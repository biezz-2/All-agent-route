//! Wave 3 + Wave 4 port of OmniGate Dashboard SPA, login/logout session lifecycle,
//! all `/dashboard/api/*` endpoints, and shared admin DB helpers from
//! `src/transport/dashboard.ts` and `src/core/gateway.ts`.

#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::fs;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::Response;
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::builtin::collect_system_info;
use crate::gateway::{self, assert_identifier_component, parse_tool_id};
use crate::guards::{is_https_request, json_serialize_response};
use crate::oauth::{self, is_allowed_redirect_uri, redirect_response};
use crate::security::{ToolTier, sha256_hex};

pub const DASHBOARD_COOKIE_NAME: &str = "ogn_dash";
pub const SESSION_TTL_MS: i64 = 12 * 60 * 60 * 1000; // 12 hours

#[derive(Debug, Clone)]
pub struct DashboardSession {
    pub client_id: String,
    pub client_name: String,
}

#[derive(Serialize)]
struct DashboardAuthError {
    error: &'static str,
    message: &'static str,
}

fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn random_secret_token(prefix: &str) -> String {
    format!(
        "{prefix}{}{}",
        Uuid::new_v4().simple(),
        Uuid::new_v4().simple()
    )
}

fn parse_cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let raw = headers.get(header::COOKIE)?.to_str().ok()?;
    for part in raw.split(';') {
        let trimmed = part.trim();
        if let Some((k, v)) = trimmed.split_once('=')
            && k.trim() == name
        {
            let val = v.trim();
            if !val.is_empty() {
                return Some(val);
            }
        }
    }
    None
}

pub fn get_dashboard_session(conn: &Connection, headers: &HeaderMap) -> Option<DashboardSession> {
    let raw_cookie = parse_cookie(headers, DASHBOARD_COOKIE_NAME)?;
    let token_hash = sha256_hex(raw_cookie.as_bytes());
    let now_ms = now_epoch_ms();

    let row: Option<(String, String, i64)> = conn
        .query_row(
            "SELECT client_id, client_name, expires_at FROM dashboard_sessions
             WHERE token_hash = ?1",
            params![token_hash],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .ok()
        .flatten();

    let (client_id, client_name, expires_at) = row?;
    if expires_at <= now_ms {
        let _ = conn.execute(
            "DELETE FROM dashboard_sessions WHERE token_hash = ?1",
            params![token_hash],
        );
        return None;
    }

    Some(DashboardSession {
        client_id,
        client_name,
    })
}

pub fn create_dashboard_session(
    conn: &Connection,
    client_id: &str,
    client_name: &str,
) -> Result<String, String> {
    let token = random_secret_token("ogs_");
    let token_hash = sha256_hex(token.as_bytes());
    let expires_at = now_epoch_ms() + SESSION_TTL_MS;
    conn.execute(
        "INSERT INTO dashboard_sessions (token_hash, client_id, client_name, expires_at)
         VALUES (?1, ?2, ?3, ?4)",
        params![token_hash, client_id, client_name, expires_at],
    )
    .map_err(|e| format!("create_dashboard_session failed: {e}"))?;
    Ok(token)
}

pub fn delete_dashboard_session(conn: &Connection, raw_token: &str) {
    let token_hash = sha256_hex(raw_token.as_bytes());
    let _ = conn.execute(
        "DELETE FROM dashboard_sessions WHERE token_hash = ?1",
        params![token_hash],
    );
}

pub fn prune_expired_sessions(conn: &Connection) {
    let _ = conn.execute(
        "DELETE FROM dashboard_sessions WHERE expires_at <= ?1",
        params![now_epoch_ms()],
    );
}

pub fn verify_admin_token(conn: &Connection, raw_token: &str) -> Option<(String, String)> {
    let trimmed = raw_token.trim();
    if trimmed.is_empty() {
        return None;
    }
    let token_hash = sha256_hex(trimmed.as_bytes());
    let row: Option<(String, String, String)> = conn
        .query_row(
            "SELECT id, client_name, permissions FROM client_tokens WHERE token_hash = ?1",
            params![token_hash],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .ok()
        .flatten();

    let (id, name, perms_raw) = row?;
    let is_admin = perms_raw
        .split(|c: char| c.is_whitespace() || c == ',')
        .any(|p| p.trim().eq_ignore_ascii_case("ADMIN"));
    if !is_admin {
        return None;
    }
    let _ = conn.execute(
        "UPDATE client_tokens SET last_used_at = CURRENT_TIMESTAMP WHERE id = ?1",
        params![id],
    );
    Some((id, name))
}

/// Sanitizes post-login `next` redirect target: strictly same-origin relative path.
pub fn sanitize_next_path(value: Option<&str>) -> String {
    let Some(raw) = value else {
        return "/".to_string();
    };
    let v = raw.trim();
    if !v.starts_with('/') || v.starts_with("//") {
        return "/".to_string();
    }
    if v.bytes().any(|b| b <= 0x1f || b == 0x7f || b == b'\\') {
        return "/".to_string();
    }
    v.to_string()
}

pub fn cookie_header(
    headers: &HeaderMap,
    public_url: Option<&str>,
    value: &str,
    max_age_sec: i64,
) -> String {
    let secure = if is_https_request(headers, public_url) {
        "; Secure"
    } else {
        ""
    };
    format!(
        "{DASHBOARD_COOKIE_NAME}={value}; HttpOnly; SameSite=Lax; Path=/; Max-Age={max_age_sec}{secure}"
    )
}

pub fn dashboard_unauth_response() -> Response {
    json_serialize_response(
        StatusCode::UNAUTHORIZED,
        &DashboardAuthError {
            error: "E_DASHBOARD_AUTH",
            message: "Dashboard session required.",
        },
    )
}

pub fn html_response(html: String) -> Response {
    Response::builder()
        .status(StatusCode::OK)
        .header(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/html; charset=utf-8"),
        )
        .body(Body::from(html))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

// ---------------------------------------------------------------------------
// Login / Logout / Root handlers
// ---------------------------------------------------------------------------

pub fn handle_root(
    conn: &Connection,
    headers: &HeaderMap,
    public_url: Option<&str>,
    version: &str,
) -> Response {
    if get_dashboard_session(conn, headers).is_some() {
        let label = public_url
            .filter(|s| !s.is_empty())
            .or_else(|| headers.get(header::HOST).and_then(|v| v.to_str().ok()))
            .unwrap_or("");
        return html_response(app_html(label));
    }
    html_response(login_html(version))
}

pub fn handle_login_get(
    conn: &Connection,
    headers: &HeaderMap,
    query: &HashMap<String, String>,
    version: &str,
) -> Response {
    if get_dashboard_session(conn, headers).is_some() {
        let next = sanitize_next_path(query.get("next").map(String::as_str));
        return redirect_response(&next);
    }
    html_response(login_html(version))
}

pub fn handle_login_post(
    conn: &Connection,
    headers: &HeaderMap,
    query: &HashMap<String, String>,
    body_bytes: &[u8],
    public_url: Option<&str>,
) -> Response {
    let parsed = oauth::parse_form_or_json_body(headers, body_bytes);
    let token = parsed.get("token").map(|s| s.trim()).unwrap_or("");

    let Some((client_id, client_name)) = verify_admin_token(conn, token) else {
        return json_serialize_response(
            StatusCode::UNAUTHORIZED,
            &DashboardAuthError {
                error: "E_DASHBOARD_AUTH",
                message: "Invalid admin token.",
            },
        );
    };

    let Ok(session_token) = create_dashboard_session(conn, &client_id, &client_name) else {
        return json_serialize_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &json!({ "error": "E_INTERNAL", "message": "Failed to create dashboard session." }),
        );
    };

    let next_raw = parsed
        .get("next")
        .map(String::as_str)
        .filter(|s| !s.is_empty())
        .or_else(|| query.get("next").map(String::as_str));
    let next = sanitize_next_path(next_raw);

    let mut resp = json_serialize_response(
        StatusCode::OK,
        &json!({ "ok": true, "client": client_name, "next": next }),
    );
    let cookie = cookie_header(headers, public_url, &session_token, SESSION_TTL_MS / 1000);
    if let Ok(hv) = HeaderValue::from_str(&cookie) {
        resp.headers_mut().insert(header::SET_COOKIE, hv);
    }
    resp
}

pub fn handle_logout_post(
    conn: &Connection,
    headers: &HeaderMap,
    public_url: Option<&str>,
) -> Response {
    if let Some(raw_cookie) = parse_cookie(headers, DASHBOARD_COOKIE_NAME) {
        delete_dashboard_session(conn, raw_cookie);
    }
    let mut resp = redirect_response("/");
    let cookie = cookie_header(headers, public_url, "", 0);
    if let Ok(hv) = HeaderValue::from_str(&cookie) {
        resp.headers_mut().insert(header::SET_COOKIE, hv);
    }
    resp
}

// ---------------------------------------------------------------------------
// Shared Admin / Dashboard DB Operations
// ---------------------------------------------------------------------------

pub fn approve_tool(
    conn: &Connection,
    tool_id: &str,
    assigned_tier: Option<ToolTier>,
) -> Result<(), String> {
    let (srv, name) = parse_tool_id(tool_id)?;
    let canonical_id = format!("{srv}::{name}");
    let existing: Option<(String, Option<String>, Option<i64>)> = conn
        .query_row(
            "SELECT status, pending_hash, tier FROM tools WHERE id = ?1",
            params![canonical_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(|e| format!("tools lookup failed: {e}"))?;

    let Some((status, pending_hash, existing_tier)) = existing else {
        return Err(format!("Tool '{canonical_id}' not found."));
    };
    let Some(ph) = pending_hash.filter(|s| !s.is_empty()) else {
        return Err(format!(
            "Tool '{tool_id}' is not awaiting approval (status='{status}', pending_hash=null)."
        ));
    };
    if status != "PENDING_APPROVAL" && status != "LOCKED_PENDING_REVIEW" {
        return Err(format!(
            "Tool '{tool_id}' is not awaiting approval (status='{status}', pending_hash={ph})."
        ));
    }

    let tier_to_set = match assigned_tier {
        Some(t) => t as i64,
        None => existing_tier.unwrap_or(1),
    };

    conn.execute(
        "UPDATE tools SET
           approved_hash = pending_hash,
           description_full = COALESCE(pending_description_full, description_full),
           description_compact = COALESCE(pending_description_compact, description_compact),
           schema_json = COALESCE(pending_schema_json, schema_json),
           annotations_json = COALESCE(pending_annotations_json, annotations_json),
           pending_hash = NULL,
           pending_schema_json = NULL,
           pending_description_full = NULL,
           pending_description_compact = NULL,
           pending_annotations_json = NULL,
           schema_diff_json = NULL,
           status = 'ACTIVE',
           is_enabled = 1,
           tier = ?1,
           updated_at = CURRENT_TIMESTAMP
         WHERE id = ?2",
        params![tier_to_set, canonical_id],
    )
    .map_err(|e| format!("approve_tool update failed: {e}"))?;

    let mut audit_args = Map::new();
    audit_args.insert("approved_hash".into(), Value::String(ph));
    audit_args.insert("tier".into(), Value::from(tier_to_set));
    let _ = gateway::log_audit(
        conn,
        "system",
        None,
        Some(&canonical_id),
        "ADMIN",
        &audit_args,
        "SUCCESS",
        0.0,
        None,
        None,
    );
    Ok(())
}

pub fn reject_tool(conn: &Connection, tool_id: &str) -> Result<bool, String> {
    let changed = conn
        .execute(
            "UPDATE tools SET status = 'REJECTED', is_enabled = 0, pending_hash = NULL,
             updated_at = CURRENT_TIMESTAMP WHERE id = ?1",
            params![tool_id],
        )
        .map_err(|e| format!("reject_tool failed: {e}"))?;
    Ok(changed > 0)
}

pub fn list_tier2_approvals(conn: &Connection, status: Option<&str>) -> Result<Vec<Value>, String> {
    let now = now_epoch_ms();
    let _ = conn.execute(
        "UPDATE pending_approvals SET status = 'EXPIRED'
         WHERE status IN ('PENDING', 'APPROVED') AND expires_at <= ?1",
        params![now],
    );

    const VALID: &[&str] = &["PENDING", "APPROVED", "REJECTED", "CONSUMED", "EXPIRED"];
    if let Some(st) = status
        && !VALID.contains(&st)
    {
        return Err(format!(
            "E_INVALID_APPROVAL_STATUS: status must be one of {}.",
            VALID.join(", ")
        ));
    }

    let map_row = |r: &rusqlite::Row<'_>| -> rusqlite::Result<Value> {
        Ok(json!({
            "id": r.get::<_, String>(0)?,
            "client_id": r.get::<_, String>(1)?,
            "tool_id": r.get::<_, String>(2)?,
            "args_hash": r.get::<_, String>(3)?,
            "masked_args_json": r.get::<_, Option<String>>(4)?,
            "status": r.get::<_, String>(5)?,
            "expires_at": r.get::<_, i64>(6)?,
            "decided_by": r.get::<_, Option<String>>(7)?,
            "decided_at": r.get::<_, Option<String>>(8)?,
            "created_at": r.get::<_, Option<String>>(9)?,
        }))
    };

    let mut out = Vec::new();
    if let Some(st) = status {
        let mut stmt = conn
            .prepare(
                "SELECT id, client_id, tool_id, args_hash, masked_args_json, status,
                        expires_at, decided_by, decided_at, created_at
                 FROM pending_approvals WHERE status = ?1
                 ORDER BY created_at DESC, id DESC LIMIT 200",
            )
            .map_err(|e| format!("list_tier2_approvals query failed: {e}"))?;
        let rows = stmt
            .query_map(params![st], map_row)
            .map_err(|e| format!("list_tier2_approvals map failed: {e}"))?;
        for row in rows.flatten() {
            out.push(row);
        }
    } else {
        let mut stmt = conn
            .prepare(
                "SELECT id, client_id, tool_id, args_hash, masked_args_json, status,
                        expires_at, decided_by, decided_at, created_at
                 FROM pending_approvals
                 ORDER BY created_at DESC, id DESC LIMIT 200",
            )
            .map_err(|e| format!("list_tier2_approvals query failed: {e}"))?;
        let rows = stmt
            .query_map([], map_row)
            .map_err(|e| format!("list_tier2_approvals map failed: {e}"))?;
        for row in rows.flatten() {
            out.push(row);
        }
    }
    Ok(out)
}

pub fn approval_exists(conn: &Connection, id: &str) -> bool {
    conn.query_row(
        "SELECT 1 FROM pending_approvals WHERE id = ?1",
        params![id],
        |r| r.get::<_, i64>(0),
    )
    .optional()
    .ok()
    .flatten()
    .is_some()
}

pub fn list_client_grants(conn: &Connection, client_id: Option<&str>) -> Vec<Value> {
    let map_row = |r: &rusqlite::Row<'_>| -> rusqlite::Result<Value> {
        Ok(json!({
            "id": r.get::<_, String>(0)?,
            "client_id": r.get::<_, String>(1)?,
            "server_pattern": r.get::<_, String>(2)?,
            "max_tier": r.get::<_, i64>(3)?,
            "created_at": r.get::<_, Option<String>>(4)?,
        }))
    };

    let mut out = Vec::new();
    if let Some(cid) = client_id {
        if let Ok(mut stmt) = conn.prepare(
            "SELECT id, client_id, server_pattern, max_tier, created_at
             FROM client_grants WHERE client_id = ?1 ORDER BY server_pattern",
        ) && let Ok(rows) = stmt.query_map(params![cid], map_row)
        {
            for r in rows.flatten() {
                out.push(r);
            }
        }
    } else if let Ok(mut stmt) = conn.prepare(
        "SELECT id, client_id, server_pattern, max_tier, created_at
         FROM client_grants ORDER BY client_id, server_pattern",
    ) && let Ok(rows) = stmt.query_map([], map_row)
    {
        for r in rows.flatten() {
            out.push(r);
        }
    }
    out
}

pub fn upsert_client_grant(
    conn: &Connection,
    client_id: &str,
    server_pattern: &str,
    max_tier: i64,
) -> Result<(), String> {
    if ToolTier::from_i64(max_tier).is_none() {
        return Err(format!(
            "E_INVALID_TIER: max_tier must be 0, 1, or 2 (got {max_tier})."
        ));
    }
    if server_pattern.is_empty() || server_pattern.len() > 256 {
        return Err("E_INVALID_GRANT_PATTERN: server_pattern must be 1-256 chars.".into());
    }
    let cid = client_id.trim();
    if cid.is_empty() {
        return Err("E_INVALID_GRANT: client_id must be non-empty.".into());
    }
    conn.execute(
        "INSERT INTO client_grants (id, client_id, server_pattern, max_tier)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(client_id, server_pattern)
         DO UPDATE SET max_tier = excluded.max_tier",
        params![Uuid::new_v4().to_string(), cid, server_pattern, max_tier],
    )
    .map_err(|e| format!("upsert_client_grant failed: {e}"))?;
    Ok(())
}

pub fn delete_client_grant_by_id(conn: &Connection, id: &str) -> Result<bool, String> {
    let changed = conn
        .execute("DELETE FROM client_grants WHERE id = ?1", params![id])
        .map_err(|e| format!("delete_client_grant_by_id failed: {e}"))?;
    Ok(changed > 0)
}

// ---------------------------------------------------------------------------
// Dashboard API Data Collectors
// ---------------------------------------------------------------------------

pub fn collect_overview(
    conn: &Connection,
    version: &str,
    transport: &str,
    uptime_seconds: u64,
    mcp_sessions: usize,
) -> Value {
    let mut by_status: HashMap<String, i64> = HashMap::new();
    let mut total = 0i64;
    if let Ok(mut stmt) = conn.prepare("SELECT status FROM servers")
        && let Ok(rows) = stmt.query_map([], |r| r.get::<_, String>(0))
    {
        for st in rows.flatten() {
            total += 1;
            *by_status.entry(st).or_insert(0) += 1;
        }
    }

    let active = *by_status.get("ACTIVE").unwrap_or(&0);
    let degraded = *by_status.get("DEGRADED").unwrap_or(&0);
    let down = *by_status.get("DOWN").unwrap_or(&0) + *by_status.get("DISABLED").unwrap_or(&0);

    let tools_total: i64 = conn
        .query_row("SELECT COUNT(*) FROM tools", [], |r| r.get(0))
        .unwrap_or(0);
    let tools_enabled: i64 = conn
        .query_row("SELECT COUNT(*) FROM tools WHERE is_enabled = 1", [], |r| {
            r.get(0)
        })
        .unwrap_or(0);
    let oauth_clients: i64 = conn
        .query_row("SELECT COUNT(*) FROM oauth_clients", [], |r| r.get(0))
        .unwrap_or(0);
    let audit_24h: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM audit_logs WHERE created_at >= datetime('now', '-24 hours')",
            [],
            |r| r.get(0),
        )
        .unwrap_or(0);

    let hostname = fs::read_to_string("/etc/hostname")
        .map(|s| s.trim().to_string())
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| std::env::var("HOSTNAME").ok())
        .unwrap_or_else(|| "localhost".to_string());

    json!({
        "version": version,
        "transport": transport,
        "uptime_seconds": uptime_seconds,
        "hostname": hostname,
        "servers": {
            "total": total,
            "active": active,
            "degraded": degraded,
            "down": down,
            "by_status": by_status,
        },
        "tools": {
            "total": tools_total,
            "enabled": tools_enabled,
        },
        "oauth_clients": oauth_clients,
        "audit_24h": audit_24h,
        "mcp_sessions": mcp_sessions,
    })
}

pub fn collect_upstreams(conn: &Connection) -> Vec<Value> {
    let mut last_by_server: HashMap<String, Value> = HashMap::new();
    if let Ok(mut stmt) = conn.prepare(
        "SELECT tool_id, status, latency_ms, created_at
         FROM audit_logs ORDER BY created_at DESC LIMIT 500",
    ) && let Ok(rows) = stmt.query_map([], |r| {
        Ok((
            r.get::<_, Option<String>>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, f64>(2)?,
            r.get::<_, String>(3)?,
        ))
    }) {
        for (tool_id_opt, status, latency_ms, created_at) in rows.flatten() {
            if let Some(tool_id) = tool_id_opt
                && let Some(srv) = tool_id.split("::").next()
                && !last_by_server.contains_key(srv)
            {
                last_by_server.insert(
                    srv.to_string(),
                    json!({
                        "status": status,
                        "latency_ms": latency_ms,
                        "created_at": created_at,
                    }),
                );
            }
        }
    }

    let mut out = Vec::new();
    if let Ok(mut stmt) = conn.prepare(
        "SELECT s.id, s.display_name, s.transport, s.status, s.url, s.updated_at,
                (SELECT COUNT(*) FROM tools t WHERE t.server_id = s.id) AS tools_count,
                (SELECT COUNT(*) FROM tools t WHERE t.server_id = s.id AND t.is_enabled = 1) AS tools_enabled
         FROM servers s ORDER BY s.display_name",
    ) && let Ok(rows) = stmt.query_map([], |r| {
        let id: String = r.get(0)?;
        let last_call = last_by_server.get(&id).cloned().unwrap_or(Value::Null);
        Ok(json!({
            "id": id,
            "display_name": r.get::<_, String>(1)?,
            "transport": r.get::<_, String>(2)?,
            "status": r.get::<_, String>(3)?,
            "url": r.get::<_, Option<String>>(4)?,
            "updated_at": r.get::<_, Option<String>>(5)?,
            "tools_count": r.get::<_, i64>(6)?,
            "tools_enabled": r.get::<_, i64>(7)?,
            "last_call": last_call,
        }))
    }) {
        for row in rows.flatten() {
            out.push(row);
        }
    }
    out
}

fn collect_root_disk() -> Value {
    let Ok(out) = std::process::Command::new("df")
        .args(["-B1", "--output=size,avail", "/"])
        .output()
    else {
        return Value::Null;
    };
    if !out.status.success() {
        return Value::Null;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let Some(line) = text.lines().nth(1) else {
        return Value::Null;
    };
    let mut nums = line
        .split_whitespace()
        .filter_map(|s| s.parse::<u64>().ok());
    match (nums.next(), nums.next()) {
        (Some(total_bytes), Some(free_bytes)) if total_bytes > 0 => {
            json!({ "total_bytes": total_bytes, "free_bytes": free_bytes })
        }
        _ => Value::Null,
    }
}

pub fn collect_system() -> Value {
    let mut info = collect_system_info();
    let release = fs::read_to_string("/proc/sys/kernel/osrelease")
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|_| "unknown".to_string());
    if let Some(obj) = info.as_object_mut() {
        obj.insert("release".into(), Value::String(release));
        obj.insert(
            "node".into(),
            Value::String(format!("rust-omnigate/{}", env!("CARGO_PKG_VERSION"))),
        );
        obj.insert("disk".into(), collect_root_disk());
    }
    info
}

fn escape_like(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 2);
    out.push('%');
    for ch in raw.chars() {
        if matches!(ch, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(ch);
    }
    out.push('%');
    out
}

pub fn collect_tools(conn: &Connection, q: Option<&str>, limit: i64) -> Vec<Value> {
    let eff_limit = limit.clamp(1, 1000);
    let map_row = |r: &rusqlite::Row<'_>| -> rusqlite::Result<Value> {
        Ok(json!({
            "id": r.get::<_, String>(0)?,
            "server_id": r.get::<_, String>(1)?,
            "name": r.get::<_, String>(2)?,
            "tier": r.get::<_, Option<i64>>(3)?,
            "status": r.get::<_, String>(4)?,
            "is_enabled": r.get::<_, i64>(5)?,
            "description_compact": r.get::<_, String>(6)?,
            "updated_at": r.get::<_, Option<String>>(7)?,
        }))
    };

    let mut out = Vec::new();
    if let Some(query) = q.map(str::trim).filter(|s| !s.is_empty()) {
        let like = escape_like(query);
        if let Ok(mut stmt) = conn.prepare(
            "SELECT t.id, t.server_id, t.name, t.tier, t.status, t.is_enabled,
                    t.description_compact, t.updated_at
             FROM tools t
             WHERE t.name LIKE ?1 ESCAPE '\\'
                OR t.description_compact LIKE ?1 ESCAPE '\\'
                OR t.server_id LIKE ?1 ESCAPE '\\'
             ORDER BY t.server_id, t.name LIMIT ?2",
        ) && let Ok(rows) = stmt.query_map(params![like, eff_limit], map_row)
        {
            for r in rows.flatten() {
                out.push(r);
            }
        }
    } else if let Ok(mut stmt) = conn.prepare(
        "SELECT t.id, t.server_id, t.name, t.tier, t.status, t.is_enabled,
                t.description_compact, t.updated_at
         FROM tools t ORDER BY t.server_id, t.name LIMIT ?1",
    ) && let Ok(rows) = stmt.query_map(params![eff_limit], map_row)
    {
        for r in rows.flatten() {
            out.push(r);
        }
    }
    out
}

pub fn collect_audit(conn: &Connection, limit: i64) -> Vec<Value> {
    let eff_limit = limit.clamp(1, 200);
    let mut out = Vec::new();
    if let Ok(mut stmt) = conn.prepare(
        "SELECT a.id, a.created_at, a.client_id, ct.client_name, a.tool_id,
                a.status, a.latency_ms, a.action_tier
         FROM audit_logs a
         LEFT JOIN client_tokens ct ON ct.id = a.client_id
         ORDER BY a.created_at DESC LIMIT ?1",
    ) && let Ok(rows) = stmt.query_map(params![eff_limit], |r| {
        Ok(json!({
            "id": r.get::<_, String>(0)?,
            "created_at": r.get::<_, Option<String>>(1)?,
            "client_id": r.get::<_, Option<String>>(2)?,
            "client_name": r.get::<_, Option<String>>(3)?,
            "tool_id": r.get::<_, Option<String>>(4)?,
            "status": r.get::<_, String>(5)?,
            "latency_ms": r.get::<_, f64>(6)?,
            "action_tier": r.get::<_, String>(7)?,
        }))
    }) {
        for r in rows.flatten() {
            out.push(r);
        }
    }
    out
}

pub fn collect_oauth_clients(conn: &Connection) -> Vec<Value> {
    let mut out = Vec::new();
    if let Ok(mut stmt) = conn.prepare(
        "SELECT client_id, client_name, redirect_uris, grant_types, created_at
         FROM oauth_clients ORDER BY created_at DESC",
    ) && let Ok(rows) = stmt.query_map([], |r| {
        let uris_raw: String = r.get(2)?;
        let redirect_uris: Vec<String> = serde_json::from_str::<Value>(&uris_raw)
            .ok()
            .and_then(|v| v.as_array().cloned())
            .map(|arr| {
                arr.into_iter()
                    .filter_map(|x| x.as_str().map(ToString::to_string))
                    .collect()
            })
            .unwrap_or_default();
        Ok(json!({
            "client_id": r.get::<_, String>(0)?,
            "client_name": r.get::<_, Option<String>>(1)?,
            "redirect_uris": redirect_uris,
            "grant_types": r.get::<_, Option<String>>(3)?,
            "created_at": r.get::<_, Option<String>>(4)?,
        }))
    }) {
        for r in rows.flatten() {
            out.push(r);
        }
    }
    out
}

pub fn create_oauth_client_dashboard(conn: &Connection, body_bytes: &[u8]) -> Response {
    let input: Value = serde_json::from_slice(body_bytes).unwrap_or(Value::Null);
    let redirect_uris: Vec<String> = match input.get("redirect_uris") {
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .collect(),
        Some(Value::String(s)) => s
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(ToString::to_string)
            .collect(),
        _ => Vec::new(),
    };
    if redirect_uris.is_empty() {
        return json_serialize_response(
            StatusCode::BAD_REQUEST,
            &json!({
                "error": "invalid_redirect_uri",
                "error_description": "redirect_uris must be a non-empty array of URIs."
            }),
        );
    }
    for uri in &redirect_uris {
        if !is_allowed_redirect_uri(uri) {
            return json_serialize_response(
                StatusCode::BAD_REQUEST,
                &json!({
                    "error": "invalid_redirect_uri",
                    "error_description": format!("redirect_uri http: hanya diizinkan untuk loopback: {uri}")
                }),
            );
        }
    }

    let client_id = random_secret_token("oc_");
    let client_name = input
        .get("client_name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(200).collect::<String>())
        .unwrap_or_else(|| client_id.clone());
    let auth_method = input
        .get("token_endpoint_auth_method")
        .and_then(Value::as_str)
        .filter(|m| matches!(*m, "none" | "client_secret_post" | "client_secret_basic"))
        .unwrap_or("client_secret_post")
        .to_string();
    let grant_types: Vec<String> = match input.get("grant_types") {
        Some(Value::Array(arr)) => {
            let v: Vec<String> = arr
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .collect();
            if v.is_empty() {
                vec![
                    "authorization_code".into(),
                    "client_credentials".into(),
                    "refresh_token".into(),
                ]
            } else {
                v
            }
        }
        Some(Value::String(s)) => {
            let v: Vec<String> = s
                .split(',')
                .map(str::trim)
                .filter(|g| !g.is_empty())
                .map(ToString::to_string)
                .collect();
            if v.is_empty() {
                vec![
                    "authorization_code".into(),
                    "client_credentials".into(),
                    "refresh_token".into(),
                ]
            } else {
                v
            }
        }
        _ => vec![
            "authorization_code".into(),
            "client_credentials".into(),
            "refresh_token".into(),
        ],
    };

    let client_secret = (auth_method != "none").then(|| random_secret_token("ocs_"));
    let secret_hash = client_secret.as_deref().map(|s| sha256_hex(s.as_bytes()));
    let redirect_json = serde_json::to_string(&redirect_uris).unwrap_or_else(|_| "[]".into());

    if let Err(e) = conn.execute(
        "INSERT INTO oauth_clients
         (client_id, client_secret_hash, client_name, redirect_uris, grant_types, token_endpoint_auth_method)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            client_id,
            secret_hash,
            client_name,
            redirect_json,
            grant_types.join(","),
            auth_method,
        ],
    ) {
        return json_serialize_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &json!({ "error": "server_error", "error_description": format!("Failed to persist OAuth client: {e}") }),
        );
    }

    let mut payload = json!({
        "client_id": client_id,
        "client_name": client_name,
        "redirect_uris": redirect_uris,
        "grant_types": grant_types,
        "token_endpoint_auth_method": auth_method,
    });
    if let Some(sec) = client_secret
        && let Some(obj) = payload.as_object_mut()
    {
        obj.insert("client_secret".into(), Value::String(sec));
    }
    json_serialize_response(StatusCode::CREATED, &payload)
}

pub fn delete_oauth_client_dashboard(conn: &Connection, client_id: &str) -> Response {
    let changed = conn
        .execute(
            "DELETE FROM oauth_clients WHERE client_id = ?1",
            params![client_id],
        )
        .unwrap_or(0);
    if changed == 0 {
        return json_serialize_response(
            StatusCode::NOT_FOUND,
            &json!({ "error": "E_NOT_FOUND", "message": "OAuth client tidak ditemukan." }),
        );
    }
    let _ = conn.execute(
        "DELETE FROM oauth_tokens WHERE client_id = ?1",
        params![client_id],
    );
    let _ = conn.execute(
        "DELETE FROM oauth_codes WHERE client_id = ?1",
        params![client_id],
    );
    json_serialize_response(
        StatusCode::OK,
        &json!({ "ok": true, "client_id": client_id }),
    )
}

pub fn validate_server_id_param(id: &str) -> Result<&str, String> {
    assert_identifier_component(id, "server ID")
}

// ---------------------------------------------------------------------------
// HTML Templates — Login & Dashboard SPA (Blocks Flat Kinetic UI)
// ---------------------------------------------------------------------------

pub fn login_html(version: &str) -> String {
    format!(
        r#"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>OMNIGATE // LOGIN</title>
<link rel="preconnect" href="https://fonts.googleapis.com">
<link href="https://fonts.googleapis.com/css2?family=Inter+Tight:wght@300;500;700&family=JetBrains+Mono:wght@500;700&display=swap" rel="stylesheet">
<style>
:root{{
  --ink:#111111; --bone:#F3F0E6; --paper:#E6E4DE; --ghost:#1C1C1B;
  --rule-dark:#3A3A38;
  --c1:#F4F03A; --c4:#FF5A14; --mint:#B9F0C6; --blue:#6E8BFF;
}}
*{{margin:0;padding:0;box-sizing:border-box;border-radius:0}}
html,body{{background:var(--ink);color:var(--bone);font-family:'Inter Tight',system-ui,sans-serif}}
body{{min-height:100vh;display:grid;place-items:center;padding:32px}}
.card{{width:100%;max-width:520px;background:var(--paper);color:var(--ink);border:3px solid var(--bone);padding:48px 40px}}
.kicker{{font-family:'JetBrains Mono',monospace;font-size:11px;letter-spacing:.12em;text-transform:uppercase;color:var(--ink);opacity:.6;margin-bottom:24px}}
h1{{font-weight:300;font-size:clamp(40px,8vw,64px);line-height:.95;letter-spacing:-0.03em;text-transform:uppercase}}
h1 em{{font-style:normal;color:var(--c4)}}
.sub{{font-family:'JetBrains Mono',monospace;font-size:11px;letter-spacing:.12em;text-transform:uppercase;margin-top:16px;opacity:.7}}
form{{margin-top:36px;display:flex;flex-direction:column;gap:14px}}
label{{font-family:'JetBrains Mono',monospace;font-size:11px;letter-spacing:.12em;text-transform:uppercase}}
input{{font-family:'JetBrains Mono',monospace;font-size:14px;letter-spacing:.06em;padding:14px 16px;background:var(--bone);border:1.5px solid var(--ink);color:var(--ink);outline:none;width:100%}}
input:focus{{border-color:var(--c4)}}
button{{font-family:'JetBrains Mono',monospace;font-size:13px;font-weight:700;letter-spacing:.12em;text-transform:uppercase;padding:16px;background:var(--c1);color:var(--ink);border:1.5px solid var(--ink);cursor:pointer;transition:transform .12s ease}}
button:hover{{background:var(--ink);color:var(--bone)}}
button:active{{transform:scale(.96)}}
.err{{font-family:'JetBrains Mono',monospace;font-size:11px;letter-spacing:.08em;text-transform:uppercase;color:var(--c4);margin-top:14px;min-height:14px}}
.foot{{margin-top:32px;font-family:'JetBrains Mono',monospace;font-size:10px;letter-spacing:.12em;text-transform:uppercase;opacity:.45}}
</style>
</head>
<body>
<main class="card">
  <div class="kicker">OMNIGATE / ADMIN CONSOLE / v{version}</div>
  <h1>GATE<br><em>KEEPER</em></h1>
  <div class="sub">Restricted — admin token required</div>
  <form id="f" autocomplete="off">
    <label for="t">Admin Token</label>
    <input id="t" name="token" type="password" placeholder="ogn_..." required autofocus>
    <button type="submit">ENTER →</button>
    <div class="err" id="err"></div>
  </form>
  <div class="foot">127.0.0.1:8640 · session cookie httponly · 12h ttl</div>
</main>
<script>
document.getElementById('f').addEventListener('submit', async (e) => {{
  e.preventDefault();
  const err = document.getElementById('err');
  err.textContent = '';
  const token = document.getElementById('t').value.trim();
  const next = new URLSearchParams(location.search).get('next') || '';
  const res = await fetch('/login', {{
    method: 'POST',
    headers: {{ 'content-type': 'application/json' }},
    body: JSON.stringify({{ token, next }}),
  }});
  if (res.ok) {{
    const data = await res.json().catch(() => ({{}}));
    location.href = (data && typeof data.next === 'string' && data.next) || '/';
    return;
  }}
  err.textContent = res.status === 401 ? 'INVALID TOKEN — ADMIN ONLY' : 'ERROR ' + res.status;
}});
</script>
</body>
</html>"#
    )
}

fn html_escape_attr(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

pub fn app_html(public_url: &str) -> String {
    APP_HTML_TEMPLATE.replace("__PUBLIC_URL__", &html_escape_attr(public_url))
}

const APP_HTML_TEMPLATE: &str = r##"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>OMNIGATE // DASHBOARD</title>
<link rel="preconnect" href="https://fonts.googleapis.com">
<link href="https://fonts.googleapis.com/css2?family=Inter+Tight:wght@300;400;500;700&family=JetBrains+Mono:wght@400;500;700&display=swap" rel="stylesheet">
<style>
:root{
  --ink:#111111; --bone:#F3F0E6; --paper:#E6E4DE; --ghost:#1C1C1B;
  --rule-dark:#3A3A38;
  --c1:#F4F03A; --c2:#FFA8E4; --c3:#B9B744; --c4:#FF5A14; --c5:#E3A83C;
  --c6:#FF6B57; --lav:#A9A2E0; --mint:#B9F0C6; --blue:#6E8BFF;
  --lime:#D7F246; --cyan:#6BE8F2; --peach:#FFB58A;
}
*{margin:0;padding:0;box-sizing:border-box;border-radius:0}
html{background:var(--ink)}
body{background:var(--ink);color:var(--bone);font-family:'Inter Tight',system-ui,sans-serif;min-height:100vh}
.mono{font-family:'JetBrains Mono',monospace;font-size:11px;letter-spacing:.12em;text-transform:uppercase;font-weight:500}
a{color:inherit}
header{padding:28px 64px 0;display:flex;flex-wrap:wrap;gap:24px;align-items:flex-end;justify-content:space-between;border-bottom:1.5px solid var(--rule-dark)}
.brand h1{font-weight:300;font-size:clamp(34px,5vw,56px);line-height:.92;letter-spacing:-0.03em;text-transform:uppercase}
.brand h1 b{font-weight:300;color:var(--c1)}
.brand .tag{margin-top:10px}
.head-right{display:flex;gap:16px;align-items:center;flex-wrap:wrap}
.pill{border:1.5px solid var(--bone);padding:8px 14px}
.pill b{font-weight:700}
.btn{font-family:'JetBrains Mono',monospace;font-size:11px;font-weight:700;letter-spacing:.12em;text-transform:uppercase;padding:10px 16px;background:transparent;color:var(--bone);border:1.5px solid var(--bone);cursor:pointer;transition:transform .1s ease,background .15s,color .15s;text-decoration:none;display:inline-block}
.btn:hover{background:var(--bone);color:var(--ink)}
.btn:active{transform:scale(.94)}
.btn.solid{background:var(--c1);border-color:var(--c1);color:var(--ink)}
.btn.solid:hover{background:var(--ink);color:var(--bone);border-color:var(--bone)}
.uptime-bar{margin:24px 64px 0}
.uptime-bar .lbl{display:flex;justify-content:space-between;margin-bottom:8px}
.segs{display:flex;gap:3px;height:14px}
.seg{flex:1;background:var(--ghost);border:1px solid var(--rule-dark)}
.seg.on{background:var(--mint)}
main{padding:24px 64px 64px;display:grid;grid-template-columns:repeat(12,1fr);gap:12px}
.block{border:1.5px solid var(--rule-dark);padding:20px;position:relative;overflow:hidden;min-height:150px;display:flex;flex-direction:column;justify-content:space-between}
.block .lbl{color:var(--bone);opacity:.85}
.block .ghost-num{position:absolute;right:8px;bottom:-18px;font-weight:300;font-size:96px;line-height:1;opacity:.08;pointer-events:none;font-variant-numeric:tabular-nums}
.num{font-weight:300;font-size:clamp(44px,6vw,72px);line-height:.9;letter-spacing:-0.03em;font-variant-numeric:tabular-nums}
.sub{font-family:'JetBrains Mono',monospace;font-size:10px;letter-spacing:.12em;text-transform:uppercase;opacity:.65;margin-top:8px}
.b-c1{background:var(--c1);color:var(--ink);border-color:var(--ink)}
.b-c4{background:var(--c4);color:var(--bone);border-color:var(--ink)}
.b-c5{background:var(--c5);color:var(--ink);border-color:var(--ink)}
.b-lav{background:var(--lav);color:var(--ink);border-color:var(--ink)}
.b-mint{background:var(--mint);color:var(--ink);border-color:var(--ink)}
.b-blue{background:var(--blue);color:var(--ink);border-color:var(--ink)}
.b-paper{background:var(--paper);color:var(--ink);border-color:var(--ink)}
.b-ghost{background:var(--ghost);color:var(--bone)}
.b-cyan{background:var(--cyan);color:var(--ink);border-color:var(--ink)}
.b-ink{background:var(--ink);color:var(--bone)}
.span-3{grid-column:span 3}.span-5{grid-column:span 5}.span-7{grid-column:span 7}.span-12{grid-column:span 12}
@media(max-width:1100px){.span-3,.span-5,.span-7{grid-column:span 12}}
@media(max-width:900px){header,main,.uptime-bar{padding-left:20px;padding-right:20px}}
.panel{background:var(--paper);color:var(--ink);border:1.5px solid var(--ink)}
.panel .p-head{display:flex;justify-content:space-between;align-items:center;padding:14px 18px;border-bottom:1.5px solid var(--ink);gap:12px;flex-wrap:wrap}
.panel .p-head h2{font-weight:300;font-size:22px;letter-spacing:-0.02em;text-transform:uppercase}
.scroll{overflow:auto;max-height:420px}
table{width:100%;border-collapse:collapse;font-family:'JetBrains Mono',monospace;font-size:11px;letter-spacing:.06em;text-transform:uppercase}
th{position:sticky;top:0;background:var(--ink);color:var(--bone);text-align:left;padding:10px 14px;font-weight:500;letter-spacing:.12em;z-index:1}
td{padding:9px 14px;border-bottom:1px dashed var(--rule-dark);font-variant-numeric:tabular-nums;white-space:nowrap}
tr:last-child td{border-bottom:none}
tbody tr:hover{background:rgba(17,17,17,.06)}
.swatch{display:inline-block;width:10px;height:10px;margin-right:8px;vertical-align:-1px}
.row-flex{display:flex;align-items:baseline;gap:6px}
.badge{display:inline-block;padding:3px 8px;font-weight:700;font-size:10px;letter-spacing:.1em}
.badge.degraded,.badge.blocked,.badge.warn{background:var(--c5);color:var(--ink)}
.badge.down,.badge.error{background:var(--c4);color:var(--bone)}
.badge.ok{background:var(--mint);color:var(--ink)}
.badge.muted{background:var(--ghost);color:var(--bone)}
.badge.info{background:var(--blue);color:var(--ink)}
input[type=search]{font-family:'JetBrains Mono',monospace;font-size:11px;letter-spacing:.08em;padding:8px 12px;background:var(--bone);border:1.5px solid var(--ink);color:var(--ink);outline:none;text-transform:uppercase;width:220px}
input[type=search]:focus{border-color:var(--c4)}
.empty{padding:32px;text-align:center;font-family:'JetBrains Mono',monospace;font-size:11px;letter-spacing:.12em;text-transform:uppercase;opacity:.5}
.sys-grid{display:grid;grid-template-columns:repeat(auto-fit,minmax(140px,1fr));gap:0}
.sys-cell{padding:14px 18px;border-right:1px dashed var(--rule-dark)}
.sys-cell:last-child{border-right:none}
.sys-cell .k{font-family:'JetBrains Mono',monospace;font-size:10px;letter-spacing:.12em;text-transform:uppercase;opacity:.55}
.sys-cell .v{font-weight:300;font-size:clamp(20px,2.4vw,30px);letter-spacing:-0.02em;margin-top:6px;font-variant-numeric:tabular-nums;word-break:break-all}
.meter{height:10px;background:var(--ghost);border:1px solid var(--rule-dark);margin-top:8px;position:relative}
.meter i{position:absolute;inset:0 auto 0 0;background:var(--c1)}
.meter i.hot{background:var(--c4)}
@keyframes rise{from{transform:scaleY(0);transform-origin:bottom}to{transform:scaleY(1);transform-origin:bottom}}
.rise{animation:rise .45s cubic-bezier(.2,.8,.2,1) both}
.refresh-note{font-family:'JetBrains Mono',monospace;font-size:10px;letter-spacing:.12em;text-transform:uppercase;opacity:.5}
.btn.mini{padding:6px 10px;font-size:10px;border-color:var(--ink);color:var(--ink)}
.btn.mini:hover{background:var(--ink);color:var(--bone)}
.oauth-grid{display:grid;grid-template-columns:1fr 380px}
@media(max-width:1100px){.oauth-grid{grid-template-columns:1fr}}
.oauth-form{border-left:1.5px solid var(--ink);padding:18px;display:flex;flex-direction:column;gap:12px}
.oauth-form h3{font-weight:300;font-size:18px;letter-spacing:-0.01em;text-transform:uppercase}
.oauth-form label{font-family:'JetBrains Mono',monospace;font-size:10px;letter-spacing:.12em;text-transform:uppercase;opacity:.7}
.oauth-form input,.oauth-form textarea{font-family:'JetBrains Mono',monospace;font-size:12px;letter-spacing:.04em;padding:10px 12px;background:var(--bone);border:1.5px solid var(--ink);color:var(--ink);outline:none;width:100%;text-transform:none}
.oauth-form textarea{min-height:96px;resize:vertical;font-size:11px;line-height:1.5}
.oauth-form .btn{border-color:var(--ink);color:var(--ink);background:transparent}
.oauth-form .btn:hover{background:var(--ink);color:var(--bone)}
.oauth-form .btn.solid{background:var(--c1);border-color:var(--ink);color:var(--ink)}
.oauth-err{font-family:'JetBrains Mono',monospace;font-size:10px;letter-spacing:.08em;text-transform:uppercase;color:var(--c4);min-height:12px}
.cred{margin:0 18px 18px;background:var(--mint);border:1.5px solid var(--ink);padding:14px 16px;font-family:'JetBrains Mono',monospace;font-size:11px;letter-spacing:.06em;text-transform:uppercase}
.cred .k{font-weight:700;margin-bottom:8px}
.cred .row{display:flex;gap:8px;margin-top:4px;word-break:break-all}
.cred .lbl2{opacity:.6;min-width:56px}
.cred .secret{font-weight:700}
</style>
</head>
<body>
<header>
  <div class="brand">
    <h1>OMNI<b>GATE</b></h1>
    <div class="tag mono">UNIFIED MCP GATEWAY / __PUBLIC_URL__</div>
  </div>
  <div class="head-right">
    <div class="pill mono" id="head-status">…</div>
    <div class="pill mono" id="head-ver">v—</div>
    <button class="btn" id="btn-refresh" type="button">REFRESH</button>
    <form method="post" action="/logout" style="margin:0"><button class="btn" type="submit">LOGOUT</button></form>
  </div>
</header>
<div class="uptime-bar">
  <div class="lbl mono"><span>UPTIME — SEGMENTED / 1 SEG = 1 HOUR (MAX 72)</span><span><span class="refresh-note" id="ov-refreshed"></span> <span id="uptime-label">—</span></span></div>
  <div class="segs" id="segs"></div>
</div>
<main>
  <section class="block b-c1 span-3 rise"><div class="lbl">UPSTREAMS ACTIVE</div><div class="num" id="m-active">0</div><div class="sub" id="m-active-sub">of 0 total</div><div class="ghost-num" id="g-active">0</div></section>
  <section class="block b-c5 span-3 rise"><div class="lbl">DEGRADED</div><div class="num" id="m-deg">0</div><div class="sub">retrying via reaper</div><div class="ghost-num" id="g-deg">0</div></section>
  <section class="block b-c4 span-3 rise"><div class="lbl">DOWN / DISABLED</div><div class="num" id="m-down">0</div><div class="sub">blocked by gate C6</div><div class="ghost-num" id="g-down">0</div></section>
  <section class="block b-mint span-3 rise"><div class="lbl">TOOLS REGISTERED</div><div class="num" id="m-tools">0</div><div class="sub" id="m-tools-sub">enabled</div><div class="ghost-num" id="g-tools">0</div></section>
  <section class="block b-lav span-3 rise"><div class="lbl">OAUTH CLIENTS</div><div class="num" id="m-oauth">0</div><div class="sub">registered clients</div><div class="ghost-num" id="g-oauth">0</div></section>
  <section class="block b-cyan span-3 rise"><div class="lbl">AUDIT EVENTS 24H</div><div class="num" id="m-audit">0</div><div class="sub">gateway calls</div><div class="ghost-num" id="g-audit">0</div></section>
  <section class="block b-blue span-3 rise"><div class="lbl">MCP SESSIONS</div><div class="num" id="m-mcp">—</div><div class="sub">active streamable + sse</div><div class="ghost-num" id="g-mcp">0</div></section>
  <section class="block b-ink span-7 panel rise" style="padding:0">
    <div class="p-head"><h2>UPSTREAM SERVERS</h2><span><span class="refresh-note" id="up-refreshed"></span> <button class="btn mini" id="up-refresh" type="button">REFRESH</button></span></div>
    <div class="scroll"><table><thead><tr><th>Server</th><th>Status</th><th>Transport</th><th>Tools</th><th>Last Call</th><th>Latency</th><th></th></tr></thead><tbody id="up-body"><tr><td colspan="7" class="empty">loading…</td></tr></tbody></table></div>
  </section>
  <section class="block b-paper span-5 rise" style="padding:0">
    <div class="p-head"><h2>HOST / SYSTEM</h2><span><span class="refresh-note" id="sys-refreshed"></span> <button class="btn mini" id="sys-refresh" type="button">REFRESH</button></span></div>
    <div class="sys-grid" id="sys-grid"><div class="empty" style="grid-column:1/-1">loading…</div></div>
  </section>
  <section class="block b-ghost span-12 panel rise" style="padding:0">
    <div class="p-head"><h2>TOOLS REGISTRY</h2><span style="display:flex;gap:10px;align-items:center"><span class="refresh-note" id="tool-refreshed"></span><button class="btn mini" id="tool-refresh" type="button">REFRESH</button><input type="search" id="tool-q" placeholder="FILTER…"></span></div>
    <div class="scroll" style="max-height:380px"><table><thead><tr><th>Tool</th><th>Server</th><th>Tier</th><th>Status</th><th>Description</th><th></th></tr></thead><tbody id="tool-body"><tr><td colspan="6" class="empty">loading…</td></tr></tbody></table></div>
  </section>
  <section class="block b-ink span-12 panel rise" style="padding:0">
    <div class="p-head"><h2>AUDIT LOG — LATEST</h2><span><span class="refresh-note" id="audit-refreshed"></span> <button class="btn mini" id="audit-refresh" type="button">REFRESH</button></span></div>
    <div class="scroll" style="max-height:340px"><table><thead><tr><th>Time (UTC)</th><th>Client</th><th>Tool</th><th>Tier</th><th>Status</th><th>Latency</th></tr></thead><tbody id="audit-body"><tr><td colspan="6" class="empty">loading…</td></tr></tbody></table></div>
  </section>
  <section class="block b-c5 span-12 panel rise" style="padding:0">
    <div class="p-head"><h2>TIER-2 APPROVALS — PENDING</h2><span><span class="refresh-note" id="appr-refreshed"></span> <button class="btn mini" id="appr-refresh" type="button">REFRESH</button></span></div>
    <div class="scroll" style="max-height:300px"><table><thead><tr><th>Requested</th><th>Client</th><th>Tool</th><th>Args (masked)</th><th>Expires (epoch ms)</th><th></th></tr></thead><tbody id="appr-body"><tr><td colspan="6" class="empty">loading…</td></tr></tbody></table></div>
  </section>
  <section class="block b-paper span-12 panel rise" style="padding:0">
    <div class="p-head"><h2>OAUTH CLIENTS</h2><span><span class="refresh-note" id="oauth-refreshed"></span> <button class="btn mini" id="oauth-refresh" type="button">REFRESH</button></span></div>
    <div class="oauth-grid">
      <div class="scroll" style="max-height:380px"><table><thead><tr><th>Client ID</th><th>Name</th><th>Redirect URIs</th><th>Created</th><th></th></tr></thead><tbody id="oauth-body"><tr><td colspan="5" class="empty">loading…</td></tr></tbody></table></div>
      <form class="oauth-form" id="oauth-form" autocomplete="off">
        <h3>Register Client</h3>
        <div><label for="oc-name">Client Name</label><input id="oc-name" name="client_name" type="text" placeholder="my-agent" required></div>
        <div><label for="oc-uris">Redirect URIs — satu per baris</label><textarea id="oc-uris" name="redirect_uris" placeholder="https://example.com/callback" required></textarea></div>
        <div><label for="oc-grants">Grant Types — opsional, koma-separated</label><input id="oc-grants" name="grant_types" type="text" placeholder="authorization_code,client_credentials,refresh_token"></div>
        <button class="btn solid" type="submit">CREATE CLIENT →</button>
        <div class="oauth-err" id="oauth-err"></div>
      </form>
    </div>
    <div id="oauth-result"></div>
  </section>
  <section class="block b-cyan span-12 panel rise" style="padding:0">
    <div class="p-head"><h2>CLIENT GRANTS — TIER CEILING PER CLIENT/SERVER</h2><span><span class="refresh-note" id="grant-refreshed"></span> <button class="btn mini" id="grant-refresh" type="button">REFRESH</button></span></div>
    <div class="oauth-grid">
      <div class="scroll" style="max-height:320px"><table><thead><tr><th>Client</th><th>Server Pattern</th><th>Max Tier</th><th>Created</th><th></th></tr></thead><tbody id="grant-body"><tr><td colspan="5" class="empty">loading…</td></tr></tbody></table></div>
      <form class="oauth-form" id="grant-form" autocomplete="off">
        <h3>Upsert Grant</h3>
        <div><label for="gr-client">Client ID</label><input id="gr-client" name="client_id" type="text" placeholder="oauth:oc_..." required></div>
        <div><label for="gr-pattern">Server Pattern</label><input id="gr-pattern" name="server_pattern" type="text" placeholder="*" required></div>
        <div><label for="gr-tier">Max Tier</label><select id="gr-tier" name="max_tier" style="font-family:'JetBrains Mono',monospace;font-size:12px;padding:10px 12px;background:var(--bone);border:1.5px solid var(--ink);color:var(--ink);width:100%"><option value="0">0 — READ ONLY</option><option value="1" selected>1 — READ + WRITE</option><option value="2">2 — DESTRUCTIVE</option></select></div>
        <button class="btn solid" type="submit">UPSERT GRANT →</button>
        <div class="oauth-err" id="grant-err"></div>
      </form>
    </div>
  </section>
  <section class="block b-paper span-12 panel rise" style="padding:0">
    <div class="p-head"><h2>SERVER MANAGER — ADD / EDIT / HISTORY / ROLLBACK</h2><span><span class="refresh-note" id="srv-refreshed"></span> <button class="btn mini" id="srv-refresh" type="button">REFRESH HISTORY</button></span></div>
    <div class="oauth-grid">
      <div class="scroll" style="max-height:300px"><table><thead><tr><th>Snapshot</th><th>Reason</th><th></th></tr></thead><tbody id="hist-body"><tr><td colspan="3" class="empty">loading…</td></tr></tbody></table></div>
      <form class="oauth-form" id="adv-form" autocomplete="off">
        <h3>Add / Patch Server (JSON)</h3>
        <div><label for="adv-id">Server ID (PATCH target, kosongkan untuk ADD)</label><input id="adv-id" type="text" placeholder="my-server"></div>
        <div><label for="adv-json">Entry JSON</label><textarea id="adv-json" placeholder='{"url":"https://…","displayName":"…","defaultTier":1}'></textarea></div>
        <button class="btn solid" type="submit">APPLY RAW →</button>
        <div class="oauth-err" id="adv-err"></div>
      </form>
    </div>
  </section>
</main>
<script>
const $ = (id) => document.getElementById(id);
function fmtUptime(sec){const d=Math.floor(sec/86400),h=Math.floor((sec%86400)/3600),m=Math.floor((sec%3600)/60),s=sec%60,p=n=>String(n).padStart(2,'0');return (d?d+'d ':'')+p(h)+':'+p(m)+':'+p(s);}
function fmtBytes(b){if(b==null)return '—';const u=['B','KB','MB','GB','TB'];let i=0,v=b;while(v>=1024&&i<u.length-1){v/=1024;i++;}return v.toFixed(v>=100?0:1)+' '+u[i];}
function esc(s){return String(s??'').replace(/[&<>"]/g,c=>({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;'}[c]));}
function statusBadge(st){const m={ACTIVE:'ok',DEGRADED:'degraded',DOWN:'down',DISABLED:'muted',PENDING_APPROVAL:'warn',LOCKED_PENDING_REVIEW:'warn',REJECTED:'down',SUCCESS:'ok',ERROR:'error',DENIED_TIER:'blocked',DENIED_PERMISSION:'blocked'};return '<span class="badge '+(m[st]??'muted')+'">'+esc(st)+'</span>';}
async function fetchApi(path,opts){const c=new AbortController();const t=setTimeout(()=>c.abort(),10000);try{return await fetch('/dashboard/api/'+path,{...(opts||{}),signal:c.signal});}finally{clearTimeout(t);}}
async function api(path){const r=await fetchApi(path);if(r.status===401){location.href='/';throw new Error('auth');}if(!r.ok)throw new Error('HTTP '+r.status);return r.json();}
async function loadOverview(){const o=await api('overview');$('head-ver').textContent='v'+o.version+' / '+o.transport.toUpperCase();$('head-status').innerHTML='<b>● '+o.servers.active+'/'+o.servers.total+' UP</b>';$('uptime-label').textContent=fmtUptime(o.uptime_seconds)+' / 72H WINDOW';const h=Math.min(72,Math.floor(o.uptime_seconds/3600));$('segs').innerHTML=Array.from({length:72},(_,i)=>'<div class="seg'+(i<h?' on':'')+'"></div>').join('');$('m-active').textContent=o.servers.active;$('m-active-sub').textContent='of '+o.servers.total+' total';$('m-deg').textContent=o.servers.degraded;$('m-down').textContent=o.servers.down;$('m-tools').textContent=o.tools.total;$('m-tools-sub').textContent=o.tools.enabled+' enabled / '+o.tools.total+' registered';$('m-oauth').textContent=o.oauth_clients;$('m-audit').textContent=o.audit_24h;$('m-mcp').textContent=o.mcp_sessions??'—';}
async function loadUpstreams(){const rows=await api('upstreams');$('up-body').innerHTML=rows.length?rows.map(s=>'<tr><td><b>'+esc(s.display_name||s.id)+'</b><div class="mono" style="opacity:.5;font-size:9px">'+esc(s.id)+'</div></td><td>'+statusBadge(s.status)+'</td><td class="mono">'+esc(s.transport)+'</td><td class="mono">'+s.tools_enabled+'/'+s.tools_count+'</td><td>'+(s.last_call?statusBadge(s.last_call.status):'—')+'</td><td class="mono">'+(s.last_call?Math.round(s.last_call.latency_ms)+'ms':'—')+'</td><td><button class="btn mini" data-srv="'+esc(s.id)+'" data-srvact="'+(s.status==='DISABLED'?'enable':'disable')+'">'+(s.status==='DISABLED'?'ENABLE':'DISABLE')+'</button></td></tr>').join(''):'<tr><td colspan="7" class="empty">no servers</td></tr>';}
async function loadSystem(){const s=await api('system');const pct=s.memory.total?Math.round(100*s.memory.used/s.memory.total):0;$('sys-grid').innerHTML=[['HOSTNAME',esc(s.hostname)],['OS',esc(s.platform+' '+s.release)],['UPTIME',fmtUptime(s.uptime_seconds)],['CPU',s.cpu_count+' cores'],['MEMORY',fmtBytes(s.memory.used)+' / '+fmtBytes(s.memory.total)+' ('+pct+'%)'],['RUNTIME',esc(s.node)]].map(c=>'<div class="sys-cell"><div class="k">'+c[0]+'</div><div class="v">'+c[1]+'</div></div>').join('');}
async function loadTools(){const q=$('tool-q').value.trim();const rows=await api('tools'+(q?'?q='+encodeURIComponent(q):''));$('tool-body').innerHTML=rows.length?rows.map(t=>'<tr><td><b>'+esc(t.name)+'</b></td><td class="mono">'+esc(t.server_id)+'</td><td class="mono">T'+(t.tier??'—')+'</td><td>'+statusBadge(t.status)+'</td><td style="white-space:normal;max-width:340px">'+esc((t.description_compact||'').slice(0,140))+'</td><td>'+((t.status==='PENDING_APPROVAL'||t.status==='LOCKED_PENDING_REVIEW')?'<button class="btn mini" data-tool="'+esc(t.id)+'" data-toolact="approve">APPROVE</button> <button class="btn mini" data-tool="'+esc(t.id)+'" data-toolact="reject">REJECT</button>':'')+'</td></tr>').join(''):'<tr><td colspan="6" class="empty">no tools match</td></tr>';}
async function loadAudit(){const rows=await api('audit');$('audit-body').innerHTML=rows.length?rows.map(a=>'<tr><td class="mono">'+esc(a.created_at)+'</td><td class="mono">'+esc(a.client_name||a.client_id||'—')+'</td><td><b>'+esc(a.tool_id||'—')+'</b></td><td class="mono">'+esc(a.action_tier)+'</td><td>'+statusBadge(a.status)+'</td><td class="mono">'+Math.round(a.latency_ms)+'ms</td></tr>').join(''):'<tr><td colspan="6" class="empty">no audit events</td></tr>';}
async function loadApprovals(){const d=await api('approvals?status=PENDING');const rows=d.approvals||[];$('appr-body').innerHTML=rows.length?rows.map(a=>'<tr><td class="mono">'+esc(a.created_at||'—')+'</td><td class="mono">'+esc(a.client_id)+'</td><td><b>'+esc(a.tool_id)+'</b></td><td style="white-space:normal">'+esc((a.masked_args_json||'').slice(0,160))+'</td><td class="mono">'+esc(a.expires_at)+'</td><td><button class="btn mini" data-appr="'+esc(a.id)+'" data-decision="approve">APPROVE</button> <button class="btn mini" data-appr="'+esc(a.id)+'" data-decision="reject">REJECT</button></td></tr>').join(''):'<tr><td colspan="6" class="empty">no pending tier-2 approvals</td></tr>';}
async function loadOAuth(){const rows=await api('oauth-clients');$('oauth-body').innerHTML=rows.length?rows.map(c=>'<tr><td class="mono"><b>'+esc(c.client_id)+'</b></td><td>'+esc(c.client_name||'—')+'</td><td>'+esc((c.redirect_uris||[]).join(', '))+'</td><td class="mono">'+esc(c.created_at||'—')+'</td><td><button class="btn mini" data-revoke="'+esc(c.client_id)+'">REVOKE</button></td></tr>').join(''):'<tr><td colspan="5" class="empty">no oauth clients</td></tr>';}
async function loadGrants(){const d=await api('grants');const rows=d.grants||[];$('grant-body').innerHTML=rows.length?rows.map(g=>'<tr><td class="mono"><b>'+esc(g.client_id)+'</b></td><td class="mono">'+esc(g.server_pattern)+'</td><td class="mono">T'+esc(g.max_tier)+'</td><td class="mono">'+esc(g.created_at||'—')+'</td><td><button class="btn mini" data-grant="'+esc(g.id)+'">DELETE</button></td></tr>').join(''):'<tr><td colspan="5" class="empty">no client grants</td></tr>';}
async function loadHistory(){const d=await api('servers-history');const rows=d.history||[];$('hist-body').innerHTML=rows.length?rows.map(h=>'<tr><td class="mono">'+esc(h.file)+'</td><td class="mono">'+esc(h.reason||'—')+'</td><td><button class="btn mini" data-rollback="'+esc(h.file)+'">ROLLBACK</button></td></tr>').join(''):'<tr><td colspan="3" class="empty">no snapshots yet</td></tr>';}
$('up-body').addEventListener('click',async e=>{const b=e.target.closest('[data-srv]');if(!b)return;await fetchApi('servers-managed/'+encodeURIComponent(b.dataset.srv)+'/'+b.dataset.srvact,{method:'POST'});loadUpstreams();loadOverview();});
$('tool-body').addEventListener('click',async e=>{const b=e.target.closest('[data-tool]');if(!b)return;await fetchApi('tools/'+encodeURIComponent(b.dataset.tool)+'/'+b.dataset.toolact,{method:'POST',headers:{'content-type':'application/json'},body:'{}'});loadTools();loadOverview();});
$('appr-body').addEventListener('click',async e=>{const b=e.target.closest('[data-appr]');if(!b)return;await fetchApi('approvals/'+encodeURIComponent(b.dataset.appr)+'/'+b.dataset.decision,{method:'POST'});loadApprovals();});
$('oauth-body').addEventListener('click',async e=>{const b=e.target.closest('[data-revoke]');if(!b)return;await fetchApi('oauth-clients/'+encodeURIComponent(b.dataset.revoke),{method:'DELETE'});loadOAuth();loadOverview();});
$('grant-body').addEventListener('click',async e=>{const b=e.target.closest('[data-grant]');if(!b)return;await fetchApi('grants/'+encodeURIComponent(b.dataset.grant),{method:'DELETE'});loadGrants();});
$('hist-body').addEventListener('click',async e=>{const b=e.target.closest('[data-rollback]');if(!b)return;await fetchApi('servers-rollback',{method:'POST',headers:{'content-type':'application/json'},body:JSON.stringify({snapshot:b.dataset.rollback})});loadHistory();loadUpstreams();loadOverview();});
$('oauth-form').addEventListener('submit',async e=>{e.preventDefault();const r=await fetchApi('oauth-clients',{method:'POST',headers:{'content-type':'application/json'},body:JSON.stringify({client_name:$('oc-name').value.trim(),redirect_uris:$('oc-uris').value.split('\n').map(s=>s.trim()).filter(Boolean),grant_types:$('oc-grants').value.split(',').map(s=>s.trim()).filter(Boolean)})});const d=await r.json().catch(()=>({}));if(!r.ok){$('oauth-err').textContent=d.error_description||d.error||'ERROR';return;}$('oauth-result').innerHTML='<div class="cred"><div class="k">CLIENT CREATED</div><div class="row"><span class="lbl2">ID</span><span>'+esc(d.client_id)+'</span></div><div class="row"><span class="lbl2">SECRET</span><span class="secret">'+esc(d.client_secret||'—')+'</span></div></div>';$('oauth-form').reset();loadOAuth();loadOverview();});
$('grant-form').addEventListener('submit',async e=>{e.preventDefault();await fetchApi('grants',{method:'POST',headers:{'content-type':'application/json'},body:JSON.stringify({client_id:$('gr-client').value.trim(),server_pattern:$('gr-pattern').value.trim(),max_tier:Number($('gr-tier').value)})});$('grant-form').reset();loadGrants();});
$('adv-form').addEventListener('submit',async e=>{e.preventDefault();const id=$('adv-id').value.trim();const url=id?'servers-managed/'+encodeURIComponent(id):'servers-managed';await fetchApi(url,{method:id?'PATCH':'POST',headers:{'content-type':'application/json'},body:$('adv-json').value});loadUpstreams();loadHistory();});
$('tool-q').addEventListener('input',()=>{loadTools();});
$('btn-refresh').addEventListener('click',refresh);
$('up-refresh').addEventListener('click',loadUpstreams);
$('sys-refresh').addEventListener('click',loadSystem);
$('tool-refresh').addEventListener('click',loadTools);
$('audit-refresh').addEventListener('click',loadAudit);
$('oauth-refresh').addEventListener('click',loadOAuth);
$('appr-refresh').addEventListener('click',loadApprovals);
$('grant-refresh').addEventListener('click',loadGrants);
$('srv-refresh').addEventListener('click',loadHistory);
async function refresh(){await Promise.allSettled([loadOverview(),loadUpstreams(),loadSystem(),loadTools(),loadAudit(),loadApprovals(),loadOAuth(),loadGrants(),loadHistory()]);}
refresh();
setInterval(refresh,30000);
</script>
</body>
</html>"##;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{DatabaseConfig, init_database, seed_builtin_servers};
    use crate::gateway::{RegisterToolOptions, register_tool};
    use crate::security::ToolDefinition;

    #[test]
    fn sanitizes_next_redirect_path() {
        assert_eq!(sanitize_next_path(None), "/");
        assert_eq!(sanitize_next_path(Some("/authorize?x=1")), "/authorize?x=1");
        assert_eq!(sanitize_next_path(Some("//evil.com")), "/");
        assert_eq!(sanitize_next_path(Some("https://evil.com")), "/");
        assert_eq!(sanitize_next_path(Some("/\\evil.com")), "/");
        assert_eq!(sanitize_next_path(Some("/foo\r\nbar")), "/");
    }

    #[test]
    fn login_session_and_dashboard_collectors_work_end_to_end() {
        let conn = init_database(&DatabaseConfig {
            db_path: None,
            in_memory: true,
        })
        .unwrap();
        seed_builtin_servers(&conn).unwrap();

        let admin_tok = "ogn_super_secret_admin";
        conn.execute(
            "INSERT INTO client_tokens (id, client_name, token_hash, permissions)
             VALUES ('adm', 'Admin', ?1, 'ADMIN AGENT')",
            params![sha256_hex(admin_tok.as_bytes())],
        )
        .unwrap();

        // POST /login with valid admin token
        let mut h = HeaderMap::new();
        h.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        let body =
            serde_json::to_vec(&json!({ "token": admin_tok, "next": "/authorize?a=1" })).unwrap();
        let resp = handle_login_post(&conn, &h, &HashMap::new(), &body, None);
        assert_eq!(resp.status(), StatusCode::OK);
        let set_cookie = resp
            .headers()
            .get(header::SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap();
        let raw_cookie = set_cookie
            .split(';')
            .next()
            .unwrap()
            .strip_prefix("ogn_dash=")
            .unwrap();

        // Session lookup succeeds
        let mut auth_h = HeaderMap::new();
        auth_h.insert(
            header::COOKIE,
            HeaderValue::from_str(&format!("{DASHBOARD_COOKIE_NAME}={raw_cookie}")).unwrap(),
        );
        let sess = get_dashboard_session(&conn, &auth_h).expect("active session");
        assert_eq!(sess.client_id, "adm");

        // System info + root disk stats
        let sys = collect_system();
        if !sys["disk"].is_null() {
            assert!(sys["disk"]["total_bytes"].as_u64().unwrap_or(0) > 0);
        }

        // Overview + upstreams + grants + tool approval
        let ov = collect_overview(&conn, "0.1.0", "http", 42, 1);
        assert_eq!(ov["servers"]["total"], 2);
        assert_eq!(ov["mcp_sessions"], 1);

        upsert_client_grant(&conn, "oauth:c1", "server-ops", 0).unwrap();
        let grants = list_client_grants(&conn, Some("oauth:c1"));
        assert_eq!(grants.len(), 1);
        let gid = grants[0]["id"].as_str().unwrap();
        assert!(delete_client_grant_by_id(&conn, gid).unwrap());

        register_tool(
            &conn,
            "server-ops",
            &ToolDefinition {
                name: "demo_pending".into(),
                description: Some("Demo tool".into()),
                input_schema: Some(json!({"type": "object"})),
                annotations: None,
            },
            &RegisterToolOptions {
                tier: ToolTier::Write,
                auto_approve: false,
                ..Default::default()
            },
        )
        .unwrap();
        approve_tool(&conn, "server-ops::demo_pending", Some(ToolTier::Read)).unwrap();
        let tools = collect_tools(&conn, Some("demo_pending"), 10);
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0]["status"], "ACTIVE");
        assert_eq!(tools[0]["tier"], 0);

        // Logout invalidates session
        let out_resp = handle_logout_post(&conn, &auth_h, None);
        assert_eq!(out_resp.status(), StatusCode::FOUND);
        assert!(get_dashboard_session(&conn, &auth_h).is_none());
    }
}
