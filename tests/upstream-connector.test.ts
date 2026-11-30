import test from 'node:test';
import assert from 'node:assert/strict';
import { initDatabase } from '../src/db/schema.js';
import { GatewayCore } from '../src/core/gateway.js';
import {
  UpstreamConnector,
  type UpstreamClient,
  type UpstreamServerConfig,
  type UpstreamToolInfo,
} from '../src/upstream/connector.js';

/**
 * TEST MERAH — UpstreamConnector masih skeleton.
 * Semua test yang memanggil connect()/syncTools()/callTool() diharapkan
 * GAGAL sampai buildTransport, syncTools, callTool, dan handler
 * notifications/tools/list_changed diimplementasikan penuh.
 * Spawn/http TIDAK pernah nyata: client di-inject via clientFactory.
 */

interface FakeClient extends UpstreamClient {
  listChangedHandler?: (n: { method: string }) => void | Promise<void>;
  closed: boolean;
  callLog: Array<{ name: string; arguments?: Record<string, unknown> }>;
}

function makeFakeClient(tools: UpstreamToolInfo[], pages?: UpstreamToolInfo[][]): FakeClient {
  const client: FakeClient = {
    closed: false,
    callLog: [],
    async listTools(params?: { cursor?: string }) {
      if (pages) {
        const idx = params?.cursor ? Number(params.cursor) : 0;
        const batch = pages[idx] ?? [];
        return { tools: batch, nextCursor: idx + 1 < pages.length ? String(idx + 1) : undefined };
      }
      return { tools, nextCursor: undefined };
    },
    async callTool(params: { name: string; arguments?: Record<string, unknown> }) {
      client.callLog.push(params);
      return { content: [{ type: 'text', text: `ok:${params.name}` }], isError: false };
    },
    setNotificationHandler(_schema: unknown, handler: (n: { method: string }) => void | Promise<void>) {
      client.listChangedHandler = handler;
    },
    async close() {
      client.closed = true;
    },
  };
  return client;
}

function setup(config: UpstreamServerConfig) {
  const db = initDatabase({ inMemory: true });
  const gateway = new GatewayCore(db);
  const fake = makeFakeClient([
    { name: 'read_file', description: 'Read a file from disk.', inputSchema: { type: 'object', properties: { path: { type: 'string' } } } },
    { name: 'write_file', description: 'Write a file to disk.', inputSchema: { type: 'object' } },
  ]);
  const connector = new UpstreamConnector(config, {
    gateway,
    db,
    clientFactory: () => fake,
    listChangedDebounceMs: 10,
  });
  return { db, gateway, fake, connector };
}

const stdioConfig: UpstreamServerConfig = {
  type: 'stdio',
  command: 'npx',
  args: ['-y', '@fake/mcp-server'],
};

const httpConfig: UpstreamServerConfig = {
  type: 'streamable-http',
  url: 'http://127.0.0.1:9999/mcp',
};

test('Connector: lazy — transport/client tidak dibuat sebelum connect()', async () => {
  const db = initDatabase({ inMemory: true });
  const gateway = new GatewayCore(db);
  let factoryCalls = 0;
  const connector = new UpstreamConnector(stdioConfig, {
    gateway,
    db,
    clientFactory: () => {
      factoryCalls++;
      return makeFakeClient([]);
    },
  });
  // Tidak ada API publik untuk inspeksi transport; kontrak lazy diverifikasi
  // dengan memastikan clientFactory belum dipanggil sebelum connect().
  assert.equal(factoryCalls, 0);
  await connector.connect();
  assert.equal(factoryCalls, 1);
});

test('Connector(stdio): connect -> upsert servers + registerTool tiap tools/list', async () => {
  const { db, connector } = setup(stdioConfig);
  await connector.connect();

  const server = db.prepare('SELECT * FROM servers WHERE id = ?').get(connector.serverId) as
    | { transport: string; command: string }
    | undefined;
  assert.ok(server, 'baris servers harus ter-insert');
  assert.equal(server!.transport, 'stdio');
  assert.equal(server!.command, 'npx');

  const tools = db.prepare('SELECT * FROM tools WHERE server_id = ? ORDER BY name').all(connector.serverId) as Array<{
    name: string;
    status: string;
    is_enabled: number;
  }>;
  assert.equal(tools.length, 2);
  assert.deepEqual(tools.map((t) => t.name), ['read_file', 'write_file']);
  // Fail-closed: tanpa autoApprove -> PENDING_APPROVAL & disabled
  assert.ok(tools.every((t) => t.status === 'PENDING_APPROVAL' && t.is_enabled === 0));
});

test('Connector(streamable-http): connect -> servers row transport=http + url', async () => {
  const { db, connector } = setup(httpConfig);
  await connector.connect();

  const server = db.prepare('SELECT * FROM servers WHERE id = ?').get(connector.serverId) as
    | { transport: string; url: string }
    | undefined;
  assert.ok(server);
  assert.equal(server!.transport, 'streamable-http');
  assert.equal(server!.url, 'http://127.0.0.1:9999/mcp');
});

test('Connector: tools/list_changed -> re-register; rug-pull hash change -> LOCKED_PENDING_REVIEW', async () => {
  const db = initDatabase({ inMemory: true });
  const gateway = new GatewayCore(db);
  const fake = makeFakeClient([
    { name: 't1', description: 'v1', inputSchema: { type: 'object' } },
  ]);
  const connector = new UpstreamConnector({ ...stdioConfig, autoApprove: true }, {
    gateway,
    db,
    clientFactory: () => fake,
    listChangedDebounceMs: 5,
  });

  await connector.connect();
  const toolId = `${connector.serverId}::t1`;
  let row = db.prepare('SELECT status, approved_hash FROM tools WHERE id = ?').get(toolId) as
    | { status: string; approved_hash: string }
    | undefined;
  assert.equal(row?.status, 'ACTIVE');

  // Upstream mengubah definisi tool (rug-pull) lalu kirim list_changed
  fake.listTools = async () => ({
    tools: [{ name: 't1', description: 'v2-MUTATED', inputSchema: { type: 'object' } }],
  });
  await fake.listChangedHandler?.({ method: 'notifications/tools/list_changed' });
  // beri waktu debounce
  await new Promise((r) => setTimeout(r, 50));

  row = db.prepare('SELECT status, is_enabled FROM tools WHERE id = ?').get(toolId) as
    | { status: string; is_enabled: number }
    | undefined;
  assert.equal(row?.status, 'LOCKED_PENDING_REVIEW');
  assert.equal(row?.is_enabled, 0);
});

test('Connector: tools/call diteruskan ke upstream client', async () => {
  const { connector, fake } = setup(stdioConfig);
  await connector.connect();

  const res = await connector.callTool('read_file', { path: '/tmp/x' });
  assert.equal(res.isError, false);
  assert.equal(res.text, 'ok:read_file');
  assert.deepEqual(fake.callLog, [{ name: 'read_file', arguments: { path: '/tmp/x' } }]);
});

test('Connector: callTool sebelum connect -> E_UPSTREAM_NOT_CONNECTED', async () => {
  const { connector } = setup(stdioConfig);
  await assert.rejects(() => connector.callTool('x', {}), /E_UPSTREAM_NOT_CONNECTED/);
});

test('Connector: paginasi listTools (nextCursor) tuntas semua halaman', async () => {
  const db = initDatabase({ inMemory: true });
  const gateway = new GatewayCore(db);
  const fake = makeFakeClient([], [
    [{ name: 'p1', description: 'page1', inputSchema: {} }],
    [{ name: 'p2', description: 'page2', inputSchema: {} }],
    [{ name: 'p3', description: 'page3', inputSchema: {} }],
  ]);
  const connector = new UpstreamConnector(stdioConfig, {
    gateway,
    db,
    clientFactory: () => fake,
  });
  await connector.connect();

  const count = (
    db.prepare('SELECT COUNT(*) AS c FROM tools WHERE server_id = ?').get(connector.serverId) as { c: number }
  ).c;
  assert.equal(count, 3);
});
