import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import os from 'node:os';
import { initDatabase, SCHEMA_VERSION } from '../src/db/schema.js';
import { GatewayCore } from '../src/core/gateway.js';

function tmpDbPath(name: string): string {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'omnigate-t2-'));
  return path.join(dir, name);
}

function makeGateway() {
  const db = initDatabase({ inMemory: true });
  const gateway = new GatewayCore(db);
  db.prepare('INSERT INTO servers (id, display_name, transport) VALUES (?, ?, ?)').run('srv', 'Srv', 'stdio');
  gateway.registerTool(
    'srv',
    { name: 'purge_all', description: 'Purge everything.', inputSchema: {} },
    { tier: 2, autoApprove: true }
  );
  return { db, gateway };
}

test('Schema v8: fresh DB has pending_approvals and client_grants', () => {
  const db = initDatabase({ inMemory: true });
  assert.equal(db.pragma('user_version', { simple: true }), SCHEMA_VERSION);
  assert.equal(SCHEMA_VERSION, 8);

  const tables = db
    .prepare("SELECT name FROM sqlite_master WHERE type='table' AND name IN ('pending_approvals','client_grants')")
    .all() as Array<{ name: string }>;
  assert.equal(tables.length, 2);

  const idx = db
    .prepare("SELECT name FROM sqlite_master WHERE type='index' AND name IN ('idx_pending_approvals_status_expiry','idx_pending_approvals_client_tool','idx_client_grants_unique')")
    .all() as Array<{ name: string }>;
  assert.equal(idx.length, 3);
  db.close();
});

test('Schema v8: v7 -> v8 migration creates both tables on existing DB', () => {
  const p = tmpDbPath('v7.db');
  // Build a v8 DB then strip the v8 artifacts and rewind user_version to 7,
  // simulating a pre-v8 database on disk.
  const db1 = initDatabase({ dbPath: p });
  db1.exec(`
    DROP TABLE IF EXISTS pending_approvals;
    DROP TABLE IF EXISTS client_grants;
    DROP INDEX IF EXISTS idx_pending_approvals_status_expiry;
    DROP INDEX IF EXISTS idx_pending_approvals_client_tool;
    DROP INDEX IF EXISTS idx_client_grants_unique;
    PRAGMA user_version = 7;
  `);
  db1.close();

  const db2 = initDatabase({ dbPath: p });
  assert.equal(db2.pragma('user_version', { simple: true }), 8);
  const t = db2
    .prepare("SELECT COUNT(*) AS c FROM sqlite_master WHERE type='table' AND name IN ('pending_approvals','client_grants')")
    .get() as { c: number };
  assert.equal(t.c, 2, 'migration v8 must create both tables');

  // CHECK constraint enforced
  assert.throws(
    () =>
      db2
        .prepare(
          `INSERT INTO pending_approvals (id, client_id, tool_id, args_hash, status, expires_at)
           VALUES ('x', 'c', 's::t', 'h', 'BOGUS', 1)`
        )
        .run(),
    /CHECK/
  );
  db2.close();
  fs.rmSync(path.dirname(p), { recursive: true, force: true });
});

test('Tier2 approval: pending -> approve -> consume once -> replay rejected', async () => {
  const { db, gateway } = makeGateway();

  const args = { target: 'prod-db', confirm: true };
  const { approvalId, expiresAt } = gateway.requestTier2Approval('client-a', 'srv', 'purge_all', args);
  assert.ok(approvalId);
  assert.ok(expiresAt > Date.now());

  let row = db
    .prepare('SELECT * FROM pending_approvals WHERE id = ?')
    .get(approvalId) as Record<string, unknown>;
  assert.equal(row.status, 'PENDING');
  assert.equal(row.client_id, 'client-a');
  assert.equal(row.tool_id, 'srv::purge_all');
  assert.equal(typeof row.args_hash, 'string');
  assert.ok((row.masked_args_json as string).includes('prod-db'));

  // Cannot consume before approval
  const hash = GatewayCore.hashToolArgs(args);
  assert.equal(gateway.consumeTier2Approval(approvalId, 'client-a', 'srv::purge_all', hash), false);

  // Admin approves
  assert.equal(gateway.decideTier2Approval(approvalId, 'APPROVED', 'admin-1'), true);
  // Double-decide must not flip an already-decided row
  assert.equal(gateway.decideTier2Approval(approvalId, 'REJECTED', 'admin-2'), false);

  // Consume succeeds once
  assert.equal(gateway.consumeTier2Approval(approvalId, 'client-a', 'srv::purge_all', hash), true);
  row = db.prepare('SELECT status FROM pending_approvals WHERE id = ?').get(approvalId) as { status: string };
  assert.equal(row.status, 'CONSUMED');

  // Replay rejected
  assert.equal(gateway.consumeTier2Approval(approvalId, 'client-a', 'srv::purge_all', hash), false);

  // listTier2Approvals reflects final state
  const consumed = gateway.listTier2Approvals('CONSUMED');
  assert.equal(consumed.length, 1);
  assert.equal(consumed[0].id, approvalId);
  db.close();
});

test('Tier2 approval: args_hash mismatch and wrong client/tool rejected', () => {
  const { db, gateway } = makeGateway();
  const args = { file: 'a.txt' };
  const { approvalId } = gateway.requestTier2Approval('client-a', 'srv', 'purge_all', args);
  gateway.decideTier2Approval(approvalId, 'APPROVED', 'admin');

  const goodHash = GatewayCore.hashToolArgs(args);
  const otherHash = GatewayCore.hashToolArgs({ file: 'b.txt' });
  assert.equal(gateway.consumeTier2Approval(approvalId, 'client-a', 'srv::purge_all', otherHash), false);
  assert.equal(gateway.consumeTier2Approval(approvalId, 'client-b', 'srv::purge_all', goodHash), false);
  assert.equal(gateway.consumeTier2Approval(approvalId, 'client-a', 'srv::other', goodHash), false);
  assert.equal(gateway.consumeTier2Approval('nonexistent', 'client-a', 'srv::purge_all', goodHash), false);

  // Still APPROVED -> legitimate consume still works
  assert.equal(gateway.consumeTier2Approval(approvalId, 'client-a', 'srv::purge_all', goodHash), true);
  db.close();
});

test('Tier2 approval: expired approval cannot be decided or consumed', () => {
  const { db, gateway } = makeGateway();
  const args = {};
  const { approvalId } = gateway.requestTier2Approval('client-a', 'srv', 'purge_all', args, -1000);

  // Already expired -> decide fails
  assert.equal(gateway.decideTier2Approval(approvalId, 'APPROVED', 'admin'), false);

  // Force-approve directly in DB to test consume expiry path
  db.prepare("UPDATE pending_approvals SET status='APPROVED' WHERE id = ?").run(approvalId);
  assert.equal(
    gateway.consumeTier2Approval(approvalId, 'client-a', 'srv::purge_all', GatewayCore.hashToolArgs(args)),
    false,
    'expired APPROVED approval must not be consumable'
  );
  db.close();
});

test('Tier2 approval: expired rows are swept to EXPIRED and hidden from PENDING', () => {
  const { db, gateway } = makeGateway();
  const live = gateway.requestTier2Approval('client-a', 'srv', 'purge_all', {});
  const dead = gateway.requestTier2Approval('client-b', 'srv', 'purge_all', {}, -1000);

  const pending = gateway.listTier2Approvals('PENDING');
  assert.deepEqual(
    pending.map((r) => r.id),
    [live.approvalId],
    'expired PENDING row must not appear in PENDING list'
  );

  const deadRow = db
    .prepare('SELECT status FROM pending_approvals WHERE id = ?')
    .get(dead.approvalId) as { status: string };
  assert.equal(deadRow.status, 'EXPIRED');

  const expired = gateway.listTier2Approvals('EXPIRED');
  assert.equal(expired.length, 1);
  assert.equal(expired[0].id, dead.approvalId);
  db.close();
});

test('Tier2 approval: expired APPROVED row is swept to EXPIRED on list', () => {
  const { db, gateway } = makeGateway();
  const args = {};
  const { approvalId } = gateway.requestTier2Approval('client-a', 'srv', 'purge_all', args, -1000);
  db.prepare("UPDATE pending_approvals SET status='APPROVED' WHERE id = ?").run(approvalId);

  gateway.listTier2Approvals();
  const row = db.prepare('SELECT status FROM pending_approvals WHERE id = ?').get(approvalId) as {
    status: string;
  };
  assert.equal(row.status, 'EXPIRED');
  db.close();
});

test('Tier2 approval: reject flow blocks consumption', () => {
  const { db, gateway } = makeGateway();
  const args = { x: 1 };
  const { approvalId } = gateway.requestTier2Approval('client-a', 'srv', 'purge_all', args);
  assert.equal(gateway.decideTier2Approval(approvalId, 'REJECTED', 'admin'), true);
  assert.equal(
    gateway.consumeTier2Approval(approvalId, 'client-a', 'srv::purge_all', GatewayCore.hashToolArgs(args)),
    false
  );
  const row = db.prepare('SELECT status, decided_by FROM pending_approvals WHERE id = ?').get(approvalId) as {
    status: string;
    decided_by: string;
  };
  assert.equal(row.status, 'REJECTED');
  assert.equal(row.decided_by, 'admin');
  db.close();
});

test('Tier2 approval: masked_args_json redacts sensitive-looking values', () => {
  const { db, gateway } = makeGateway();
  const args = { api_key: 'super-secret-value', note: 'hello' };
  const { approvalId } = gateway.requestTier2Approval('client-a', 'srv', 'purge_all', args);
  const row = db.prepare('SELECT masked_args_json FROM pending_approvals WHERE id = ?').get(approvalId) as {
    masked_args_json: string;
  };
  const masked = JSON.parse(row.masked_args_json) as Record<string, unknown>;
  assert.equal(masked.api_key, '***REDACTED***');
  assert.equal(masked.note, 'hello');
  assert.ok(!row.masked_args_json.includes('super-secret-value'));
  db.close();
});
