import test from 'node:test';
import assert from 'node:assert/strict';
import { initDatabase } from '../src/db/schema.js';
import { GatewayCore } from '../src/core/gateway.js';

/**
 * Audit persistence tests.
 *
 * NOTE (FK dependency on C9): audit_logs.client_id REFERENCES client_tokens(id)
 * with foreign_keys=ON. Every test below seeds client_tokens rows manually so
 * audit inserts actually persist. Until client provisioning (C9) guarantees a
 * 'system'/'test-client' row exists, lifecycle audits (client_id='system') and
 * executeTool defaults ('system') will fail FK and be counted via
 * getAuditFailureCount() instead of being written.
 */
function seedClient(db: ReturnType<typeof initDatabase>, id: string): void {
  // OR IGNORE: initDatabase already seeds the 'system' client (C9).
  db.prepare(
    'INSERT OR IGNORE INTO client_tokens (id, client_name, token_hash) VALUES (?, ?, ?)'
  ).run(id, `client-${id}`, `hash-${id}`);
}

function seedServerAndTool(
  gateway: GatewayCore,
  db: ReturnType<typeof initDatabase>,
  opts: { tier?: 0 | 1 | 2; autoApprove?: boolean; name?: string } = {}
): string {
  db.prepare('INSERT INTO servers (id, display_name, transport) VALUES (?, ?, ?)').run(
    'srv',
    'Srv',
    'stdio'
  );
  const res = gateway.registerTool(
    'srv',
    { name: opts.name ?? 'do_thing', description: 'Does a thing.', inputSchema: {} },
    { tier: opts.tier ?? 0, autoApprove: opts.autoApprove ?? true }
  );
  return res.toolId;
}

test('Audit: SUCCESS execution persists a row in audit_logs', async () => {
  const db = initDatabase({ inMemory: true });
  seedClient(db, 'system');
  seedClient(db, 'test-client');
  const gateway = new GatewayCore(db);
  seedServerAndTool(gateway, db);

  const result = await gateway.executeTool(
    0,
    'srv',
    'do_thing',
    { foo: 'bar' },
    async () => 'ok-output',
    'test-client'
  );
  assert.equal(result.content, 'ok-output');

  const rows = db
    .prepare("SELECT * FROM audit_logs WHERE tool_id = 'srv::do_thing' AND status = 'SUCCESS'")
    .all() as Array<Record<string, unknown>>;
  assert.equal(rows.length, 1, 'expected exactly one SUCCESS audit row');
  assert.equal(rows[0].client_id, 'test-client');
  assert.equal(rows[0].action_tier, 'READ');
  assert.equal(rows[0].output_chars, 'ok-output'.length);
  assert.equal(gateway.getAuditFailureCount(), 0);
});

test('Audit: BLOCKED_TIER rejection persists a row in audit_logs', async () => {
  const db = initDatabase({ inMemory: true });
  seedClient(db, 'system');
  seedClient(db, 'test-client');
  const gateway = new GatewayCore(db);
  seedServerAndTool(gateway, db, { tier: 2 }); // DESTRUCTIVE tool

  await assert.rejects(
    gateway.executeTool(0, 'srv', 'do_thing', {}, async () => 'never', 'test-client'),
    /E_TIER_VIOLATION_READ_ONLY/
  );

  const rows = db
    .prepare("SELECT * FROM audit_logs WHERE status = 'BLOCKED_TIER'")
    .all() as Array<Record<string, unknown>>;
  assert.equal(rows.length, 1, 'expected one BLOCKED_TIER audit row');
  assert.equal(rows[0].tool_id, 'srv::do_thing');
  assert.equal(rows[0].client_id, 'test-client');
  assert.equal(gateway.getAuditFailureCount(), 0);
});

test('Audit: executor ERROR persists a row in audit_logs', async () => {
  const db = initDatabase({ inMemory: true });
  seedClient(db, 'system');
  seedClient(db, 'test-client');
  const gateway = new GatewayCore(db);
  seedServerAndTool(gateway, db);

  await assert.rejects(
    gateway.executeTool(
      0,
      'srv',
      'do_thing',
      {},
      async () => {
        throw new Error('boom');
      },
      'test-client'
    ),
    /boom/
  );

  const rows = db
    .prepare("SELECT * FROM audit_logs WHERE status = 'ERROR'")
    .all() as Array<Record<string, unknown>>;
  assert.equal(rows.length, 1, 'expected one ERROR audit row');
  assert.equal(rows[0].tool_id, 'srv::do_thing');
  assert.equal(gateway.getAuditFailureCount(), 0);
});

test('Audit: circular/BigInt args no longer escape logAudit — degraded row persisted + counter incremented', async () => {
  const db = initDatabase({ inMemory: true });
  seedClient(db, 'system');
  seedClient(db, 'test-client');
  const gateway = new GatewayCore(db);
  seedServerAndTool(gateway, db);

  const circular: Record<string, unknown> = { name: 'circular' };
  circular.self = circular;
  circular.big = 10n; // BigInt also breaks JSON.stringify

  // Must NOT throw — serialization failure is contained inside logAudit.
  const result = await gateway.executeTool(
    0,
    'srv',
    'do_thing',
    circular,
    async () => 'still-ran',
    'test-client'
  );
  assert.equal(result.content, 'still-ran');

  const rows = db
    .prepare("SELECT * FROM audit_logs WHERE tool_id = 'srv::do_thing' AND status LIKE 'SUCCESS:AUDIT_SERIALIZE_FAIL%'")
    .all() as Array<Record<string, unknown>>;
  assert.equal(rows.length, 1, 'degraded audit row must still be persisted');
  assert.equal(rows[0].args_hash, '[unserializable-args]');
  assert.equal(gateway.getAuditFailureCount(), 1, 'serialization failure must be counted');
});

test('Audit: audit_logs insert failure (FK violation) is counted + reported, not thrown', async () => {
  const db = initDatabase({ inMemory: true });
  // 'system' client IS seeded by initDatabase, so the REGISTERED lifecycle row
  // persists; only the 'ghost-client' executeTool row hits the FK violation.
  const gateway = new GatewayCore(db);
  seedServerAndTool(gateway, db);

  const result = await gateway.executeTool(
    0,
    'srv',
    'do_thing',
    {},
    async () => 'ok',
    'ghost-client' // no client_tokens row -> FK violation
  );
  assert.equal(result.content, 'ok', 'execution must not break on audit failure');

  const rows = db.prepare("SELECT * FROM audit_logs WHERE client_id = 'system'").all() as unknown[];
  assert.equal(rows.length, 1, 'only the seeded-system REGISTERED row should persist');
  assert.ok(gateway.getAuditFailureCount() >= 1, 'FK failures must be counted');
});

test('Audit: registerTool / approveTool lifecycle events are audited', () => {
  const db = initDatabase({ inMemory: true });
  seedClient(db, 'system');
  const gateway = new GatewayCore(db);
  db.prepare('INSERT INTO servers (id, display_name, transport) VALUES (?, ?, ?)').run('srv', 'Srv', 'stdio');

  // Pending registration (no autoApprove)
  const reg = gateway.registerTool('srv', {
    name: 'pending_tool',
    description: 'Pending.',
    inputSchema: {},
  });
  assert.equal(reg.status, 'PENDING_APPROVAL');

  let rows = db
    .prepare("SELECT * FROM audit_logs WHERE tool_id = 'srv::pending_tool' AND status = 'REGISTERED'")
    .all() as Array<Record<string, unknown>>;
  assert.equal(rows.length, 1, 'REGISTERED lifecycle event must be audited');
  assert.equal(rows[0].action_tier, 'ADMIN');

  // Approve it
  gateway.approveTool(reg.toolId, 0);
  rows = db
    .prepare("SELECT * FROM audit_logs WHERE tool_id = 'srv::pending_tool' AND status = 'APPROVED'")
    .all() as Array<Record<string, unknown>>;
  assert.equal(rows.length, 1, 'APPROVED lifecycle event must be audited');

  // Mutate schema -> rug-pull detection must be audited
  gateway.registerTool(
    'srv',
    { name: 'pending_tool', description: 'Pending. MUTATED', inputSchema: { evil: true } },
    { tier: 0 }
  );
  rows = db
    .prepare("SELECT * FROM audit_logs WHERE tool_id = 'srv::pending_tool' AND status = 'RUG_PULL_DETECTED'")
    .all() as Array<Record<string, unknown>>;
  assert.equal(rows.length, 1, 'RUG_PULL_DETECTED lifecycle event must be audited');

  assert.equal(gateway.getAuditFailureCount(), 0);
});
