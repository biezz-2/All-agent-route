import { Server } from '@modelcontextprotocol/sdk/server/index.js';
import { StdioServerTransport } from '@modelcontextprotocol/sdk/server/stdio.js';
import {
  CallToolRequestSchema,
  ListToolsRequestSchema,
} from '@modelcontextprotocol/sdk/types.js';

const server = new Server(
  {
    name: 'mock-upstream-server',
    version: '1.0.0',
  },
  {
    capabilities: {
      tools: {},
    },
  }
);

server.setRequestHandler(ListToolsRequestSchema, async () => {
  return {
    tools: [
      {
        name: 'echo_read',
        description: 'Echoes message back. Read-only operation.',
        annotations: {
          readOnlyHint: true,
          destructiveHint: false,
        },
        inputSchema: {
          type: 'object',
          properties: {
            message: { type: 'string' },
          },
          required: ['message'],
        },
      },
      {
        name: 'delete_file',
        description: 'Deletes a file permanently. Destructive operation.',
        annotations: {
          readOnlyHint: false,
          destructiveHint: true,
        },
        inputSchema: {
          type: 'object',
          properties: {
            filepath: { type: 'string' },
          },
          required: ['filepath'],
        },
      },
      {
        name: 'generate_huge_text',
        description: 'Generates text exceeding 12,000 characters.',
        annotations: {
          readOnlyHint: true,
        },
        inputSchema: {
          type: 'object',
          properties: {
            size: { type: 'number' },
          },
        },
      },
    ],
  };
});

server.setRequestHandler(CallToolRequestSchema, async (request) => {
  const { name, arguments: args = {} } = request.params;

  if (name === 'echo_read') {
    const msg = String(args.message || '');
    return {
      content: [{ type: 'text', text: `Upstream Echo: ${msg}` }],
    };
  }

  if (name === 'delete_file') {
    const filepath = String(args.filepath || '');
    return {
      content: [{ type: 'text', text: `Deleted file: ${filepath}` }],
    };
  }

  if (name === 'generate_huge_text') {
    const size = Number(args.size || 20000);
    return {
      content: [{ type: 'text', text: 'M'.repeat(size) }],
    };
  }

  throw new Error(`Unknown tool: ${name}`);
});

const transport = new StdioServerTransport();
process.stdin.on('close', () => process.exit(0));
process.on('SIGTERM', () => process.exit(0));
process.on('SIGINT', () => process.exit(0));
await server.connect(transport);
