import { initDatabase } from './db/schema.js';
import { GatewayCore } from './core/gateway.js';
import { createOmniGateMcpServer } from './mcp/server.js';
import { StdioServerTransport } from '@modelcontextprotocol/sdk/server/stdio.js';
import { UpstreamConnector, type UpstreamServerConfig } from './upstream/connector.js';
import { loadUpstreamConfigs } from './config/upstreamServers.js';
import { registerSkills, skillExecutor, SKILLS_SERVER_ID, type SkillEntry } from './skills/registry.js';

const CONNECT_TIMEOUT_MS = 30_000;

async function main() {
  const db = initDatabase();
  const gateway = new GatewayCore(db);

  // --- Upstream MCP servers (Hermes config + omnigate.servers.yaml) ---
  const configs = await loadUpstreamConfigs();
  const connectors = new Map<string, UpstreamConnector>();

  // Sumber tepercaya (config lokal user) -> autoApprove agar langsung usable;
  // rug-pull tetap terproteksi via hash pinning + LOCKED_PENDING_REVIEW.
  // Override per-server via omnigate.servers.yaml `autoApprove: false`.
  for (const cfg of configs) {
    if (cfg.autoApprove === undefined) cfg.autoApprove = true;
    const conn = new UpstreamConnector(cfg, { gateway, db });
    connectors.set(conn.serverId, conn);
  }

  // --- Local skills (SKILL.md registry) ---
  const { registered: skillCount, skills } = registerSkills(gateway, db);
  const skillExec = skillExecutor(skills);

  // --- Executor dispatcher ---
  const upstreamExecutor = async (
    serverId: string,
    toolName: string,
    args: Record<string, unknown>
  ): Promise<string> => {
    if (serverId === SKILLS_SERVER_ID) {
      return skillExec(serverId, toolName);
    }
    const conn = connectors.get(serverId);
    if (!conn) {
      throw new Error(`E_UPSTREAM_UNKNOWN_SERVER: Tidak ada connector untuk server '${serverId}'.`);
    }
    const res = await conn.callTool(toolName, args);
    if (res.isError) {
      throw new Error(`UPSTREAM_TOOL_ERROR [${serverId}::${toolName}]: ${res.text.slice(0, 4000)}`);
    }
    return res.text;
  };

  const mcpServer = createOmniGateMcpServer(gateway, upstreamExecutor);
  const transport = new StdioServerTransport();
  await mcpServer.connect(transport);

  process.stderr.write(
    `[OmniGate] Daemon started on stdio. ${configs.length} upstream MCP servers configured, ` +
      `${skillCount} local skills registered.\n`
  );

  // Connect upstreams di background — gateway langsung melayani stdio;
  // server yang gagal connect ditandai DEGRADED (diblokir C6 gate).
  void (async () => {
    for (const [id, conn] of connectors) {
      try {
        const timeout = new Promise<never>((_, rej) =>
          setTimeout(() => rej(new Error(`connect timeout ${CONNECT_TIMEOUT_MS}ms`)), CONNECT_TIMEOUT_MS)
        );
        await Promise.race([conn.connect(), timeout]);
        process.stderr.write(`[OmniGate] upstream '${id}' connected.\n`);
      } catch (err) {
        const msg = err instanceof Error ? err.message : String(err);
        process.stderr.write(`[OmniGate] upstream '${id}' FAILED: ${msg}\n`);
        // Pastikan baris servers ada dan berstatus DEGRADED agar C6 gate
        // memblokir eksekusi tool dari server yang gagal connect.
        try {
          await conn.disconnect();
          db.prepare(
            `INSERT INTO servers (id, display_name, transport, status)
             VALUES (?, ?, 'unknown', 'DEGRADED')
             ON CONFLICT(id) DO UPDATE SET status = 'DEGRADED', updated_at = CURRENT_TIMESTAMP`
          ).run(id, id);
        } catch {
          // abaikan — server mungkin belum pernah upsert
        }
      }
    }
    process.stderr.write('[OmniGate] upstream sync complete.\n');
  })();
}

main().catch((err) => {
  process.stderr.write(`[OmniGate Fatal] ${err instanceof Error ? err.message : String(err)}\n`);
  process.exit(1);
});
