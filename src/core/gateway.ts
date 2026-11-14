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
  pending_hash?: string;
  schema_diff_json?: string;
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
            tier, is_pinned, is_enabled, status
          ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
        `)
        .run(
          toolId,
          canonicalServerId,
          canonicalToolName,
          tool.description || '',
          compactDesc,
          schemaJson,
          annotationsJson,
          approvedHash,
          pendingHash,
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
      // No schema change
      return { toolId, status: existing.status, hash };
    }

    // Upstream mutation detected! Rug-pull prevention
    const status = 'LOCKED_PENDING_REVIEW';
    this.db
      .prepare(`
        UPDATE tools SET
          pending_hash = ?,
          schema_diff_json = ?,
          status = ?,
          is_enabled = 0,
          updated_at = CURRENT_TIMESTAMP
        WHERE id = ?
      `)
      .run(hash, JSON.stringify({ old_hash: existing.approved_hash, new_hash: hash }), status, toolId);

    this.reloadIndex();
    return { toolId, status, hash };
  }

  /**
   * Approve tool changes explicitly (Admin action)
   */
  public approveTool(toolId: string, assignedTier?: ToolTier): void {
    const { serverId: canonicalServerId, toolName: canonicalToolName } = parseToolId(toolId);
    const canonicalToolId = `${canonicalServerId}::${canonicalToolName}`;
    const existing = this.db.prepare('SELECT * FROM tools WHERE id = ?').get(canonicalToolId) as ToolRecord | undefined;
    if (!existing) {
      throw new Error(`Tool '${canonicalToolId}' not found.`);
    }

    if (assignedTier !== undefined) {
      assertValidTier(assignedTier, `assignedTier for tool '${toolId}'`);
    }
    const hashToApprove = existing.pending_hash || existing.approved_hash;
    const tierToSet = assignedTier !== undefined ? assignedTier : existing.tier;

    this.db
      .prepare(`
        UPDATE tools SET
          approved_hash = ?,
          pending_hash = NULL,
          schema_diff_json = NULL,
          status = 'ACTIVE',
          is_enabled = 1,
          tier = ?,
          updated_at = CURRENT_TIMESTAMP
        WHERE id = ?
      `)
      .run(hashToApprove, tierToSet, canonicalToolId);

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
    clientId: string = 'system'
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
    const server = this.db.prepare('SELECT status FROM servers WHERE id = ?').get(cleanedServer) as
      | { status: string | null }
      | undefined;

    if (!server || server.status !== 'ACTIVE') {
      const serverStatus = server ? String(server.status) : 'MISSING';
      throw new Error(
        `E_SERVER_UNAVAILABLE: Server '${cleanedServer}' (status: ${serverStatus}) is not ACTIVE. ` +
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
      rawOutput = await executorFn(canonicalServerId, canonicalToolName, args);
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
