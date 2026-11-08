import { initDatabase } from './db/schema.js';
import { GatewayCore } from './core/gateway.js';
import { StdioProcessSupervisor } from './process/supervisor.js';
import { createOmniGateMcpServer } from './mcp/server.js';
import { StdioServerTransport } from '@modelcontextprotocol/sdk/server/stdio.js';

async function main() {
  const db = initDatabase();
  const gateway = new GatewayCore(db);
  const supervisor = new StdioProcessSupervisor(db, gateway);
  gateway.setSupervisor(supervisor);

  // Upstream dispatcher wired to real StdioProcessSupervisor
  const upstreamExecutor = async (
    serverId: string,
    toolName: string,
    args: Record<string, unknown>
  ): Promise<string> => {
    return supervisor.executeTool(serverId, toolName, args);
  };

  const mcpServer = createOmniGateMcpServer(gateway, upstreamExecutor);
  const transport = new StdioServerTransport();
  await mcpServer.connect(transport);

  const cleanup = async () => {
    process.stderr.write('[OmniGate] Shutting down supervisor...\n');
    await supervisor.close();
    process.exit(0);
  };

  process.on('SIGINT', cleanup);
  process.on('SIGTERM', cleanup);

  process.stderr.write('[OmniGate] Daemon started on stdio transport with StdioProcessSupervisor.\n');
}

main().catch((err) => {
  process.stderr.write(`[OmniGate Fatal] ${err.message}\n`);
  process.exit(1);
});
