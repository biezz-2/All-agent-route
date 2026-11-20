import Database from 'better-sqlite3';
import { HybridRetrievalEngine, SearchableItem, RetrievalResult } from '../retrieval/engine.js';
import { OutputGovernor, TruncationResult } from '../governor/output.js';
import {
  computeCanonicalToolHash,
  extractCompactDescription,
  maskSensitiveArgs,
  ToolDefinition,
  ToolTier,
} from './security.js';
import crypto from 'node:crypto';

const VALID_TIERS: readonly number[] = [0, 1, 2];

/** Fail-closed tier validation: only ToolTier 0, 1, 2 are permitted. */
function assertValidTier(tier: unknown, context: string): void {
  if (typeof tier !== 'number' || !VALID_TIERS.includes(tier)) {
    throw new Error(`E_SECURITY_UNDEFINED_TIER: ${context} must be a valid tier (0, 1, or 2).`);
  }
}

/**
 * Canonical identifier rules (fail-closed, applied consistently to
 * register / describe / approve / execute):
 * - each component: 1-128 chars, charset [A-Za-z0-9._-], must start
 *   with an alphanumeric, and MUST NOT contain whitespace or '::'
 * - composite tool IDs use exactly one '::' separator
 *
 * Identifiers are NEVER silently trimmed: any deviation is rejected
 * with E_INVALID_IDENTIFIER so authorization and dispatch always
 * operate on the exact same canonical values.
 */
const IDENTIFIER_COMPONENT_PATTERN = /^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$/;

function assertIdentifierComponent(value: string, label: string): string {
  if (typeof value !== 'string' || !IDENTIFIER_COMPONENT_PATTERN.test(value)) {
    throw new Error(
      `E_INVALID_IDENTIFIER: ${label} must be 1-128 chars matching [A-Za-z0-9._-] ` +
        `(start alphanumeric, no whitespace, no '::'). Got: ${JSON.stringify(value)}`
    );
  }
  return value;
}

function parseToolId(toolId: string): { serverId: string; toolName: string } {
  if (typeof toolId !== 'string') {
    throw new Error(`E_INVALID_IDENTIFIER: Tool ID must be a string. Got: ${JSON.stringify(toolId)}`);
  }
  const parts = toolId.split('::');
  if (parts.length !== 2) {
    throw new Error(`E_INVALID_IDENTIFIER: Tool ID must be in 'server::tool' format (exactly one '::'). Got: ${JSON.stringify(toolId)}`);
  }
  return {
    serverId: assertIdentifierComponent(parts[0], 'server ID'),
    toolName: assertIdentifierComponent(parts[1], 'tool name'),
  };
}

export interface ToolRecord {
  id: string;
  server_id: string;
  name: string;
  description_full: string;
  description_compact: string;
  schema_json: string;
  annotations_json?: string;
  approved_hash: string;
  pending_hash?: string | null;
  pending_schema_json?: string | null;
  pending_description_full?: string | null;
  pending_description_compact?: string | null;
  pending_annotations_json?: string | null;
  schema_diff_json?: string | null;
  tier: number;
  is_pinned: number;
  is_enabled: number;
  status: string;
}

export class GatewayCore {
  private db: Database.Database;
  private retrieval: HybridRetrievalEngine;
  private governor: OutputGovernor;
  private auditFailures = 0;

  constructor(db: Database.Database) {
    this.db = db;
    this.retrieval = new HybridRetrievalEngine();
    this.governor = new OutputGovernor(undefined, db);
    this.reloadIndex();
  }

  public reloadIndex(): void {
    const rows = this.db
      .prepare(
        `SELECT t.id, t.server_id, t.name, t.description_full, t.description_compact, t.tier
         FROM tools t
         JOIN servers s ON s.id = t.server_id
         WHERE t.is_enabled = 1 AND t.status = 'ACTIVE' AND s.status = 'ACTIVE'`
      )
      .all() as Array<{
      id: string;
      server_id: string;
      name: string;
      description_full: string;
      description_compact: string;
      tier: number;
    }>;

    const items: SearchableItem[] = rows.map((r) => ({
      id: r.id,
      server_id: r.server_id,
      name: r.name,
      description: r.description_full,
      compact: r.description_compact,
      tier: r.tier,
    }));

    this.retrieval.indexTools(items);
  }

  /**
   * Register or update tool with Canonical JSON SHA-256 verification
   */
  public registerTool(
    serverId: string,
    tool: ToolDefinition,
    options: {
      tier?: ToolTier;
      isPinned?: boolean;
      autoApprove?: boolean;
      /**
       * Reaktivasi tool DISABLED yang definisinya masih sama (hash approved
       * cocok). Dipakai untuk registrasi terkelola (skill/upstream sync) di
       * mana DISABLED berarti "stale", bukan keputusan admin.
       */
      reviveDisabled?: boolean;
      /** Tunda reloadIndex — untuk registrasi batch; caller reload sekali di akhir. */
      deferIndexReload?: boolean;
    } = {}
  ): { toolId: string; status: string; hash: string } {
    const canonicalServerId = assertIdentifierComponent(serverId, 'server ID');
    const canonicalToolName = assertIdentifierComponent(tool.name, 'tool name');
    const toolId = `${canonicalServerId}::${canonicalToolName}`;
    const hash = computeCanonicalToolHash(tool);
    const compactDesc = extractCompactDescription(tool.description);
    const schemaJson = JSON.stringify(tool.inputSchema || {});
    const annotationsJson = JSON.stringify(tool.annotations || {});
    // Fail-closed: caller-supplied tier must be a valid ToolTier before any lookup
    if (options.tier !== undefined) {
      assertValidTier(options.tier, `options.tier for tool '${toolId}'`);
    }
    const descriptionFull = tool.description || '';
    const assignedTier = options.tier !== undefined ? options.tier : 1; // Default fail-closed: 1 (WRITE)
    const reload = () => {
      if (!options.deferIndexReload) this.reloadIndex();
    };

    const existing = this.db.prepare('SELECT * FROM tools WHERE id = ?').get(toolId) as ToolRecord | undefined;

    if (!existing) {
      // New tool registration
      const status = options.autoApprove ? 'ACTIVE' : 'PENDING_APPROVAL';
      const isEnabled = options.autoApprove ? 1 : 0;
      const approvedHash = options.autoApprove ? hash : '';
      const pendingHash = options.autoApprove ? null : hash;

      this.db
        .prepare(`
          INSERT INTO tools (
            id, server_id, name, description_full, description_compact,
            schema_json, annotations_json, approved_hash, pending_hash,
            pending_schema_json, pending_description_full, pending_description_compact,
            pending_annotations_json,
            tier, is_pinned, is_enabled, status
          ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
        `)
        .run(
          toolId,
          canonicalServerId,
          canonicalToolName,
          descriptionFull,
          compactDesc,
          schemaJson,
          annotationsJson,
          approvedHash,
          pendingHash,
          pendingHash ? schemaJson : null,
          pendingHash ? descriptionFull : null,
          pendingHash ? compactDesc : null,
          pendingHash ? annotationsJson : null,
          assignedTier,
          options.isPinned ? 1 : 0,
          isEnabled,
          status
        );

      if (isEnabled) reload();
      this.logAudit({
        client_id: 'system',
        tool_id: toolId,
        action_tier: 'ADMIN',
        args: { name: tool.name, hash, tier: assignedTier, auto_approve: !!options.autoApprove },
        status: 'REGISTERED',
        latency_ms: 0,
      });
      return { toolId, status, hash };
    }

    // Existing tool update check
    if (existing.approved_hash === hash) {
      // Definition matches the approved hash: clear any stale pending review
      // state (e.g. upstream reverted a rug-pull attempt) and restore ACTIVE
      // if the tool was auto-disabled by the pending-review lock.
      const hadPending = !!(existing.pending_hash || existing.pending_schema_json);
      if (hadPending) {
        const restoreActive =
          existing.approved_hash !== '' &&
          (existing.status === 'LOCKED_PENDING_REVIEW' || existing.status === 'PENDING_APPROVAL');
        const newStatus = restoreActive ? 'ACTIVE' : existing.status;
        const newEnabled = restoreActive ? 1 : existing.is_enabled;

        this.db
          .prepare(`
            UPDATE tools SET
              pending_hash = NULL,
              pending_schema_json = NULL,
              pending_description_full = NULL,
              pending_description_compact = NULL,
              pending_annotations_json = NULL,
              schema_diff_json = NULL,
              status = ?,
              is_enabled = ?,
              updated_at = CURRENT_TIMESTAMP
            WHERE id = ?
          `)
          .run(newStatus, newEnabled, toolId);

        if (restoreActive) reload();
        return { toolId, status: newStatus, hash };
      }
      // Registrasi terkelola (skill/upstream): DISABLED di sini berarti stale
      // (file dihapus / tool hilang dari upstream), bukan keputusan admin —
      // hidupkan kembali bila definisi approved masih sama.
      if (options.reviveDisabled && existing.status === 'DISABLED' && existing.is_enabled === 0) {
        this.db
          .prepare(
            `UPDATE tools SET status = 'ACTIVE', is_enabled = 1, updated_at = CURRENT_TIMESTAMP WHERE id = ?`
          )
          .run(toolId);
        reload();
        this.logAudit({
          client_id: 'system',
          tool_id: toolId,
          action_tier: 'ADMIN',
          args: { hash, reason: 'revive_disabled' },
          status: 'REVIVED',
          latency_ms: 0,
        });
        return { toolId, status: 'ACTIVE', hash };
      }
      // No schema change
      return { toolId, status: existing.status, hash };
    }

    // Never-approved tool (approved_hash = ''): re-registration stays in the
    // PENDING_APPROVAL lifecycle — it is not a rug-pull against an approved hash.
    if (existing.approved_hash === '') {
      this.db
        .prepare(`
          UPDATE tools SET
            description_full = ?,
            description_compact = ?,
            schema_json = ?,
            annotations_json = ?,
            pending_hash = ?,
            pending_schema_json = ?,
            pending_description_full = ?,
            pending_description_compact = ?,
            pending_annotations_json = ?,
            schema_diff_json = NULL,
            status = 'PENDING_APPROVAL',
            is_enabled = 0,
            updated_at = CURRENT_TIMESTAMP
          WHERE id = ?
        `)
        .run(
          descriptionFull,
          compactDesc,
          schemaJson,
          annotationsJson,
          hash,
          schemaJson,
          descriptionFull,
          compactDesc,
          annotationsJson,
          toolId
        );

      reload();
      return { toolId, status: 'PENDING_APPROVAL', hash };
    }

    if (existing.pending_hash === hash) {
      // Same pending definition re-registered: refresh stored pending payload
      // (defensive; hash covers the full definition so payload is identical).
      this.db
        .prepare(`
          UPDATE tools SET
            pending_schema_json = ?,
            pending_description_full = ?,
            pending_description_compact = ?,
            pending_annotations_json = ?,
            updated_at = CURRENT_TIMESTAMP
          WHERE id = ?
        `)
        .run(schemaJson, descriptionFull, compactDesc, annotationsJson, toolId);

      return { toolId, status: 'LOCKED_PENDING_REVIEW', hash };
    }

    // Upstream mutation detected! Rug-pull prevention: keep the approved
    // schema live and stage the new definition in pending_* columns.
    const status = 'LOCKED_PENDING_REVIEW';
    this.db
      .prepare(`
        UPDATE tools SET
          pending_hash = ?,
          pending_schema_json = ?,
          pending_description_full = ?,
          pending_description_compact = ?,
          pending_annotations_json = ?,
          schema_diff_json = ?,
          status = ?,
          is_enabled = 0,
          updated_at = CURRENT_TIMESTAMP
        WHERE id = ?
      `)
      .run(
        hash,
        schemaJson,
        descriptionFull,
        compactDesc,
        annotationsJson,
        JSON.stringify({ old_hash: existing.approved_hash, new_hash: hash }),
        status,
        toolId
      );

    reload();
    this.logAudit({
      client_id: 'system',
      tool_id: toolId,
      action_tier: 'ADMIN',
      args: { old_hash: existing.approved_hash, new_hash: hash },
      status: 'RUG_PULL_DETECTED',
      latency_ms: 0,
    });
    return { toolId, status, hash };
  }

  /**
   * Approve tool changes explicitly (Admin action).
   * Only tools awaiting review (PENDING_APPROVAL or LOCKED_PENDING_REVIEW with
   * a non-null pending_hash) may be approved — this prevents approveTool from
   * re-enabling manually DISABLED tools or silently "approving" ACTIVE tools.
   */
  public approveTool(toolId: string, assignedTier?: ToolTier): void {
    const { serverId: canonicalServerId, toolName: canonicalToolName } = parseToolId(toolId);
    const canonicalToolId = `${canonicalServerId}::${canonicalToolName}`;
    const existing = this.db.prepare('SELECT * FROM tools WHERE id = ?').get(canonicalToolId) as ToolRecord | undefined;
    if (!existing) {
      throw new Error(`Tool '${canonicalToolId}' not found.`);
    }

    const approvableStatuses = ['PENDING_APPROVAL', 'LOCKED_PENDING_REVIEW'];
    if (!existing.pending_hash || !approvableStatuses.includes(existing.status)) {
      throw new Error(
        `Tool '${toolId}' is not awaiting approval (status='${existing.status}', pending_hash=${existing.pending_hash ?? 'null'}).`
      );
    }

    if (assignedTier !== undefined) {
      assertValidTier(assignedTier, `assignedTier for tool '${toolId}'`);
    }

    const tierToSet = assignedTier !== undefined ? assignedTier : existing.tier;

    this.db
      .prepare(`
        UPDATE tools SET
          approved_hash = pending_hash,
          description_full = COALESCE(pending_description_full, description_full),
          description_compact = COALESCE(pending_description_compact, description_compact),
          schema_json = COALESCE(pending_schema_json, schema_json),
          annotations_json = COALESCE(pending_annotations_json, annotations_json),
          pending_hash = NULL,
          pending_schema_json = NULL,
          pending_description_full = NULL,
          pending_description_compact = NULL,
          pending_annotations_json = NULL,
          schema_diff_json = NULL,
          status = 'ACTIVE',
          is_enabled = 1,
          tier = ?,
          updated_at = CURRENT_TIMESTAMP
        WHERE id = ?
      `)
      .run(tierToSet, canonicalToolId);

    this.reloadIndex();
    this.logAudit({
      client_id: 'system',
      tool_id: toolId,
      action_tier: 'ADMIN',
      args: { approved_hash: existing.pending_hash, tier: tierToSet },
      status: 'APPROVED',
      latency_ms: 0,
    });
  }

  /**
   * Search tools dynamically via hybrid lexical engine
   */
  public searchTools(query: string, limit: number = 5): RetrievalResult[] {
    return this.retrieval.search(query, limit);
  }

  /**
   * Describe tool schema on demand
   */
  public describeTool(toolId: string): { id: string; name: string; serverId: string; description: string; schema: unknown; tier: number } {
    const { serverId: canonicalServerId, toolName: canonicalToolName } = parseToolId(toolId);
    const canonicalToolId = `${canonicalServerId}::${canonicalToolName}`;
    const row = this.db.prepare('SELECT * FROM tools WHERE id = ? AND is_enabled = 1').get(canonicalToolId) as ToolRecord | undefined;
    if (!row) {
      throw new Error(`Tool '${canonicalToolId}' not found or inactive.`);
    }

    return {
      id: row.id,
      name: row.name,
      serverId: row.server_id,
      description: row.description_full,
      schema: JSON.parse(row.schema_json),
      tier: row.tier,
    };
  }

  /**
   * Tier-enforced tool execution gate (Fail-Closed)
   *
   * @param allowedTier 0 = invoke_read, 1 = invoke_write, 2 = invoke_destructive
   */
  public async executeTool(
    allowedTier: ToolTier,
    serverId: string,
    toolName: string,
    args: Record<string, unknown>,
    executorFn: (serverId: string, toolName: string, args: Record<string, unknown>) => Promise<string>,
    clientId: string = 'system',
    sessionId?: string
  ): Promise<TruncationResult> {
    // Fail-Closed: allowedTier MUST be a valid ToolTier (0, 1, 2) before any lookup.
    // NaN / out-of-range / non-number values would make `tool.tier > allowedTier` false
    // and silently bypass the tier gate.
    assertValidTier(allowedTier, 'allowedTier');

    // Canonical identifiers: strict validation, NEVER silently trimmed.
    // Authorization lookup and executor dispatch use the same canonical
    // values, eliminating the dispatch/authorization divergence.
    const canonicalServerId = assertIdentifierComponent(serverId, 'server ID');
    const canonicalToolName = assertIdentifierComponent(toolName, 'tool name');

    const toolId = `${canonicalServerId}::${canonicalToolName}`;
    const tool = this.db.prepare('SELECT tier, is_enabled, status FROM tools WHERE id = ?').get(toolId) as
      | { tier: number; is_enabled: number; status: string }
      | undefined;

    if (!tool || tool.is_enabled !== 1 || tool.status !== 'ACTIVE') {
      throw new Error(`E_TOOL_NOT_FOUND: Tool '${toolId}' is not registered, not approved, or disabled.`);
    }

    // Fail-Closed Server Status Gate: the owning server must exist and be ACTIVE.
    // A tool row without a matching server row, or a server whose status is
    // DISABLED/DEGRADED (or anything other than 'ACTIVE'), is never executable.
    const server = this.db.prepare('SELECT status FROM servers WHERE id = ?').get(canonicalServerId) as
      | { status: string | null }
      | undefined;

    if (!server || server.status !== 'ACTIVE') {
      const serverStatus = server ? String(server.status) : 'MISSING';
      throw new Error(
        `E_SERVER_UNAVAILABLE: Server '${canonicalServerId}' (status: ${serverStatus}) is not ACTIVE. ` +
          `Tool '${toolId}' execution blocked.`
      );
    }

    // Fail-Closed: tier MUST be strictly a defined ToolTier (0, 1, or 2) from DB
    if (tool.tier === undefined || tool.tier === null || ![0, 1, 2].includes(tool.tier)) {
      throw new Error(`E_SECURITY_UNDEFINED_TIER: Tool '${toolId}' has no valid tier defined. Execution blocked.`);
    }

    // Fail-Closed Tier Verification
    if (tool.tier > allowedTier) {
      const errCode = allowedTier === 0 ? 'E_TIER_VIOLATION_READ_ONLY' : 'E_TIER_VIOLATION_WRITE_ONLY';
      const errMsg = `[Gate Reject: ${errCode}] Tool '${toolId}' is Tier ${tool.tier}, but called via invoke_tier ${allowedTier}. Execution blocked.`;

      // Log blocked attempt to audit
      this.logAudit({
        client_id: clientId,
        session_id: sessionId,
        tool_id: toolId,
        action_tier: allowedTier === 0 ? 'READ' : allowedTier === 1 ? 'WRITE' : 'DESTRUCTIVE',
        args,
        status: 'BLOCKED_TIER',
        latency_ms: 0,
      });

      throw new Error(errMsg);
    }

    const start = Date.now();
    let rawOutput: string;
    let status = 'SUCCESS';
    const auditSession = { client_id: clientId, session_id: sessionId };

    try {
      rawOutput = await executorFn(canonicalServerId, canonicalToolName, args);
    } catch (err: unknown) {
      const message = err instanceof Error ? err.message : String(err);
      this.logAudit({
        ...auditSession,
        tool_id: toolId,
        action_tier: allowedTier === 0 ? 'READ' : allowedTier === 1 ? 'WRITE' : 'DESTRUCTIVE',
        args,
        status: 'ERROR',
        latency_ms: Date.now() - start,
      });
      throw err;
    }

    const latencyMs = Date.now() - start;
    const governed = this.governor.govern(rawOutput, 'text/plain', { toolId });
    if (governed.isTruncated) status = 'TRUNCATED';

    this.logAudit({
      ...auditSession,
      tool_id: toolId,
      action_tier: allowedTier === 0 ? 'READ' : allowedTier === 1 ? 'WRITE' : 'DESTRUCTIVE',
      args,
      status,
      latency_ms: latencyMs,
      output_chars: governed.charSize,
      artifact_id: governed.artifactId,
    });

    return governed;
  }

  /**
   * Audit internal (non-tool-call): jalur trusted seperti sync SQL internal
   * ke upstream. Args harus sudah di-redact — JANGAN pernah kirim konten
   * skill / SQL mentah; cukup hash + metadata.
   */
  public auditInternal(
    toolId: string,
    args: Record<string, unknown>,
    status: string,
    clientId: string = 'system',
    sessionId?: string
  ): void {
    this.logAudit({
      client_id: clientId,
      session_id: sessionId,
      tool_id: toolId,
      action_tier: 'ADMIN',
      args,
      status,
      latency_ms: 0,
    });
  }

  public readArtifact(id: string, offset: number = 0, limit: number = 12000) {
    return this.governor.readArtifact(id, offset, limit);
  }

  /** Hapus artefak kedaluwarsa (TTL 24 jam) — dipanggil scheduler di index.ts. */
  public cleanExpiredArtifacts(ttlHours: number = 24): number {
    return this.governor.cleanExpiredArtifacts(ttlHours);
  }

  /**
   * Number of audit log writes that failed to persist (serialization or DB error).
   * Fail-closed observability: callers/tests can assert this stays 0 in healthy runs.
   */
  public getAuditFailureCount(): number {
    return this.auditFailures;
  }

  private logAudit(entry: {
    client_id: string;
    session_id?: string;
    tool_id: string;
    action_tier: string;
    args: Record<string, unknown>;
    status: string;
    latency_ms: number;
    output_chars?: number;
    artifact_id?: string;
  }): void {
    const id = crypto.randomUUID();
    let status = entry.status;
    let argsHash: string;
    let maskedArgsJson: string;

    // Serialization MUST happen inside a guarded block: circular refs, BigInt,
    // or toJSON() throwing would otherwise escape before the DB try/catch.
    try {
      const argsJson = JSON.stringify(entry.args);
      argsHash = crypto.createHash('sha256').update(argsJson, 'utf8').digest('hex');
      maskedArgsJson = JSON.stringify(maskSensitiveArgs(entry.args));
    } catch (serErr: unknown) {
      this.auditFailures++;
      const serMsg = serErr instanceof Error ? serErr.message : String(serErr);
      console.error(`[omnigate:audit] args serialization failed for tool '${entry.tool_id}' (status=${entry.status}): ${serMsg}`);
      // Still persist a degraded row so the event is not silently lost.
      argsHash = '[unserializable-args]';
      maskedArgsJson = JSON.stringify({ audit_error: 'args_not_serializable', detail: serMsg });
      status = `${entry.status}:AUDIT_SERIALIZE_FAIL`;
    }

    try {
      this.db
        .prepare(`
          INSERT INTO audit_logs (
            id, session_id, client_id, tool_id, action_tier, args_hash,
            masked_args_json, status, latency_ms, output_chars, artifact_id
          ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
        `)
        .run(
          id,
          entry.session_id ?? null,
          entry.client_id,
          entry.tool_id,
          entry.action_tier,
          argsHash,
          maskedArgsJson,
          status,
          entry.latency_ms,
          entry.output_chars || 0,
          entry.artifact_id || null
        );
    } catch (dbErr: unknown) {
      // Audit persistence must never break tool execution, but failures are
      // no longer silent: counted + surfaced on stderr for operators.
      this.auditFailures++;
      const dbMsg = dbErr instanceof Error ? dbErr.message : String(dbErr);
      console.error(`[omnigate:audit] failed to persist audit log for tool '${entry.tool_id}' (status=${entry.status}): ${dbMsg}`);
    }
  }
}
