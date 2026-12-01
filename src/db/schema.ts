import Database from 'better-sqlite3';
import path from 'node:path';
import fs from 'node:fs';
import os from 'node:os';

/**
 * OmniGate SQLite schema — v2.2+
 *
 * Changes vs v2.1:
 *  - WAL journal mode + `busy_timeout` pragma for concurrent readers/writers.
 *  - `PRAGMA user_version` driven minimal migration runner (`runMigrations`).
 *  - `client_tokens.token_hash` is UNIQUE (unique index — enforced on both
 *    fresh and pre-existing databases).
 *  - `audit_logs.client_id` FK is satisfied by a seeded `'system'` client row
 *    (see SYSTEM_CLIENT_ID). We chose a seed row over making the column
 *    nullable because `GatewayCore.executeTool` always passes a concrete
 *    clientId (default `'system'`); a NOT NULL-able FK keeps referential
 *    integrity meaningful while guaranteeing INSERT never fails on FK.
 *  - `audit_logs.artifact_id` FK now uses `ON DELETE SET NULL`: artifact rows
 *    are owned by the OutputGovernor lifecycle (expiry/cleanup is C10's
 *    domain), and audit history must survive artifact deletion. Inserting
 *    artifact rows remains the governor's responsibility — this schema only
 *    prepares the FK policy.
 *  - CHECK constraints on `tools.tier`, `tools.status`,
 *    `audit_logs.action_tier`, `audit_logs.status`. `tools.tier` permits NULL
 *    because the gateway treats NULL/malformed tier as fail-closed
 *    (`E_SECURITY_UNDEFINED_TIER`); CHECK only rejects out-of-range values.
 *    Legacy databases that predate CHECK constraints get equivalent
 *    enforcement via BEFORE INSERT triggers (see `LEGACY_CHECK_TRIGGERS`).
 *  - Index `idx_audit_client_tool` on `audit_logs(client_id, tool_id)`.
 *  - v9 (E4): additive `mcp_sessions` table for restart-surviving MCP
 *    Streamable HTTP sessions (non-secret metadata only; bound to client_id).
 */

export const SCHEMA_VERSION = 9;

/** Reserved client_tokens.id used for internal/system-initiated calls. */
export const SYSTEM_CLIENT_ID = 'system';

export interface DatabaseConfig {
  dbPath?: string;
  inMemory?: boolean;
}

export function getOmniGateDir(): string {
  const dir = path.join(os.homedir(), '.omnigate');
  if (!fs.existsSync(dir)) {
    fs.mkdirSync(dir, { recursive: true, mode: 0o700 });
  }
  return dir;
}

export function getArtifactsDir(): string {
  const dir = process.env.OMNIGATE_ARTIFACTS_DIR
    ? path.resolve(process.env.OMNIGATE_ARTIFACTS_DIR)
    : path.join(getOmniGateDir(), 'artifacts');
  if (!fs.existsSync(dir)) {
    fs.mkdirSync(dir, { recursive: true, mode: 0o700 });
  }
  return dir;
}

/** Idempotent seed: guarantees the 'system' client row exists. */
function seedSystemClient(db: Database.Database): void {
  db.prepare(
    `INSERT OR IGNORE INTO client_tokens (id, client_name, token_hash, permissions)
     VALUES (?, ?, ?, 'AGENT')`
  ).run(SYSTEM_CLIENT_ID, 'OmniGate System (internal)', 'system-internal-no-token');
}

/**
 * BEFORE INSERT triggers enforcing the same CHECK rules on legacy databases
 * whose tables were created before CHECK constraints existed (SQLite cannot
 * ADD a CHECK via ALTER TABLE). Harmless on fresh DBs (double enforcement).
 */
const LEGACY_CHECK_TRIGGERS = `
  DROP TRIGGER IF EXISTS trg_tools_tier_check;
  DROP TRIGGER IF EXISTS trg_tools_status_check;
  DROP TRIGGER IF EXISTS trg_audit_action_tier_check;
  DROP TRIGGER IF EXISTS trg_audit_status_check;

  CREATE TRIGGER IF NOT EXISTS trg_tools_tier_check
  BEFORE INSERT ON tools
  WHEN NEW.tier IS NOT NULL AND NEW.tier NOT IN (0, 1, 2)
  BEGIN SELECT RAISE(ABORT, 'CHECK constraint failed: tools.tier must be NULL or in (0,1,2)'); END;

  CREATE TRIGGER IF NOT EXISTS trg_tools_status_check
  BEFORE INSERT ON tools
  WHEN NEW.status IS NOT NULL AND NEW.status NOT IN ('PENDING_APPROVAL', 'ACTIVE', 'LOCKED_PENDING_REVIEW', 'DISABLED', 'REJECTED')
  BEGIN SELECT RAISE(ABORT, 'CHECK constraint failed: tools.status invalid'); END;

  CREATE TRIGGER IF NOT EXISTS trg_audit_action_tier_check
  BEFORE INSERT ON audit_logs
  WHEN NEW.action_tier NOT IN ('READ', 'WRITE', 'DESTRUCTIVE', 'ADMIN')
  BEGIN SELECT RAISE(ABORT, 'CHECK constraint failed: audit_logs.action_tier invalid'); END;

  CREATE TRIGGER IF NOT EXISTS trg_audit_status_check
  BEFORE INSERT ON audit_logs
  WHEN NEW.status NOT IN ('SUCCESS', 'ERROR', 'BLOCKED_TIER', 'TRUNCATED', 'REGISTERED', 'APPROVED', 'RUG_PULL_DETECTED', 'REVIVED', 'DENIED_PERMISSION')
     AND NEW.status NOT LIKE '%:AUDIT_SERIALIZE_FAIL'
  BEGIN SELECT RAISE(ABORT, 'CHECK constraint failed: audit_logs.status invalid'); END;
`;

interface Migration {
  version: number;
  up: (db: Database.Database) => void;
}

// Widened audit enums: lifecycle events (register/approve/rug-pull) are audited
// with action_tier='ADMIN' and statuses REGISTERED/APPROVED/RUG_PULL_DETECTED.
// Degraded serialization rows carry a ':AUDIT_SERIALIZE_FAIL' status suffix.
const AUDIT_ACTION_TIER_CHECK =
  "CHECK (action_tier IN ('READ', 'WRITE', 'DESTRUCTIVE', 'ADMIN'))";
const AUDIT_STATUS_CHECK =
  "CHECK (status IN ('SUCCESS', 'ERROR', 'BLOCKED_TIER', 'TRUNCATED', 'REGISTERED', 'APPROVED', 'RUG_PULL_DETECTED', 'REVIVED', 'DENIED_PERMISSION') " +
  "OR status LIKE '%:AUDIT_SERIALIZE_FAIL')";

/**
 * Rebuild audit_logs (SQLite cannot ALTER CHECK/FK clauses).
 * foreign_keys must be toggled outside a transaction to take effect.
 */
function rebuildAuditLogs(db: Database.Database): void {
  db.pragma('foreign_keys = OFF');
  db.exec(`
    CREATE TABLE IF NOT EXISTS audit_logs_v2 (
      id TEXT PRIMARY KEY,
      session_id TEXT,
      client_id TEXT REFERENCES client_tokens(id),
      tool_id TEXT,
      action_tier TEXT NOT NULL ${AUDIT_ACTION_TIER_CHECK},
      args_hash TEXT NOT NULL,
      masked_args_json TEXT,
      status TEXT NOT NULL ${AUDIT_STATUS_CHECK},
      latency_ms REAL NOT NULL,
      output_chars INTEGER,
      artifact_id TEXT REFERENCES artifacts(id) ON DELETE SET NULL,
      created_at DATETIME DEFAULT CURRENT_TIMESTAMP
    );

    INSERT INTO audit_logs_v2 (
      id, session_id, client_id, tool_id, action_tier, args_hash,
      masked_args_json, status, latency_ms, output_chars, artifact_id,
      created_at
    )
    SELECT
      id, session_id, client_id, tool_id, action_tier, args_hash,
      masked_args_json, status, latency_ms, output_chars, artifact_id,
      created_at
    FROM audit_logs;

    DROP TABLE audit_logs;
    ALTER TABLE audit_logs_v2 RENAME TO audit_logs;
  `);
  db.pragma('foreign_keys = ON');
}

const MIGRATIONS: Migration[] = [
  {
    // v1 -> v2: unique token_hash, seed 'system' client, rebuild audit_logs
    // with ON DELETE SET NULL artifact FK, add audit client/tool index.
    version: 2,
    up: (db) => {
      rebuildAuditLogs(db);

      db.exec(`
        CREATE UNIQUE INDEX IF NOT EXISTS idx_client_tokens_token_hash
          ON client_tokens(token_hash);
        CREATE INDEX IF NOT EXISTS idx_audit_client_tool
          ON audit_logs(client_id, tool_id);
      `);
      seedSystemClient(db);
    },
  },
  {
    // v2 -> v3: widen audit_logs CHECK enums for lifecycle/degraded statuses.
    // Rebuild drops indexes on audit_logs — recreate them afterwards.
    version: 3,
    up: (db) => {
      rebuildAuditLogs(db);
      db.exec(`
        CREATE UNIQUE INDEX IF NOT EXISTS idx_client_tokens_token_hash
          ON client_tokens(token_hash);
        CREATE INDEX IF NOT EXISTS idx_audit_client_tool
          ON audit_logs(client_id, tool_id);
      `);
    },
  },
  {
    // v3 -> v4: tambah status 'REVIVED' (tool DISABLED distale yang
    // direaktivasi registrasi terkelola — skill/upstream sync).
    version: 4,
    up: (db) => {
      rebuildAuditLogs(db);
      db.exec(`
        CREATE UNIQUE INDEX IF NOT EXISTS idx_client_tokens_token_hash
          ON client_tokens(token_hash);
        CREATE INDEX IF NOT EXISTS idx_audit_client_tool
          ON audit_logs(client_id, tool_id);
      `);
    },
  },
  {
    // v4 -> v5: tambah status 'DENIED_PERMISSION' untuk penolakan
    // permission meta-tool (mis. manage_server oleh client non-ADMIN).
    version: 5,
    up: (db) => {
      rebuildAuditLogs(db);
      db.exec(`
        CREATE UNIQUE INDEX IF NOT EXISTS idx_client_tokens_token_hash
          ON client_tokens(token_hash);
        CREATE INDEX IF NOT EXISTS idx_audit_client_tool
          ON audit_logs(client_id, tool_id);
      `);
    },
  },
  {
    // v5 -> v6: OAuth 2.0 Authorization Server — dynamic client registration,
    // authorization codes (PKCE), dan access/refresh token hashes.
    version: 6,
    up: (db) => {
      rebuildAuditLogs(db);
      db.exec(`
        CREATE UNIQUE INDEX IF NOT EXISTS idx_client_tokens_token_hash
          ON client_tokens(token_hash);
        CREATE INDEX IF NOT EXISTS idx_audit_client_tool
          ON audit_logs(client_id, tool_id);

        CREATE TABLE IF NOT EXISTS oauth_clients (
          client_id TEXT PRIMARY KEY,
          client_secret_hash TEXT,
          client_name TEXT,
          redirect_uris TEXT NOT NULL,
          grant_types TEXT,
          token_endpoint_auth_method TEXT,
          created_at DATETIME DEFAULT CURRENT_TIMESTAMP
        );

        CREATE TABLE IF NOT EXISTS oauth_codes (
          code TEXT PRIMARY KEY,
          client_id TEXT NOT NULL,
          redirect_uri TEXT NOT NULL,
          code_challenge TEXT,
          code_challenge_method TEXT,
          scope TEXT,
          expires_at INTEGER NOT NULL,
          used INTEGER DEFAULT 0,
          created_at DATETIME DEFAULT CURRENT_TIMESTAMP
        );
        CREATE INDEX IF NOT EXISTS idx_oauth_codes_expiry ON oauth_codes(expires_at);

        CREATE TABLE IF NOT EXISTS oauth_tokens (
          id TEXT PRIMARY KEY,
          client_id TEXT NOT NULL,
          client_name TEXT,
          kind TEXT NOT NULL CHECK (kind IN ('access', 'refresh')),
          token_hash TEXT NOT NULL,
          scope TEXT,
          expires_at INTEGER NOT NULL,
          created_at DATETIME DEFAULT CURRENT_TIMESTAMP
        );
        CREATE UNIQUE INDEX IF NOT EXISTS idx_oauth_tokens_hash ON oauth_tokens(token_hash);
        CREATE INDEX IF NOT EXISTS idx_oauth_tokens_expiry ON oauth_tokens(expires_at);
      `);
    },
  },
  {
    // v6 -> v7: dashboard admin sessions dipersist ke SQLite (hash SHA-256
    // saja, tanpa token mentah) supaya session cookie `ogn_dash` tetap valid
    // setelah PM2 restart — sebelumnya sessions disimpan in-memory (Map) dan
    // hilang setiap restart, menyebabkan semua /dashboard/api/* return 401.
    version: 7,
    up: (db) => {
      db.exec(`
        CREATE TABLE IF NOT EXISTS dashboard_sessions (
          token_hash TEXT PRIMARY KEY,
          client_id TEXT NOT NULL,
          client_name TEXT NOT NULL,
          created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
          expires_at INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_dashboard_sessions_expiry
          ON dashboard_sessions(expires_at);
      `);
    },
  },
  {
    // v7 -> v8: Tier-2 destructive execution approval flow + per-client
    // server grants. pending_approvals menampung approval satu-kali-pakai
    // (args_hash SHA-256 canonical JSON, masked args untuk review admin,
    // expire epoch ms). client_grants membatasi tier maksimum yang boleh
    // dieksekusi sebuah client per server (exact / '*' / prefix 'foo-*').
    version: 8,
    up: (db) => {
      db.exec(`
        CREATE TABLE IF NOT EXISTS pending_approvals (
          id TEXT PRIMARY KEY,
          client_id TEXT NOT NULL,
          tool_id TEXT NOT NULL,
          args_hash TEXT NOT NULL,
          masked_args_json TEXT,
          status TEXT NOT NULL
            CHECK (status IN ('PENDING','APPROVED','REJECTED','CONSUMED','EXPIRED')),
          expires_at INTEGER NOT NULL,
          decided_by TEXT,
          decided_at DATETIME,
          created_at DATETIME DEFAULT CURRENT_TIMESTAMP
        );
        CREATE INDEX IF NOT EXISTS idx_pending_approvals_status_expiry
          ON pending_approvals(status, expires_at);
        CREATE INDEX IF NOT EXISTS idx_pending_approvals_client_tool
          ON pending_approvals(client_id, tool_id);

        CREATE TABLE IF NOT EXISTS client_grants (
          id TEXT PRIMARY KEY,
          client_id TEXT NOT NULL,
          server_pattern TEXT NOT NULL,
          max_tier INTEGER NOT NULL CHECK (max_tier IN (0,1,2)),
          created_at DATETIME DEFAULT CURRENT_TIMESTAMP
        );
        CREATE UNIQUE INDEX IF NOT EXISTS idx_client_grants_unique
          ON client_grants(client_id, server_pattern);
      `);
    },
  },
  {
    // v8 -> v9 (E4): additive mcp_sessions table for restart-surviving MCP
    // Streamable HTTP sessions (non-secret metadata only; bound to client_id).
    version: 9,
    up: (db) => {
      db.exec(`
        CREATE TABLE IF NOT EXISTS mcp_sessions (
          session_id TEXT PRIMARY KEY,
          client_id TEXT NOT NULL,
          protocol_version TEXT NOT NULL,
          client_info_json TEXT,
          capabilities_json TEXT,
          created_at INTEGER NOT NULL,
          last_seen_at INTEGER NOT NULL,
          resurrect_count INTEGER NOT NULL DEFAULT 0
        );
        CREATE INDEX IF NOT EXISTS idx_mcp_sessions_last_seen
          ON mcp_sessions(last_seen_at);
        CREATE INDEX IF NOT EXISTS idx_mcp_sessions_client
          ON mcp_sessions(client_id);
      `);
    },
  },
];

/**
 * Minimal migration runner driven by `PRAGMA user_version`.
 * Each migration runs once, in order, and stamps user_version afterwards.
 */
export function runMigrations(db: Database.Database): void {
  const current = db.pragma('user_version', { simple: true }) as number;
  for (const m of MIGRATIONS) {
    if (m.version > current) {
      m.up(db);
      db.pragma(`user_version = ${m.version}`);
    }
  }
}

export function initDatabase(config: DatabaseConfig = {}): Database.Database {
  const defaultPath = path.join(getOmniGateDir(), 'omnigate.db');
  const targetPath = config.inMemory ? ':memory:' : (config.dbPath || defaultPath);

  const db = new Database(targetPath);

  // WAL mode for concurrency and performance; busy_timeout so concurrent
  // readers/writers wait instead of failing with SQLITE_BUSY.
  db.pragma('journal_mode = WAL');
  db.pragma('synchronous = NORMAL');
  db.pragma('foreign_keys = ON');
  db.pragma('busy_timeout = 5000');

  // Skema v2.2+ — fresh-database DDL. Legacy DBs get the deltas via
  // runMigrations() below (CREATE TABLE IF NOT EXISTS is a no-op for them).
  db.exec(`
    CREATE TABLE IF NOT EXISTS client_tokens (
      id TEXT PRIMARY KEY,
      client_name TEXT NOT NULL,
      token_hash TEXT NOT NULL,
      permissions TEXT DEFAULT 'AGENT',
      created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
      last_used_at DATETIME
    );

    CREATE TABLE IF NOT EXISTS servers (
      id TEXT PRIMARY KEY,
      display_name TEXT NOT NULL,
      transport TEXT NOT NULL,
      command TEXT,
      command_hash TEXT,
      args TEXT,
      env_var_names TEXT,
      url TEXT,
      status TEXT DEFAULT 'ACTIVE',
      is_stateful INTEGER DEFAULT 0,
      idle_timeout_seconds INTEGER DEFAULT 900,
      created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
      updated_at DATETIME DEFAULT CURRENT_TIMESTAMP
    );

    CREATE TABLE IF NOT EXISTS tools (
      id TEXT PRIMARY KEY,
      server_id TEXT NOT NULL REFERENCES servers(id) ON DELETE CASCADE,
      name TEXT NOT NULL,
      description_full TEXT NOT NULL,
      description_compact TEXT NOT NULL,
      schema_json TEXT NOT NULL,
      annotations_json TEXT,
      approved_hash TEXT NOT NULL,
      pending_hash TEXT,
      pending_schema_json TEXT,
      pending_description_full TEXT,
      pending_description_compact TEXT,
      pending_annotations_json TEXT,
      schema_diff_json TEXT,
      tier INTEGER DEFAULT 1 CHECK (tier IS NULL OR tier IN (0, 1, 2)),
      is_pinned INTEGER DEFAULT 0,
      is_enabled INTEGER DEFAULT 0,
      status TEXT DEFAULT 'PENDING_APPROVAL'
        CHECK (status IN ('PENDING_APPROVAL', 'ACTIVE', 'LOCKED_PENDING_REVIEW', 'DISABLED', 'REJECTED')),
      embedding BLOB,
      updated_at DATETIME DEFAULT CURRENT_TIMESTAMP
    );

    CREATE TABLE IF NOT EXISTS skills (
      id TEXT PRIMARY KEY,
      name TEXT NOT NULL,
      description TEXT NOT NULL,
      file_path TEXT NOT NULL,
      content_hash TEXT NOT NULL,
      is_offloaded INTEGER DEFAULT 1,
      embedding BLOB,
      updated_at DATETIME DEFAULT CURRENT_TIMESTAMP
    );

    CREATE TABLE IF NOT EXISTS artifacts (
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

    CREATE TABLE IF NOT EXISTS audit_logs (
      id TEXT PRIMARY KEY,
      session_id TEXT,
      client_id TEXT REFERENCES client_tokens(id),
      tool_id TEXT,
      action_tier TEXT NOT NULL ${AUDIT_ACTION_TIER_CHECK},
      args_hash TEXT NOT NULL,
      masked_args_json TEXT,
      status TEXT NOT NULL ${AUDIT_STATUS_CHECK},
      latency_ms REAL NOT NULL,
      output_chars INTEGER,
      artifact_id TEXT REFERENCES artifacts(id) ON DELETE SET NULL,
      created_at DATETIME DEFAULT CURRENT_TIMESTAMP
    );

    CREATE UNIQUE INDEX IF NOT EXISTS idx_client_tokens_token_hash
      ON client_tokens(token_hash);
    CREATE INDEX IF NOT EXISTS idx_tools_server ON tools(server_id);
    CREATE INDEX IF NOT EXISTS idx_tools_tier ON tools(tier);
    CREATE INDEX IF NOT EXISTS idx_artifacts_expires ON artifacts(expires_at);
    CREATE INDEX IF NOT EXISTS idx_audit_created ON audit_logs(created_at);
    CREATE INDEX IF NOT EXISTS idx_audit_client_tool
      ON audit_logs(client_id, tool_id);

    CREATE TABLE IF NOT EXISTS dashboard_sessions (
      token_hash TEXT PRIMARY KEY,
      client_id TEXT NOT NULL,
      client_name TEXT NOT NULL,
      created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
      expires_at INTEGER NOT NULL
    );
    CREATE INDEX IF NOT EXISTS idx_dashboard_sessions_expiry
      ON dashboard_sessions(expires_at);

    CREATE TABLE IF NOT EXISTS pending_approvals (
      id TEXT PRIMARY KEY,
      client_id TEXT NOT NULL,
      tool_id TEXT NOT NULL,
      args_hash TEXT NOT NULL,
      masked_args_json TEXT,
      status TEXT NOT NULL
        CHECK (status IN ('PENDING','APPROVED','REJECTED','CONSUMED','EXPIRED')),
      expires_at INTEGER NOT NULL,
      decided_by TEXT,
      decided_at DATETIME,
      created_at DATETIME DEFAULT CURRENT_TIMESTAMP
    );
    CREATE INDEX IF NOT EXISTS idx_pending_approvals_status_expiry
      ON pending_approvals(status, expires_at);
    CREATE INDEX IF NOT EXISTS idx_pending_approvals_client_tool
      ON pending_approvals(client_id, tool_id);

    CREATE TABLE IF NOT EXISTS client_grants (
      id TEXT PRIMARY KEY,
      client_id TEXT NOT NULL,
      server_pattern TEXT NOT NULL,
      max_tier INTEGER NOT NULL CHECK (max_tier IN (0,1,2)),
      created_at DATETIME DEFAULT CURRENT_TIMESTAMP
    );
    CREATE UNIQUE INDEX IF NOT EXISTS idx_client_grants_unique
      ON client_grants(client_id, server_pattern);

    CREATE TABLE IF NOT EXISTS mcp_sessions (
      session_id TEXT PRIMARY KEY,
      client_id TEXT NOT NULL,
      protocol_version TEXT NOT NULL,
      client_info_json TEXT,
      capabilities_json TEXT,
      created_at INTEGER NOT NULL,
      last_seen_at INTEGER NOT NULL,
      resurrect_count INTEGER NOT NULL DEFAULT 0
    );
    CREATE INDEX IF NOT EXISTS idx_mcp_sessions_last_seen
      ON mcp_sessions(last_seen_at);
    CREATE INDEX IF NOT EXISTS idx_mcp_sessions_client
      ON mcp_sessions(client_id);
  `);

  // Migration: add pending_* columns to pre-existing tools tables (v2.1 -> v2.2)
  const pendingColumns = [
    'pending_schema_json TEXT',
    'pending_description_full TEXT',
    'pending_description_compact TEXT',
    'pending_annotations_json TEXT',
  ];
  const existingCols = new Set(
    (db.prepare("PRAGMA table_info(tools)").all() as Array<{ name: string }>).map((c) => c.name)
  );
  for (const colDef of pendingColumns) {
    const colName = colDef.split(' ')[0];
    if (!existingCols.has(colName)) {
      db.exec(`ALTER TABLE tools ADD COLUMN ${colDef}`);
    }
  }

  // Seed + legacy CHECK enforcement (no-ops / redundant on fresh DBs).
  seedSystemClient(db);
  db.exec(LEGACY_CHECK_TRIGGERS);

  runMigrations(db);

  return db;
}
