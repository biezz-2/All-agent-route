import test from 'node:test';
import assert from 'node:assert/strict';
import crypto from 'node:crypto';
import { initDatabase } from '../src/db/schema.js';
import { GatewayCore } from '../src/core/gateway.js';
import { createOmniGateMcpServer } from '../src/mcp/server.js';
import { buildHttpTransportServer, isAllowedHost, isAllowedOrigin } from '../src/transport/http.js';
import type { HttpTransportDeps } from '../src/transport/http.js';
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

function makeApp(overrides: Partial<HttpTransportDeps> = {}) {
  const db = seedDb();
  const gateway = new GatewayCore(db);
  const upstreamExecutor = async () => JSON.stringify({ ok: true });
  const app = buildHttpTransportServer({
    db,
    gateway,
    createMcpServer: () => createOmniGateMcpServer(gateway, upstreamExecutor),
    ...overrides,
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

test('Host/Origin allowlists support exact public deployment entries', () => {
  assert.equal(isAllowedHost('mcp.example.com', ['mcp.example.com']), true);
  assert.equal(isAllowedHost('mcp.example.com:8443', ['mcp.example.com']), true);
  assert.equal(isAllowedHost('sub.mcp.example.com', ['mcp.example.com']), false);
  assert.equal(isAllowedHost('evil.com', ['mcp.example.com']), false);
  assert.equal(isAllowedOrigin('https://app.example.com', ['https://app.example.com']), true);
  assert.equal(isAllowedOrigin('https://app.example.com:8443', ['https://app.example.com']), false);
  assert.equal(isAllowedOrigin('https://evil.com', ['https://app.example.com']), false);
});

test('publicUrl allows configured Host and Origin only', async () => {
  const { app } = makeApp({ publicUrl: 'https://mcp.example.com' });
  const ok = await app.inject({
    method: 'GET',
    url: '/health',
    headers: { host: 'mcp.example.com', origin: 'https://mcp.example.com' },
  });
  assert.equal(ok.statusCode, 200);

  const badHost = await app.inject({
    method: 'GET',
    url: '/health',
    headers: { host: 'evil.example.com' },
  });
  assert.equal(badHost.statusCode, 403);
  assert.equal(JSON.parse(badHost.body).error, 'E_DNS_REBINDING');

  const badOrigin = await app.inject({
    method: 'GET',
    url: '/health',
    headers: { host: 'mcp.example.com', origin: 'https://evil.example.com' },
  });
  assert.equal(badOrigin.statusCode, 403);
  assert.equal(JSON.parse(badOrigin.body).error, 'E_BAD_ORIGIN');
});

test('OAuth Protected Resource Metadata + WWW-Authenticate challenge (MCP auth spec)', async () => {
  const { app } = makeApp({ publicUrl: 'https://mcp.example.com' });

  const prRoot = await app.inject({ method: 'GET', url: '/.well-known/oauth-protected-resource' });
  assert.equal(prRoot.statusCode, 200);
  const pr = JSON.parse(prRoot.body);
  assert.equal(pr.resource, 'https://mcp.example.com/mcp');
  assert.deepEqual(pr.authorization_servers, ['https://mcp.example.com']);
  assert.deepEqual(pr.bearer_methods_supported, ['header']);

  const prPath = await app.inject({ method: 'GET', url: '/.well-known/oauth-protected-resource/mcp' });
  assert.equal(prPath.statusCode, 200);
  assert.equal(JSON.parse(prPath.body).resource, 'https://mcp.example.com/mcp');

  const as = await app.inject({ method: 'GET', url: '/.well-known/oauth-authorization-server' });
  assert.equal(as.statusCode, 200);
  assert.equal(JSON.parse(as.body).issuer, 'https://mcp.example.com');

  const denied = await app.inject({
    method: 'POST',
    url: '/mcp',
    headers: { 'content-type': 'application/json', accept: 'application/json, text/event-stream' },
    payload: { jsonrpc: '2.0', id: 1, method: 'initialize', params: {} },
  });
  assert.equal(denied.statusCode, 401);
  const challenge = denied.headers['www-authenticate'];
  assert.ok(
    typeof challenge === 'string' &&
      challenge.startsWith('Bearer ') &&
      challenge.includes('resource_metadata="https://mcp.example.com/.well-known/oauth-protected-resource/mcp"'),
    `expected Bearer resource_metadata challenge, got: ${challenge}`
  );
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

test('/mcp DELETE menutup session — session id tidak bisa dipakai ulang', async (t) => {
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
  assert.ok(sessionId);
  await initRes.text();

  const sessHeaders = {
    ...headers,
    'mcp-session-id': sessionId!,
    'mcp-protocol-version': '2025-03-26',
  };
  // Lengkapi handshake: notifications/initialized wajib sebelum request lain.
  await fetch(`${base}/mcp`, {
    method: 'POST',
    headers: sessHeaders,
    body: JSON.stringify({ jsonrpc: '2.0', method: 'notifications/initialized' }),
  });
  // DELETE dengan content-type json + body kosong harus tetap tembus —
  // parser toleran empty body (klien MCP nyata berperilaku demikian).
  const delRes = await fetch(`${base}/mcp`, {
    method: 'DELETE',
    headers: { ...sessHeaders, 'content-type': 'application/json' },
  });
  assert.equal(delRes.status, 200);

  // Session sudah ditutup: request dengan session id lama harus ditolak
  // transport (400/404) — bukan dilayani session yatim.
  const reuse = await fetch(`${base}/mcp`, {
    method: 'POST',
    headers: sessHeaders,
    body: JSON.stringify({ jsonrpc: '2.0', id: 2, method: 'tools/list', params: {} }),
  });
  assert.ok([400, 404].includes(reuse.status), `expected rejection, got ${reuse.status}`);
});

test('/mcp max-session cap: inisiasi ke-101 ditolak 503', async (t) => {
  const { app } = makeApp();
  const { port, close } = await listen(app);
  t.after(close);
  const base = `http://127.0.0.1:${port}`;
  const headers = {
    ...agentAuth,
    'content-type': 'application/json',
    accept: 'application/json, text/event-stream',
  };
  const initBody = JSON.stringify({
    jsonrpc: '2.0',
    id: 1,
    method: 'initialize',
    params: {
      protocolVersion: '2025-03-26',
      capabilities: {},
      clientInfo: { name: 'cap-test', version: '0.0.1' },
    },
  });

  // MAX_SESSIONS = 100 -> inisiasi pertama 100 harus 200, ke-101 -> 503.
  let lastStatus = 0;
  for (let i = 0; i < 101; i++) {
    const res = await fetch(`${base}/mcp`, { method: 'POST', headers, body: initBody });
    lastStatus = res.status;
    await res.text();
    if (res.status === 503) break;
  }
  assert.equal(lastStatus, 503, 'session ke-101 harus ditolak E_SESSION_LIMIT');
});

// ---------------------------------------------------------------------------
// OAuth client permissions (Gemini/admin-terbatas policy)
// ---------------------------------------------------------------------------

function seedOAuthClient(
  db: ReturnType<typeof initDatabase>,
  opts: { clientId: string; name: string; redirectUris?: string[]; token: string }
) {
  db.prepare(
    'INSERT INTO oauth_clients (client_id, client_secret_hash, client_name, redirect_uris) VALUES (?, NULL, ?, ?)'
  ).run(opts.clientId, opts.name, JSON.stringify(opts.redirectUris ?? []));
  db.prepare(
    `INSERT INTO oauth_tokens (id, client_id, client_name, kind, token_hash, expires_at)
     VALUES (?, ?, ?, 'access', ?, ?)`
  ).run(`at-${opts.clientId}`, opts.clientId, opts.name, sha256(opts.token), Date.now() + 3_600_000);
}

test('OAuth Gemini client (googleusercontent redirect) gets ADMIN AGENT', async () => {
  const { app, db } = makeApp();
  const token = 'oauth-gemini-token-0123456789';
  seedOAuthClient(db, {
    clientId: 'oc_gemini1',
    name: 'Gemini',
    redirectUris: ['https://oauth-redirect.googleusercontent.com/r/user_bound_custom-mcp-x'],
    token,
  });

  const res = await app.inject({
    method: 'GET',
    url: '/admin/servers',
    headers: { authorization: `Bearer ${token}` },
  });
  assert.equal(res.statusCode, 200, 'gemini oauth client should reach ADMIN endpoints');

  const row = db
    .prepare("SELECT permissions FROM client_tokens WHERE id = 'oauth:oc_gemini1'")
    .get() as { permissions: string };
  assert.match(row.permissions, /ADMIN/);
});

test('OAuth Gemini client via gemini.google.com redirect also gets ADMIN', async () => {
  const { app, db } = makeApp();
  const token = 'oauth-gemini2-token-0123456789';
  seedOAuthClient(db, {
    clientId: 'oc_gemini2',
    name: 'Gemini Test',
    redirectUris: ['https://gemini.google.com/oauth/callback'],
    token,
  });
  const res = await app.inject({
    method: 'GET',
    url: '/admin/servers',
    headers: { authorization: `Bearer ${token}` },
  });
  assert.equal(res.statusCode, 200);
});

test('OAuth non-Gemini client stays AGENT (403 on /admin/*)', async () => {
  const { app, db } = makeApp();
  const token = 'oauth-mistral-token-0123456789';
  seedOAuthClient(db, {
    clientId: 'oc_mistral',
    name: 'mistral',
    redirectUris: ['https://callback.mistral.ai/v1/integrations_auth/oauth2_callback'],
    token,
  });
  const res = await app.inject({
    method: 'GET',
    url: '/admin/servers',
    headers: { authorization: `Bearer ${token}` },
  });
  assert.equal(res.statusCode, 403);
});

test('OMNIGATE_OAUTH_ADMIN_CLIENTS elevates listed static clients', async () => {
  const { app, db } = makeApp();
  const token = 'oauth-static-admin-token-0123';
  // Static env client: tidak ada baris oauth_clients -> redirect_uris NULL.
  db.prepare(
    `INSERT INTO oauth_tokens (id, client_id, client_name, kind, token_hash, expires_at)
     VALUES ('at-ai-studio', 'ai-studio', 'env:ai-studio', 'access', ?, ?)`
  ).run(sha256(token), Date.now() + 3_600_000);

  const prev = process.env.OMNIGATE_OAUTH_ADMIN_CLIENTS;
  process.env.OMNIGATE_OAUTH_ADMIN_CLIENTS = 'ai-studio';
  try {
    const res = await app.inject({
      method: 'GET',
      url: '/admin/servers',
      headers: { authorization: `Bearer ${token}` },
    });
    assert.equal(res.statusCode, 200);
  } finally {
    if (prev === undefined) delete process.env.OMNIGATE_OAUTH_ADMIN_CLIENTS;
    else process.env.OMNIGATE_OAUTH_ADMIN_CLIENTS = prev;
  }
});

test('OAuth admin cannot mutate client_grants or decide approvals (admin terbatas)', async () => {
  const { app, db } = makeApp();
  const token = 'oauth-gemini-admin-token-012';
  seedOAuthClient(db, {
    clientId: 'oc_gemini_admin',
    name: 'Gemini',
    redirectUris: ['https://oauth-redirect.googleusercontent.com/r/x'],
    token,
  });
  const auth = { authorization: `Bearer ${token}`, 'content-type': 'application/json' };

  // Grant mutation ditolak.
  const grantRes = await app.inject({
    method: 'POST',
    url: '/admin/grants',
    headers: auth,
    payload: { client_id: 'oauth:oc_gemini_admin', server_pattern: '*', max_tier: 2 },
  });
  assert.equal(grantRes.statusCode, 403);
  assert.equal(JSON.parse(grantRes.body).error, 'E_PERMISSION_DENIED');

  // Grant read tetap boleh (transparansi).
  const grantList = await app.inject({ method: 'GET', url: '/admin/grants', headers: auth });
  assert.equal(grantList.statusCode, 200);

  // Approval destructive ditolak.
  db.prepare(
    `INSERT INTO pending_approvals (id, client_id, tool_id, args_hash, status, expires_at)
     VALUES ('ap-oauth-1', 'some-client', 'srv1::pending_tool', 'h', 'PENDING', ?)`
  ).run(Date.now() + 60_000);
  const ap = await app.inject({
    method: 'POST',
    url: '/admin/approvals/ap-oauth-1/approve',
    headers: auth,
  });
  assert.equal(ap.statusCode, 403);

  // Admin token asli tetap bisa memutuskan approval.
  const apAdmin = await app.inject({
    method: 'POST',
    url: '/admin/approvals/ap-oauth-1/approve',
    headers: { ...adminAuth, 'content-type': 'application/json' },
  });
  assert.equal(apAdmin.statusCode, 200);
});

test('Stored client_tokens permissions override OAuth default (manual downgrade persists)', async () => {
  const { app, db } = makeApp();
  const token = 'oauth-gemini-downgraded-012';
  seedOAuthClient(db, {
    clientId: 'oc_gemini_down',
    name: 'Gemini',
    redirectUris: ['https://gemini.google.com/oauth/callback'],
    token,
  });
  // Pre-seed baris AGENT -> INSERT OR IGNORE tidak menimpa; auth pakai nilai tersimpan.
  db.prepare(
    "INSERT INTO client_tokens (id, client_name, token_hash, permissions) VALUES ('oauth:oc_gemini_down', 'Gemini', 'oauth-internal:oc_gemini_down', 'AGENT')"
  ).run();
  const res = await app.inject({
    method: 'GET',
    url: '/admin/servers',
    headers: { authorization: `Bearer ${token}` },
  });
  assert.equal(res.statusCode, 403, 'stored AGENT must be respected over gemini default');
});

// RED / TODO — spec items not yet implemented in the skeleton:
//   - Legacy SSE full-duplex flow: GET /sse stream + POST /sse/messages round-trip
//     against a live server (route exists, session cleanup via onclose ada,
//     tapi full-duplex belum diuji end-to-end).
//   - StreamableHTTP idle reaper 30 menit (implementasi ada; tidak diuji
//     karena menunggu 30 menit — diverifikasi via kode + unref timer).
//   - GET /dashboard static UI (out of scope untuk transport).
test.todo('SSE legacy /sse + /sse/messages full-duplex flow');
test.todo('StreamableHTTP idle reaper 30m (timeout terlalu lama untuk test)');
