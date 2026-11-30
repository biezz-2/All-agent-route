import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import os from 'node:os';
import Database from 'better-sqlite3';
import {
  initDatabase,
  runMigrations,
  SCHEMA_VERSION,
  SYSTEM_CLIENT_ID,
} from '../src/db/schema.js';

function tmpDbPath(name: string): string {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'omnigate-schema-'));
  return path.join(dir, name);
}

test('Schema: user_version is stamped and busy_timeout is set', () => {
  const db = initDatabase({ inMemory: true });
  assert.equal(db.pragma('user_version', { simple: true }), SCHEMA_VERSION);
  assert.equal(db.pragma('busy_timeout', { simple: true }), 5000);
  db.close();
});

test('Schema: system client is seeded so audit INSERT with client_id=system succeeds', () => {
  const db = initDatabase({ inMemory: true });
  const row = db
    .prepare('SELECT id, client_name FROM client_tokens WHERE id = ?')
    .get(SYSTEM_CLIENT_ID) as { id: string; client_name: string } | undefined;
  assert.ok(row, 'system client_tokens row must exist');
  assert.equal(row.id, 'system');

  // The exact INSERT shape GatewayCore.logAudit performs must not fail on FK.
  db.prepare(`
    INSERT INTO audit_logs (
      id, client_id, tool_id, action_tier, args_hash,
      masked_args_json, status, latency_ms, output_chars, artifact_id
    ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
  `).run('a1', 'system', 'srv::tool', 'READ', 'hash', '{}', 'SUCCESS', 1.5, 10, null);

  const count = db.prepare('SELECT COUNT(*) AS c FROM audit_logs').get() as { c: number };
  assert.equal(count.c, 1);
  db.close();
});

test('Schema: audit_logs.client_id FK still rejects unknown clients', () => {
  const db = initDatabase({ inMemory: true });
  assert.throws(
    () =>
      db.prepare(`
        INSERT INTO audit_logs (id, client_id, action_tier, args_hash, status, latency_ms)
        VALUES ('a2', 'nonexistent-client', 'READ', 'h', 'SUCCESS', 1)
      `).run(),
    /FOREIGN KEY/,
    'unknown client_id must still violate FK'
  );
  db.close();
});

test('Schema: audit_logs.artifact_id uses ON DELETE SET NULL', () => {
  const db = initDatabase({ inMemory: true });
  db.prepare('INSERT INTO servers (id, display_name, transport) VALUES (?, ?, ?)').run('s1', 'S', 'stdio');
  db.prepare(`
    INSERT INTO tools (id, server_id, name, description_full, description_compact, schema_json, approved_hash)
    VALUES ('s1::t', 's1', 't', 'd', 'd', '{}', 'h')
  `).run();
  db.prepare(`
    INSERT INTO artifacts (id, tool_id, content_path, byte_size, char_size, mime_type, expires_at)
    VALUES ('art-1', 's1::t', '/tmp/x', 1, 1, 'text/plain', '2999-01-01')
  `).run();
  db.prepare(`
    INSERT INTO audit_logs (id, client_id, tool_id, action_tier, args_hash, status, latency_ms, artifact_id)
    VALUES ('a3', 'system', 's1::t', 'READ', 'h', 'TRUNCATED', 2, 'art-1')
  `).run();

  db.prepare('DELETE FROM artifacts WHERE id = ?').run('art-1');
  const row = db.prepare('SELECT artifact_id FROM audit_logs WHERE id = ?').get('a3') as {
    artifact_id: string | null;
  };
  assert.equal(row.artifact_id, null, 'artifact deletion must SET NULL, not fail or cascade');
  db.close();
});

test('Schema: client_tokens.token_hash is UNIQUE', () => {
  const db = initDatabase({ inMemory: true });
  const idx = db
    .prepare("SELECT name, sql FROM sqlite_master WHERE type='index' AND name='idx_client_tokens_token_hash'")
    .get() as { sql: string } | undefined;
  assert.ok(idx, 'unique index on token_hash must exist');
  assert.match(idx.sql, /UNIQUE/i);

  db.prepare(
    "INSERT INTO client_tokens (id, client_name, token_hash) VALUES ('c1', 'A', 'dup-hash')"
  ).run();
  assert.throws(
    () =>
      db.prepare(
        "INSERT INTO client_tokens (id, client_name, token_hash) VALUES ('c2', 'B', 'dup-hash')"
      ).run(),
    /UNIQUE/,
    'duplicate token_hash must be rejected'
  );
  db.close();
});

test('Schema: CHECK constraints reject invalid tier/status, allow NULL tier', () => {
  const db = initDatabase({ inMemory: true });
  db.prepare('INSERT INTO servers (id, display_name, transport) VALUES (?, ?, ?)').run('s1', 'S', 'stdio');

  // Valid statuses pass
  db.prepare(`
    INSERT INTO tools (id, server_id, name, description_full, description_compact, schema_json, approved_hash, tier, status)
    VALUES ('ok', 's1', 'n', 'd', 'd', '{}', 'h', 1, 'ACTIVE')
  `).run();

  // NULL tier allowed (fail-closed handled at runtime by gateway)
  db.prepare(`
    INSERT INTO tools (id, server_id, name, description_full, description_compact, schema_json, approved_hash, tier, status)
    VALUES ('nulltier', 's1', 'n', 'd', 'd', '{}', 'h', NULL, 'ACTIVE')
  `).run();

  // Out-of-range tier rejected
  assert.throws(
    () =>
      db.prepare(`
        INSERT INTO tools (id, server_id, name, description_full, description_compact, schema_json, approved_hash, tier, status)
        VALUES ('bad-tier', 's1', 'n', 'd', 'd', '{}', 'h', 7, 'ACTIVE')
      `).run(),
    /CHECK/
  );

  // Invalid tool status rejected
  assert.throws(
    () =>
      db.prepare(`
        INSERT INTO tools (id, server_id, name, description_full, description_compact, schema_json, approved_hash, status)
        VALUES ('bad-status', 's1', 'n', 'd', 'd', '{}', 'h', 'BOGUS')
      `).run(),
    /CHECK|status/i
  );

  // Invalid audit action_tier / status rejected
  assert.throws(
    () =>
      db.prepare(`
        INSERT INTO audit_logs (id, client_id, action_tier, args_hash, status, latency_ms)
        VALUES ('bad-at', 'system', 'NUKE', 'h', 'SUCCESS', 1)
      `).run(),
    /CHECK/
  );
  assert.throws(
    () =>
      db.prepare(`
        INSERT INTO audit_logs (id, client_id, action_tier, args_hash, status, latency_ms)
        VALUES ('bad-st', 'system', 'READ', 'h', 'MAYBE', 1)
      `).run(),
    /CHECK/
  );
  db.close();
});

test('Schema: index idx_audit_client_tool exists on audit_logs(client_id, tool_id)', () => {
  const db = initDatabase({ inMemory: true });
  const idx = db
    .prepare(
      "SELECT name FROM sqlite_master WHERE type='index' AND name='idx_audit_client_tool'"
    )
    .get() as { name: string } | undefined;
  assert.ok(idx, 'idx_audit_client_tool must exist');
  const plan = db
    .prepare("EXPLAIN QUERY PLAN SELECT * FROM audit_logs WHERE client_id = 'system' AND tool_id = 'x'")
    .all() as { detail: string }[];
  assert.ok(
    plan.some((p) => /idx_audit_client_tool/.test(p.detail)),
    `expected index usage, got: ${JSON.stringify(plan)}`
  );
  db.close();
});

test('Schema: initDatabase is idempotent across reopen on same file', () => {
  const p = tmpDbPath('reopen.db');
  const db1 = initDatabase({ dbPath: p });
  db1.prepare(
    "INSERT INTO client_tokens (id, client_name, token_hash) VALUES ('keep', 'K', 'h1')"
  ).run();
  db1.close();

  const db2 = initDatabase({ dbPath: p });
  assert.equal(db2.pragma('user_version', { simple: true }), SCHEMA_VERSION);
  const row = db2.prepare('SELECT id FROM client_tokens WHERE id = ?').get('keep') as
    | { id: string }
    | undefined;
  assert.equal(row?.id, 'keep', 'data must persist across reopen');
  db2.close();
  fs.rmSync(path.dirname(p), { recursive: true, force: true });
});

test('Migration: legacy v2.1 database is upgraded (system seed, SET NULL FK, unique hash)', () => {
  const p = tmpDbPath('legacy.db');

  // Hand-build a minimal v2.1-shaped database (old FK without ON DELETE SET NULL).
  const legacy = new Database(p);
  legacy.pragma('journal_mode = WAL');
  legacy.pragma('foreign_keys = ON');
  legacy.exec(`
    CREATE TABLE client_tokens (
      id TEXT PRIMARY KEY,
      client_name TEXT NOT NULL,
      token_hash TEXT NOT NULL,
      permissions TEXT DEFAULT 'AGENT',
      created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
      last_used_at DATETIME
    );
    CREATE TABLE artifacts (
      id TEXT PRIMARY KEY,
      tool_id TEXT NOT NULL,
      session_id TEXT,
      content_path TEXT NOT NULL,
      byte_size INTEGER NOT NULL,
      char_size INTEGER NOT NULL,
      mime_type TEXT NOT NULL,
      is_binary INTEGER DEFAULT 0,
      expires_at DATETIME NOT NULL,
      created_at DATETIME DEFAULT CURRENT_TIMESTAMP
    );
    CREATE TABLE servers (
      id TEXT PRIMARY KEY,
      display_name TEXT NOT NULL,
      transport TEXT NOT NULL
    );
    CREATE TABLE tools (
      id TEXT PRIMARY KEY,
      server_id TEXT NOT NULL REFERENCES servers(id) ON DELETE CASCADE,
      name TEXT NOT NULL,
      description_full TEXT NOT NULL,
      description_compact TEXT NOT NULL,
      schema_json TEXT NOT NULL,
      approved_hash TEXT NOT NULL,
      tier INTEGER DEFAULT 1,
      is_enabled INTEGER DEFAULT 0,
      status TEXT DEFAULT 'PENDING_APPROVAL'
    );
    CREATE TABLE audit_logs (
      id TEXT PRIMARY KEY,
      session_id TEXT,
      client_id TEXT REFERENCES client_tokens(id),
      tool_id TEXT,
      action_tier TEXT NOT NULL,
      args_hash TEXT NOT NULL,
      masked_args_json TEXT,
      status TEXT NOT NULL,
      latency_ms REAL NOT NULL,
      output_chars INTEGER,
      artifact_id TEXT REFERENCES artifacts(id),
      created_at DATETIME DEFAULT CURRENT_TIMESTAMP
    );
    PRAGMA user_version = 1;
  `);
  legacy
    .prepare("INSERT INTO client_tokens (id, client_name, token_hash) VALUES ('legacy-c', 'L', 'lh')")
    .run();
  legacy
    .prepare(`INSERT INTO artifacts (id, tool_id, content_path, byte_size, char_size, mime_type, expires_at)
              VALUES ('la1', 't', '/p', 1, 1, 'text/plain', '2999-01-01')`)
    .run();
  legacy
    .prepare(`INSERT INTO audit_logs (id, client_id, tool_id, action_tier, args_hash, status, latency_ms, artifact_id)
              VALUES ('la', 'legacy-c', 't', 'READ', 'h', 'SUCCESS', 1, 'la1')`)
    .run();
  legacy.close();

  // Now open via initDatabase — must run migrations.
  const db = initDatabase({ dbPath: p });
  assert.equal(db.pragma('user_version', { simple: true }), SCHEMA_VERSION);

  // system client seeded
  const sys = db.prepare('SELECT id FROM client_tokens WHERE id = ?').get(SYSTEM_CLIENT_ID);
  assert.ok(sys, 'migration must seed system client');

  // legacy audit row preserved
  const audit = db.prepare('SELECT artifact_id FROM audit_logs WHERE id = ?').get('la') as {
    artifact_id: string | null;
  };
  assert.equal(audit.artifact_id, 'la1');

  // New FK policy: deleting artifact SET NULLs audit.artifact_id
  db.prepare('DELETE FROM artifacts WHERE id = ?').run('la1');
  const after = db.prepare('SELECT artifact_id FROM audit_logs WHERE id = ?').get('la') as {
    artifact_id: string | null;
  };
  assert.equal(after.artifact_id, null);

  // unique token_hash enforced post-migration
  assert.throws(
    () =>
      db.prepare("INSERT INTO client_tokens (id, client_name, token_hash) VALUES ('x', 'X', 'lh')").run(),
    /UNIQUE/,
    'duplicate token_hash must fail after migration'
  );

  // audit insert for system client works on migrated DB
  db.prepare(`INSERT INTO audit_logs (id, client_id, action_tier, args_hash, status, latency_ms)
              VALUES ('new1', 'system', 'WRITE', 'h', 'ERROR', 3)`).run();
  db.close();
  fs.rmSync(path.dirname(p), { recursive: true, force: true });
});

test('Migration: runMigrations is a no-op when user_version is current', () => {
  const db = initDatabase({ inMemory: true });
  const before = db.prepare('SELECT COUNT(*) AS c FROM audit_logs').get() as { c: number };
  runMigrations(db); // must not throw / must not rebuild
  const after = db.prepare('SELECT COUNT(*) AS c FROM audit_logs').get() as { c: number };
  assert.equal(after.c, before.c);
  db.close();
});
