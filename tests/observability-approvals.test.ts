import test from 'node:test';
import assert from 'node:assert/strict';
import crypto from 'node:crypto';
import { initDatabase, SCHEMA_VERSION } from '../src/db/schema.js';
import { GatewayCore } from '../src/core/gateway.js';
import { createOmniGateMcpServer } from '../src/mcp/server.js';
import { buildHttpTransportServer } from '../src/transport/http.js';
import type { HttpTransportDeps } from '../src/transport/http.js';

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
    "INSERT INTO servers (id, display_name, transport, status) VALUES ('srv2', 'Server Two', 'stdio', 'DEGRADED')"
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

function requestApproval(gateway: GatewayCore, clientId = 'client-a') {
  return gateway.requestTier2Approval(clientId, 'srv1', 'purge_all', { target: 'prod' });
}

async function dashboardCookie(app: ReturnType<typeof makeApp>['app']): Promise<string> {
  const res = await app.inject({
    method: 'POST',
    url: '/login',
    headers: { 'content-type': 'application/json' },
    payload: { token: ADMIN_TOKEN },
  });
  assert.equal(res.statusCode, 200);
  const setCookie = res.headers['set-cookie'];
  const raw = Array.isArray(setCookie) ? setCookie[0] : setCookie;
  assert.ok(typeof raw === 'string' && raw.includes('ogn_dash='), 'login harus set cookie ogn_dash');
  return raw.split(';')[0]!;
}

// ---------------------------------------------------------------------------
// Deep /health
// ---------------------------------------------------------------------------

test('GET /health returns deep observability fields', async () => {
  const { app } = makeApp({ version: '9.9.9-test' });
  const res = await app.inject({ method: 'GET', url: '/health' });
  assert.equal(res.statusCode, 200);
  const body = JSON.parse(res.body) as Record<string, unknown>;

  // Backwards-compatible fields preserved
  assert.equal(body.status, 'ok');
  assert.equal(body.service, 'omnigate');

  assert.equal(body.db, 'ok');
  assert.equal(body.schema_version, SCHEMA_VERSION);
  assert.equal(body.version, '9.9.9-test');
  assert.equal(typeof body.uptime_seconds, 'number');
  assert.ok((body.uptime_seconds as number) >= 0);
  assert.equal(body.mcp_sessions, 0);

  const servers = body.servers as { total: number; active: number; degraded: number };
  assert.equal(servers.total, 2);
  assert.equal(servers.active, 1);
  assert.equal(servers.degraded, 1);
});

// ---------------------------------------------------------------------------
// /admin/approvals
// ---------------------------------------------------------------------------

test('GET /admin/approvals lists approvals; AGENT token gets 403', async () => {
  const { app, gateway } = makeApp();
  const { approvalId } = requestApproval(gateway);
  requestApproval(gateway, 'client-b');

  const forbidden = await app.inject({ method: 'GET', url: '/admin/approvals', headers: agentAuth });
  assert.equal(forbidden.statusCode, 403);

  const res = await app.inject({ method: 'GET', url: '/admin/approvals', headers: adminAuth });
  assert.equal(res.statusCode, 200);
  const { approvals } = JSON.parse(res.body) as { approvals: Array<Record<string, unknown>> };
  assert.equal(approvals.length, 2);
  assert.ok(approvals.some((a) => a.id === approvalId));

  const pending = await app.inject({
    method: 'GET',
    url: '/admin/approvals?status=PENDING',
    headers: adminAuth,
  });
  assert.equal(pending.statusCode, 200);
  assert.equal((JSON.parse(pending.body) as { approvals: unknown[] }).approvals.length, 2);

  const bogus = await app.inject({
    method: 'GET',
    url: '/admin/approvals?status=BOGUS',
    headers: adminAuth,
  });
  assert.equal(bogus.statusCode, 400);
});

test('POST /admin/approvals/:id/approve and /reject decide pending approvals', async () => {
  const { app, db, gateway } = makeApp();
  const { approvalId: approveId } = requestApproval(gateway, 'client-a');
  const { approvalId: rejectId } = requestApproval(gateway, 'client-b');
  const missingId = 'nonexistent-id';

  const forbidden = await app.inject({
    method: 'POST',
    url: `/admin/approvals/${approveId}/approve`,
    headers: agentAuth,
  });
  assert.equal(forbidden.statusCode, 403);

  const notFound = await app.inject({
    method: 'POST',
    url: `/admin/approvals/${missingId}/approve`,
    headers: adminAuth,
  });
  assert.equal(notFound.statusCode, 404);

  const approve = await app.inject({
    method: 'POST',
    url: `/admin/approvals/${approveId}/approve`,
    headers: adminAuth,
  });
  assert.equal(approve.statusCode, 200);
  assert.equal((JSON.parse(approve.body) as { status: string }).status, 'APPROVED');
  const approved = db
    .prepare('SELECT status, decided_by FROM pending_approvals WHERE id = ?')
    .get(approveId) as { status: string; decided_by: string };
  assert.equal(approved.status, 'APPROVED');
  assert.equal(approved.decided_by, 'tok-admin');

  // Sudah diputuskan -> 400
  const again = await app.inject({
    method: 'POST',
    url: `/admin/approvals/${approveId}/reject`,
    headers: adminAuth,
  });
  assert.equal(again.statusCode, 400);

  const reject = await app.inject({
    method: 'POST',
    url: `/admin/approvals/${rejectId}/reject`,
    headers: adminAuth,
  });
  assert.equal(reject.statusCode, 200);
  const rejected = db
    .prepare('SELECT status, decided_by FROM pending_approvals WHERE id = ?')
    .get(rejectId) as { status: string; decided_by: string };
  assert.equal(rejected.status, 'REJECTED');
  assert.equal(rejected.decided_by, 'tok-admin');
});

// ---------------------------------------------------------------------------
// /admin/grants
// ---------------------------------------------------------------------------

test('GET|POST|DELETE /admin/grants roundtrip; AGENT token gets 403', async () => {
  const { app, db } = makeApp();

  const forbiddenList = await app.inject({ method: 'GET', url: '/admin/grants', headers: agentAuth });
  assert.equal(forbiddenList.statusCode, 403);
  const forbiddenPost = await app.inject({
    method: 'POST',
    url: '/admin/grants',
    headers: { ...agentAuth, 'content-type': 'application/json' },
    payload: { client_id: 'c1', server_pattern: '*', max_tier: 0 },
  });
  assert.equal(forbiddenPost.statusCode, 403);
  const forbiddenDelete = await app.inject({
    method: 'DELETE',
    url: '/admin/grants/whatever',
    headers: agentAuth,
  });
  assert.equal(forbiddenDelete.statusCode, 403);

  const empty = await app.inject({ method: 'GET', url: '/admin/grants', headers: adminAuth });
  assert.equal(empty.statusCode, 200);
  assert.equal((JSON.parse(empty.body) as { grants: unknown[] }).grants.length, 0);

  const bad = await app.inject({
    method: 'POST',
    url: '/admin/grants',
    headers: { ...adminAuth, 'content-type': 'application/json' },
    payload: { client_id: 'c1', server_pattern: 'srv1', max_tier: 9 },
  });
  assert.equal(bad.statusCode, 400);

  const create = await app.inject({
    method: 'POST',
    url: '/admin/grants',
    headers: { ...adminAuth, 'content-type': 'application/json' },
    payload: { client_id: 'c1', server_pattern: 'srv1', max_tier: 1 },
  });
  assert.equal(create.statusCode, 200);

  const list = await app.inject({
    method: 'GET',
    url: '/admin/grants?client_id=c1',
    headers: adminAuth,
  });
  assert.equal(list.statusCode, 200);
  const { grants } = JSON.parse(list.body) as { grants: Array<Record<string, unknown>> };
  assert.equal(grants.length, 1);
  assert.equal(grants[0]!.client_id, 'c1');
  assert.equal(grants[0]!.server_pattern, 'srv1');
  assert.equal(grants[0]!.max_tier, 1);
  const grantId = String(grants[0]!.id);

  // Upsert pattern yang sama meng-update max_tier
  const upsert = await app.inject({
    method: 'POST',
    url: '/admin/grants',
    headers: { ...adminAuth, 'content-type': 'application/json' },
    payload: { client_id: 'c1', server_pattern: 'srv1', max_tier: 2 },
  });
  assert.equal(upsert.statusCode, 200);
  const relisted = await app.inject({ method: 'GET', url: '/admin/grants?client_id=c1', headers: adminAuth });
  const relistedGrants = (JSON.parse(relisted.body) as { grants: Array<Record<string, unknown>> }).grants;
  assert.equal(relistedGrants.length, 1);
  assert.equal(relistedGrants[0]!.max_tier, 2);

  const del404 = await app.inject({ method: 'DELETE', url: '/admin/grants/nope', headers: adminAuth });
  assert.equal(del404.statusCode, 404);

  const del = await app.inject({ method: 'DELETE', url: `/admin/grants/${grantId}`, headers: adminAuth });
  assert.equal(del.statusCode, 200);
  const after = await app.inject({ method: 'GET', url: '/admin/grants?client_id=c1', headers: adminAuth });
  assert.equal((JSON.parse(after.body) as { grants: unknown[] }).grants.length, 0);
});

// ---------------------------------------------------------------------------
// /dashboard/api/approvals
// ---------------------------------------------------------------------------

test('GET /dashboard/api/approvals requires dashboard session (401 tanpa cookie)', async () => {
  const { app } = makeApp();
  const res = await app.inject({ method: 'GET', url: '/dashboard/api/approvals' });
  assert.equal(res.statusCode, 401);
  assert.equal((JSON.parse(res.body) as { error: string }).error, 'E_DASHBOARD_AUTH');

  const postNoCookie = await app.inject({
    method: 'POST',
    url: '/dashboard/api/approvals/x/approve',
  });
  assert.equal(postNoCookie.statusCode, 401);
});

test('GET /dashboard/api/approvals + approve/reject dengan sesi admin', async () => {
  const { app, db, gateway } = makeApp();
  const cookie = await dashboardCookie(app);
  const { approvalId: approveId } = requestApproval(gateway, 'client-a');
  const { approvalId: rejectId } = requestApproval(gateway, 'client-b');

  const list = await app.inject({
    method: 'GET',
    url: '/dashboard/api/approvals?status=PENDING',
    headers: { cookie },
  });
  assert.equal(list.statusCode, 200);
  const { approvals } = JSON.parse(list.body) as { approvals: Array<Record<string, unknown>> };
  assert.equal(approvals.length, 2);

  const approve = await app.inject({
    method: 'POST',
    url: `/dashboard/api/approvals/${approveId}/approve`,
    headers: { cookie },
  });
  assert.equal(approve.statusCode, 200);
  const approved = db
    .prepare('SELECT status, decided_by FROM pending_approvals WHERE id = ?')
    .get(approveId) as { status: string; decided_by: string };
  assert.equal(approved.status, 'APPROVED');
  assert.equal(approved.decided_by, 'tok-admin');

  const reject = await app.inject({
    method: 'POST',
    url: `/dashboard/api/approvals/${rejectId}/reject`,
    headers: { cookie },
  });
  assert.equal(reject.statusCode, 200);
  const rejected = db
    .prepare('SELECT status FROM pending_approvals WHERE id = ?')
    .get(rejectId) as { status: string };
  assert.equal(rejected.status, 'REJECTED');

  const missing = await app.inject({
    method: 'POST',
    url: '/dashboard/api/approvals/does-not-exist/approve',
    headers: { cookie },
  });
  assert.equal(missing.statusCode, 404);
});
