//! Wave 3 + Wave 4 port of OmniGate Dashboard SPA, login/logout session lifecycle,
//! all `/dashboard/api/*` endpoints, and shared admin DB helpers from
//! `src/transport/dashboard.ts` and `src/core/gateway.ts`.

#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::Response;
use chrono::Utc;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde::Serialize;
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::builtin::collect_system_info;
use crate::config;
use crate::gateway::{self, assert_identifier_component, parse_tool_id};
use crate::guards::{is_https_request, json_serialize_response};
use crate::oauth::{self, is_allowed_redirect_uri, redirect_response};
use crate::security::{ToolTier, mask_yaml_secret_value, sha256_hex};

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

fn compute_tool_diff(
    approved_desc: &str,
    pending_desc: Option<&str>,
    approved_schema: &Value,
    pending_schema: Option<&Value>,
    approved_ann: Option<&Value>,
    pending_ann: Option<&Value>,
    current_tier: Option<i64>,
) -> (Vec<Value>, bool, Option<i64>, Option<String>) {
    let mut entries = Vec::new();
    let mut has_schema_or_ann = false;

    if let Some(p_desc) = pending_desc
        && p_desc != approved_desc
    {
        entries.push(json!({
            "field": "description",
            "op": "~",
            "before": approved_desc,
            "after": p_desc,
        }));
    }

    if let Some(p_schema) = pending_schema
        && p_schema != approved_schema
    {
        has_schema_or_ann = true;
        let old_props = approved_schema
            .get("properties")
            .and_then(Value::as_object);
        let new_props = p_schema.get("properties").and_then(Value::as_object);
        match (old_props, new_props) {
            (Some(op), Some(np)) => {
                for (k, nv) in np {
                    match op.get(k) {
                        None => entries.push(json!({
                            "field": format!("inputSchema.properties.{k}"),
                            "op": "+",
                            "before": Value::Null,
                            "after": nv,
                        })),
                        Some(ov) if ov != nv => entries.push(json!({
                            "field": format!("inputSchema.properties.{k}"),
                            "op": "~",
                            "before": ov,
                            "after": nv,
                        })),
                        _ => {}
                    }
                }
                for (k, ov) in op {
                    if !np.contains_key(k) {
                        entries.push(json!({
                            "field": format!("inputSchema.properties.{k}"),
                            "op": "-",
                            "before": ov,
                            "after": Value::Null,
                        }));
                    }
                }
                if approved_schema.get("required") != p_schema.get("required") {
                    entries.push(json!({
                        "field": "inputSchema.required",
                        "op": "~",
                        "before": approved_schema.get("required").cloned().unwrap_or(Value::Null),
                        "after": p_schema.get("required").cloned().unwrap_or(Value::Null),
                    }));
                }
            }
            _ => {
                entries.push(json!({
                    "field": "inputSchema",
                    "op": "~",
                    "before": approved_schema,
                    "after": p_schema,
                }));
            }
        }
    }

    let mut implied_tier: Option<i64> = None;
    let mut tier_warning: Option<String> = None;
    if let Some(p_ann) = pending_ann
        && Some(p_ann) != approved_ann
    {
        has_schema_or_ann = true;
        entries.push(json!({
            "field": "annotations",
            "op": if approved_ann.is_none() { "+" } else { "~" },
            "before": approved_ann.cloned().unwrap_or(Value::Null),
            "after": p_ann,
        }));
        if let Some(obj) = p_ann.as_object() {
            let derived = if obj.get("destructiveHint").and_then(Value::as_bool) == Some(true) {
                Some(2i64)
            } else if obj.get("readOnlyHint").and_then(Value::as_bool) == Some(true) {
                Some(0i64)
            } else {
                None
            };
            if let Some(d) = derived {
                implied_tier = Some(d);
                let cur = current_tier.unwrap_or(1);
                if d != cur {
                    tier_warning = Some(format!(
                        "Tier saat ini: T{cur}, annotations upstream menyiratkan: T{d}. Approve tidak mengubah tier otomatis."
                    ));
                }
            }
        }
    }

    (entries, has_schema_or_ann, implied_tier, tier_warning)
}

pub fn get_tool_detail(conn: &Connection, tool_id: &str) -> Option<Value> {
    conn.query_row(
        "SELECT id, server_id, name, description_full, description_compact,
                schema_json, annotations_json, approved_hash, pending_hash,
                schema_diff_json, tier, is_pinned, is_enabled, status, updated_at,
                pending_description_full, pending_schema_json, pending_annotations_json
         FROM tools WHERE id = ?1",
        params![tool_id],
        |r| {
            let desc_full: String = r.get(3)?;
            let schema_raw: String = r.get(5)?;
            let ann_raw: Option<String> = r.get(6)?;
            let diff_raw: Option<String> = r.get(9)?;
            let tier: Option<i64> = r.get(10)?;
            let pending_desc: Option<String> = r.get(15)?;
            let pending_schema_raw: Option<String> = r.get(16)?;
            let pending_ann_raw: Option<String> = r.get(17)?;

            let schema_val =
                serde_json::from_str::<Value>(&schema_raw).unwrap_or_else(|_| json!({}));
            let ann_val = ann_raw.and_then(|s| serde_json::from_str::<Value>(&s).ok());
            let pending_schema_val =
                pending_schema_raw.and_then(|s| serde_json::from_str::<Value>(&s).ok());
            let pending_ann_val =
                pending_ann_raw.and_then(|s| serde_json::from_str::<Value>(&s).ok());

            let (diff_entries, has_schema_or_ann, implied_tier, tier_warning) = compute_tool_diff(
                &desc_full,
                pending_desc.as_deref(),
                &schema_val,
                pending_schema_val.as_ref(),
                ann_val.as_ref(),
                pending_ann_val.as_ref(),
                tier,
            );

            Ok(json!({
                "id": r.get::<_, String>(0)?,
                "server_id": r.get::<_, String>(1)?,
                "name": r.get::<_, String>(2)?,
                "description_full": desc_full,
                "description_compact": r.get::<_, String>(4)?,
                "schema": schema_val,
                "annotations": ann_val,
                "approved_hash": r.get::<_, String>(7)?,
                "pending_hash": r.get::<_, Option<String>>(8)?,
                "schema_diff": diff_raw.and_then(|s| serde_json::from_str::<Value>(&s).ok()),
                "pending_description_full": pending_desc,
                "pending_schema": pending_schema_val,
                "pending_annotations": pending_ann_val,
                "diff_entries": diff_entries,
                "has_schema_or_annotation_change": has_schema_or_ann,
                "implied_tier": implied_tier,
                "tier_warning": tier_warning,
                "tier": tier,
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

pub fn bulk_review_tools(
    conn: &Connection,
    action: &str,
    ids: &[String],
    actor_id: &str,
) -> Result<Value, String> {
    if action != "approve" && action != "reject" {
        return Err("action must be 'approve' or 'reject'.".into());
    }
    if ids.is_empty() {
        return Err("ids must be a non-empty array.".into());
    }
    if ids.len() > 200 {
        return Err("Maximum 200 tool ids per bulk request.".into());
    }
    let mut results = Vec::with_capacity(ids.len());
    for id in ids {
        let res = if action == "approve" {
            approve_tool(conn, id, None)
        } else {
            match reject_tool(conn, id) {
                Ok(true) => {
                    let mut args = Map::new();
                    args.insert("action".into(), Value::String("reject".into()));
                    let _ = gateway::log_audit(
                        conn,
                        actor_id,
                        None,
                        Some(id),
                        "ADMIN",
                        &args,
                        "SUCCESS",
                        0.0,
                        None,
                        None,
                    );
                    Ok(())
                }
                Ok(false) => Err(format!("Tool '{id}' not found.")),
                Err(e) => Err(e),
            }
        };
        match res {
            Ok(()) => results.push(json!({ "id": id, "ok": true, "error": Value::Null })),
            Err(err) => results.push(json!({ "id": id, "ok": false, "error": err })),
        }
    }
    Ok(json!({ "results": results }))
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenGuardError {
    pub code: &'static str,
    pub status: StatusCode,
    pub message: String,
}

fn has_admin_perm(perms: &str) -> bool {
    perms
        .split(|c: char| c.is_whitespace() || c == ',')
        .any(|p| p.trim().eq_ignore_ascii_case("ADMIN"))
}

fn count_other_static_admins(conn: &Connection, exclude_id: &str) -> i64 {
    let Ok(mut stmt) = conn.prepare(
        "SELECT id, permissions FROM client_tokens
         WHERE id != 'system' AND id NOT LIKE 'oauth:%' AND id != ?1",
    ) else {
        return 0;
    };
    let Ok(rows) = stmt.query_map(params![exclude_id], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    }) else {
        return 0;
    };
    rows.flatten()
        .filter(|(_, perms)| has_admin_perm(perms))
        .count() as i64
}

pub fn collect_client_tokens(
    conn: &Connection,
    current_session_client_id: Option<&str>,
) -> Vec<Value> {
    let mut out = Vec::new();
    if let Ok(mut stmt) = conn.prepare(
        "SELECT id, client_name, permissions, created_at, last_used_at
         FROM client_tokens
         WHERE id != 'system'
         ORDER BY created_at DESC",
    ) && let Ok(rows) = stmt.query_map([], |r| {
        let id: String = r.get(0)?;
        let is_current = current_session_client_id == Some(id.as_str());
        Ok(json!({
            "id": id,
            "client_name": r.get::<_, String>(1)?,
            "permissions": r.get::<_, String>(2)?,
            "is_oauth": id.starts_with("oauth:"),
            "is_current_session": is_current,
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
    let norm_perms = if has_admin_perm(permissions) {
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

/// Updates client token permissions with anti-self-lockout protection (PRD §6.3):
/// - Rejects `system` token.
/// - Rejects demoting the caller's own session token (`409 E_SELF_DEMOTE`).
/// - Rejects demoting the last remaining static `ADMIN` token (`409 E_LAST_ADMIN`).
/// Runs inside a single DB lock/savepoint so concurrent PATCHes cannot bypass the check.
pub fn update_client_token_permissions(
    conn: &Connection,
    id: &str,
    permissions: &str,
    current_session_client_id: &str,
) -> Result<bool, TokenGuardError> {
    if id == "system" {
        return Err(TokenGuardError {
            code: "E_SYSTEM_TOKEN",
            status: StatusCode::FORBIDDEN,
            message: "Cannot modify system token.".into(),
        });
    }
    let norm_perms = if has_admin_perm(permissions) {
        "ADMIN AGENT"
    } else {
        "AGENT"
    };
    let removing_admin = !has_admin_perm(norm_perms);

    if removing_admin && id == current_session_client_id {
        return Err(TokenGuardError {
            code: "E_SELF_DEMOTE",
            status: StatusCode::CONFLICT,
            message: "Tidak dapat menurunkan role token yang sedang dipakai sesi dashboard Anda."
                .into(),
        });
    }

    conn.execute_batch("SAVEPOINT sp_token_perm")
        .map_err(|e| TokenGuardError {
            code: "E_TOKEN_UPDATE_FAILED",
            status: StatusCode::INTERNAL_SERVER_ERROR,
            message: format!("savepoint failed: {e}"),
        })?;

    let existing_perms: Option<String> = conn
        .query_row(
            "SELECT permissions FROM client_tokens WHERE id = ?1",
            params![id],
            |r| r.get(0),
        )
        .optional()
        .unwrap_or(None);

    let Some(cur_perms) = existing_perms else {
        let _ = conn.execute_batch("RELEASE sp_token_perm");
        return Ok(false);
    };

    let is_static = !id.starts_with("oauth:");
    if removing_admin
        && is_static
        && has_admin_perm(&cur_perms)
        && count_other_static_admins(conn, id) == 0
    {
        let _ = conn.execute_batch("ROLLBACK TO sp_token_perm; RELEASE sp_token_perm;");
        return Err(TokenGuardError {
            code: "E_LAST_ADMIN",
            status: StatusCode::CONFLICT,
            message: "Tidak dapat menurunkan token ADMIN statis terakhir. Buat token ADMIN lain terlebih dahulu.".into(),
        });
    }

    let changed = conn
        .execute(
            "UPDATE client_tokens SET permissions = ?1 WHERE id = ?2",
            params![norm_perms, id],
        )
        .map_err(|e| {
            let _ = conn.execute_batch("ROLLBACK TO sp_token_perm; RELEASE sp_token_perm;");
            TokenGuardError {
                code: "E_TOKEN_UPDATE_FAILED",
                status: StatusCode::INTERNAL_SERVER_ERROR,
                message: format!("update_client_token_permissions failed: {e}"),
            }
        })?;

    let _ = conn.execute_batch("RELEASE sp_token_perm");
    Ok(changed > 0)
}

pub fn delete_client_token(
    conn: &Connection,
    id: &str,
    current_session_client_id: &str,
) -> Result<bool, TokenGuardError> {
    if id == "system" {
        return Err(TokenGuardError {
            code: "E_SYSTEM_TOKEN",
            status: StatusCode::FORBIDDEN,
            message: "Cannot delete system token.".into(),
        });
    }
    if id == current_session_client_id {
        return Err(TokenGuardError {
            code: "E_SELF_DEMOTE",
            status: StatusCode::CONFLICT,
            message: "Cannot delete the admin token currently backing your dashboard session."
                .into(),
        });
    }

    conn.execute_batch("SAVEPOINT sp_token_del")
        .map_err(|e| TokenGuardError {
            code: "E_TOKEN_DELETE_FAILED",
            status: StatusCode::INTERNAL_SERVER_ERROR,
            message: format!("savepoint failed: {e}"),
        })?;

    let existing_perms: Option<String> = conn
        .query_row(
            "SELECT permissions FROM client_tokens WHERE id = ?1",
            params![id],
            |r| r.get(0),
        )
        .optional()
        .unwrap_or(None);

    let Some(cur_perms) = existing_perms else {
        let _ = conn.execute_batch("RELEASE sp_token_del");
        return Ok(false);
    };

    let is_static = !id.starts_with("oauth:");
    if is_static && has_admin_perm(&cur_perms) && count_other_static_admins(conn, id) == 0 {
        let _ = conn.execute_batch("ROLLBACK TO sp_token_del; RELEASE sp_token_del;");
        return Err(TokenGuardError {
            code: "E_LAST_ADMIN",
            status: StatusCode::CONFLICT,
            message: "Tidak dapat menghapus token ADMIN statis terakhir.".into(),
        });
    }

    let changed = conn
        .execute("DELETE FROM client_tokens WHERE id = ?1", params![id])
        .map_err(|e| {
            let _ = conn.execute_batch("ROLLBACK TO sp_token_del; RELEASE sp_token_del;");
            TokenGuardError {
                code: "E_TOKEN_DELETE_FAILED",
                status: StatusCode::INTERNAL_SERVER_ERROR,
                message: format!("delete_client_token failed: {e}"),
            }
        })?;
    let _ = conn.execute_batch("RELEASE sp_token_del");
    Ok(changed > 0)
}

/// Neutralizes CSV formula injection (`=`, `+`, `-`, `@`, tab, CR) and quotes RFC-4180 cells (PRD §8.4).
pub fn neutralize_csv_cell(raw: &str) -> String {
    let first = raw.chars().next();
    let safe = if matches!(first, Some('=' | '+' | '-' | '@' | '\t' | '\r')) {
        format!("'{raw}")
    } else {
        raw.to_string()
    };
    if safe.contains(',') || safe.contains('"') || safe.contains('\n') || safe.contains('\r') {
        format!("\"{}\"", safe.replace('"', "\"\""))
    } else {
        safe
    }
}

/// Exports masked audit logs as CSV or NDJSON (max 10,000 rows, PRD §8.4).
pub fn export_audit(
    conn: &Connection,
    format: &str,
    from: Option<&str>,
    to: Option<&str>,
    limit: i64,
) -> Result<(String, &'static str), String> {
    if format != "csv" && format != "ndjson" {
        return Err("format must be 'csv' or 'ndjson'.".into());
    }
    let eff_limit = limit.clamp(1, 10_000);
    let mut clauses = Vec::new();
    let mut vals: Vec<rusqlite::types::Value> = Vec::new();
    if let Some(f) = from.map(str::trim).filter(|s| !s.is_empty()) {
        clauses.push("a.created_at >= ?".to_string());
        vals.push(rusqlite::types::Value::Text(f.to_string()));
    }
    if let Some(t) = to.map(str::trim).filter(|s| !s.is_empty()) {
        clauses.push("a.created_at <= ?".to_string());
        vals.push(rusqlite::types::Value::Text(t.to_string()));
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

    let mut stmt = conn
        .prepare(&sql)
        .map_err(|e| format!("export_audit prepare failed: {e}"))?;
    let rows = stmt
        .query_map(rusqlite::params_from_iter(vals.iter()), |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                r.get::<_, Option<String>>(2)?.unwrap_or_default(),
                r.get::<_, Option<String>>(3)?.unwrap_or_default(),
                r.get::<_, Option<String>>(4)?.unwrap_or_default(),
                r.get::<_, String>(5)?,
                r.get::<_, f64>(6)?,
                r.get::<_, String>(7)?,
                r.get::<_, Option<String>>(8)?.unwrap_or_default(),
                r.get::<_, Option<i64>>(9)?,
                r.get::<_, Option<String>>(10)?.unwrap_or_default(),
            ))
        })
        .map_err(|e| format!("export_audit query failed: {e}"))?;

    if format == "ndjson" {
        let mut out = String::new();
        for row in rows.flatten() {
            let line = json!({
                "id": row.0,
                "created_at": row.1,
                "client_id": row.2,
                "client_name": row.3,
                "tool_id": row.4,
                "status": row.5,
                "latency_ms": row.6,
                "action_tier": row.7,
                "masked_args_json": row.8,
                "output_chars": row.9,
                "session_id": row.10,
            });
            out.push_str(&serde_json::to_string(&line).unwrap_or_default());
            out.push('\n');
        }
        return Ok((out, "application/x-ndjson; charset=utf-8"));
    }

    let mut csv = String::from(
        "id,created_at,client_id,client_name,tool_id,status,latency_ms,action_tier,masked_args_json,output_chars,session_id\n",
    );
    for row in rows.flatten() {
        let cells = [
            neutralize_csv_cell(&row.0),
            neutralize_csv_cell(&row.1),
            neutralize_csv_cell(&row.2),
            neutralize_csv_cell(&row.3),
            neutralize_csv_cell(&row.4),
            neutralize_csv_cell(&row.5),
            format!("{:.2}", row.6),
            neutralize_csv_cell(&row.7),
            neutralize_csv_cell(&row.8),
            row.9.map(|n| n.to_string()).unwrap_or_default(),
            neutralize_csv_cell(&row.10),
        ];
        csv.push_str(&cells.join(","));
        csv.push('\n');
    }
    Ok((csv, "text/csv; charset=utf-8"))
}

/// Exports `~/.omnigate/servers.yaml` preserving `${VAR}` placeholders while masking
/// any hardcoded plaintext secrets in `env` or `headers` (PRD §8.5).
pub fn export_servers_yaml_masked(yaml_path: &Path) -> Result<String, String> {
    let mut doc = config::read_servers_doc(yaml_path)?;
    for entry in doc.values_mut() {
        if let Some(ref mut env_map) = entry.env {
            for (k, v) in env_map.iter_mut() {
                *v = mask_yaml_secret_value(k, v);
            }
        }
        if let Some(ref mut hdr_map) = entry.headers {
            for (k, v) in hdr_map.iter_mut() {
                *v = mask_yaml_secret_value(k, v);
            }
        }
    }
    Ok(config::serialize_servers_yaml(&doc))
}

#[cfg(unix)]
fn chmod_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(mode));
}

#[cfg(not(unix))]
fn chmod_mode(_path: &Path, _mode: u32) {}

/// Performs a native SQLite `VACUUM INTO` backup using a SEPARATE read-only WAL connection
/// so the main `AppState.db` Mutex is never blocked during backup (PRD §8.5).
/// Keeps the 14 newest backups in `backups_dir` (mode 0700, files 0600).
pub fn backup_database_native(db_path: &Path, backups_dir: &Path) -> Result<Value, String> {
    fs::create_dir_all(backups_dir).map_err(|e| format!("create backups dir failed: {e}"))?;
    chmod_mode(backups_dir, 0o700);

    let ts = Utc::now().format("%Y%m%dT%H%M%S%.3fZ").to_string();
    let filename = format!("omnigate-{ts}.db");
    let dest_path: PathBuf = backups_dir.join(&filename);
    let dest_str = dest_path.to_string_lossy().to_string();

    // Open a dedicated read-only connection so live MCP calls are never blocked
    let ro_conn = Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| format!("open readonly db for backup failed: {e}"))?;
    let _ = ro_conn.busy_timeout(std::time::Duration::from_secs(5));
    ro_conn
        .execute("VACUUM INTO ?1", params![dest_str])
        .map_err(|e| format!("VACUUM INTO failed: {e}"))?;
    drop(ro_conn);

    chmod_mode(&dest_path, 0o600);

    // Verify integrity of the backup copy
    let verify_conn = Connection::open_with_flags(
        &dest_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| format!("open backup for integrity_check failed: {e}"))?;
    let integrity: String = verify_conn
        .query_row("PRAGMA integrity_check", [], |r| r.get(0))
        .unwrap_or_else(|e| format!("error: {e}"));
    drop(verify_conn);

    if integrity != "ok" {
        let _ = fs::remove_file(&dest_path);
        return Err(format!("Backup integrity_check failed: {integrity}"));
    }

    let bytes = fs::metadata(&dest_path).map(|m| m.len()).unwrap_or(0);

    // Retain 14 most recent backups
    if let Ok(entries) = fs::read_dir(backups_dir) {
        let mut names: Vec<String> = entries
            .flatten()
            .filter_map(|e| {
                let n = e.file_name().into_string().ok()?;
                (n.starts_with("omnigate-") && n.ends_with(".db")).then_some(n)
            })
            .collect();
        names.sort();
        if names.len() > 14 {
            for old in &names[..names.len() - 14] {
                let _ = fs::remove_file(backups_dir.join(old));
            }
        }
    }

    Ok(json!({
        "ok": true,
        "path": dest_str,
        "bytes": bytes,
        "integrity": integrity,
    }))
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

    #[test]
    fn anti_self_lockout_blocks_self_demote_and_last_static_admin() {
        let conn = init_database(&DatabaseConfig {
            db_path: None,
            in_memory: true,
        })
        .unwrap();
        let a1 = create_static_client_token(&conn, "Admin 1", "ADMIN AGENT").unwrap();
        let a2 = create_static_client_token(&conn, "Admin 2", "ADMIN AGENT").unwrap();
        let id1 = a1["id"].as_str().unwrap();
        let id2 = a2["id"].as_str().unwrap();

        // 1. Self-demote blocked with 409 E_SELF_DEMOTE
        let err = update_client_token_permissions(&conn, id1, "AGENT", id1).unwrap_err();
        assert_eq!(err.code, "E_SELF_DEMOTE");
        assert_eq!(err.status, StatusCode::CONFLICT);

        // 2. Demote other admin succeeds while caller remains static ADMIN
        assert!(update_client_token_permissions(&conn, id2, "AGENT", id1).unwrap());

        // 3. Now id1 is the LAST static admin; even if called by an OAuth admin session,
        // demoting or deleting id1 MUST fail with 409 E_LAST_ADMIN
        let err_last =
            update_client_token_permissions(&conn, id1, "AGENT", "oauth:other").unwrap_err();
        assert_eq!(err_last.code, "E_LAST_ADMIN");
        assert_eq!(err_last.status, StatusCode::CONFLICT);

        let err_del_last = delete_client_token(&conn, id1, "oauth:other").unwrap_err();
        assert_eq!(err_del_last.code, "E_LAST_ADMIN");
        assert_eq!(err_del_last.status, StatusCode::CONFLICT);

        // 4. Two sequential demotes against two static admins (simulating race on single DB lock)
        assert!(update_client_token_permissions(&conn, id2, "ADMIN AGENT", id1).unwrap());
        assert!(update_client_token_permissions(&conn, id2, "AGENT", "oauth:adm").unwrap());
        let second_err =
            update_client_token_permissions(&conn, id1, "AGENT", "oauth:adm").unwrap_err();
        assert_eq!(second_err.code, "E_LAST_ADMIN");
    }

    #[test]
    fn tool_diff_bulk_review_csv_neutralization_and_native_backup_work() {
        let tmp = std::env::temp_dir().join(format!("omnigate-dash-test-{}", Uuid::new_v4()));
        fs::create_dir_all(&tmp).unwrap();
        let db_file = tmp.join("test.db");
        let conn = init_database(&DatabaseConfig {
            db_path: Some(db_file.clone()),
            in_memory: false,
        })
        .unwrap();
        seed_builtin_servers(&conn).unwrap();

        // Register a tool and then mutate its schema + annotations to trigger LOCKED_PENDING_REVIEW
        register_tool(
            &conn,
            "server-ops",
            &ToolDefinition {
                name: "diff_demo".into(),
                description: Some("Old desc".into()),
                input_schema: Some(json!({
                    "type": "object",
                    "properties": { "a": { "type": "string" } }
                })),
                annotations: Some(json!({ "readOnlyHint": true })),
            },
            &RegisterToolOptions {
                tier: ToolTier::Read,
                auto_approve: true,
                ..Default::default()
            },
        )
        .unwrap();
        register_tool(
            &conn,
            "server-ops",
            &ToolDefinition {
                name: "diff_demo".into(),
                description: Some("New desc".into()),
                input_schema: Some(json!({
                    "type": "object",
                    "properties": { "a": { "type": "string" }, "b": { "type": "number" } }
                })),
                annotations: Some(json!({ "destructiveHint": true })),
            },
            &RegisterToolOptions {
                tier: ToolTier::Destructive,
                auto_approve: true,
                ..Default::default()
            },
        )
        .unwrap();

        let detail = get_tool_detail(&conn, "server-ops::diff_demo").unwrap();
        assert_eq!(detail["status"], "LOCKED_PENDING_REVIEW");
        assert_eq!(detail["has_schema_or_annotation_change"], true);
        assert_eq!(detail["implied_tier"], 2);
        assert!(detail["tier_warning"].as_str().unwrap().contains("T0"));
        assert!(detail["diff_entries"].as_array().unwrap().len() >= 3);

        // Bulk review rejects > 200 ids
        let too_many: Vec<String> = (0..201).map(|i| format!("s::t{i}")).collect();
        assert!(bulk_review_tools(&conn, "approve", &too_many, "system").is_err());

        // Bulk review handles partial failure cleanly
        let bulk = bulk_review_tools(
            &conn,
            "approve",
            &["server-ops::diff_demo".into(), "server-ops::missing".into()],
            "system",
        )
        .unwrap();
        assert_eq!(bulk["results"][0]["ok"], true);
        assert_eq!(bulk["results"][1]["ok"], false);

        // CSV formula neutralization
        assert_eq!(neutralize_csv_cell("=CMD()"), "'=CMD()");
        assert_eq!(neutralize_csv_cell("+1+1"), "'+1+1");
        assert_eq!(neutralize_csv_cell("-2+3"), "'-2+3");
        assert_eq!(neutralize_csv_cell("@SUM(A1)"), "'@SUM(A1)");
        assert_eq!(neutralize_csv_cell("normal"), "normal");

        // Native SQLite VACUUM INTO backup on separate read-only connection
        let backup_dir = tmp.join("backups");
        let bres = backup_database_native(&db_file, &backup_dir).unwrap();
        assert_eq!(bres["ok"], true);
        assert_eq!(bres["integrity"], "ok");
        assert!(bres["bytes"].as_u64().unwrap() > 0);

        drop(conn);
        let _ = fs::remove_dir_all(&tmp);
    }
}
