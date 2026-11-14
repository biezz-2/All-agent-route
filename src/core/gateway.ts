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

  constructor(db: Database.Database) {
    this.db = db;
    this.retrieval = new HybridRetrievalEngine();
    this.governor = new OutputGovernor();
    this.reloadIndex();
  }

  public reloadIndex(): void {
    const rows = this.db
      .prepare("SELECT id, server_id, name, description_full, description_compact, tier FROM tools WHERE is_enabled = 1 AND status = 'ACTIVE'")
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
    options: { tier?: ToolTier; isPinned?: boolean; autoApprove?: boolean } = {}
  ): { toolId: string; status: string; hash: string } {
    const toolId = `${serverId}::${tool.name}`;
    const hash = computeCanonicalToolHash(tool);
    const compactDesc = extractCompactDescription(tool.description);
    const schemaJson = JSON.stringify(tool.inputSchema || {});
    const annotationsJson = JSON.stringify(tool.annotations || {});
    const descriptionFull = tool.description || '';
    const assignedTier = options.tier !== undefined ? options.tier : 1; // Default fail-closed: 1 (WRITE)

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
          serverId,
          tool.name,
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

      if (isEnabled) this.reloadIndex();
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

        if (restoreActive) this.reloadIndex();
        return { toolId, status: newStatus, hash };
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

      this.reloadIndex();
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

    this.reloadIndex();
    return { toolId, status, hash };
  }

  /**
   * Approve tool changes explicitly (Admin action).
   * Only tools awaiting review (PENDING_APPROVAL or LOCKED_PENDING_REVIEW with
   * a non-null pending_hash) may be approved — this prevents approveTool from
   * re-enabling manually DISABLED tools or silently "approving" ACTIVE tools.
   */
  public approveTool(toolId: string, assignedTier?: ToolTier): void {
    const existing = this.db.prepare('SELECT * FROM tools WHERE id = ?').get(toolId) as ToolRecord | undefined;
    if (!existing) {
      throw new Error(`Tool '${toolId}' not found.`);
    }

    const approvableStatuses = ['PENDING_APPROVAL', 'LOCKED_PENDING_REVIEW'];
    if (!existing.pending_hash || !approvableStatuses.includes(existing.status)) {
      throw new Error(
        `Tool '${toolId}' is not awaiting approval (status='${existing.status}', pending_hash=${existing.pending_hash ?? 'null'}).`
      );
    }

    if (assignedTier !== undefined && ![0, 1, 2].includes(assignedTier)) {
      throw new Error(`E_INVALID_TIER: assignedTier must be a defined ToolTier (0, 1, or 2).`);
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
      .run(tierToSet, toolId);

    this.reloadIndex();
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
    const row = this.db.prepare('SELECT * FROM tools WHERE id = ? AND is_enabled = 1').get(toolId) as ToolRecord | undefined;
    if (!row) {
      throw new Error(`Tool '${toolId}' not found or inactive.`);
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
    clientId: string = 'system'
  ): Promise<TruncationResult> {
    const cleanedServer = serverId.trim();
    const cleanedTool = toolName.trim();

    // Verify server and tool name do not contain traversal or separator injection
    if (!cleanedServer || !cleanedTool || cleanedServer.includes('::') || cleanedTool.includes('::')) {
      throw new Error(`E_INVALID_IDENTIFIER: Server ID and tool name must not contain '::' or be empty.`);
    }

    const toolId = `${cleanedServer}::${cleanedTool}`;
    const tool = this.db.prepare('SELECT tier, is_enabled, status FROM tools WHERE id = ?').get(toolId) as
      | { tier: number; is_enabled: number; status: string }
      | undefined;

    if (!tool || tool.is_enabled !== 1 || tool.status !== 'ACTIVE') {
      throw new Error(`E_TOOL_NOT_FOUND: Tool '${toolId}' is not registered, not approved, or disabled.`);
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

    try {
      rawOutput = await executorFn(serverId, toolName, args);
    } catch (err: unknown) {
      const message = err instanceof Error ? err.message : String(err);
      this.logAudit({
        client_id: clientId,
        tool_id: toolId,
        action_tier: allowedTier === 0 ? 'READ' : allowedTier === 1 ? 'WRITE' : 'DESTRUCTIVE',
        args,
        status: 'ERROR',
        latency_ms: Date.now() - start,
      });
      throw err;
    }

    const latencyMs = Date.now() - start;
    const governed = this.governor.govern(rawOutput);
    if (governed.isTruncated) status = 'TRUNCATED';

    this.logAudit({
      client_id: clientId,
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

  public readArtifact(id: string, offset: number = 0, limit: number = 12000) {
    return this.governor.readArtifact(id, offset, limit);
  }

  private logAudit(entry: {
    client_id: string;
    tool_id: string;
    action_tier: string;
    args: Record<string, unknown>;
    status: string;
    latency_ms: number;
    output_chars?: number;
    artifact_id?: string;
  }): void {
    const id = crypto.randomUUID();
    const argsJson = JSON.stringify(entry.args);
    const argsHash = crypto.createHash('sha256').update(argsJson, 'utf8').digest('hex');
    const maskedArgsJson = JSON.stringify(maskSensitiveArgs(entry.args));

    try {
      this.db
        .prepare(`
          INSERT INTO audit_logs (
            id, client_id, tool_id, action_tier, args_hash,
            masked_args_json, status, latency_ms, output_chars, artifact_id
          ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
        `)
        .run(
          id,
          entry.client_id,
          entry.tool_id,
          entry.action_tier,
          argsHash,
          maskedArgsJson,
          entry.status,
          entry.latency_ms,
          entry.output_chars || 0,
          entry.artifact_id || null
        );
    } catch {
      // prevent audit log insertion failure from breaking tool execution
    }
  }
}
