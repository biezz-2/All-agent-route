import { HybridRetrievalEngine } from '../retrieval/engine.js';
import { OutputGovernor } from '../governor/output.js';
import { computeCanonicalToolHash, extractCompactDescription, maskSensitiveArgs, } from './security.js';
import crypto from 'node:crypto';
export class GatewayCore {
    db;
    retrieval;
    governor;
    supervisor;
    constructor(db) {
        this.db = db;
        this.retrieval = new HybridRetrievalEngine();
        this.governor = new OutputGovernor();
        this.reloadIndex();
    }
    setSupervisor(supervisor) {
        this.supervisor = supervisor;
    }
    reloadIndex() {
        const rows = this.db
            .prepare("SELECT id, server_id, name, description_full, description_compact, tier FROM tools WHERE is_enabled = 1 AND status = 'ACTIVE'")
            .all();
        const items = rows.map((r) => ({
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
    registerTool(serverId, tool, options = {}) {
        const toolId = `${serverId}::${tool.name}`;
        const hash = computeCanonicalToolHash(tool);
        const compactDesc = extractCompactDescription(tool.description);
        const schemaJson = JSON.stringify(tool.inputSchema || {});
        const annotationsJson = JSON.stringify(tool.annotations || {});
        const assignedTier = options.tier !== undefined ? options.tier : 1; // Default fail-closed: 1 (WRITE)
        const existing = this.db.prepare('SELECT * FROM tools WHERE id = ?').get(toolId);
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
                .run(toolId, serverId, tool.name, tool.description || '', compactDesc, schemaJson, annotationsJson, approvedHash, pendingHash, assignedTier, options.isPinned ? 1 : 0, isEnabled, status);
            if (isEnabled)
                this.reloadIndex();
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
    approveTool(toolId, assignedTier) {
        const existing = this.db.prepare('SELECT * FROM tools WHERE id = ?').get(toolId);
        if (!existing) {
            throw new Error(`Tool '${toolId}' not found.`);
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
            .run(hashToApprove, tierToSet, toolId);
        this.reloadIndex();
    }
    /**
     * Search tools dynamically via hybrid lexical engine
     */
    searchTools(query, limit = 5) {
        return this.retrieval.search(query, limit);
    }
    /**
     * Describe tool schema on demand
     */
    describeTool(toolId) {
        const row = this.db.prepare('SELECT * FROM tools WHERE id = ? AND is_enabled = 1').get(toolId);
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
    async executeTool(allowedTier, serverId, toolName, args, executorFn, clientId = 'system') {
        const cleanedServer = serverId.trim();
        const cleanedTool = toolName.trim();
        // Verify server and tool name do not contain traversal or separator injection
        if (!cleanedServer || !cleanedTool || cleanedServer.includes('::') || cleanedTool.includes('::')) {
            throw new Error(`E_INVALID_IDENTIFIER: Server ID and tool name must not contain '::' or be empty.`);
        }
        const toolId = `${cleanedServer}::${cleanedTool}`;
        const tool = this.db.prepare('SELECT tier, is_enabled, status FROM tools WHERE id = ?').get(toolId);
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
        let rawOutput;
        let status = 'SUCCESS';
        const actualExecutor = executorFn || (this.supervisor ? this.supervisor.executeTool.bind(this.supervisor) : undefined);
        if (!actualExecutor) {
            throw new Error(`E_NO_EXECUTOR: No executor function provided and no supervisor configured.`);
        }
        try {
            rawOutput = await actualExecutor(serverId, toolName, args);
        }
        catch (err) {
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
        if (governed.isTruncated) {
            status = 'TRUNCATED';
            if (governed.artifactId) {
                const expiresAt = new Date(Date.now() + 24 * 60 * 60 * 1000).toISOString();
                this.db
                    .prepare(`
            INSERT OR REPLACE INTO artifacts (
              id, tool_id, content_path, byte_size, char_size, mime_type, expires_at
            ) VALUES (?, ?, ?, ?, ?, ?, ?)
          `)
                    .run(governed.artifactId, toolId, governed.artifactId, governed.byteSize, governed.charSize, 'text/plain', expiresAt);
            }
        }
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
    readArtifact(id, offset = 0, limit = 12000) {
        return this.governor.readArtifact(id, offset, limit);
    }
    logAudit(entry) {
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
                .run(id, entry.client_id, entry.tool_id, entry.action_tier, argsHash, maskedArgsJson, entry.status, entry.latency_ms, entry.output_chars || 0, entry.artifact_id || null);
        }
        catch {
            // prevent audit log insertion failure from breaking tool execution
        }
    }
}
