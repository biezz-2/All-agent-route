import { Client } from '@modelcontextprotocol/sdk/client/index.js';
import { StdioClientTransport } from '@modelcontextprotocol/sdk/client/stdio.js';
import fs from 'node:fs';
import path from 'node:path';
import crypto from 'node:crypto';
export class StdioProcessSupervisor {
    db;
    gateway;
    activeServers = new Map();
    constructor(db, gateway) {
        this.db = db;
        this.gateway = gateway;
    }
    setGateway(gateway) {
        this.gateway = gateway;
    }
    /**
     * Resolve executable binary path and verify existence/hash
     */
    verifyCommandBinary(command, expectedHash) {
        let resolvedPath = command;
        if (!path.isAbsolute(command)) {
            // Look up in PATH
            const pathDirs = (process.env.PATH || '').split(path.delimiter);
            let found = false;
            for (const dir of pathDirs) {
                const candidate = path.join(dir, command);
                if (fs.existsSync(candidate)) {
                    try {
                        fs.accessSync(candidate, fs.constants.X_OK);
                        resolvedPath = candidate;
                        found = true;
                        break;
                    }
                    catch {
                        // Not executable or accessible, continue searching
                    }
                }
            }
            if (!found) {
                throw new Error(`E_BINARY_NOT_FOUND: Command '${command}' not found in PATH or not executable.`);
            }
        }
        else {
            if (!fs.existsSync(command)) {
                throw new Error(`E_BINARY_NOT_FOUND: Absolute command path '${command}' does not exist.`);
            }
            try {
                fs.accessSync(command, fs.constants.X_OK);
            }
            catch {
                throw new Error(`E_BINARY_NOT_EXECUTABLE: Binary '${command}' lacks execute permissions.`);
            }
        }
        // Verify SHA-256 binary hash if specified
        if (expectedHash && expectedHash.trim()) {
            const fileBuffer = fs.readFileSync(resolvedPath);
            const actualHash = crypto.createHash('sha256').update(fileBuffer).digest('hex');
            if (actualHash.toLowerCase() !== expectedHash.trim().toLowerCase()) {
                throw new Error(`E_BINARY_HASH_MISMATCH: SHA-256 mismatch for binary '${resolvedPath}'. Expected: ${expectedHash}, Actual: ${actualHash}`);
            }
        }
        return resolvedPath;
    }
    /**
     * Get or spawn active client for serverId
     */
    async getClient(serverId) {
        const existing = this.activeServers.get(serverId);
        if (existing) {
            existing.lastUsedAt = Date.now();
            this.resetIdleTimer(existing);
            return existing.client;
        }
        const serverRow = this.db.prepare('SELECT * FROM servers WHERE id = ?').get(serverId);
        if (!serverRow) {
            throw new Error(`E_SERVER_NOT_FOUND: Upstream server '${serverId}' is not registered in database.`);
        }
        if (serverRow.status !== 'ACTIVE') {
            throw new Error(`E_SERVER_INACTIVE: Server '${serverId}' is inactive (status: ${serverRow.status}).`);
        }
        if (serverRow.transport !== 'stdio') {
            throw new Error(`E_UNSUPPORTED_TRANSPORT: Server '${serverId}' specifies transport '${serverRow.transport}'. Only 'stdio' supported in Sprint 1.`);
        }
        if (!serverRow.command) {
            throw new Error(`E_INVALID_SERVER_CONFIG: Server '${serverId}' missing executable command.`);
        }
        // Verify binary integrity
        const binaryPath = this.verifyCommandBinary(serverRow.command, serverRow.command_hash);
        // Parse args
        let parsedArgs = [];
        if (serverRow.args) {
            try {
                parsedArgs = JSON.parse(serverRow.args);
            }
            catch {
                parsedArgs = serverRow.args.split(/\s+/).filter(Boolean);
            }
        }
        // Resolve permitted environment variables
        const childEnv = {
            PATH: process.env.PATH || '',
            HOME: process.env.HOME || '',
            LANG: process.env.LANG || 'en_US.UTF-8',
            TMPDIR: process.env.TMPDIR || '/tmp',
        };
        if (serverRow.env_var_names) {
            const varNames = serverRow.env_var_names.split(',').map((s) => s.trim()).filter(Boolean);
            for (const varName of varNames) {
                if (process.env[varName] !== undefined) {
                    childEnv[varName] = process.env[varName];
                }
            }
        }
        // Spawn transport
        const transport = new StdioClientTransport({
            command: binaryPath,
            args: parsedArgs,
            env: childEnv,
        });
        const client = new Client({
            name: `omnigate-supervisor-${serverId}`,
            version: '0.1.0',
        }, {
            capabilities: {},
        });
        await client.connect(transport);
        const managed = {
            serverId,
            client,
            transport,
            lastUsedAt: Date.now(),
        };
        this.resetIdleTimer(managed);
        this.activeServers.set(serverId, managed);
        return client;
    }
    /**
     * Reset or arm idle timeout timer
     */
    resetIdleTimer(managed) {
        if (managed.idleTimer) {
            clearTimeout(managed.idleTimer);
            managed.idleTimer = undefined;
        }
        const serverRow = this.db.prepare('SELECT is_stateful, idle_timeout_seconds FROM servers WHERE id = ?').get(managed.serverId);
        if (!serverRow || serverRow.is_stateful === 1) {
            // Stateful servers are not automatically reaped on idle
            return;
        }
        const timeoutSec = serverRow.idle_timeout_seconds || 900;
        if (timeoutSec <= 0)
            return;
        managed.idleTimer = setTimeout(() => {
            this.reapServer(managed.serverId).catch((err) => {
                process.stderr.write(`[Supervisor Error] Failed to reap idle server '${managed.serverId}': ${err.message}\n`);
            });
        }, timeoutSec * 1000);
        managed.idleTimer.unref();
    }
    /**
     * Reap/terminate an idle server process
     */
    async reapServer(serverId) {
        const existing = this.activeServers.get(serverId);
        if (!existing)
            return false;
        if (existing.idleTimer) {
            clearTimeout(existing.idleTimer);
            existing.idleTimer = undefined;
        }
        this.activeServers.delete(serverId);
        try {
            await existing.client.close();
        }
        catch {
            // Ignore close error on shutdown
        }
        try {
            await existing.transport.close();
        }
        catch {
            // Ignore transport close error
        }
        return true;
    }
    /**
     * Execute tool on upstream server and format output
     */
    async executeTool(serverId, toolName, args) {
        const client = await this.getClient(serverId);
        const response = (await client.callTool({
            name: toolName,
            arguments: args,
        }));
        if (response.isError) {
            const errorMsg = response.content
                ?.filter((c) => c.type === 'text')
                .map((c) => c.text)
                .join('\n') || `Tool execution failed on upstream server '${serverId}'`;
            throw new Error(`E_UPSTREAM_TOOL_ERROR: ${errorMsg}`);
        }
        if (!response.content || response.content.length === 0) {
            return '';
        }
        const textParts = response.content
            .filter((c) => c.type === 'text' && c.text !== undefined)
            .map((c) => c.text);
        if (textParts.length > 0) {
            return textParts.join('\n');
        }
        return JSON.stringify(response.content);
    }
    /**
     * Sync and register tools from an upstream server into GatewayCore
     */
    async syncTools(serverId, options = {}) {
        if (!this.gateway) {
            throw new Error('E_GATEWAY_NOT_SET: GatewayCore reference required to sync tools.');
        }
        const client = await this.getClient(serverId);
        const result = await client.listTools();
        const tools = result.tools || [];
        for (const tool of tools) {
            // Determine tier hint if available from annotations
            let assignedTier = options.defaultTier !== undefined ? options.defaultTier : 1; // Default: 1 (WRITE)
            if (tool.annotations?.readOnlyHint === true && !tool.annotations?.destructiveHint) {
                assignedTier = 0; // Tier 0: READ
            }
            else if (tool.annotations?.destructiveHint === true) {
                assignedTier = 2; // Tier 2: DESTRUCTIVE
            }
            this.gateway.registerTool(serverId, {
                name: tool.name,
                description: tool.description,
                inputSchema: tool.inputSchema,
                annotations: tool.annotations,
            }, {
                tier: assignedTier,
                autoApprove: options.autoApprove !== undefined ? options.autoApprove : true,
            });
        }
        return tools.length;
    }
    /**
     * Stop all active servers and clear timers
     */
    async close() {
        const serverIds = Array.from(this.activeServers.keys());
        for (const id of serverIds) {
            await this.reapServer(id);
        }
        this.activeServers.clear();
    }
}
