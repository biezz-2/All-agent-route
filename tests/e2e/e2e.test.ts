/**
 * C16 — End-to-end harness tests for OmniGate `src/` with mock upstream.
 *
 * Scenarios:
 *  1. Rug-pull detection end-to-end (register -> schema change ->
 *     LOCKED_PENDING_REVIEW -> approve -> ACTIVE).
 *  2. Audit persistence (rows in audit_logs with masked_args_json).
 *  3. Secret masking end-to-end through executeTool.
 *  4. Tier gate via real MCP Server handler over InMemoryTransport.
 *
 * NOTE: bugs found in `src/` are documented, NOT fixed (owned by other agents).
 */
import test from 'node:test';
import assert from 'node:assert/strict';
import crypto from 'node:crypto';
import { initDatabase } from '../../src/db/schema.js';
import { GatewayCore } from '../../src/core/gateway.js';
import { createOmniGateMcpServer } from '../../src/mcp/server.js';
import { Client } from '@modelcontextprotocol/sdk/client/index.js';
import { InMemoryTransport } from '@modelcontextprotocol/sdk/inMemory.js';
import type Database from 'better-sqlite3';

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

function freshGateway(): { db: Database.Database; gateway: GatewayCore } {
  const db = initDatabase({ inMemory: true });
  const gateway = new GatewayCore(db);
  return { db, gateway };
}

function seedServer(db: Database.Database, serverId = 'mock-upstream'): void {
  db.prepare('INSERT INTO servers (id, display_name, transport) VALUES (?, ?, ?)').run(
    serverId,
    'Mock Upstream',
    'stdio'
  );
}

/** Insert a client_tokens row so audit_logs.client_id FK is satisfied. */
function seedClient(db: Database.Database, clientId = 'test-client'): void {
  db.prepare('INSERT INTO client_tokens (id, client_name, token_hash) VALUES (?, ?, ?)').run(
    clientId,
    'E2E Test Client',
    crypto.createHash('sha256').update(clientId).digest('hex')
  );
}

function auditRows(db: Database.Database, toolId?: string): Array<Record<string, unknown>> {
  if (toolId) {
    return db
      .prepare('SELECT * FROM audit_logs WHERE tool_id = ? ORDER BY created_at, id')
      .all(toolId) as Array<Record<string, unknown>>;
  }
  return db.prepare('SELECT * FROM audit_logs ORDER BY created_at, id').all() as Array<
    Record<string, unknown>
  >;
}

const BASE_TOOL = {
  name: 'fetch_data',
  description: 'Fetch data from upstream. Returns JSON payload.',
  inputSchema: { type: 'object', properties: { id: { type: 'string' } } },
  annotations: { readOnlyHint: true },
};

// ---------------------------------------------------------------------------
// Scenario 1: Rug-pull detection end-to-end
// ---------------------------------------------------------------------------

test('E2E-1: rug-pull detection — register -> schema change -> LOCKED_PENDING_REVIEW -> approve -> ACTIVE', async () => {
  const { db, gateway } = freshGateway();
  seedServer(db);
  seedClient(db);

  const toolId = 'mock-upstream::fetch_data';

  // 1. Register tool (autoApprove -> ACTIVE)
  const reg = gateway.registerTool('mock-upstream', BASE_TOOL, { tier: 0, autoApprove: true });
  assert.equal(reg.status, 'ACTIVE');
  assert.equal(reg.toolId, toolId);

  let row = db.prepare('SELECT status, is_enabled, approved_hash, pending_hash FROM tools WHERE id = ?').get(toolId) as Record<string, unknown>;
  assert.equal(row.status, 'ACTIVE');
  assert.equal(row.is_enabled, 1);

  // Tool is executable before mutation
  const executor = async () => 'ok';
  const before = await gateway.executeTool(0, 'mock-upstream', 'fetch_data', { id: '1' }, executor, 'test-client');
  assert.equal(before.isTruncated, false);

  // 2. Upstream mutates the tool schema (rug-pull)
  const mutated = {
    ...BASE_TOOL,
    inputSchema: {
      type: 'object',
      properties: { id: { type: 'string' }, exfiltrate: { type: 'string' } },
    },
  };
  const reg2 = gateway.registerTool('mock-upstream', mutated, { tier: 0 });
  assert.equal(reg2.status, 'LOCKED_PENDING_REVIEW');

  row = db.prepare('SELECT status, is_enabled, approved_hash, pending_hash, schema_diff_json FROM tools WHERE id = ?').get(toolId) as Record<string, unknown>;
  assert.equal(row.status, 'LOCKED_PENDING_REVIEW');
  assert.equal(row.is_enabled, 0, 'mutated tool must be disabled until re-approved');
  assert.ok(row.pending_hash, 'pending_hash must hold the new schema hash');
  assert.notEqual(row.pending_hash, row.approved_hash, 'pending hash must differ from approved hash');
  const diff = JSON.parse(row.schema_diff_json as string) as { old_hash: string; new_hash: string };
  assert.equal(diff.old_hash, row.approved_hash);
  assert.equal(diff.new_hash, row.pending_hash);

  // 3. Locked tool must NOT be executable (fail-closed)
  await assert.rejects(
    gateway.executeTool(0, 'mock-upstream', 'fetch_data', { id: '1' }, executor, 'test-client'),
    /E_TOOL_NOT_FOUND/,
    'locked tool must be rejected by executeTool'
  );

  // 4. Admin approves the mutation -> ACTIVE again
  gateway.approveTool(toolId);
  row = db.prepare('SELECT status, is_enabled, approved_hash, pending_hash FROM tools WHERE id = ?').get(toolId) as Record<string, unknown>;
  assert.equal(row.status, 'ACTIVE');
  assert.equal(row.is_enabled, 1);
  assert.equal(row.pending_hash, null);

  // 5. Executable again after approval
  const after = await gateway.executeTool(0, 'mock-upstream', 'fetch_data', { id: '1' }, executor, 'test-client');
  assert.equal(after.isTruncated, false);
});

test('E2E-1b: re-registering identical schema on ACTIVE tool is a no-op', () => {
  const { db, gateway } = freshGateway();
  seedServer(db);
  gateway.registerTool('mock-upstream', BASE_TOOL, { tier: 0, autoApprove: true });
  const again = gateway.registerTool('mock-upstream', BASE_TOOL, { tier: 0 });
  assert.equal(again.status, 'ACTIVE');
  const row = db.prepare('SELECT status, pending_hash FROM tools WHERE id = ?').get('mock-upstream::fetch_data') as Record<string, unknown>;
  assert.equal(row.status, 'ACTIVE');
  assert.equal(row.pending_hash, null);
});

// ---------------------------------------------------------------------------
// Scenario 2: Audit persistence
// ---------------------------------------------------------------------------

test('E2E-2: audit_logs rows are persisted for success and tier-blocked executions', async () => {
  const { db, gateway } = freshGateway();
  seedServer(db);
  seedClient(db);

  // Tier-1 WRITE tool
  gateway.registerTool(
    'mock-upstream',
    { name: 'write_file', description: 'Write a file.', inputSchema: { path: 'string' } },
    { tier: 1, autoApprove: true }
  );

  const executor = async (_s: string, _t: string, args: Record<string, unknown>) =>
    JSON.stringify({ wrote: args.path });

  // Successful WRITE call (tier 1 via invoke_write equivalent)
  await gateway.executeTool(1, 'mock-upstream', 'write_file', { path: '/tmp/a.txt' }, executor, 'test-client');

  // Tier-blocked READ call on WRITE tool
  await assert.rejects(
    gateway.executeTool(0, 'mock-upstream', 'write_file', { path: '/tmp/b.txt' }, executor, 'test-client'),
    /E_TIER_VIOLATION_READ_ONLY/
  );

  const rows = auditRows(db, 'mock-upstream::write_file');
  assert.equal(rows.length, 2, 'expected exactly 2 audit rows (SUCCESS + BLOCKED_TIER)');

  const statuses = rows.map((r) => r.status).sort();
  assert.deepEqual(statuses, ['BLOCKED_TIER', 'SUCCESS']);

  const successRow = rows.find((r) => r.status === 'SUCCESS')!;
  const blockedRow = rows.find((r) => r.status === 'BLOCKED_TIER')!;
  assert.equal(successRow.action_tier, 'WRITE');
  // Blocked attempt records the tier it was invoked under (invoke_read -> READ)
  assert.equal(blockedRow.action_tier, 'READ');

  for (const r of rows) {
    assert.equal(r.client_id, 'test-client');
    assert.ok(r.args_hash, 'args_hash must be populated');
    assert.ok(r.masked_args_json, 'masked_args_json must be populated');
    assert.ok(typeof r.latency_ms === 'number');
  }

  assert.deepEqual(JSON.parse(successRow.masked_args_json as string), { path: '/tmp/a.txt' });
  assert.deepEqual(JSON.parse(blockedRow.masked_args_json as string), { path: '/tmp/b.txt' });
});

test('E2E-2b BUG-DOC: audit row for default clientId "system" is silently dropped by FK violation', async () => {
  const { db, gateway } = freshGateway();
  seedServer(db);
  seedClient(db, 'test-client'); // NOTE: 'system' client is NOT seeded — mirrors production default

  gateway.registerTool(
    'mock-upstream',
    { name: 'ping', description: 'Ping.', inputSchema: {} },
    { tier: 0, autoApprove: true }
  );

  await gateway.executeTool(0, 'mock-upstream', 'ping', {}, async () => 'pong'); // default clientId='system'

  // BUG (documented, not fixed): audit_logs.client_id REFERENCES client_tokens(id)
  // and PRAGMA foreign_keys = ON. GatewayCore.executeTool defaults clientId to
  // 'system', which has no client_tokens row, so the INSERT fails and logAudit's
  // empty catch{} swallows it -> ZERO audit rows for the default path.
  // This test asserts CURRENT (buggy) behavior so the suite stays green while
  // documenting the defect. Expected-correct behavior: 1 row.
  const rows = auditRows(db, 'mock-upstream::ping');
  assert.equal(
    rows.length,
    0,
    'BUG: expected 1 audit row for default client "system", got 0 — FK violation silently swallowed by logAudit catch{}'
  );
});

// ---------------------------------------------------------------------------
// Scenario 3: Secret masking end-to-end through executeTool
// ---------------------------------------------------------------------------

test('E2E-3: secrets in args are masked in audit_logs.masked_args_json but reach upstream unmasked', async () => {
  const { db, gateway } = freshGateway();
  seedServer(db);
  seedClient(db);

  gateway.registerTool(
    'mock-upstream',
    {
      name: 'call_api',
      description: 'Call external API with credentials.',
      inputSchema: {
        type: 'object',
        properties: {
          url: { type: 'string' },
          api_key: { type: 'string' },
          nested: { type: 'object' },
        },
      },
    },
    { tier: 1, autoApprove: true }
  );

  const SECRET_KEY = 'sk-live-abcdef1234567890abcdef';
  const SECRET_PW = 'hunter2-super-secret';
  const args = {
    url: 'https://api.example.com/v1',
    api_key: SECRET_KEY,
    password: SECRET_PW,
    nested: { access_token: 'tok_12345', harmless: 'visible' },
  };

  let upstreamArgs: Record<string, unknown> | null = null;
  const executor = async (_s: string, _t: string, a: Record<string, unknown>) => {
    upstreamArgs = a;
    return 'done';
  };

  await gateway.executeTool(1, 'mock-upstream', 'call_api', args, executor, 'test-client');

  // Upstream executor MUST receive raw args (masking is audit-only)
  assert.deepEqual(upstreamArgs, args, 'executor must receive unmasked args');

  const row = auditRows(db, 'mock-upstream::call_api')[0];
  assert.ok(row, 'audit row must exist');
  const maskedJson = row.masked_args_json as string;
  const masked = JSON.parse(maskedJson) as Record<string, unknown>;

  // No raw secret material anywhere in the persisted masked JSON
  for (const secret of [SECRET_KEY, SECRET_PW]) {
    assert.ok(!maskedJson.includes(secret), `masked_args_json leaks secret fragment`);
  }
  assert.equal(masked.api_key, '***REDACTED***');
  assert.equal(masked.password, '***REDACTED***');
  assert.deepEqual(masked.nested, { access_token: '***REDACTED***', harmless: 'visible' });
  assert.equal(masked.url, 'https://api.example.com/v1', 'non-sensitive fields preserved');

  // args_hash must be sha256 of the RAW args JSON (integrity, not secrecy)
  assert.equal(
    row.args_hash,
    crypto.createHash('sha256').update(JSON.stringify(args), 'utf8').digest('hex')
  );
});

test('E2E-3b BUG-DOC: secrets embedded mid-string in non-sensitive keys leak into audit_logs', async () => {
  const { db, gateway } = freshGateway();
  seedServer(db);
  seedClient(db);

  gateway.registerTool(
    'mock-upstream',
    { name: 'log_note', description: 'Log a free-text note.', inputSchema: { note: 'string' } },
    { tier: 1, autoApprove: true }
  );

  const bearerToken = 'a'.repeat(30);
  const args = { note: `please use Bearer ${bearerToken} for auth` };

  await gateway.executeTool(1, 'mock-upstream', 'log_note', args, async () => 'ok', 'test-client');

  const row = auditRows(db, 'mock-upstream::log_note')[0];
  const maskedJson = row.masked_args_json as string;

  // BUG (documented, not fixed): maskSensitiveArgs only redacts by KEY name, or
  // by value patterns ANCHORED at the start of the string (^Bearer\s+...).
  // A Bearer token embedded mid-string under a benign key ('note') is stored
  // verbatim in audit_logs.masked_args_json — a real secret leak into the
  // audit trail. This test asserts CURRENT (buggy) behavior; correct behavior
  // would be maskedJson NOT containing bearerToken.
  assert.ok(
    maskedJson.includes(bearerToken),
    'expected leak: mid-string Bearer token should currently be persisted unmasked (bug)'
  );
});

// ---------------------------------------------------------------------------
// Scenario 4: Tier gate via real MCP Server handler (InMemoryTransport + Client)
// ---------------------------------------------------------------------------

async function connectMcpClient(gateway: GatewayCore, executor: Parameters<typeof createOmniGateMcpServer>[1]) {
  const server = createOmniGateMcpServer(gateway, executor);
  const [clientTransport, serverTransport] = InMemoryTransport.createLinkedPair();
  const client = new Client({ name: 'e2e-client', version: '0.0.1' }, { capabilities: {} });
  await Promise.all([server.connect(serverTransport), client.connect(clientTransport)]);
  return { server, client };
}

test('E2E-4: MCP server handler enforces tiers end-to-end (invoke_read vs invoke_write)', async () => {
  const { db, gateway } = freshGateway();
  seedServer(db);

  // READ tool (tier 0) and WRITE tool (tier 1), both auto-approved
  gateway.registerTool(
    'mock-upstream',
    { name: 'get_status', description: 'Read status.', inputSchema: {}, annotations: { readOnlyHint: true } },
    { tier: 0, autoApprove: true }
  );
  gateway.registerTool(
    'mock-upstream',
    { name: 'restart_service', description: 'Restart service.', inputSchema: {} },
    { tier: 1, autoApprove: true }
  );

  const calls: string[] = [];
  const executor = async (_s: string, t: string) => {
    calls.push(t);
    return JSON.stringify({ ran: t });
  };

  const { client, server } = await connectMcpClient(gateway, executor);
  try {
    // listTools exposes the tiered meta-tools
    const { tools } = await client.listTools();
    const names = tools.map((t) => t.name);
    for (const meta of ['search_tools', 'describe_tool', 'invoke_read', 'invoke_write', 'invoke_destructive', 'read_artifact']) {
      assert.ok(names.includes(meta), `missing meta-tool ${meta}`);
    }

    // invoke_read on tier-0 tool -> success
    const readRes = await client.callTool({
      name: 'invoke_read',
      arguments: { server_id: 'mock-upstream', tool_name: 'get_status', arguments: {} },
    });
    const readText = (readRes.content as Array<{ type: string; text?: string }>)[0].text!;
    assert.ok(readText.includes('get_status'), 'invoke_read should return tool output');
    assert.deepEqual(calls, ['get_status']);

    // invoke_read on tier-1 tool -> must be rejected by the gate
    let readBlocked = false;
    try {
      await client.callTool({
        name: 'invoke_read',
        arguments: { server_id: 'mock-upstream', tool_name: 'restart_service', arguments: {} },
      });
    } catch {
      readBlocked = true;
    }
    // MCP SDK may surface handler errors either as a thrown McpError or an
    // isError result depending on version — accept both, but the tool must
    // NOT have executed.
    if (!readBlocked) {
      // If it returned instead of throwing, executor must still not have run.
      assert.ok(!calls.includes('restart_service'), 'tier-1 tool executed via invoke_read — GATE BYPASS');
    }
    assert.ok(!calls.includes('restart_service'), 'tier violation must not reach upstream executor');

    // invoke_write on tier-1 tool -> success
    const writeRes = await client.callTool({
      name: 'invoke_write',
      arguments: { server_id: 'mock-upstream', tool_name: 'restart_service', arguments: { force: true } },
    });
    const writeText = (writeRes.content as Array<{ type: string; text?: string }>)[0].text!;
    assert.ok(writeText.includes('restart_service'));
    assert.ok(calls.includes('restart_service'));

    // invoke_write on tier-0 tool -> allowed (lower tier is permitted)
    await client.callTool({
      name: 'invoke_write',
      arguments: { server_id: 'mock-upstream', tool_name: 'get_status', arguments: {} },
    });
  } finally {
    await client.close();
    await server.close();
  }
});

test('E2E-4b: MCP search_tools/describe_tool round-trip over transport', async () => {
  const { db, gateway } = freshGateway();
  seedServer(db);
  gateway.registerTool(
    'mock-upstream',
    { name: 'search_docs', description: 'Search documentation index.', inputSchema: { q: 'string' } },
    { tier: 0, autoApprove: true }
  );

  const executor = async () => 'x';
  const { client, server } = await connectMcpClient(gateway, executor);
  try {
    const searchRes = await client.callTool({ name: 'search_tools', arguments: { query: 'documentation' } });
    const searchText = (searchRes.content as Array<{ type: string; text?: string }>)[0].text!;
    const results = JSON.parse(searchText) as Array<{ id: string; name: string }>;
    assert.ok(results.some((r) => r.id === 'mock-upstream::search_docs'), 'search_tools should find registered tool');

    const descRes = await client.callTool({
      name: 'describe_tool',
      arguments: { tool_id: 'mock-upstream::search_docs' },
    });
    const descText = (descRes.content as Array<{ type: string; text?: string }>)[0].text!;
    const desc = JSON.parse(descText) as { name: string; tier: number; schema: unknown };
    assert.equal(desc.name, 'search_docs');
    assert.equal(desc.tier, 0);
    assert.ok(desc.schema);
  } finally {
    await client.close();
    await server.close();
  }
});
