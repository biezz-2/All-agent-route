import test from 'node:test';
import assert from 'node:assert/strict';
import crypto from 'node:crypto';
import { initDatabase } from '../src/db/schema.js';
import { GatewayCore } from '../src/core/gateway.js';
import { createOmniGateMcpServer } from '../src/mcp/server.js';
import { buildHttpTransportServer, isAllowedHost, isAllowedOrigin } from '../src/transport/http.js';
import type { FastifyInstance } from 'fastify';

const AGENT_TOKEN = 'agent-token-0123456789abcdef';
const ADMIN_TOKEN = 'admin-token-fedcba9876543210';

function sha256(s: string): string {
  return crypto.createHash('sha256').update(s, 'utf8').digest('hex');
}

function seedDb() {
  const db = initDatabase({ inMemory: true });
  db.prepare(
    "INSERT INTO client_tokens (id, client_name, token_hash, permissions) VALUES ('tok-agent', 'agent-cli', ?, 'AGENT')"
  ).run(sha256(AGENT_TOKEN));
  db.prepare(
    "INSERT INTO client_tokens (id, client_name, token_hash, permissions) VALUES ('tok-admin', 'admin-cli', ?, 'ADMIN')"
  ).run(sha256(ADMIN_TOKEN));
  db.prepare(
    "INSERT INTO servers (id, display_name, transport, status) VALUES ('srv1', 'Server One', 'stdio', 'ACTIVE')"
  ).run();
  db.prepare(
    `INSERT INTO tools (id, server_id, name, description_full, description_compact, schema_json,
       approved_hash, pending_hash, tier, is_enabled, status)
     VALUES ('srv1::pending_tool', 'srv1', 'pending_tool', 'Does pending things.', 'Does pending things.', '{}',
       'oldhash', 'newhash', 1, 0, 'PENDING_APPROVAL')`
  ).run();
  return db;
}

function makeApp() {
  const db = seedDb();
  const gateway = new GatewayCore(db);
  const upstreamExecutor = async () => JSON.stringify({ ok: true });
  const app = buildHttpTransportServer({
    db,
    gateway,
    createMcpServer: () => createOmniGateMcpServer(gateway, upstreamExecutor),
  });
  return { app, db, gateway };
}

const agentAuth = { authorization: `Bearer ${AGENT_TOKEN}` };
const adminAuth = { authorization: `Bearer ${ADMIN_TOKEN}` };

test('Host validation allows loopback, rejects foreign hosts', () => {
  assert.equal(isAllowedHost('127.0.0.1:8640'), true);
  assert.equal(isAllowedHost('localhost:8640'), true);
  assert.equal(isAllowedHost('[::1]:8640'), true);
  assert.equal(isAllowedHost('192.168.1.5:8640'), false);
  assert.equal(isAllowedHost('evil.example.com'), false);
  assert.equal(isAllowedHost('127.0.0.1.evil.com:8640'), false);
  assert.equal(isAllowedHost(undefined), false);
});

test('Origin validation allows absent/loopback, rejects foreign origins', () => {
  assert.equal(isAllowedOrigin(undefined), true);
  assert.equal(isAllowedOrigin('http://127.0.0.1:8640'), true);
  assert.equal(isAllowedOrigin('http://localhost:3000'), true);
  assert.equal(isAllowedOrigin('https://evil.com'), false);
  assert.equal(isAllowedOrigin('null'), false);
  assert.equal(isAllowedOrigin('not a url'), false);
});

test('rejects requests with non-loopback Host (DNS rebinding guard)', async () => {
  const { app } = makeApp();
  const res = await app.inject({
    method: 'GET',
    url: '/admin/servers',
    headers: { ...adminAuth, host: 'evil.example.com' },
  });
  assert.equal(res.statusCode, 403);
  assert.equal(JSON.parse(res.body).error, 'E_DNS_REBINDING');
});

test('rejects requests with non-loopback Origin', async () => {
  const { app } = makeApp();
  const res = await app.inject({
    method: 'GET',
    url: '/admin/servers',
    headers: { ...adminAuth, origin: 'https://evil.com' },
  });
  assert.equal(res.statusCode, 403);
  assert.equal(JSON.parse(res.body).error, 'E_BAD_ORIGIN');
});

test('agent endpoints require bearer token', async () => {
  const { app } = makeApp();
  const res = await app.inject({ method: 'GET', url: '/admin/servers' });
  assert.equal(res.statusCode, 401);
});

test('AGENT token cannot access /admin/* (403)', async () => {
  const { app } = makeApp();
  const res = await app.inject({
    method: 'GET',
    url: '/admin/servers',
    headers: agentAuth,
  });
  assert.equal(res.statusCode, 403);
});

test('ADMIN token can list servers and pending tools', async () => {
  const { app } = makeApp();
  const servers = await app.inject({ method: 'GET', url: '/admin/servers', headers: adminAuth });
  assert.equal(servers.statusCode, 200);
  assert.equal(JSON.parse(servers.body).servers.length, 1);

  const tools = await app.inject({
    method: 'GET',
    url: '/admin/tools?status=PENDING_APPROVAL',
    headers: adminAuth,
  });
  assert.equal(tools.statusCode, 200);
  assert.equal(JSON.parse(tools.body).tools.length, 1);
});

test('ADMIN approve activates pending tool; reject marks REJECTED', async () => {
  const { app, db } = makeApp();
  // Tool kedua untuk reject — approveTool menolak tool non-pending (C8),
  // jadi reject dan approve harus diuji pada tool yang berbeda.
  db.prepare(
    `INSERT INTO tools (id, server_id, name, description_full, description_compact, schema_json,
       approved_hash, pending_hash, tier, is_enabled, status)
     VALUES ('srv1::reject_tool', 'srv1', 'reject_tool', 'Reject me.', 'Reject me.', '{}',
       'oldhash', 'newhash', 1, 0, 'PENDING_APPROVAL')`
  ).run();

  const rej = await app.inject({
    method: 'POST',
    url: '/admin/tools/srv1::reject_tool/reject',
    headers: adminAuth,
  });
  assert.equal(rej.statusCode, 200);
  let row = db.prepare('SELECT status, is_enabled FROM tools WHERE id = ?').get('srv1::reject_tool') as {
    status: string; is_enabled: number;
  };
  assert.equal(row.status, 'REJECTED');
  assert.equal(row.is_enabled, 0);

  const ap = await app.inject({
    method: 'POST',
    url: '/admin/tools/srv1::pending_tool/approve',
    headers: { ...adminAuth, 'content-type': 'application/json' },
    payload: { tier: 1 },
  });
  assert.equal(ap.statusCode, 200);
  row = db.prepare('SELECT status, is_enabled FROM tools WHERE id = ?').get('srv1::pending_tool') as {
    status: string; is_enabled: number;
  };
  assert.equal(row.status, 'ACTIVE');
  assert.equal(row.is_enabled, 1);
});

test('ADMIN can disable and re-enable a server', async () => {
  const { app, db } = makeApp();

  const dis = await app.inject({
    method: 'POST',
    url: '/admin/servers/srv1/disable',
    headers: adminAuth,
  });
  assert.equal(dis.statusCode, 200);
  let row = db.prepare('SELECT status FROM servers WHERE id = ?').get('srv1') as { status: string };
  assert.equal(row.status, 'DISABLED');

  const en = await app.inject({
    method: 'POST',
    url: '/admin/servers/srv1/enable',
    headers: adminAuth,
  });
  assert.equal(en.statusCode, 200);
  row = db.prepare('SELECT status FROM servers WHERE id = ?').get('srv1') as { status: string };
  assert.equal(row.status, 'ACTIVE');
});

// ---------------------------------------------------------------------------
// Live-server tests for raw MCP transports (inject cannot exercise hijacked
// req/res streaming reliably).
// ---------------------------------------------------------------------------

async function listen(app: FastifyInstance): Promise<{ port: number; close: () => Promise<void> }> {
  await app.listen({ host: '127.0.0.1', port: 0 });
  const addr = app.server.address();
  const port = typeof addr === 'object' && addr ? addr.port : 0;
  return { port, close: () => app.close() };
}

test('/mcp Streamable HTTP: initialize + tools/list exposes meta-tools only', async (t) => {
  const { app } = makeApp();
  const { port, close } = await listen(app);
  t.after(close);

  const base = `http://127.0.0.1:${port}`;
  const headers = {
    ...agentAuth,
    'content-type': 'application/json',
    accept: 'application/json, text/event-stream',
  };

  const initRes = await fetch(`${base}/mcp`, {
    method: 'POST',
    headers,
    body: JSON.stringify({
      jsonrpc: '2.0',
      id: 1,
      method: 'initialize',
      params: {
        protocolVersion: '2025-03-26',
        capabilities: {},
        clientInfo: { name: 'test-client', version: '0.0.1' },
      },
    }),
  });
  assert.equal(initRes.status, 200);
  const sessionId = initRes.headers.get('mcp-session-id');
  assert.ok(sessionId, 'expected mcp-session-id header');

  // consume body (SSE or JSON)
  const initText = await initRes.text();
  assert.match(initText, /omnigate|serverInfo|result/i);

  const sessHeaders = { ...headers, 'mcp-session-id': sessionId! };
  await fetch(`${base}/mcp`, {
    method: 'POST',
    headers: sessHeaders,
    body: JSON.stringify({ jsonrpc: '2.0', method: 'notifications/initialized' }),
  });

  const listRes = await fetch(`${base}/mcp`, {
    method: 'POST',
    headers: sessHeaders,
    body: JSON.stringify({ jsonrpc: '2.0', id: 2, method: 'tools/list', params: {} }),
  });
  assert.equal(listRes.status, 200);
  const listText = await listRes.text();
  for (const meta of ['search_tools', 'describe_tool', 'invoke_read', 'invoke_write', 'invoke_destructive', 'read_artifact']) {
    assert.ok(listText.includes(meta), `tools/list missing meta-tool ${meta}`);
  }
  // Meta-tools only: upstream tool names must NOT be advertised.
  assert.ok(!listText.includes('pending_tool'), 'tools/list leaked upstream tool');

  // cleanup session
  await fetch(`${base}/mcp`, { method: 'DELETE', headers: sessHeaders });
});

test('/mcp rejects unauthenticated agent requests on live server', async (t) => {
  const { app } = makeApp();
  const { port, close } = await listen(app);
  t.after(close);
  const res = await fetch(`http://127.0.0.1:${port}/mcp`, {
    method: 'POST',
    headers: { 'content-type': 'application/json', accept: 'application/json, text/event-stream' },
    body: JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'initialize', params: {} }),
  });
  assert.equal(res.status, 401);
});

// RED / TODO — spec items not yet implemented in the skeleton:
//   - Legacy SSE full-duplex flow: GET /sse stream + POST /sse/messages round-trip
//     against a live server (route exists, but session reaper/keepalive untested).
//   - StreamableHTTP session idle-timeout reaper and max-session cap.
//   - GET /dashboard static UI (out of scope for transport skeleton).
test.todo('SSE legacy /sse + /sse/messages full-duplex flow (skeleton TODO)');
test.todo('StreamableHTTP session idle reaper + max-session cap (skeleton TODO)');
