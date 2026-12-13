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
    mcp_max_sessions: usize,
    mcp_max_parallel_calls: usize,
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
    let tools_pending: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM tools WHERE status IN ('PENDING_APPROVAL', 'LOCKED_PENDING_REVIEW')",
            [],
            |r| r.get(0),
        )
        .unwrap_or(0);
    let oauth_clients: i64 = conn
        .query_row("SELECT COUNT(*) FROM oauth_clients", [], |r| r.get(0))
        .unwrap_or(0);
    let api_tokens: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM client_tokens WHERE id != 'system' AND id NOT LIKE 'oauth:%'",
            [],
            |r| r.get(0),
        )
        .unwrap_or(0);
    let pending_approvals: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM pending_approvals WHERE status = 'PENDING' AND expires_at > ?1",
            params![now_epoch_ms()],
            |r| r.get(0),
        )
        .unwrap_or(0);
    let audit_24h: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM audit_logs WHERE created_at >= datetime('now', '-24 hours')",
            [],
            |r| r.get(0),
        )
        .unwrap_or(0);
    let errors_24h: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM audit_logs WHERE created_at >= datetime('now', '-24 hours') AND status != 'SUCCESS'",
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
            "pending": tools_pending,
        },
        "oauth_clients": oauth_clients,
        "api_tokens": api_tokens,
        "pending_approvals": pending_approvals,
        "audit_24h": audit_24h,
        "errors_24h": errors_24h,
        "mcp_sessions": mcp_sessions,
        "mcp_max_sessions": mcp_max_sessions,
        "mcp_max_parallel_calls": mcp_max_parallel_calls,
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

pub fn collect_tools_filtered(
    conn: &Connection,
    q: Option<&str>,
    server: Option<&str>,
    status: Option<&str>,
    tier: Option<i64>,
    limit: i64,
) -> Vec<Value> {
    let eff_limit = limit.clamp(1, 2000);
    let mut clauses: Vec<String> = Vec::new();
    let mut vals: Vec<rusqlite::types::Value> = Vec::new();

    if let Some(query) = q.map(str::trim).filter(|s| !s.is_empty()) {
        let like = escape_like(query);
        clauses.push(
            "(t.name LIKE ? ESCAPE '\\' OR t.description_compact LIKE ? ESCAPE '\\' OR t.server_id LIKE ? ESCAPE '\\')"
                .into(),
        );
        vals.push(rusqlite::types::Value::Text(like.clone()));
        vals.push(rusqlite::types::Value::Text(like.clone()));
        vals.push(rusqlite::types::Value::Text(like));
    }
    if let Some(srv) = server.map(str::trim).filter(|s| !s.is_empty()) {
        clauses.push("t.server_id = ?".into());
        vals.push(rusqlite::types::Value::Text(srv.to_string()));
    }
    if let Some(st) = status.map(str::trim).filter(|s| !s.is_empty()) {
        clauses.push("t.status = ?".into());
        vals.push(rusqlite::types::Value::Text(st.to_string()));
    }
    if let Some(t_val) = tier {
        clauses.push("t.tier = ?".into());
        vals.push(rusqlite::types::Value::Integer(t_val));
    }

    let where_sql = if clauses.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", clauses.join(" AND "))
    };
    let sql = format!(
        "SELECT t.id, t.server_id, t.name, t.tier, t.status, t.is_enabled,
                t.description_compact, t.updated_at, t.is_pinned
         FROM tools t {where_sql}
         ORDER BY t.is_pinned DESC, t.server_id, t.name LIMIT ?"
    );
    vals.push(rusqlite::types::Value::Integer(eff_limit));

    let mut out = Vec::new();
    if let Ok(mut stmt) = conn.prepare(&sql)
        && let Ok(rows) = stmt.query_map(rusqlite::params_from_iter(vals.iter()), |r| {
            Ok(json!({
                "id": r.get::<_, String>(0)?,
                "server_id": r.get::<_, String>(1)?,
                "name": r.get::<_, String>(2)?,
                "tier": r.get::<_, Option<i64>>(3)?,
                "status": r.get::<_, String>(4)?,
                "is_enabled": r.get::<_, i64>(5)?,
                "description_compact": r.get::<_, String>(6)?,
                "updated_at": r.get::<_, Option<String>>(7)?,
                "is_pinned": r.get::<_, Option<i64>>(8)?.unwrap_or(0) != 0,
            }))
        })
    {
        for r in rows.flatten() {
            out.push(r);
        }
    }
    out
}

pub fn get_tool_detail(conn: &Connection, tool_id: &str) -> Option<Value> {
    conn.query_row(
        "SELECT id, server_id, name, description_full, description_compact,
                schema_json, annotations_json, approved_hash, pending_hash,
                schema_diff_json, tier, is_pinned, is_enabled, status, updated_at
         FROM tools WHERE id = ?1",
        params![tool_id],
        |r| {
            let schema_raw: String = r.get(5)?;
            let ann_raw: Option<String> = r.get(6)?;
            let diff_raw: Option<String> = r.get(9)?;
            Ok(json!({
                "id": r.get::<_, String>(0)?,
                "server_id": r.get::<_, String>(1)?,
                "name": r.get::<_, String>(2)?,
                "description_full": r.get::<_, String>(3)?,
                "description_compact": r.get::<_, String>(4)?,
                "schema": serde_json::from_str::<Value>(&schema_raw).unwrap_or_else(|_| json!({})),
                "annotations": ann_raw.and_then(|s| serde_json::from_str::<Value>(&s).ok()),
                "approved_hash": r.get::<_, String>(7)?,
                "pending_hash": r.get::<_, Option<String>>(8)?,
                "schema_diff": diff_raw.and_then(|s| serde_json::from_str::<Value>(&s).ok()),
                "tier": r.get::<_, Option<i64>>(10)?,
                "is_pinned": r.get::<_, Option<i64>>(11)?.unwrap_or(0) != 0,
                "is_enabled": r.get::<_, i64>(12)? != 0,
                "status": r.get::<_, String>(13)?,
                "updated_at": r.get::<_, Option<String>>(14)?,
            }))
        },
    )
    .optional()
    .ok()
    .flatten()
}

pub fn patch_tool_settings(
    conn: &Connection,
    tool_id: &str,
    tier: Option<ToolTier>,
    is_enabled: Option<bool>,
    is_pinned: Option<bool>,
) -> Result<bool, String> {
    let exists: Option<String> = conn
        .query_row(
            "SELECT status FROM tools WHERE id = ?1",
            params![tool_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| format!("tool lookup failed: {e}"))?;
    let Some(cur_status) = exists else {
        return Ok(false);
    };
    if let Some(t) = tier {
        conn.execute(
            "UPDATE tools SET tier = ?1, updated_at = CURRENT_TIMESTAMP WHERE id = ?2",
            params![t as i64, tool_id],
        )
        .map_err(|e| format!("update tool tier failed: {e}"))?;
    }
    if let Some(en) = is_enabled {
        let next_status = if en {
            "ACTIVE"
        } else if cur_status == "REJECTED" {
            "REJECTED"
        } else {
            "DISABLED"
        };
        conn.execute(
            "UPDATE tools SET is_enabled = ?1, status = ?2, updated_at = CURRENT_TIMESTAMP WHERE id = ?3",
            params![if en { 1 } else { 0 }, next_status, tool_id],
        )
        .map_err(|e| format!("update tool enabled failed: {e}"))?;
    }
    if let Some(pin) = is_pinned {
        conn.execute(
            "UPDATE tools SET is_pinned = ?1, updated_at = CURRENT_TIMESTAMP WHERE id = ?2",
            params![if pin { 1 } else { 0 }, tool_id],
        )
        .map_err(|e| format!("update tool pinned failed: {e}"))?;
    }
    Ok(true)
}

pub fn collect_tools(conn: &Connection, q: Option<&str>, limit: i64) -> Vec<Value> {
    collect_tools_filtered(conn, q, None, None, None, limit)
}

pub fn collect_audit_filtered(
    conn: &Connection,
    q: Option<&str>,
    status: Option<&str>,
    tier: Option<&str>,
    limit: i64,
) -> Vec<Value> {
    let eff_limit = limit.clamp(1, 500);
    let mut clauses: Vec<String> = Vec::new();
    let mut vals: Vec<rusqlite::types::Value> = Vec::new();
    if let Some(query) = q.map(str::trim).filter(|s| !s.is_empty()) {
        let like = escape_like(query);
        clauses.push(
            "(a.tool_id LIKE ? ESCAPE '\\' OR a.client_id LIKE ? ESCAPE '\\' OR COALESCE(ct.client_name, '') LIKE ? ESCAPE '\\')"
                .into(),
        );
        vals.push(rusqlite::types::Value::Text(like.clone()));
        vals.push(rusqlite::types::Value::Text(like.clone()));
        vals.push(rusqlite::types::Value::Text(like));
    }
    if let Some(st) = status.map(str::trim).filter(|s| !s.is_empty()) {
        clauses.push("a.status = ?".into());
        vals.push(rusqlite::types::Value::Text(st.to_string()));
    }
    if let Some(tr) = tier.map(str::trim).filter(|s| !s.is_empty()) {
        clauses.push("a.action_tier = ?".into());
        vals.push(rusqlite::types::Value::Text(tr.to_string()));
    }
    let where_sql = if clauses.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", clauses.join(" AND "))
    };
    let sql = format!(
        "SELECT a.id, a.created_at, a.client_id, ct.client_name, a.tool_id,
                a.status, a.latency_ms, a.action_tier, a.masked_args_json,
                a.output_chars, a.session_id
         FROM audit_logs a
         LEFT JOIN client_tokens ct ON ct.id = a.client_id
         {where_sql}
         ORDER BY a.created_at DESC LIMIT ?"
    );
    vals.push(rusqlite::types::Value::Integer(eff_limit));

    let mut out = Vec::new();
    if let Ok(mut stmt) = conn.prepare(&sql)
        && let Ok(rows) = stmt.query_map(rusqlite::params_from_iter(vals.iter()), |r| {
            Ok(json!({
                "id": r.get::<_, String>(0)?,
                "created_at": r.get::<_, Option<String>>(1)?,
                "client_id": r.get::<_, Option<String>>(2)?,
                "client_name": r.get::<_, Option<String>>(3)?,
                "tool_id": r.get::<_, Option<String>>(4)?,
                "status": r.get::<_, String>(5)?,
                "latency_ms": r.get::<_, f64>(6)?,
                "action_tier": r.get::<_, String>(7)?,
                "masked_args_json": r.get::<_, Option<String>>(8)?,
                "output_chars": r.get::<_, Option<i64>>(9)?,
                "session_id": r.get::<_, Option<String>>(10)?,
            }))
        })
    {
        for r in rows.flatten() {
            out.push(r);
        }
    }
    out
}

pub fn collect_audit(conn: &Connection, limit: i64) -> Vec<Value> {
    collect_audit_filtered(conn, None, None, None, limit)
}

pub fn collect_client_tokens(conn: &Connection) -> Vec<Value> {
    let mut out = Vec::new();
    if let Ok(mut stmt) = conn.prepare(
        "SELECT id, client_name, permissions, created_at, last_used_at
         FROM client_tokens
         WHERE id != 'system'
         ORDER BY created_at DESC",
    ) && let Ok(rows) = stmt.query_map([], |r| {
        let id: String = r.get(0)?;
        Ok(json!({
            "id": id,
            "client_name": r.get::<_, String>(1)?,
            "permissions": r.get::<_, String>(2)?,
            "is_oauth": id.starts_with("oauth:"),
            "created_at": r.get::<_, Option<String>>(3)?,
            "last_used_at": r.get::<_, Option<String>>(4)?,
        }))
    }) {
        for r in rows.flatten() {
            out.push(r);
        }
    }
    out
}

pub fn create_static_client_token(
    conn: &Connection,
    client_name: &str,
    permissions: &str,
) -> Result<Value, String> {
    let name = client_name.trim();
    if name.is_empty() || name.len() > 120 {
        return Err("client_name must be 1-120 chars.".into());
    }
    let norm_perms = if permissions
        .split(|c: char| c.is_whitespace() || c == ',')
        .any(|p| p.eq_ignore_ascii_case("ADMIN"))
    {
        "ADMIN AGENT"
    } else {
        "AGENT"
    };
    let id = format!("tok-{}", Uuid::new_v4().simple());
    let raw_token = random_secret_token("ogn_");
    let token_hash = sha256_hex(raw_token.as_bytes());
    conn.execute(
        "INSERT INTO client_tokens (id, client_name, token_hash, permissions)
         VALUES (?1, ?2, ?3, ?4)",
        params![id, name, token_hash, norm_perms],
    )
    .map_err(|e| format!("create_static_client_token failed: {e}"))?;
    Ok(json!({
        "id": id,
        "client_name": name,
        "permissions": norm_perms,
        "token": raw_token,
    }))
}

pub fn update_client_token_permissions(
    conn: &Connection,
    id: &str,
    permissions: &str,
) -> Result<bool, String> {
    if id == "system" {
        return Err("Cannot modify system token.".into());
    }
    let norm_perms = if permissions
        .split(|c: char| c.is_whitespace() || c == ',')
        .any(|p| p.eq_ignore_ascii_case("ADMIN"))
    {
        "ADMIN AGENT"
    } else {
        "AGENT"
    };
    let changed = conn
        .execute(
            "UPDATE client_tokens SET permissions = ?1 WHERE id = ?2",
            params![norm_perms, id],
        )
        .map_err(|e| format!("update_client_token_permissions failed: {e}"))?;
    Ok(changed > 0)
}

pub fn delete_client_token(
    conn: &Connection,
    id: &str,
    current_session_client_id: &str,
) -> Result<bool, String> {
    if id == "system" {
        return Err("Cannot delete system token.".into());
    }
    if id == current_session_client_id {
        return Err("Cannot delete the admin token currently backing your dashboard session.".into());
    }
    let changed = conn
        .execute("DELETE FROM client_tokens WHERE id = ?1", params![id])
        .map_err(|e| format!("delete_client_token failed: {e}"))?;
    Ok(changed > 0)
}

pub fn collect_oauth_clients(conn: &Connection) -> Vec<Value> {
    let now_ms = now_epoch_ms();
    let mut out = Vec::new();
    if let Ok(mut stmt) = conn.prepare(
        "SELECT oc.client_id, oc.client_name, oc.redirect_uris, oc.grant_types, oc.created_at,
                (SELECT COUNT(*) FROM oauth_tokens ot WHERE ot.client_id = oc.client_id AND ot.kind = 'access' AND ot.expires_at > ?1) AS active_tokens,
                (SELECT ct.permissions FROM client_tokens ct WHERE ct.id = 'oauth:' || oc.client_id) AS permissions
         FROM oauth_clients oc ORDER BY oc.created_at DESC",
    ) && let Ok(rows) = stmt.query_map(params![now_ms], |r| {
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
            "active_tokens": r.get::<_, i64>(5)?,
            "permissions": r.get::<_, Option<String>>(6)?.unwrap_or_else(|| "AGENT".to_string()),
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

const APP_HTML_TEMPLATE: &str = include_str!("dashboard_app.html");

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
        let ov = collect_overview(&conn, "0.1.0", "http", 42, 1, 1000, 32);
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
