//! Wave 0 port of `src/db/schema.ts` — OmniGate SQLite WAL schema (v8).

#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

pub const SCHEMA_VERSION: i32 = 11;
pub const SYSTEM_CLIENT_ID: &str = "system";

pub const DEFAULT_IMAGE_MAX_BYTES: usize = 2 * 1024 * 1024;
pub const DEFAULT_IMAGE_MAX_COUNT: usize = 4;
pub const DEFAULT_IMAGE_TOTAL_MAX_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GatewayRuntimeConfig {
    pub mcp_max_sessions: usize,
    pub mcp_session_idle_ms: u64,
    pub mcp_max_sessions_per_client: usize,
    pub mcp_max_parallel_calls: usize,
    pub oauth_dcr_enabled: bool,
    pub enforce_client_grants: bool,
    pub output_char_limit: usize,
    pub image_max_bytes: usize,
    pub image_max_count: usize,
    pub image_total_max_bytes: usize,
    pub health_probe_interval_sec: u64,
    pub sync_timeout_ms: u64,
    pub uptime_retention_days: u64,
    pub allowed_hosts: Vec<String>,
    pub allowed_origins: Vec<String>,
    pub mcp_instructions: Option<String>,
}

fn parse_csv(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    for part in raw.split(',') {
        let t = part.trim();
        if !t.is_empty() && !out.iter().any(|x: &String| x == t) {
            out.push(t.to_string());
        }
    }
    out
}

impl GatewayRuntimeConfig {
    pub fn from_env(public_url: Option<&str>) -> Self {
        let mut allowed_hosts =
            parse_csv(&std::env::var("OMNIGATE_ALLOWED_HOSTS").unwrap_or_default());
        let mut allowed_origins =
            parse_csv(&std::env::var("OMNIGATE_ALLOWED_ORIGINS").unwrap_or_default());
        if let Some(pub_url) = public_url
            && let Ok(parsed) = url::Url::parse(pub_url)
            && (parsed.scheme() == "http" || parsed.scheme() == "https")
        {
            if let Some(h) = parsed.host_str()
                && !allowed_hosts.iter().any(|x| x == h)
            {
                allowed_hosts.push(h.to_string());
            }
            let origin = parsed.origin().ascii_serialization();
            if !allowed_origins.iter().any(|x| x == &origin) {
                allowed_origins.push(origin);
            }
        }
        Self {
            mcp_max_sessions: std::env::var("OMNIGATE_MCP_MAX_SESSIONS")
                .ok()
                .and_then(|v| v.parse::<usize>().ok())
                .filter(|&v| v > 0)
                .unwrap_or(1000),
            mcp_session_idle_ms: std::env::var("OMNIGATE_MCP_SESSION_IDLE_MS")
                .ok()
                .and_then(|v| v.parse::<u64>().ok())
                .filter(|&v| v > 0)
                .unwrap_or(15 * 60 * 1000),
            mcp_max_sessions_per_client: std::env::var("OMNIGATE_MCP_MAX_SESSIONS_PER_CLIENT")
                .ok()
                .and_then(|v| v.parse::<usize>().ok())
                .unwrap_or(50),
            mcp_max_parallel_calls: std::env::var("OMNIGATE_MCP_MAX_PARALLEL_CALLS")
                .ok()
                .and_then(|v| v.parse::<usize>().ok())
                .filter(|&v| v > 0)
                .unwrap_or(32),
            oauth_dcr_enabled: std::env::var("OMNIGATE_OAUTH_DCR").as_deref() == Ok("true"),
            enforce_client_grants: std::env::var("OMNIGATE_ENFORCE_CLIENT_GRANTS").as_deref()
                == Ok("true"),
            output_char_limit: std::env::var("OMNIGATE_OUTPUT_CHAR_LIMIT")
                .ok()
                .and_then(|v| v.parse::<usize>().ok())
                .filter(|&v| v >= 1000)
                .unwrap_or(12_000),
            image_max_bytes: std::env::var("OMNIGATE_IMAGE_MAX_BYTES")
                .ok()
                .and_then(|v| v.parse::<usize>().ok())
                .map(|v| v.clamp(64 * 1024, 20 * 1024 * 1024))
                .unwrap_or(DEFAULT_IMAGE_MAX_BYTES),
            image_max_count: std::env::var("OMNIGATE_IMAGE_MAX_COUNT")
                .ok()
                .and_then(|v| v.parse::<usize>().ok())
                .map(|v| v.clamp(1, 16))
                .unwrap_or(DEFAULT_IMAGE_MAX_COUNT),
            image_total_max_bytes: std::env::var("OMNIGATE_IMAGE_TOTAL_MAX_BYTES")
                .ok()
                .and_then(|v| v.parse::<usize>().ok())
                .map(|v| v.clamp(64 * 1024, 32 * 1024 * 1024))
                .unwrap_or(DEFAULT_IMAGE_TOTAL_MAX_BYTES),
            health_probe_interval_sec: 30,
            sync_timeout_ms: 15_000,
            uptime_retention_days: 7,
            allowed_hosts,
            allowed_origins,
            mcp_instructions: None,
        }
    }

    pub fn load_from_db(conn: &Connection, public_url: Option<&str>) -> Self {
        let mut cfg = Self::from_env(public_url);
        let stored = load_raw_gateway_settings(conn);

        if let Some(v) = stored
            .get("mcp_max_sessions")
            .and_then(|s| s.parse::<usize>().ok())
            .filter(|&n| (10..=50_000).contains(&n))
        {
            cfg.mcp_max_sessions = v;
        }
        if let Some(v) = stored
            .get("mcp_session_idle_ms")
            .and_then(|s| s.parse::<u64>().ok())
            .filter(|&n| (10_000..=86_400_000).contains(&n))
        {
            cfg.mcp_session_idle_ms = v;
        }
        if let Some(v) = stored
            .get("mcp_max_sessions_per_client")
            .and_then(|s| s.parse::<usize>().ok())
            .filter(|&n| n <= 50_000)
        {
            cfg.mcp_max_sessions_per_client = v;
        }
        if let Some(v) = stored
            .get("mcp_max_parallel_calls")
            .and_then(|s| s.parse::<usize>().ok())
            .filter(|&n| (1..=256).contains(&n))
        {
            cfg.mcp_max_parallel_calls = v;
        }
        if let Some(v) = stored.get("oauth_dcr_enabled") {
            cfg.oauth_dcr_enabled = v == "true" || v == "1";
        }
        if let Some(v) = stored.get("enforce_client_grants") {
            cfg.enforce_client_grants = v == "true" || v == "1";
        }
        if let Some(v) = stored
            .get("output_char_limit")
            .and_then(|s| s.parse::<usize>().ok())
            .filter(|&n| (1_000..=500_000).contains(&n))
        {
            cfg.output_char_limit = v;
        }
        if let Some(v) = stored
            .get("image_max_bytes")
            .and_then(|s| s.parse::<usize>().ok())
            .filter(|&n| (65_536..=20 * 1024 * 1024).contains(&n))
        {
            cfg.image_max_bytes = v;
        }
        if let Some(v) = stored
            .get("image_max_count")
            .and_then(|s| s.parse::<usize>().ok())
            .filter(|&n| (1..=16).contains(&n))
        {
            cfg.image_max_count = v;
        }
        if let Some(v) = stored
            .get("image_total_max_bytes")
            .and_then(|s| s.parse::<usize>().ok())
            .filter(|&n| (65_536..=32 * 1024 * 1024).contains(&n))
        {
            cfg.image_total_max_bytes = v;
        }
        if let Some(v) = stored
            .get("health_probe_interval_sec")
            .and_then(|s| s.parse::<u64>().ok())
            .filter(|&n| (5..=3_600).contains(&n))
        {
            cfg.health_probe_interval_sec = v;
        }
        if let Some(v) = stored
            .get("sync_timeout_ms")
            .and_then(|s| s.parse::<u64>().ok())
            .filter(|&n| (1_000..=120_000).contains(&n))
        {
            cfg.sync_timeout_ms = v;
        }
        if let Some(v) = stored
            .get("uptime_retention_days")
            .and_then(|s| s.parse::<u64>().ok())
            .filter(|&n| (1..=90).contains(&n))
        {
            cfg.uptime_retention_days = v;
        }
        if let Some(v) = stored.get("allowed_hosts") {
            let mut hosts = parse_csv(v);
            if let Some(pub_url) = public_url
                && let Ok(parsed) = url::Url::parse(pub_url)
                && let Some(h) = parsed.host_str()
                && !hosts.iter().any(|x| x == h)
            {
                hosts.push(h.to_string());
            }
            cfg.allowed_hosts = hosts;
        }
        if let Some(v) = stored.get("allowed_origins") {
            let mut origins = parse_csv(v);
            if let Some(pub_url) = public_url
                && let Ok(parsed) = url::Url::parse(pub_url)
            {
                let origin = parsed.origin().ascii_serialization();
                if !origins.iter().any(|x| x == &origin) {
                    origins.push(origin);
                }
            }
            cfg.allowed_origins = origins;
        }
        if let Some(v) = stored.get("mcp_instructions") {
            let trimmed = v.trim();
            cfg.mcp_instructions = if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            };
        }
        cfg
    }

    pub fn apply_patch(
        &mut self,
        conn: &Connection,
        patch: &Map<String, Value>,
        public_url: Option<&str>,
    ) -> Result<(), String> {
        // Validate every field up-front into a staged copy & KV writes so partial failure never mutates DB or memory (H8).
        let mut next = self.clone();
        let mut writes: Vec<(&'static str, String)> = Vec::new();

        if let Some(v) = patch.get("mcp_max_sessions").and_then(Value::as_u64) {
            if !(10..=50_000).contains(&v) {
                return Err("mcp_max_sessions must be between 10 and 50000.".into());
            }
            writes.push(("mcp_max_sessions", v.to_string()));
            next.mcp_max_sessions = v as usize;
        }
        if let Some(v) = patch.get("mcp_session_idle_ms").and_then(Value::as_u64) {
            if !(10_000..=86_400_000).contains(&v) {
                return Err("mcp_session_idle_ms must be between 10000 and 86400000.".into());
            }
            writes.push(("mcp_session_idle_ms", v.to_string()));
            next.mcp_session_idle_ms = v;
        }
        if let Some(v) = patch
            .get("mcp_max_sessions_per_client")
            .and_then(Value::as_u64)
        {
            if v > 50_000 {
                return Err("mcp_max_sessions_per_client must be <= 50000.".into());
            }
            writes.push(("mcp_max_sessions_per_client", v.to_string()));
            next.mcp_max_sessions_per_client = v as usize;
        }
        if let Some(v) = patch.get("mcp_max_parallel_calls").and_then(Value::as_u64) {
            if !(1..=256).contains(&v) {
                return Err("mcp_max_parallel_calls must be between 1 and 256.".into());
            }
            writes.push(("mcp_max_parallel_calls", v.to_string()));
            next.mcp_max_parallel_calls = v as usize;
        }
        if let Some(b) = patch.get("oauth_dcr_enabled").and_then(Value::as_bool) {
            writes.push(("oauth_dcr_enabled", if b { "true" } else { "false" }.into()));
            next.oauth_dcr_enabled = b;
        }
        if let Some(b) = patch.get("enforce_client_grants").and_then(Value::as_bool) {
            writes.push((
                "enforce_client_grants",
                if b { "true" } else { "false" }.into(),
            ));
            next.enforce_client_grants = b;
        }
        if let Some(v) = patch.get("output_char_limit").and_then(Value::as_u64) {
            if !(1_000..=500_000).contains(&v) {
                return Err("output_char_limit must be between 1000 and 500000.".into());
            }
            writes.push(("output_char_limit", v.to_string()));
            next.output_char_limit = v as usize;
        }
        if let Some(v) = patch.get("image_max_bytes").and_then(Value::as_u64) {
            if !(65_536..=20 * 1024 * 1024).contains(&v) {
                return Err("image_max_bytes must be between 65536 and 20971520.".into());
            }
            writes.push(("image_max_bytes", v.to_string()));
            next.image_max_bytes = v as usize;
        }
        if let Some(v) = patch.get("image_max_count").and_then(Value::as_u64) {
            if !(1..=16).contains(&v) {
                return Err("image_max_count must be between 1 and 16.".into());
            }
            writes.push(("image_max_count", v.to_string()));
            next.image_max_count = v as usize;
        }
        if let Some(v) = patch.get("image_total_max_bytes").and_then(Value::as_u64) {
            if !(65_536..=32 * 1024 * 1024).contains(&v) {
                return Err("image_total_max_bytes must be between 65536 and 33554432.".into());
            }
            writes.push(("image_total_max_bytes", v.to_string()));
            next.image_total_max_bytes = v as usize;
        }
        if let Some(v) = patch
            .get("health_probe_interval_sec")
            .and_then(Value::as_u64)
        {
            if !(5..=3_600).contains(&v) {
                return Err("health_probe_interval_sec must be between 5 and 3600.".into());
            }
            writes.push(("health_probe_interval_sec", v.to_string()));
            next.health_probe_interval_sec = v;
        }
        if let Some(v) = patch.get("sync_timeout_ms").and_then(Value::as_u64) {
            if !(1_000..=120_000).contains(&v) {
                return Err("sync_timeout_ms must be between 1000 and 120000.".into());
            }
            writes.push(("sync_timeout_ms", v.to_string()));
            next.sync_timeout_ms = v;
        }
        if let Some(v) = patch.get("uptime_retention_days").and_then(Value::as_u64) {
            if !(1..=90).contains(&v) {
                return Err("uptime_retention_days must be between 1 and 90.".into());
            }
            writes.push(("uptime_retention_days", v.to_string()));
            next.uptime_retention_days = v;
        }
        if let Some(val) = patch.get("allowed_hosts") {
            let mut hosts = match val {
                Value::Array(arr) => arr
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .collect::<Vec<_>>(),
                Value::String(s) => parse_csv(s),
                _ => return Err("allowed_hosts must be string or array of strings.".into()),
            };
            if let Some(pub_url) = public_url
                && let Ok(parsed) = url::Url::parse(pub_url)
                && let Some(h) = parsed.host_str()
                && !hosts.iter().any(|x| x == h)
            {
                hosts.push(h.to_string());
            }
            writes.push(("allowed_hosts", hosts.join(",")));
            next.allowed_hosts = hosts;
        }
        if let Some(val) = patch.get("allowed_origins") {
            let mut origins = match val {
                Value::Array(arr) => arr
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .collect::<Vec<_>>(),
                Value::String(s) => parse_csv(s),
                _ => return Err("allowed_origins must be string or array of strings.".into()),
            };
            if let Some(pub_url) = public_url
                && let Ok(parsed) = url::Url::parse(pub_url)
            {
                let origin = parsed.origin().ascii_serialization();
                if !origins.iter().any(|x| x == &origin) {
                    origins.push(origin);
                }
            }
            writes.push(("allowed_origins", origins.join(",")));
            next.allowed_origins = origins;
        }
        if let Some(val) = patch.get("mcp_instructions") {
            match val {
                Value::Null => {
                    writes.push(("mcp_instructions", String::new()));
                    next.mcp_instructions = None;
                }
                Value::String(s) => {
                    let trimmed = s.trim();
                    writes.push(("mcp_instructions", trimmed.to_string()));
                    next.mcp_instructions = if trimmed.is_empty() {
                        None
                    } else {
                        Some(trimmed.to_string())
                    };
                }
                _ => return Err("mcp_instructions must be string or null.".into()),
            }
        }

        if !writes.is_empty() {
            conn.execute_batch("SAVEPOINT sp_gateway_settings;")
                .map_err(|e| format!("savepoint failed: {e}"))?;
            for (k, v) in &writes {
                if let Err(err) = save_gateway_setting(conn, k, v) {
                    let _ = conn.execute_batch(
                        "ROLLBACK TO SAVEPOINT sp_gateway_settings; RELEASE SAVEPOINT sp_gateway_settings;",
                    );
                    return Err(err);
                }
            }
            conn.execute_batch("RELEASE SAVEPOINT sp_gateway_settings;")
                .map_err(|e| format!("release savepoint failed: {e}"))?;
        }
        *self = next;
        Ok(())
    }
}

pub fn load_raw_gateway_settings(conn: &Connection) -> HashMap<String, String> {
    let mut out = HashMap::new();
    if let Ok(mut stmt) = conn.prepare("SELECT key, value FROM gateway_settings")
        && let Ok(rows) =
            stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
    {
        for (k, v) in rows.flatten() {
            out.insert(k, v);
        }
    }
    out
}

pub fn save_gateway_setting(conn: &Connection, key: &str, value: &str) -> Result<(), String> {
    conn.execute(
        "INSERT INTO gateway_settings (key, value, updated_at)
         VALUES (?1, ?2, CURRENT_TIMESTAMP)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = CURRENT_TIMESTAMP",
        params![key, value],
    )
    .map_err(|e| format!("save_gateway_setting failed: {e}"))?;
    Ok(())
}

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
    client_id TEXT,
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
    output_meta_json TEXT,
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

  CREATE TABLE IF NOT EXISTS gateway_settings (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL,
    updated_at DATETIME DEFAULT CURRENT_TIMESTAMP
  );

  CREATE TABLE IF NOT EXISTS uptime_samples (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    target_id TEXT NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('UP','DEGRADED','DOWN','IDLE')),
    latency_ms INTEGER,
    error TEXT,
    checked_at INTEGER NOT NULL
  );
  CREATE INDEX IF NOT EXISTS idx_uptime_samples_target_time
    ON uptime_samples(target_id, checked_at);

  CREATE TABLE IF NOT EXISTS uptime_incidents (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    target_id TEXT NOT NULL,
    target_name TEXT NOT NULL,
    severity TEXT NOT NULL CHECK (severity IN ('DEGRADED','DOWN')),
    started_at INTEGER NOT NULL,
    resolved_at INTEGER,
    duration_seconds INTEGER,
    last_error TEXT
  );
  CREATE UNIQUE INDEX IF NOT EXISTS idx_uptime_incidents_one_open
    ON uptime_incidents(target_id) WHERE resolved_at IS NULL;

  CREATE TABLE IF NOT EXISTS upstream_oauth_clients (
    server_id TEXT PRIMARY KEY, issuer TEXT NOT NULL, client_id TEXT NOT NULL,
    client_secret_enc TEXT,
    token_endpoint_auth_method TEXT NOT NULL DEFAULT 'none'
      CHECK (token_endpoint_auth_method IN ('none','client_secret_basic','client_secret_post')),
    authorization_endpoint TEXT NOT NULL, token_endpoint TEXT NOT NULL,
    registration_endpoint TEXT, revocation_endpoint TEXT, scope TEXT, resource TEXT,
    redirect_uri TEXT NOT NULL, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL
  );
  CREATE TABLE IF NOT EXISTS upstream_oauth_tokens (
    server_id TEXT PRIMARY KEY, access_token_enc TEXT NOT NULL, refresh_token_enc TEXT,
    token_type TEXT NOT NULL DEFAULT 'Bearer', expires_at INTEGER, scope TEXT,
    obtained_at INTEGER NOT NULL, updated_at INTEGER NOT NULL,
    refresh_failures INTEGER NOT NULL DEFAULT 0, last_error_code TEXT, last_error_at INTEGER
  );
  CREATE TABLE IF NOT EXISTS upstream_oauth_pending (
    state_hash TEXT PRIMARY KEY, server_id TEXT NOT NULL, issuer TEXT NOT NULL,
    code_verifier_enc TEXT NOT NULL, nonce_hash TEXT, redirect_uri TEXT NOT NULL,
    created_at INTEGER NOT NULL, expires_at INTEGER NOT NULL, consumed_at INTEGER
  );
  CREATE INDEX IF NOT EXISTS idx_upstream_oauth_pending_expiry ON upstream_oauth_pending(expires_at);
  CREATE INDEX IF NOT EXISTS idx_upstream_oauth_pending_server ON upstream_oauth_pending(server_id);

";

fn ensure_column(conn: &Connection, table: &str, column: &str, col_def: &str) -> Result<(), String> {
    let mut stmt = conn
        .prepare(&format!("PRAGMA table_info({table})"))
        .map_err(|e| format!("pragma table_info({table}) failed: {e}"))?;
    let exists = stmt
        .query_map([], |row| row.get::<_, String>(1))
        .map_err(|e| format!("read table_info({table}) failed: {e}"))?
        .flatten()
        .any(|name| name == column);
    if !exists {
        conn.execute(
            &format!("ALTER TABLE {table} ADD COLUMN {column} {col_def}"),
            [],
        )
        .map_err(|e| format!("alter table {table} add {column} failed: {e}"))?;
    }
    Ok(())
}

pub fn run_migrations(conn: &Connection) -> Result<(), String> {
    ensure_column(conn, "artifacts", "client_id", "TEXT")?;
    ensure_column(conn, "audit_logs", "output_meta_json", "TEXT")?;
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

        // Verify GatewayRuntimeConfig persistence
        let mut cfg = GatewayRuntimeConfig::load_from_db(&conn, Some("https://aimcp.biezz.my.id"));
        let patch: Map<String, Value> = serde_json::from_value(serde_json::json!({
            "mcp_max_sessions": 2500,
            "mcp_max_sessions_per_client": 25,
            "mcp_max_parallel_calls": 48,
            "oauth_dcr_enabled": true,
            "output_char_limit": 24000
        }))
        .unwrap();
        cfg.apply_patch(&conn, &patch, Some("https://aimcp.biezz.my.id"))
            .unwrap();

        let reloaded =
            GatewayRuntimeConfig::load_from_db(&conn, Some("https://aimcp.biezz.my.id"));
        assert_eq!(reloaded.mcp_max_sessions, 2500);
        assert_eq!(reloaded.mcp_max_sessions_per_client, 25);
        assert_eq!(reloaded.mcp_max_parallel_calls, 48);
        assert!(reloaded.oauth_dcr_enabled);
        assert_eq!(reloaded.output_char_limit, 24000);
    }

    #[test]
    fn schema_v11_upstream_oauth_tables_and_idempotent() {
        let conn = init_database(&DatabaseConfig { db_path: None, in_memory: true }).unwrap();
        let ver: i32 = conn.pragma_query_value(None, "user_version", |r| r.get(0)).unwrap();
        assert_eq!(ver, 11);
        for t in ["upstream_oauth_clients","upstream_oauth_tokens","upstream_oauth_pending"] {
            let n: i64 = conn.query_row("SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name=?1", params![t], |r| r.get(0)).unwrap();
            assert_eq!(n, 1);
        }
        run_migrations(&conn).unwrap();
    }
}
