import test from 'node:test';
import assert from 'node:assert/strict';
import { initDatabase } from '../src/db/schema.js';
import { GatewayCore } from '../src/core/gateway.js';

function makeGateway() {
  const db = initDatabase({ inMemory: true });
  const gateway = new GatewayCore(db);
  db.prepare('INSERT INTO servers (id, display_name, transport) VALUES (?, ?, ?)').run('srv-a', 'A', 'stdio');
  db.prepare('INSERT INTO servers (id, display_name, transport) VALUES (?, ?, ?)').run('srv-b', 'B', 'stdio');
  gateway.registerTool(
    'srv-a',
    { name: 'read_thing', description: 'Read.', inputSchema: {} },
    { tier: 0, autoApprove: true }
  );
  gateway.registerTool(
    'srv-a',
    { name: 'write_thing', description: 'Write.', inputSchema: {} },
    { tier: 1, autoApprove: true }
  );
  gateway.registerTool(
    'srv-b',
    { name: 'read_other', description: 'Read other.', inputSchema: {} },
    { tier: 0, autoApprove: true }
  );
  return { db, gateway };
}

function addClient(db: ReturnType<typeof initDatabase>, id: string): void {
  db.prepare(
    "INSERT INTO client_tokens (id, client_name, token_hash, permissions) VALUES (?, ?, ?, 'AGENT')"
  ).run(id, id, `hash-${id}`);
}

test('Client grants: upsert/list/remove roundtrip', () => {
  const { db, gateway } = makeGateway();
  gateway.upsertClientGrant('c1', 'srv-a', 1);
  gateway.upsertClientGrant('c1', '*', 0);
  // upsert same pattern updates max_tier
  gateway.upsertClientGrant('c1', 'srv-a', 2);

  const grants = gateway.listClientGrants('c1');
  assert.equal(grants.length, 2);
  const srvA = grants.find((g) => g.server_pattern === 'srv-a');
  assert.equal(srvA?.max_tier, 2);

  assert.equal(gateway.removeClientGrant('c1', 'srv-a'), true);
  assert.equal(gateway.removeClientGrant('c1', 'srv-a'), false);
  assert.equal(gateway.listClientGrants('c1').length, 1);
  db.close();
});

test('Client grants: checkClientGrant matches exact, wildcard, and prefix', () => {
  const { db, gateway } = makeGateway();
  gateway.upsertClientGrant('c1', 'srv-a', 1);      // exact
  gateway.upsertClientGrant('c1', 'other-*', 2);    // prefix
  gateway.upsertClientGrant('c2', '*', 0);         // wildcard

  assert.equal(gateway.checkClientGrant('c1', 'srv-a'), 1);
  assert.equal(gateway.checkClientGrant('c1', 'other-1'), 2);
  assert.equal(gateway.checkClientGrant('c1', 'srv-b'), null, 'no matching grant -> null');
  assert.equal(gateway.checkClientGrant('c2', 'anything'), 0);
  assert.equal(gateway.checkClientGrant('c2', 'srv-a'), 0);
  db.close();
});

test('Client grants: highest matching grant wins', () => {
  const { db, gateway } = makeGateway();
  gateway.upsertClientGrant('c1', '*', 0);
  gateway.upsertClientGrant('c1', 'srv-a', 2);
  assert.equal(gateway.checkClientGrant('c1', 'srv-a'), 2);
  assert.equal(gateway.checkClientGrant('c1', 'srv-b'), 0);
  db.close();
});

test('Client grants: most-specific pattern wins (exact > prefix > wildcard)', () => {
  const { db, gateway } = makeGateway();
  // Carve-out restriktif: wildcard longgar, server-ops diketatkan read-only.
  gateway.upsertClientGrant('c1', '*', 1);
  gateway.upsertClientGrant('c1', 'srv-a', 0);
  assert.equal(gateway.checkClientGrant('c1', 'srv-a'), 0, 'exact match beats wildcard');
  assert.equal(gateway.checkClientGrant('c1', 'srv-b'), 1, 'wildcard still applies elsewhere');

  // Prefix lebih spesifik dari wildcard.
  gateway.upsertClientGrant('c2', '*', 0);
  gateway.upsertClientGrant('c2', 'srv-*', 2);
  assert.equal(gateway.checkClientGrant('c2', 'srv-a'), 2);
  assert.equal(gateway.checkClientGrant('c2', 'other-x'), 0);

  // Exact mengalahkan prefix.
  gateway.upsertClientGrant('c3', 'srv-*', 2);
  gateway.upsertClientGrant('c3', 'srv-a', 1);
  assert.equal(gateway.checkClientGrant('c3', 'srv-a'), 1);
  assert.equal(gateway.checkClientGrant('c3', 'srv-b'), 2);
  db.close();
});

test('Client grants: invalid max_tier rejected fail-closed', () => {
  const { db, gateway } = makeGateway();
  assert.throws(() => gateway.upsertClientGrant('c1', 'srv-a', 7 as never), /E_SECURITY_UNDEFINED_TIER/);
  assert.throws(() => gateway.upsertClientGrant('c1', 'srv-a', NaN as never), /E_SECURITY_UNDEFINED_TIER/);
  db.close();
});

test('Client grants: enforcement denies tool above max_tier, audits DENIED_PERMISSION', async () => {
  const { db, gateway } = makeGateway();
  addClient(db, 'c1');
  gateway.upsertClientGrant('c1', 'srv-a', 0); // read-only on srv-a

  const executor = async () => 'ran';

  // Tier 1 tool exceeds grant max_tier 0 -> denied
  await assert.rejects(
    () => gateway.executeTool(1, 'srv-a', 'write_thing', {}, executor, 'c1'),
    /E_GRANT_DENIED/
  );

  // Tier 0 tool within grant -> executes
  const res = await gateway.executeTool(0, 'srv-a', 'read_thing', {}, executor, 'c1');
  assert.equal(res.content, 'ran');

  // srv-b has no matching grant -> denied even for Tier 0
  await assert.rejects(
    () => gateway.executeTool(0, 'srv-b', 'read_other', {}, executor, 'c1'),
    /E_GRANT_DENIED/
  );

  const denied = db
    .prepare("SELECT status FROM audit_logs WHERE client_id = 'c1' AND status = 'DENIED_PERMISSION'")
    .all() as Array<{ status: string }>;
  assert.ok(denied.length >= 2, 'denials must be audited as DENIED_PERMISSION');
  db.close();
});

test('Client grants: client without any grant rows is unaffected (non-strict mode)', async () => {
  const { db, gateway } = makeGateway();
  addClient(db, 'c-free');
  // c-free punya nol baris client_grants -> enforcement tidak aktif untuknya
  const res = await gateway.executeTool(1, 'srv-a', 'write_thing', {}, async () => 'ok', 'c-free');
  assert.equal(res.content, 'ok');
  db.close();
});

test('Client grants: OMNIGATE_ENFORCE_CLIENT_GRANTS=strict denies clients with no grants', async () => {
  const { db, gateway } = makeGateway();
  addClient(db, 'c-strict');
  const prev = process.env.OMNIGATE_ENFORCE_CLIENT_GRANTS;
  process.env.OMNIGATE_ENFORCE_CLIENT_GRANTS = 'true';
  try {
    await assert.rejects(
      () => gateway.executeTool(0, 'srv-a', 'read_thing', {}, async () => 'x', 'c-strict'),
      /E_GRANT_DENIED/,
      'strict env mode must deny clients with no matching grant'
    );
    // Dengan wildcard grant -> lolos
    gateway.upsertClientGrant('c-strict', '*', 0);
    const res = await gateway.executeTool(0, 'srv-a', 'read_thing', {}, async () => 'ok', 'c-strict');
    assert.equal(res.content, 'ok');
  } finally {
    if (prev === undefined) delete process.env.OMNIGATE_ENFORCE_CLIENT_GRANTS;
    else process.env.OMNIGATE_ENFORCE_CLIENT_GRANTS = prev;
  }
  db.close();
});

test('Client grants: system client is always exempt', async () => {
  const { db, gateway } = makeGateway();
  // Bahkan dengan env strict, 'system' (stdio lokal) tidak pernah dibatasi.
  gateway.upsertClientGrant('system', 'srv-a', 0);
  const prev = process.env.OMNIGATE_ENFORCE_CLIENT_GRANTS;
  process.env.OMNIGATE_ENFORCE_CLIENT_GRANTS = 'true';
  try {
    const res = await gateway.executeTool(1, 'srv-a', 'write_thing', {}, async () => 'sys-ok', 'system');
    assert.equal(res.content, 'sys-ok');
    // Default clientId ('system') juga exempt
    const res2 = await gateway.executeTool(0, 'srv-b', 'read_other', {}, async () => 'sys-ok2');
    assert.equal(res2.content, 'sys-ok2');
  } finally {
    if (prev === undefined) delete process.env.OMNIGATE_ENFORCE_CLIENT_GRANTS;
    else process.env.OMNIGATE_ENFORCE_CLIENT_GRANTS = prev;
  }
  db.close();
});
