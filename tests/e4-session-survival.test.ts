import test from 'node:test';
import assert from 'node:assert/strict';
import crypto from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import type Database from 'better-sqlite3';
import type { FastifyInstance } from 'fastify';
import { initDatabase } from '../src/db/schema.js';
import { GatewayCore } from '../src/core/gateway.js';
import { createOmniGateMcpServer } from '../src/mcp/server.js';
import { buildHttpTransportServer, type HttpTransportDeps } from '../src/transport/http.js';

const CLIENT_A_TOKEN = 'e4-token-client-alpha-0123456789';
const CLIENT_B_TOKEN = 'e4-token-client-bravo-9876543210';

function sha256(s: string): string {
  return crypto.createHash('sha256').update(s, 'utf8').digest('hex');
}

function tmpDbPath(): string {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'omnigate-e4-'));
  return path.join(dir, 'omnigate.db');
}

function seedDb(dbPath?: string): Database.Database {
  const db = dbPath ? initDatabase({ dbPath }) : initDatabase({ inMemory: true });
  db.prepare(
    `INSERT OR IGNORE INTO client_tokens (id, client_name, token_hash, permissions)
     VALUES ('client-a', 'Client Alpha', ?, 'AGENT')`
  ).run(sha256(CLIENT_A_TOKEN));
  db.prepare(
    `INSERT OR IGNORE INTO client_tokens (id, client_name, token_hash, permissions)
     VALUES ('client-b', 'Client Bravo', ?, 'AGENT')`
  ).run(sha256(CLIENT_B_TOKEN));
  db.prepare(
    `INSERT OR IGNORE INTO servers (id, display_name, transport, status)
     VALUES ('demo-srv', 'Demo Server', 'stdio', 'ACTIVE')`
  ).run();
  return db;
}

function buildTestApp(db: Database.Database, overrides: Partial<HttpTransportDeps> = {}) {
  const gateway = new GatewayCore(db);
  gateway.registerTool(
    'demo-srv',
    { name: 'ping', description: 'Ping demo server.', inputSchema: { type: 'object', properties: {} } },
    { tier: 0, autoApprove: true }
  );
  const app = buildHttpTransportServer({
    db,
    gateway,
    createMcpServer: (client, sessionRef) =>
      createOmniGateMcpServer(gateway, async (_srv, _tool, args) => JSON.stringify({ pong: true, args }), {
        clientPermissions: client?.permissions,
        clientId: client?.id,
        sessionRef,
      }),
    ...overrides,
  });
  return { app, gateway };
}

async function listen(app: FastifyInstance): Promise<{ baseUrl: string; close: () => Promise<void> }> {
  await app.listen({ host: '127.0.0.1', port: 0 });
  const addr = app.server.address();
  const port = typeof addr === 'object' && addr ? addr.port : 0;
  return { baseUrl: `http://127.0.0.1:${port}`, close: () => app.close() };
}

function mcpHeaders(token: string, sessionId?: string): Record<string, string> {
  return {
    authorization: `Bearer ${token}`,
    'content-type': 'application/json',
    accept: 'application/json, text/event-stream',
    ...(sessionId ? { 'mcp-session-id': sessionId } : {}),
  };
}

function parseSseOrJson(text: string): Record<string, unknown> {
  const trimmed = text.trim();
  if (trimmed.startsWith('{')) return JSON.parse(trimmed) as Record<string, unknown>;
  const dataLines = trimmed
    .split('\n')
    .filter((l) => l.startsWith('data:'))
    .map((l) => l.slice('data:'.length).trim())
    .filter(Boolean);
  assert.ok(dataLines.length > 0, `expected JSON or SSE data line, got: ${text.slice(0, 300)}`);
  return JSON.parse(dataLines[dataLines.length - 1]!) as Record<string, unknown>;
}

async function initializeSession(baseUrl: string, token: string): Promise<string> {
  const initRes = await fetch(`${baseUrl}/mcp`, {
    method: 'POST',
    headers: mcpHeaders(token),
    body: JSON.stringify({
      jsonrpc: '2.0',
      id: 1,
      method: 'initialize',
      params: {
        protocolVersion: '2025-03-26',
        capabilities: {},
        clientInfo: { name: 'e4-suite-client', version: '1.0.0' },
      },
    }),
  });
  assert.equal(initRes.status, 200);
  const sessionId = initRes.headers.get('mcp-session-id');
  assert.ok(sessionId, 'initialize response must include mcp-session-id');
  await initRes.text();

  const notifRes = await fetch(`${baseUrl}/mcp`, {
    method: 'POST',
    headers: mcpHeaders(token, sessionId!),
    body: JSON.stringify({ jsonrpc: '2.0', method: 'notifications/initialized' }),
  });
  assert.ok(notifRes.status === 202 || notifRes.status === 200);
  return sessionId!;
}

test('T-401 (FR-401): unknown mcp-session-id returns 404 -32001; non-initialize without session header returns 400', async (t) => {
  const db = seedDb();
  t.after(() => db.close());
  const { app } = buildTestApp(db);
  const { baseUrl, close } = await listen(app);
  t.after(close);

  // Unknown session ID -> HTTP 404 JSON-RPC -32001
  const unknownRes = await fetch(`${baseUrl}/mcp`, {
    method: 'POST',
    headers: mcpHeaders(CLIENT_A_TOKEN, '00000000-0000-4000-8000-000000000000'),
    body: JSON.stringify({ jsonrpc: '2.0', id: 2, method: 'tools/list', params: {} }),
  });
  assert.equal(unknownRes.status, 404);
  const unknownJson = JSON.parse(await unknownRes.text()) as { error: { code: number; message: string } };
  assert.equal(unknownJson.error.code, -32001);
  assert.match(unknownJson.error.message, /Session not found/i);

  // Non-initialize without mcp-session-id -> HTTP 400
  const missingHeaderRes = await fetch(`${baseUrl}/mcp`, {
    method: 'POST',
    headers: mcpHeaders(CLIENT_A_TOKEN),
    body: JSON.stringify({ jsonrpc: '2.0', id: 3, method: 'tools/list', params: {} }),
  });
  assert.equal(missingHeaderRes.status, 400);
});

test('T-402 (FR-402): unauthenticated request with valid persisted session ID returns 401 and does not resurrect', async (t) => {
  const dbPath = tmpDbPath();
  t.after(() => fs.rmSync(path.dirname(dbPath), { recursive: true, force: true }));

  const db1 = seedDb(dbPath);
  const { app: app1 } = buildTestApp(db1);
  const srv1 = await listen(app1);
  const sid = await initializeSession(srv1.baseUrl, CLIENT_A_TOKEN);
  await srv1.close();
  db1.close();

  const db2 = seedDb(dbPath);
  t.after(() => db2.close());
  const { app: app2 } = buildTestApp(db2);
  const srv2 = await listen(app2);
  t.after(srv2.close);

  const unauthRes = await fetch(`${srv2.baseUrl}/mcp`, {
    method: 'POST',
    headers: {
      'content-type': 'application/json',
      accept: 'application/json, text/event-stream',
      'mcp-session-id': sid,
    },
    body: JSON.stringify({ jsonrpc: '2.0', id: 2, method: 'tools/list', params: {} }),
  });
  assert.equal(unauthRes.status, 401);

  const row = db2
    .prepare('SELECT resurrect_count FROM mcp_sessions WHERE session_id = ?')
    .get(sid) as { resurrect_count: number };
  assert.equal(row.resurrect_count, 0, 'unauthenticated probe must not trigger resurrection');
});

test('T-403 & T-408 (FR-403, FR-408): mcp_sessions stores non-secret metadata only, survives shutdown, purges on DELETE & TTL expiry', async (t) => {
  const dbPath = tmpDbPath();
  t.after(() => fs.rmSync(path.dirname(dbPath), { recursive: true, force: true }));

  const db1 = seedDb(dbPath);
  const { app: app1 } = buildTestApp(db1);
  const srv1 = await listen(app1);
  const sid = await initializeSession(srv1.baseUrl, CLIENT_A_TOKEN);

  // Execute a tool call with sensitive-looking payload to verify it is NOT written into mcp_sessions
  const callRes = await fetch(`${srv1.baseUrl}/mcp`, {
    method: 'POST',
    headers: mcpHeaders(CLIENT_A_TOKEN, sid),
    body: JSON.stringify({
      jsonrpc: '2.0',
      id: 2,
      method: 'tools/call',
      params: {
        name: 'invoke_read',
        arguments: { server_id: 'demo-srv', tool_name: 'ping', arguments: { secret: 'TOP_SECRET_ARG_999' } },
      },
    }),
  });
  assert.equal(callRes.status, 200);
  await callRes.text();

  // Shutdown instance #1 (simulates pm2 restart) -> persisted row MUST survive
  await srv1.close();
  const rowAfterShutdown = db1
    .prepare('SELECT * FROM mcp_sessions WHERE session_id = ?')
    .get(sid) as Record<string, unknown> | undefined;
  assert.ok(rowAfterShutdown, 'mcp_sessions row must survive shutdown/onClose');
  const serializedRow = JSON.stringify(rowAfterShutdown);
  assert.doesNotMatch(serializedRow, new RegExp(CLIENT_A_TOKEN));
  assert.doesNotMatch(serializedRow, /TOP_SECRET_ARG_999/);
  assert.doesNotMatch(serializedRow, /pong/);
  db1.close();

  // Instance #2: DELETE /mcp purges persisted row -> subsequent request gets 404
  const db2 = seedDb(dbPath);
  t.after(() => db2.close());
  const { app: app2 } = buildTestApp(db2);
  const srv2 = await listen(app2);
  t.after(srv2.close);

  const delRes = await fetch(`${srv2.baseUrl}/mcp`, {
    method: 'DELETE',
    headers: mcpHeaders(CLIENT_A_TOKEN, sid),
  });
  assert.equal(delRes.status, 200);
  const afterDelRow = db2.prepare('SELECT 1 FROM mcp_sessions WHERE session_id = ?').get(sid);
  assert.equal(afterDelRow, undefined, 'DELETE /mcp must purge mcp_sessions row');

  const afterDelCall = await fetch(`${srv2.baseUrl}/mcp`, {
    method: 'POST',
    headers: mcpHeaders(CLIENT_A_TOKEN, sid),
    body: JSON.stringify({ jsonrpc: '2.0', id: 3, method: 'tools/list', params: {} }),
  });
  assert.equal(afterDelCall.status, 404);

  // Expired session past TTL -> 404 and purged
  const sid2 = await initializeSession(srv2.baseUrl, CLIENT_A_TOKEN);
  await srv2.close();
  db2.prepare('UPDATE mcp_sessions SET last_seen_at = ? WHERE session_id = ?').run(
    Date.now() - 60 * 60 * 1000,
    sid2
  );
  const { app: app3 } = buildTestApp(db2, { sessionIdleTtlMs: 5 * 60 * 1000 });
  const srv3 = await listen(app3);
  t.after(srv3.close);

  const expiredRes = await fetch(`${srv3.baseUrl}/mcp`, {
    method: 'POST',
    headers: mcpHeaders(CLIENT_A_TOKEN, sid2),
    body: JSON.stringify({ jsonrpc: '2.0', id: 4, method: 'tools/list', params: {} }),
  });
  assert.equal(expiredRes.status, 404);
  assert.equal(db2.prepare('SELECT 1 FROM mcp_sessions WHERE session_id = ?').get(sid2), undefined);
});

test('T-404 (FR-404): cross-identity session hijack returns 404 without harming owner; grants re-evaluated live', async (t) => {
  const dbPath = tmpDbPath();
  t.after(() => fs.rmSync(path.dirname(dbPath), { recursive: true, force: true }));

  const db1 = seedDb(dbPath);
  const { app: app1 } = buildTestApp(db1);
  const srv1 = await listen(app1);
  const sidA = await initializeSession(srv1.baseUrl, CLIENT_A_TOKEN);

  // Live cross-identity attempt by Client B -> 404
  const liveHijack = await fetch(`${srv1.baseUrl}/mcp`, {
    method: 'POST',
    headers: mcpHeaders(CLIENT_B_TOKEN, sidA),
    body: JSON.stringify({ jsonrpc: '2.0', id: 2, method: 'tools/list', params: {} }),
  });
  assert.equal(liveHijack.status, 404);
  await srv1.close();
  db1.close();

  // Post-restart cross-identity attempt by Client B -> 404, row untouched
  const db2 = seedDb(dbPath);
  t.after(() => db2.close());
  const { app: app2 } = buildTestApp(db2);
  const srv2 = await listen(app2);
  t.after(srv2.close);

  const postHijack = await fetch(`${srv2.baseUrl}/mcp`, {
    method: 'POST',
    headers: mcpHeaders(CLIENT_B_TOKEN, sidA),
    body: JSON.stringify({ jsonrpc: '2.0', id: 3, method: 'tools/list', params: {} }),
  });
  assert.equal(postHijack.status, 404);

  // Add restrictive client_grant for Client A after restart and verify live enforcement
  db2.prepare(
    `INSERT INTO client_grants (id, client_id, server_pattern, max_tier)
     VALUES ('g-deny', 'client-a', 'other-srv', 0)`
  ).run();

  // Client A can still resurrect its own session, and live grant blocks demo-srv
  const ownerCall = await fetch(`${srv2.baseUrl}/mcp`, {
    method: 'POST',
    headers: mcpHeaders(CLIENT_A_TOKEN, sidA),
    body: JSON.stringify({
      jsonrpc: '2.0',
      id: 4,
      method: 'tools/call',
      params: {
        name: 'invoke_read',
        arguments: { server_id: 'demo-srv', tool_name: 'ping', arguments: {} },
      },
    }),
  });
  assert.equal(ownerCall.status, 200);
  const parsed = parseSseOrJson(await ownerCall.text());
  assert.match(JSON.stringify(parsed), /E_GRANT_DENIED/);
});

test('T-405 (FR-405): concurrent post-restart requests share single-flight resurrection', async (t) => {
  const dbPath = tmpDbPath();
  t.after(() => fs.rmSync(path.dirname(dbPath), { recursive: true, force: true }));

  const db1 = seedDb(dbPath);
  const { app: app1 } = buildTestApp(db1);
  const srv1 = await listen(app1);
  const sid = await initializeSession(srv1.baseUrl, CLIENT_A_TOKEN);
  await srv1.close();
  db1.close();

  const db2 = seedDb(dbPath);
  t.after(() => db2.close());
  const { app: app2 } = buildTestApp(db2);
  const srv2 = await listen(app2);
  t.after(srv2.close);

  const responses = await Promise.all(
    Array.from({ length: 5 }, (_, idx) =>
      fetch(`${srv2.baseUrl}/mcp`, {
        method: 'POST',
        headers: mcpHeaders(CLIENT_A_TOKEN, sid),
        body: JSON.stringify({ jsonrpc: '2.0', id: 10 + idx, method: 'tools/list', params: {} }),
      })
    )
  );

  for (const r of responses) {
    assert.equal(r.status, 200);
    const body = parseSseOrJson(await r.text());
    assert.ok(body.result, 'each concurrent call must succeed');
  }

  const row = db2
    .prepare('SELECT resurrect_count FROM mcp_sessions WHERE session_id = ?')
    .get(sid) as { resurrect_count: number };
  assert.equal(row.resurrect_count, 1, 'single-flight must resurrect exactly once');
});

test('T-406 / M1 (FR-406): 10/10 end-to-end restart survival runs succeed without re-initialize', async (t) => {
  const dbPath = tmpDbPath();
  t.after(() => fs.rmSync(path.dirname(dbPath), { recursive: true, force: true }));

  let db = seedDb(dbPath);
  let { app } = buildTestApp(db);
  let srv = await listen(app);
  const sid = await initializeSession(srv.baseUrl, CLIENT_A_TOKEN);

  for (let run = 1; run <= 10; run++) {
    await srv.close();
    db.close();

    db = seedDb(dbPath);
    ({ app } = buildTestApp(db));
    srv = await listen(app);

    const callRes = await fetch(`${srv.baseUrl}/mcp`, {
      method: 'POST',
      headers: mcpHeaders(CLIENT_A_TOKEN, sid),
      body: JSON.stringify({
        jsonrpc: '2.0',
        id: 100 + run,
        method: 'tools/call',
        params: {
          name: 'invoke_read',
          arguments: { server_id: 'demo-srv', tool_name: 'ping', arguments: { run } },
        },
      }),
    });
    assert.equal(callRes.status, 200, `restart run #${run} must return 200`);
    const payload = parseSseOrJson(await callRes.text());
    assert.match(JSON.stringify(payload), /"pong":true/);
  }

  const row = db
    .prepare('SELECT resurrect_count FROM mcp_sessions WHERE session_id = ?')
    .get(sid) as { resurrect_count: number };
  assert.equal(row.resurrect_count, 10);

  await srv.close();
  db.close();
});
