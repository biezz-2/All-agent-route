import Database from 'better-sqlite3';
import type { ContentBlock } from '@modelcontextprotocol/sdk/types.js';
import { HybridRetrievalEngine, SearchableItem, RetrievalResult } from '../retrieval/engine.js';
import { OutputGovernor, TruncationResult } from '../governor/output.js';
import {
  canonicalizeJson,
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

/**
 * Hasil tool terstruktur non-teks: executor mengembalikan MCP content
 * blocks (mis. {type:'image', data:<base64>, mimeType}) yang diteruskan
 * apa adanya ke response tools/call — melewati OutputGovernor karena
 * payload biner tidak bisa di-govern sebagai teks. Eksekusi tetap
 * melewati tier gate, server-status gate, dan audit seperti biasa.
 */
export interface StructuredToolOutput {
  contentBlocks: ContentBlock[];
  /** Ringkasan teks opsional untuk fallback content / audit. */
  summary?: string;
}

export type ToolExecutorResult = string | StructuredToolOutput;
export type ToolExecutorFn = (
  serverId: string,
  toolName: string,
  args: Record<string, unknown>
) => Promise<ToolExecutorResult>;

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
    executorFn: ToolExecutorFn,
    clientId: string = 'system',
    sessionId?: string
  ): Promise<TruncationResult & { contentBlocks?: ContentBlock[] }> {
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

    // Client grant enforcement (fail-closed saat aktif): client 'system'
    // (stdio lokal / internal) selalu exempt. Enforcement aktif bila env
    // OMNIGATE_ENFORCE_CLIENT_GRANTS='true' ATAU client punya >=1 baris di
    // client_grants. Tanpa grant yang cocok -> tolak.
    const grantClientId = clientId || 'system';
    if (grantClientId !== 'system' && this.clientGrantsEnforced(grantClientId)) {
      const maxAllowedTier = this.checkClientGrant(grantClientId, canonicalServerId);
      if (maxAllowedTier === null || tool.tier > maxAllowedTier) {
        this.logAudit({
          client_id: grantClientId,
          session_id: sessionId,
          tool_id: toolId,
          action_tier: allowedTier === 0 ? 'READ' : allowedTier === 1 ? 'WRITE' : 'DESTRUCTIVE',
          args,
          status: 'DENIED_PERMISSION',
          latency_ms: 0,
        });
        throw new Error(
          `E_GRANT_DENIED: Client '${grantClientId}' has no client_grants row permitting ` +
            `server '${canonicalServerId}' at tier ${tool.tier} (max allowed: ${maxAllowedTier ?? 'none'}).`
        );
      }
    }

    const start = Date.now();
    let rawOutput: ToolExecutorResult;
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
    let governed: TruncationResult;
    let contentBlocks: ContentBlock[] | undefined;
    if (typeof rawOutput === 'string') {
      governed = this.governor.govern(rawOutput, 'text/plain', { toolId });
      if (governed.isTruncated) status = 'TRUNCATED';
    } else {
      // Output terstruktur (image/audio/dll): bypass governor — payload
      // biner tidak masuk akal di-govern sebagai teks. Tetap teraudit.
      contentBlocks = rawOutput.contentBlocks;
      const payloadJson = JSON.stringify(contentBlocks);
      governed = {
        isTruncated: false,
        content: rawOutput.summary ?? `[structured tool output: ${contentBlocks.length} content block(s)]`,
        charSize: payloadJson.length,
        byteSize: Buffer.byteLength(payloadJson, 'utf8'),
        mimeType: 'application/json',
      };
    }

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

    return contentBlocks ? { ...governed, contentBlocks } : governed;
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

  /**
   * Hapus artefak kedaluwarsa (TTL 24 jam) — dipanggil scheduler di index.ts. */
  public cleanExpiredArtifacts(ttlHours: number = 24): number {
    return this.governor.cleanExpiredArtifacts(ttlHours);
  }

  // -------------------------------------------------------------------------
  // Tier-2 destructive approval flow (pending_approvals, schema v8)
  // -------------------------------------------------------------------------

  /** SHA-256 hex dari canonical JSON args — kontrak identik untuk request & consume. */
  public static hashToolArgs(args: Record<string, unknown>): string {
    return crypto.createHash('sha256').update(canonicalizeJson(args), 'utf8').digest('hex');
  }

  /**
   * Buat approval PENDING untuk eksekusi Tier-2. args di-hash canonical JSON
   * (urutan key tidak relevan); masked_args_json disimpan untuk review admin.
   */
  public requestTier2Approval(
    clientId: string,
    serverId: string,
    toolName: string,
    args: Record<string, unknown>,
    ttlMs: number = 5 * 60 * 1000
  ): { approvalId: string; expiresAt: number } {
    const canonicalServerId = assertIdentifierComponent(serverId, 'server ID');
    const canonicalToolName = assertIdentifierComponent(toolName, 'tool name');
    const toolId = `${canonicalServerId}::${canonicalToolName}`;
    const argsHash = GatewayCore.hashToolArgs(args);
    const maskedArgsJson = JSON.stringify(maskSensitiveArgs(args));
    const approvalId = crypto.randomUUID();
    const expiresAt = Date.now() + ttlMs;

    this.db
      .prepare(`
        INSERT INTO pending_approvals (
          id, client_id, tool_id, args_hash, masked_args_json, status, expires_at
        ) VALUES (?, ?, ?, ?, ?, 'PENDING', ?)
      `)
      .run(approvalId, clientId, toolId, argsHash, maskedArgsJson, expiresAt);

    return { approvalId, expiresAt };
  }

  /**
   * Lazy sweep: approval PENDING/APPROVED yang sudah melewati expires_at
   * ditandai EXPIRED. Tanpa ini baris kedaluwarsa tetap berstatus PENDING
   * di DB dan tampil "hidup" di dashboard padahal decide selalu gagal 400.
   */
  private sweepExpiredApprovals(): void {
    this.db
      .prepare(`
        UPDATE pending_approvals SET status = 'EXPIRED'
        WHERE status IN ('PENDING', 'APPROVED') AND expires_at <= ?
      `)
      .run(Date.now());
  }

  /**
   * Keputusan admin (APPROVED/REJECTED). Hanya baris yang masih PENDING dan
   * belum kedaluwarsa yang bisa diputuskan — return true bila UPDATE mengenai.
   */
  public decideTier2Approval(
    approvalId: string,
    decision: 'APPROVED' | 'REJECTED',
    decidedBy: string
  ): boolean {
    this.sweepExpiredApprovals();
    const res = this.db
      .prepare(`
        UPDATE pending_approvals
        SET status = ?, decided_by = ?, decided_at = CURRENT_TIMESTAMP
        WHERE id = ? AND status = 'PENDING' AND expires_at > ?
      `)
      .run(decision, decidedBy, approvalId, Date.now());
    return res.changes > 0;
  }

  /** Daftar approval terbaru (maks 200), opsional difilter per status. */
  public listTier2Approvals(status?: string): Array<Record<string, unknown>> {
    this.sweepExpiredApprovals();
    const valid = ['PENDING', 'APPROVED', 'REJECTED', 'CONSUMED', 'EXPIRED'];
    if (status !== undefined && !valid.includes(status)) {
      throw new Error(`E_INVALID_APPROVAL_STATUS: status must be one of ${valid.join(', ')}.`);
    }
    if (status !== undefined) {
      return this.db
        .prepare(
          `SELECT * FROM pending_approvals WHERE status = ?
           ORDER BY created_at DESC, id DESC LIMIT 200`
        )
        .all(status) as Array<Record<string, unknown>>;
    }
    return this.db
      .prepare(
        `SELECT * FROM pending_approvals
         ORDER BY created_at DESC, id DESC LIMIT 200`
      )
      .all() as Array<Record<string, unknown>>;
  }

  /**
   * Konsumsi approval satu-kali-pakai sebelum eksekusi Tier-2.
   * Syarat: status APPROVED, client_id/tool_id/args_hash cocok, belum expired.
   * Transisi APPROVED -> CONSUMED atomik (WHERE status='APPROVED') — replay
   * atau race kedua selalu gagal. Return true hanya bila consume berhasil.
   */
  public consumeTier2Approval(
    approvalId: string,
    clientId: string,
    toolId: string,
    argsHash: string
  ): boolean {
    const row = this.db
      .prepare(
        `SELECT status, client_id, tool_id, args_hash, expires_at
         FROM pending_approvals WHERE id = ?`
      )
      .get(approvalId) as
      | { status: string; client_id: string; tool_id: string; args_hash: string; expires_at: number }
      | undefined;

    if (
      !row ||
      row.status !== 'APPROVED' ||
      row.client_id !== clientId ||
      row.tool_id !== toolId ||
      row.args_hash !== argsHash ||
      row.expires_at <= Date.now()
    ) {
      return false;
    }

    const res = this.db
      .prepare(
        `UPDATE pending_approvals SET status = 'CONSUMED'
         WHERE id = ? AND status = 'APPROVED'`
      )
      .run(approvalId);
    return res.changes === 1;
  }

  // -------------------------------------------------------------------------
  // Client grants (client_grants, schema v8)
  // -------------------------------------------------------------------------

  /**
   * server_pattern: '*' cocok semua server; 'foo-*' prefix match; selain itu
   * exact match terhadap server_id.
   */
  private serverPatternMatches(pattern: string, serverId: string): boolean {
    if (pattern === '*') return true;
    if (pattern.endsWith('*')) {
      return serverId.startsWith(pattern.slice(0, -1));
    }
    return pattern === serverId;
  }

  /** Upsert grant (client_id, server_pattern) -> max_tier. */
  public upsertClientGrant(clientId: string, serverPattern: string, maxTier: number): void {
    assertValidTier(maxTier, `maxTier for client grant '${clientId}'/'${serverPattern}'`);
    if (typeof serverPattern !== 'string' || serverPattern.length === 0 || serverPattern.length > 256) {
      throw new Error(`E_INVALID_GRANT_PATTERN: server_pattern must be 1-256 chars.`);
    }
    this.db
      .prepare(`
        INSERT INTO client_grants (id, client_id, server_pattern, max_tier)
        VALUES (?, ?, ?, ?)
        ON CONFLICT(client_id, server_pattern)
        DO UPDATE SET max_tier = excluded.max_tier
      `)
      .run(crypto.randomUUID(), clientId, serverPattern, maxTier);
  }

  /** Hapus satu grant exact (client_id, server_pattern). Return true bila ada yang dihapus. */
  public removeClientGrant(clientId: string, serverPattern: string): boolean {
    const res = this.db
      .prepare('DELETE FROM client_grants WHERE client_id = ? AND server_pattern = ?')
      .run(clientId, serverPattern);
    return res.changes > 0;
  }

  /** Daftar grants; opsional filter per client_id. */
  public listClientGrants(clientId?: string): Array<Record<string, unknown>> {
    if (clientId !== undefined) {
      return this.db
        .prepare('SELECT * FROM client_grants WHERE client_id = ? ORDER BY server_pattern')
        .all(clientId) as Array<Record<string, unknown>>;
    }
    return this.db
      .prepare('SELECT * FROM client_grants ORDER BY client_id, server_pattern')
      .all() as Array<Record<string, unknown>>;
  }

  /**
   * Tier maksimum yang diizinkan grant untuk (clientId, serverId).
   *
   * Semantik most-specific-wins (mirip firewall rule): pattern exact
   * mengalahkan prefix 'foo-*', yang mengalahkan wildcard '*'. Ini
   * memungkinkan carve-out restriktif (mis. '*' -> tier 1 tetapi
   * 'server-ops' -> tier 0). Bila beberapa pattern setara spesifiknya,
   * max_tier tertinggi yang dipakai. Return null bila tidak ada grant
   * yang cocok. Arg `requestedTier` opsional — bila diberikan dan lebih
   * besar dari max, tetap return max (caller yang memutuskan tolak/izinkan).
   */
  public checkClientGrant(
    clientId: string,
    serverId: string,
    _requestedTier?: number
  ): number | null {
    const rows = this.db
      .prepare('SELECT server_pattern, max_tier FROM client_grants WHERE client_id = ?')
      .all(clientId) as Array<{ server_pattern: string; max_tier: number }>;
    let bestSpecificity = -1;
    let best: number | null = null;
    for (const row of rows) {
      if (!this.serverPatternMatches(row.server_pattern, serverId)) continue;
      const specificity =
        row.server_pattern === '*' ? 0 : row.server_pattern.endsWith('*') ? 1 : 2;
      if (
        specificity > bestSpecificity ||
        (specificity === bestSpecificity && (best === null || row.max_tier > best))
      ) {
        bestSpecificity = specificity;
        best = row.max_tier;
      }
    }
    return best;
  }

  /**
   * Enforcement aktif untuk client ini? Env strict mode berlaku global;
   * selain itu client dengan >=1 baris client_grants ikut ditegakkan.
   */
  private clientGrantsEnforced(clientId: string): boolean {
    if (process.env.OMNIGATE_ENFORCE_CLIENT_GRANTS === 'true') return true;
    const row = this.db
      .prepare('SELECT COUNT(*) AS c FROM client_grants WHERE client_id = ?')
      .get(clientId) as { c: number };
    return row.c > 0;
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
