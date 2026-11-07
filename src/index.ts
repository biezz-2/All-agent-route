import { initDatabase } from './db/schema.js';
import { GatewayCore } from './core/gateway.js';
import { createOmniGateMcpServer } from './mcp/server.js';
import { StdioServerTransport } from '@modelcontextprotocol/sdk/server/stdio.js';

async function main() {
  const db = initDatabase();
  const gateway = new GatewayCore(db);

  // Upstream dispatcher (mock/stdio connector placeholder for now)
  const upstreamExecutor = async (serverId: string, toolName: string, args: Record<string, unknown>): Promise<string> => {
    return JSON.stringify({
      status: 'executed',
      serverId,
      toolName,
      receivedArgs: args,
      timestamp: new Date().toISOString(),
    });
  };

  const mcpServer = createOmniGateMcpServer(gateway, upstreamExecutor);
  const transport = new StdioServerTransport();
  await mcpServer.connect(transport);

  process.stderr.write('[OmniGate] Daemon started on stdio transport.\n');
}

main().catch((err) => {
  process.stderr.write(`[OmniGate Fatal] ${err.message}\n`);
  process.exit(1);
});
