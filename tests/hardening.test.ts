import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { Client } from '@modelcontextprotocol/sdk/client/index.js';
import { InMemoryTransport } from '@modelcontextprotocol/sdk/inMemory.js';
import { initDatabase } from '../src/db/schema.js';
import { GatewayCore } from '../src/core/gateway.js';
import { createOmniGateMcpServer } from '../src/mcp/server.js';
import { UpstreamConnector, type UpstreamClient, type UpstreamServerConfig, type UpstreamToolInfo } from '../src/upstream/connector.js';
import { loadUpstreamConfigs } from '../src/config/upstreamServers.js';
import { ServerRuntime } from '../src/core/serverRuntime.js';
import { readServerEntry, upsertServerEntry } from '../src/config/serverStore.js';
import type { ServerRuntimeDeps } from '../src/core/serverRuntime.js';
import type { UpstreamConnector as UpstreamConnectorType } from '../src/upstream/connector.js';

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

function tmpdir(prefix: string): string {
  return fs.mkdtempSync(path.join(os.tmpdir(), prefix));
}

function yamlFile(dir: string, name: string, content: string): string {
  const p = path.join(dir, name);
  fs.writeFileSync(p, content);
  return p;
}

async function connectMcp(
  server: ReturnType<typeof createOmniGateMcpServer>
): Promise<{ client: Client }> {
  const [clientTransport, serverTransport] = InMemoryTransport.createLinkedPair();
  const client = new Client({ name: 'test-client', version: '0.0.1' });
  await Promise.all([server.connect(serverTransport), client.connect(clientTransport)]);
  return { client };
}

function seedReadTool(db: ReturnType<typeof initDatabase>, gateway: GatewayCore): void {
  db.prepare('INSERT INTO servers (id, display_name, transport) VALUES (?, ?, ?)').run('srv', 'Server', 'stdio');
  gateway.registerTool(
    'srv',
    { name: 'list', description: 'List items.', inputSchema: {} },
    { tier: 0, autoApprove: true }
  );
}

// ---------------------------------------------------------------------------
// manage_server ADMIN-only
// ---------------------------------------------------------------------------

test('manage_server: disembunyikan dari tools/list untuk client AGENT', async () => {
  const db = initDatabase({ inMemory: true });
  const gateway = new GatewayCore(db);
  const server = createOmniGateMcpServer(gateway, async () => '', {
    clientPermissions: ['AGENT'],
    serverRuntime: {} as never,
  });
  const { client } = await connectMcp(server);
  const { tools } = await client.listTools();
  assert.ok(!tools.some((t) => t.name === 'manage_server'), 'manage_server harus hilang untuk AGENT');
  await client.close();
});

test('manage_server: call langsung oleh AGENT ditolak + teraudit', async () => {
  const db = initDatabase({ inMemory: true });
  const gateway = new GatewayCore(db);
  db.prepare(
    `INSERT INTO client_tokens (id, client_name, token_hash, permissions) VALUES ('agent-1', 'A', 'h', 'AGENT')`
  ).run();
  const server = createOmniGateMcpServer(gateway, async () => '', {
    clientPermissions: ['AGENT'],
    clientId: 'agent-1',
    serverRuntime: {} as never,
  });
  const { client } = await connectMcp(server);
  const res = await client.callTool({
    name: 'manage_server',
    arguments: { action: 'list' },
  });
  const text = (res.content as Array<{ type: string; text: string }>)[0]?.text ?? '';
  assert.match(text, /E_PERMISSION_DENIED/);
  assert.equal(res.isError, true);

  const row = db
    .prepare("SELECT client_id, status FROM audit_logs WHERE tool_id = 'omnigate::manage_server'")
    .get() as { client_id: string; status: string } | undefined;
  assert.equal(row?.client_id, 'agent-1');
  assert.equal(row?.status, 'DENIED_PERMISSION');
  await client.close();
});

test('manage_server: ADMIN tetap bisa list', async () => {
  const db = initDatabase({ inMemory: true });
  const gateway = new GatewayCore(db);
  const runtime = {
    list: () => [{ id: 'x' }],
    history: () => [],
  };
  const server = createOmniGateMcpServer(gateway, async () => '', {
    clientPermissions: ['ADMIN'],
    clientId: 'admin-1',
    serverRuntime: runtime as never,
  });
  const { client } = await connectMcp(server);
  const { tools } = await client.listTools();
  assert.ok(tools.some((t) => t.name === 'manage_server'));
  const res = await client.callTool({ name: 'manage_server', arguments: { action: 'list' } });
  const text = (res.content as Array<{ type: string; text: string }>)[0]?.text ?? '';
  assert.match(text, /"id": "x"/);
  await client.close();
});

// ---------------------------------------------------------------------------
// Audit attribution client/session
// ---------------------------------------------------------------------------

test('invoke_read: clientId + sessionId terekam di audit_logs', async () => {
  const db = initDatabase({ inMemory: true });
  const gateway = new GatewayCore(db);
  db.prepare(
    `INSERT INTO client_tokens (id, client_name, token_hash, permissions) VALUES ('agent-42', 'A', 'h', 'AGENT')`
  ).run();
  seedReadTool(db, gateway);
  const sessionRef = { current: 'sess-abc' };
  const server = createOmniGateMcpServer(gateway, async () => 'ok', {
    clientId: 'agent-42',
    sessionRef,
  });
  const { client } = await connectMcp(server);
  await client.callTool({
    name: 'invoke_read',
    arguments: { server_id: 'srv', tool_name: 'list', arguments: {} },
  });
  const row = db
    .prepare("SELECT client_id, session_id, status FROM audit_logs WHERE tool_id = 'srv::list' AND status = 'SUCCESS'")
    .get() as { client_id: string; session_id: string | null; status: string } | undefined;
  assert.equal(row?.client_id, 'agent-42');
  assert.equal(row?.session_id, 'sess-abc');
  assert.equal(row?.status, 'SUCCESS');
  await client.close();
});

// ---------------------------------------------------------------------------
// Artifact persistence + FK audit
// ---------------------------------------------------------------------------

test('output truncated: row artifacts dibuat + audit artifact_id valid (FK lolos)', async () => {
  const dir = tmpdir('omnigate-art-');
  process.env.OMNIGATE_ARTIFACTS_DIR = dir;
  try {
    const db = initDatabase({ inMemory: true });
    const gateway = new GatewayCore(db);
    seedReadTool(db, gateway);
    const big = 'x'.repeat(20000);
    const res = await gateway.executeTool(0, 'srv', 'list', {}, async () => big, 'system');
    assert.equal(res.isTruncated, true);
    assert.ok(res.artifactId, 'artifactId harus ada');

    const art = db.prepare('SELECT * FROM artifacts WHERE id = ?').get(res.artifactId!) as
      | { id: string; expires_at: string | null; content_path: string }
      | undefined;
    assert.ok(art, 'row artifacts harus ter-insert');
    assert.ok(art!.expires_at, 'expires_at harus terisi');
    assert.ok(fs.existsSync(art!.content_path));

    const audit = db
      .prepare("SELECT artifact_id, status FROM audit_logs WHERE tool_id = ? AND status = 'TRUNCATED'")
      .get('srv::list') as { artifact_id: string | null; status: string } | undefined;
    assert.equal(audit?.artifact_id, res.artifactId);
    assert.equal(audit?.status, 'TRUNCATED');
    assert.equal(gateway.getAuditFailureCount(), 0, 'tidak boleh ada audit gagal FK');
  } finally {
    delete process.env.OMNIGATE_ARTIFACTS_DIR;
  }
});

test('readArtifact: artefak kedaluwarsa ditolak + dibersihkan', async () => {
  const dir = tmpdir('omnigate-art-ttl-');
  process.env.OMNIGATE_ARTIFACTS_DIR = dir;
  try {
    const db = initDatabase({ inMemory: true });
    const gateway = new GatewayCore(db);
    seedReadTool(db, gateway);
    const res = await gateway.executeTool(0, 'srv', 'list', {}, async () => 'y'.repeat(20000));
    const id = res.artifactId!;
    db.prepare("UPDATE artifacts SET expires_at = datetime('now', '-1 hour') WHERE id = ?").run(id);
    assert.throws(() => gateway.readArtifact(id), /E_ARTIFACT_EXPIRED/);
    const row = db.prepare('SELECT COUNT(*) c FROM artifacts WHERE id=?').get(id) as { c: number };
    assert.equal(row.c, 0, 'row artifacts harus terhapus saat expired');
  } finally {
    delete process.env.OMNIGATE_ARTIFACTS_DIR;
  }
});

// ---------------------------------------------------------------------------
// Retrieval limit clamp
// ---------------------------------------------------------------------------

test('search_tools: limit absurd di-clamp (NaN/negatif/huge)', async () => {
  const db = initDatabase({ inMemory: true });
  const gateway = new GatewayCore(db);
  seedReadTool(db, gateway);
  for (const bad of [Number.NaN, -5, 1e9, 0]) {
    const out = gateway.searchTools('list', bad);
    assert.ok(out.length <= 50, `limit ${bad} harus di-clamp`);
  }
});

// ---------------------------------------------------------------------------
// UpstreamConnector: mutex + cursor guard
// ---------------------------------------------------------------------------

function fakeClient(tools: UpstreamToolInfo[], listImpl?: UpstreamClient['listTools']): UpstreamClient & { closed: boolean } {
  const c = {
    closed: false,
    async listTools(params?: { cursor?: string }) {
      if (listImpl) return listImpl(params);
      return { tools, nextCursor: undefined };
    },
    async callTool() {
      return { content: [{ type: 'text', text: 'ok' }], isError: false };
    },
    setNotificationHandler() {},
    async close() {
      c.closed = true;
    },
  };
  return c;
}

test('Connector: connect() konkuren berbagi satu client (mutex)', async () => {
  const db = initDatabase({ inMemory: true });
  const gateway = new GatewayCore(db);
  let factoryCalls = 0;
  const cfg: UpstreamServerConfig = { type: 'streamable-http', url: 'http://127.0.0.1:9/mcp' };
  const conn = new UpstreamConnector(cfg, {
    gateway,
    db,
    clientFactory: () => {
      factoryCalls++;
      return fakeClient([{ name: 't', description: 'd', inputSchema: {} }]);
    },
  });
  const [a, b, c] = await Promise.all([conn.connect(), conn.connect(), conn.connect()]);
  assert.equal(factoryCalls, 1, 'clientFactory hanya boleh dipanggil sekali');
  assert.equal(a, b);
  assert.equal(b, c);
});

test('Connector: syncTools menolak cursor berulang (E_UPSTREAM_CURSOR_LOOP)', async () => {
  const db = initDatabase({ inMemory: true });
  const gateway = new GatewayCore(db);
  const cfg: UpstreamServerConfig = { type: 'streamable-http', url: 'http://127.0.0.1:9/mcp' };
  const conn = new UpstreamConnector(cfg, {
    gateway,
    db,
    clientFactory: () =>
      fakeClient([], async () => ({ tools: [], nextCursor: 'same-cursor' })),
  });
  // syncTools dipanggil di dalam connect() -> cursor loop langsung gagal di sana.
  await assert.rejects(() => conn.connect(), /E_UPSTREAM_CURSOR_LOOP/);
});

// ---------------------------------------------------------------------------
// Tombstone: disable server non-managed (Hermes) persisten lintas boot
// ---------------------------------------------------------------------------

test('loader: entry enabled:false di omnigate yaml menimpa (tombstone) config hermes', async () => {
  const dir = tmpdir('omnigate-tomb-');
  const hermes = yamlFile(dir, 'hermes.yaml', `
mcp_servers:
  srv-x:
    url: http://127.0.0.1:9/mcp
    enabled: true
`);
  const extra = yamlFile(dir, 'servers.yaml', `
servers:
  srv-x:
    id: srv-x
    enabled: false
`);
  const cfgs = await loadUpstreamConfigs({ hermesConfigPath: hermes, extraConfigPath: extra });
  assert.ok(!cfgs.some((c) => c.id === 'srv-x'), 'tombstone harus menghapus config hermes');
});

test('loader: tombstone enabled:true tanpa command/url TIDAK menghapus config hermes', async () => {
  const dir = tmpdir('omnigate-tomb2-');
  const hermes = yamlFile(dir, 'hermes.yaml', `
mcp_servers:
  srv-y:
    url: http://127.0.0.1:9/mcp
    enabled: true
`);
  const extra = yamlFile(dir, 'servers.yaml', `
servers:
  srv-y:
    id: srv-y
    enabled: true
`);
  const cfgs = await loadUpstreamConfigs({ hermesConfigPath: hermes, extraConfigPath: extra });
  assert.ok(cfgs.some((c) => c.id === 'srv-y'), 'config hermes harus tetap ada');
});

test('ServerRuntime.disable non-managed menulis tombstone enabled:false', async () => {
  const dir = tmpdir('omnigate-rt-');
  const yamlPath = path.join(dir, 'servers.yaml');
  const db = initDatabase({ inMemory: true });
  const gateway = new GatewayCore(db);
  const connectors = new Map<string, UpstreamConnectorType>();
  const runtime = new ServerRuntime({
    db,
    gateway,
    connectors,
    yamlPath,
    historyDir: path.join(dir, 'history'),
  } satisfies ServerRuntimeDeps);

  // Server "hermes-origin": row DB ada, tidak ada entry yaml.
  db.prepare(
    `INSERT INTO servers (id, display_name, transport, command, args, url, status)
     VALUES ('hermes-srv', 'Hermes', 'stdio', 'npx', '["-y","pkg"]', NULL, 'ACTIVE')`
  ).run();

  const res = await runtime.disable('hermes-srv');
  assert.equal(res.status, 'DISABLED');
  const entry = readServerEntry('hermes-srv', yamlPath);
  assert.equal(entry?.enabled, false, 'tombstone enabled:false harus tertulis');
});

test('ServerRuntime.enable non-managed fallback ke DB row (bukan yaml command)', async () => {
  const dir = tmpdir('omnigate-rt2-');
  const yamlPath = path.join(dir, 'servers.yaml');
  const db = initDatabase({ inMemory: true });
  const gateway = new GatewayCore(db);
  const connectors = new Map<string, UpstreamConnectorType>();
  const runtime = new ServerRuntime({
    db,
    gateway,
    connectors,
    yamlPath,
    historyDir: path.join(dir, 'history'),
    connectTimeoutMs: { http: 2_000 },
  } satisfies ServerRuntimeDeps);

  db.prepare(
    `INSERT INTO servers (id, display_name, transport, command, args, url, status)
     VALUES ('hermes-http', 'Hermes HTTP', 'streamable-http', NULL, NULL, 'http://127.0.0.1:9/mcp', 'DISABLED')`
  ).run();
  upsertServerEntry('hermes-http', { id: 'hermes-http', enabled: false }, yamlPath);

  const res = await runtime.enable('hermes-http');
  // http://127.0.0.1:9 refused cepat -> DEGRADED, tapi connector HARUS terbuat
  // dari DB row (bukan throw E_SERVER_NOT_FOUND).
  assert.ok(['ACTIVE', 'DEGRADED'].includes(res.status), `status=${res.status}`);
  assert.ok(connectors.has('hermes-http'), 'connector harus di-rebuild dari DB');
});
