import { Server } from '@modelcontextprotocol/sdk/server/index.js';
import {
  CallToolRequestSchema,
  ListToolsRequestSchema,
} from '@modelcontextprotocol/sdk/types.js';
import { GatewayCore } from '../core/gateway.js';
import type { ServerRuntime } from '../core/serverRuntime.js';

export interface OmniGateMcpOptions {
  /** Runtime manager untuk meta-tool manage_server. Undefined = tool disabled. */
  serverRuntime?: ServerRuntime;
  /**
   * Permission client MCP (mis. ['AGENT'] / ['ADMIN'] dari client_tokens).
   * Undefined = mode stdio lokal -> diperlakukan ADMIN (trusted local user).
   */
  clientPermissions?: string[];
  /**
   * ID client terautentikasi (client_tokens.id) untuk audit attribution.
   * Default 'system' (stdio / test).
   */
  clientId?: string;
  /**
   * Referensi mutable ke session ID transport (diisi setelah initialize).
   * Dipakai untuk kolom audit_logs.session_id.
   */
  sessionRef?: { current?: string };
}

export function createOmniGateMcpServer(
  gateway: GatewayCore,
  upstreamExecutor: (serverId: string, toolName: string, args: Record<string, unknown>) => Promise<string>,
  options: OmniGateMcpOptions = {}
): Server {
  const server = new Server(
    {
      name: 'omnigate',
      version: '0.1.0',
    },
    {
      capabilities: {
        tools: {},
      },
    }
  );

  // stdio lokal (clientPermissions undefined) = trusted -> ADMIN.
  // HTTP client wajib membawa 'ADMIN' eksplisit untuk manage_server.
  const isAdmin =
    options.clientPermissions === undefined ||
    options.clientPermissions.includes('ADMIN');
  const auditClientId = options.clientId ?? 'system';
  const auditSessionId = () => options.sessionRef?.current;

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
          description:
            'Reserved for destructive or critical tools (Tier 2: delete/drop/purge). ' +
            'Currently deny-by-default: Tier 2 execution is blocked until a host confirmation mechanism is implemented.',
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
        ...(isAdmin
          ? [
              {
                name: 'manage_server',
                description:
                  'Manage upstream MCP server registrations. Actions: list, add, update, ' +
                  'remove, enable, disable, history (list config snapshots), rollback ' +
                  '(restore a snapshot by file name — resyncs connectors live). ' +
                  'Mutations persist to servers.yaml and are snapshotted for rollback. ' +
                  'ADMIN permission required.',
                inputSchema: {
                  type: 'object',
                  properties: {
                    action: {
                      type: 'string',
                      enum: ['list', 'add', 'update', 'remove', 'enable', 'disable', 'history', 'rollback'],
                      description: 'Management action',
                    },
                    id: { type: 'string', description: 'Server ID (required for update/remove/enable/disable)' },
                    snapshot: { type: 'string', description: 'Snapshot file name from history (required for rollback)' },
                    server: {
                      type: 'object',
                      description:
                        'Server entry for add/update: {command|url, args, env, headers, cwd, ' +
                        'displayName, defaultTier, autoApprove, requestTimeoutMs, enabled}. ' +
                        'Exactly one of command (stdio) or url (streamable-http) required.',
                    },
                  },
                  required: ['action'],
                },
              },
            ]
          : []),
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
      gateway.auditInternal('omnigate::search_tools', { query, limit: results.length }, 'SUCCESS', auditClientId, auditSessionId());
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
      const toolArgs = (args.arguments as Record<string, unknown>) || {};
      const res = await gateway.executeTool(0, serverId, toolName, toolArgs, upstreamExecutor, auditClientId, auditSessionId());
      return {
        content: [{ type: 'text', text: res.content }],
      };
    }

    if (name === 'invoke_write') {
      const serverId = String(args.server_id);
      const toolName = String(args.tool_name);
      const toolArgs = (args.arguments as Record<string, unknown>) || {};
      const res = await gateway.executeTool(1, serverId, toolName, toolArgs, upstreamExecutor, auditClientId, auditSessionId());
      return {
        content: [{ type: 'text', text: res.content }],
      };
    }

    if (name === 'invoke_destructive') {
      // Deny-by-default: no host confirmation mechanism exists yet, so Tier 2
      // execution is always refused. Re-enable only after confirmation exists.
      return {
        content: [
          {
            type: 'text',
            text:
              '[Gate Deny: E_DESTRUCTIVE_CONFIRMATION_UNAVAILABLE] ' +
              'invoke_destructive is deny-by-default. Destructive (Tier 2) tool execution ' +
              'requires a host confirmation mechanism that is not yet implemented. ' +
              'No upstream tool was executed.',
          },
        ],
        isError: true,
      };
    }

    if (name === 'manage_server') {
      // Defense-in-depth: tool disembunyikan dari list untuk non-ADMIN, tapi
      // call langsung tetap harus ditolak di sini.
      if (!isAdmin) {
        gateway.auditInternal(
          'omnigate::manage_server',
          { action: String(args.action ?? ''), denied: true },
          'DENIED_PERMISSION',
          auditClientId,
          auditSessionId()
        );
        return {
          content: [{ type: 'text', text: '[E_PERMISSION_DENIED] manage_server requires ADMIN permission.' }],
          isError: true,
        };
      }
      const runtime = options.serverRuntime;
      if (!runtime) {
        return {
          content: [{ type: 'text', text: '[E_SERVER_MGMT_UNAVAILABLE] Server management is not enabled on this transport.' }],
          isError: true,
        };
      }
      const action = String(args.action || '');
      try {
        let result: unknown;
        switch (action) {
          case 'list':
            result = { servers: runtime.list() };
            break;
          case 'history':
            result = { history: runtime.history() };
            break;
          case 'rollback':
            result = await runtime.rollback(String(args.snapshot ?? ''));
            break;
          case 'add':
            result = await runtime.add((args.server as Record<string, unknown>) ?? {});
            break;
          case 'update':
            result = await runtime.update(String(args.id ?? ''), (args.server as Record<string, unknown>) ?? {});
            break;
          case 'remove':
            result = await runtime.remove(String(args.id ?? ''));
            break;
          case 'enable':
            result = await runtime.enable(String(args.id ?? ''));
            break;
          case 'disable':
            result = await runtime.disable(String(args.id ?? ''));
            break;
          default:
            return {
              content: [{ type: 'text', text: `[E_INVALID_ACTION] Unknown manage_server action '${action}'.` }],
              isError: true,
            };
        }
        gateway.auditInternal(
          'omnigate::manage_server',
          { action, id: args.id ?? null, snapshot: args.snapshot ?? null },
          'SUCCESS',
          auditClientId,
          auditSessionId()
        );
        return { content: [{ type: 'text', text: JSON.stringify(result, null, 2) }] };
      } catch (err) {
        gateway.auditInternal(
          'omnigate::manage_server',
          { action: String(args.action ?? ''), id: args.id ?? null },
          'ERROR',
          auditClientId,
          auditSessionId()
        );
        return {
          content: [{ type: 'text', text: `[ServerRuntime Error] ${err instanceof Error ? err.message : String(err)}` }],
          isError: true,
        };
      }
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
