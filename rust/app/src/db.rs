//! Wave 0 port of `src/db/schema.ts` — OmniGate SQLite WAL schema (v8).

#![forbid(unsafe_code)]

use std::fs;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, params};

pub const SCHEMA_VERSION: i32 = 8;
pub const SYSTEM_CLIENT_ID: &str = "system";

#[derive(Debug, Default, Clone)]
pub struct DatabaseConfig {
    pub db_path: Option<PathBuf>,
    pub in_memory: bool,
}

#[cfg(unix)]
fn set_dir_mode_700(dir: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
}

#[cfg(not(unix))]
fn set_dir_mode_700(_dir: &Path) {}

pub fn get_omnigate_dir() -> Result<PathBuf, String> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| "HOME environment variable is not set".to_string())?;
    let dir = home.join(".omnigate");
    if !dir.exists() {
        fs::create_dir_all(&dir).map_err(|e| format!("failed to create {}: {e}", dir.display()))?;
        set_dir_mode_700(&dir);
    }
    Ok(dir)
}

pub fn get_artifacts_dir() -> Result<PathBuf, String> {
    let dir = match std::env::var_os("OMNIGATE_ARTIFACTS_DIR") {
        Some(raw) if !raw.is_empty() => PathBuf::from(raw),
        _ => get_omnigate_dir()?.join("artifacts"),
    };
    if !dir.exists() {
        fs::create_dir_all(&dir).map_err(|e| format!("failed to create {}: {e}", dir.display()))?;
        set_dir_mode_700(&dir);
    }
    Ok(dir)
}

fn seed_system_client(conn: &Connection) -> Result<(), String> {
    conn.execute(
        "INSERT OR IGNORE INTO client_tokens (id, client_name, token_hash, permissions)
         VALUES (?1, ?2, ?3, 'AGENT')",
        params![
            SYSTEM_CLIENT_ID,
            "OmniGate System (internal)",
            "system-internal-no-token"
        ],
    )
    .map_err(|e| format!("seed_system_client failed: {e}"))?;
    Ok(())
}

/// Seed built-in virtual servers (`local-skills`, `server-ops`) so `/health`
/// and server counts match bootstrap behavior.
pub fn seed_builtin_servers(conn: &Connection) -> Result<(), String> {
    conn.execute_batch(
        "
        INSERT OR IGNORE INTO servers (id, display_name, transport, status)
        VALUES ('local-skills', 'Local Skills (SKILL.md registry)', 'local', 'ACTIVE');

        INSERT OR IGNORE INTO servers (id, display_name, transport, status)
        VALUES ('server-ops', 'Server Ops (built-in host management)', 'local', 'ACTIVE');
        ",
    )
    .map_err(|e| format!("seed_builtin_servers failed: {e}"))
}

const LEGACY_CHECK_TRIGGERS: &str = "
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
  WHEN NEW.status NOT IN ('SUCCESS', 'ERROR', 'DENIED_TIER', 'DENIED_HASH', 'DENIED_PERMISSION', 'TIMEOUT')
  BEGIN SELECT RAISE(ABORT, 'CHECK constraint failed: audit_logs.status invalid'); END;
";

const BASE_DDL: &str = "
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
    action_tier TEXT NOT NULL CHECK (action_tier IN ('READ', 'WRITE', 'DESTRUCTIVE', 'ADMIN')),
    args_hash TEXT NOT NULL,
    masked_args_json TEXT,
    status TEXT NOT NULL CHECK (status IN ('SUCCESS', 'ERROR', 'DENIED_TIER', 'DENIED_HASH', 'DENIED_PERMISSION', 'TIMEOUT')),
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
";

pub fn run_migrations(conn: &Connection) -> Result<(), String> {
    let current: i32 = conn
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(|e| format!("read user_version failed: {e}"))?;
    if current < SCHEMA_VERSION {
        conn.pragma_update(None, "user_version", SCHEMA_VERSION)
            .map_err(|e| format!("update user_version failed: {e}"))?;
    }
    Ok(())
}

pub fn init_database(config: &DatabaseConfig) -> Result<Connection, String> {
    let conn = if config.in_memory {
        Connection::open_in_memory().map_err(|e| format!("open in-memory db failed: {e}"))?
    } else {
        let target = match &config.db_path {
            Some(p) => p.clone(),
            None => get_omnigate_dir()?.join("omnigate.db"),
        };
        if let Some(parent) = target.parent()
            && !parent.exists()
        {
            fs::create_dir_all(parent).map_err(|e| format!("create db parent dir failed: {e}"))?;
        }
        Connection::open(&target)
            .map_err(|e| format!("open sqlite db {} failed: {e}", target.display()))?
    };

    conn.execute_batch(
        "
        PRAGMA journal_mode = WAL;
        PRAGMA synchronous = NORMAL;
        PRAGMA foreign_keys = ON;
        PRAGMA busy_timeout = 5000;
        ",
    )
    .map_err(|e| format!("pragma setup failed: {e}"))?;

    conn.execute_batch(BASE_DDL)
        .map_err(|e| format!("base DDL failed: {e}"))?;

    seed_system_client(&conn)?;
    conn.execute_batch(LEGACY_CHECK_TRIGGERS)
        .map_err(|e| format!("triggers setup failed: {e}"))?;
    run_migrations(&conn)?;

    Ok(conn)
}

#[derive(Debug, Default, Clone, Copy)]
pub struct ServerCounts {
    pub total: i64,
    pub active: i64,
    pub degraded: i64,
}

pub fn query_health_db(conn: &Connection) -> (String, i32, ServerCounts) {
    let mut db_status = "ok".to_string();
    let schema_version = conn
        .pragma_query_value(None, "user_version", |row| row.get::<_, i32>(0))
        .unwrap_or_else(|_| {
            db_status = "error".to_string();
            0
        });

    let mut counts = ServerCounts::default();
    match conn.prepare("SELECT status, COUNT(*) AS n FROM servers GROUP BY status") {
        Ok(mut stmt) => {
            let rows = stmt.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            });
            match rows {
                Ok(iter) => {
                    for item in iter.flatten() {
                        counts.total += item.1;
                        if item.0 == "ACTIVE" {
                            counts.active = item.1;
                        } else if item.0 == "DEGRADED" {
                            counts.degraded = item.1;
                        }
                    }
                }
                Err(_) => db_status = "error".to_string(),
            }
        }
        Err(_) => db_status = "error".to_string(),
    }

    (db_status, schema_version, counts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initializes_in_memory_schema_v8_and_seeds_system() {
        let conn = init_database(&DatabaseConfig {
            db_path: None,
            in_memory: true,
        })
        .expect("init_database");

        seed_builtin_servers(&conn).expect("seed_builtin_servers");
        let (status, ver, counts) = query_health_db(&conn);
        assert_eq!(status, "ok");
        assert_eq!(ver, SCHEMA_VERSION);
        assert_eq!(counts.total, 2);
        assert_eq!(counts.active, 2);
        assert_eq!(counts.degraded, 0);

        let sys_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM client_tokens WHERE id = ?1",
                params![SYSTEM_CLIENT_ID],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(sys_count, 1);
    }
}
