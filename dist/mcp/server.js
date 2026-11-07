import { Server } from '@modelcontextprotocol/sdk/server/index.js';
import { CallToolRequestSchema, ListToolsRequestSchema, } from '@modelcontextprotocol/sdk/types.js';
export function createOmniGateMcpServer(gateway, upstreamExecutor) {
    const server = new Server({
        name: 'omnigate',
        version: '0.1.0',
    }, {
        capabilities: {
            tools: {},
        },
    });
    // Return ONLY the tiered meta-tools (+ dynamic tools)
    server.setRequestHandler(ListToolsRequestSchema, async () => {
        return {
            tools: [
                {
                    name: 'search_tools',
                    description: 'Search available tools by keyword or capability across all connected upstream servers.',
                    inputSchema: {
                        type: 'object',
                        properties: {
                            query: { type: 'string', description: 'Search query describing needed action' },
                            limit: { type: 'number', description: 'Max results to return (default: 5)' },
                        },
                        required: ['query'],
                    },
                },
                {
                    name: 'describe_tool',
                    description: 'Fetch the full parameter JSON schema for a specific tool ID before invoking it.',
                    inputSchema: {
                        type: 'object',
                        properties: {
                            tool_id: { type: 'string', description: 'Format: server_id::tool_name' },
                        },
                        required: ['tool_id'],
                    },
                },
                {
                    name: 'invoke_read',
                    description: 'Execute a read-only tool (Tier 0). Blocked if tool makes mutations or state changes.',
                    annotations: {
                        readOnlyHint: true,
                        destructiveHint: false,
                    },
                    inputSchema: {
                        type: 'object',
                        properties: {
                            server_id: { type: 'string', description: 'Target upstream server ID' },
                            tool_name: { type: 'string', description: 'Tool name on target server' },
                            arguments: { type: 'object', description: 'Arguments for the tool' },
                        },
                        required: ['server_id', 'tool_name', 'arguments'],
                    },
                },
                {
                    name: 'invoke_write',
                    description: 'Execute a state-changing tool (Tier 1: write/create/update). Blocked if destructive.',
                    annotations: {
                        readOnlyHint: false,
                        destructiveHint: false,
                    },
                    inputSchema: {
                        type: 'object',
                        properties: {
                            server_id: { type: 'string', description: 'Target upstream server ID' },
                            tool_name: { type: 'string', description: 'Tool name on target server' },
                            arguments: { type: 'object', description: 'Arguments for the tool' },
                        },
                        required: ['server_id', 'tool_name', 'arguments'],
                    },
                },
                {
                    name: 'invoke_destructive',
                    description: 'Execute a destructive or critical tool (Tier 2: delete/drop/purge). Triggers host confirmation.',
                    annotations: {
                        readOnlyHint: false,
                        destructiveHint: true,
                    },
                    inputSchema: {
                        type: 'object',
                        properties: {
                            server_id: { type: 'string', description: 'Target upstream server ID' },
                            tool_name: { type: 'string', description: 'Tool name on target server' },
                            arguments: { type: 'object', description: 'Arguments for the tool' },
                        },
                        required: ['server_id', 'tool_name', 'arguments'],
                    },
                },
                {
                    name: 'read_artifact',
                    description: 'Read full content chunks of large tool outputs governed by OmniGate (max 12,000 chars per call).',
                    inputSchema: {
                        type: 'object',
                        properties: {
                            artifact_id: { type: 'string', description: 'Artifact UUID' },
                            offset: { type: 'number', description: 'Starting character offset (default: 0)' },
                            limit: { type: 'number', description: 'Number of characters to read (max: 12000)' },
                        },
                        required: ['artifact_id'],
                    },
                },
            ],
        };
    });
    server.setRequestHandler(CallToolRequestSchema, async (request) => {
        const { name, arguments: args = {} } = request.params;
        if (name === 'search_tools') {
            const query = String(args.query || '');
            const limit = Number(args.limit || 5);
            const results = gateway.searchTools(query, limit);
            return {
                content: [{ type: 'text', text: JSON.stringify(results, null, 2) }],
            };
        }
        if (name === 'describe_tool') {
            const toolId = String(args.tool_id || '');
            const schema = gateway.describeTool(toolId);
            return {
                content: [{ type: 'text', text: JSON.stringify(schema, null, 2) }],
            };
        }
        if (name === 'invoke_read') {
            const serverId = String(args.server_id);
            const toolName = String(args.tool_name);
            const toolArgs = args.arguments || {};
            const res = await gateway.executeTool(0, serverId, toolName, toolArgs, upstreamExecutor);
            return {
                content: [{ type: 'text', text: res.content }],
            };
        }
        if (name === 'invoke_write') {
            const serverId = String(args.server_id);
            const toolName = String(args.tool_name);
            const toolArgs = args.arguments || {};
            const res = await gateway.executeTool(1, serverId, toolName, toolArgs, upstreamExecutor);
            return {
                content: [{ type: 'text', text: res.content }],
            };
        }
        if (name === 'invoke_destructive') {
            const serverId = String(args.server_id);
            const toolName = String(args.tool_name);
            const toolArgs = args.arguments || {};
            const res = await gateway.executeTool(2, serverId, toolName, toolArgs, upstreamExecutor);
            return {
                content: [{ type: 'text', text: res.content }],
            };
        }
        if (name === 'read_artifact') {
            const artifactId = String(args.artifact_id);
            const offset = Number(args.offset || 0);
            const limit = Number(args.limit || 12000);
            const res = gateway.readArtifact(artifactId, offset, limit);
            return {
                content: [{ type: 'text', text: JSON.stringify(res, null, 2) }],
            };
        }
        throw new Error(`Unknown tool: ${name}`);
    });
    return server;
}
