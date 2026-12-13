//! OmniGate Full Rust Server (Wave 0-4) — standalone native axum binary without Node.js proxy.

#![forbid(unsafe_code)]

#[allow(dead_code)]
mod auth;
#[allow(dead_code)]
mod builtin;
#[allow(dead_code)]
mod config;
#[allow(dead_code)]
mod dashboard;
#[allow(dead_code)]
mod db;
#[allow(dead_code)]
mod gateway;
#[allow(dead_code)]
mod governor;
mod guards;
#[allow(dead_code)]
mod mcp;
#[allow(dead_code)]
mod oauth;
#[allow(dead_code)]
mod security;
#[allow(dead_code)]
mod units;
#[allow(dead_code)]
mod upstream;

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Body;
use axum::extract::{Path, Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware;
use axum::response::Response;
use axum::routing::{any, delete, get, patch, post};
use axum::serve::ListenerExt;
use rusqlite::Connection;
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::auth::{AuthenticatedClient, Permission};
use crate::security::ToolTier;

const MAX_BODY_BYTES: usize = 4 * 1024 * 1024;

#[derive(Clone)]
struct AppState {
    db: Arc<Mutex<Connection>>,
    mcp_sessions: mcp::McpSessionStore,
    registry: upstream::UpstreamRegistry,
    builtin: builtin::BuiltinExecutor,
    consent_store: oauth::ConsentStore,
    runtime_cfg: Arc<RwLock<db::GatewayRuntimeConfig>>,
    servers_yaml_path: PathBuf,
    port: u16,
    issuer: String,
    public_url: Option<String>,
    started_at: Instant,
}

impl AppState {
    fn snapshot_cfg(&self) -> db::GatewayRuntimeConfig {
        self.runtime_cfg
            .read()
            .map(|g| g.clone())
            .unwrap_or_else(|_| db::GatewayRuntimeConfig::from_env(self.public_url.as_deref()))
    }
}

#[derive(Serialize)]
struct HealthServers {
    total: i64,
    active: i64,
    degraded: i64,
}

#[derive(Serialize)]
struct HealthResponse {
    status: &'static str,
    service: &'static str,
    port: u16,
    db: String,
    schema_version: i32,
    version: &'static str,
    uptime_seconds: u64,
    mcp_sessions: usize,
    servers: HealthServers,
}

#[derive(Serialize)]
struct FastifyNotFoundBody {
    message: String,
    error: &'static str,
    #[serde(rename = "statusCode")]
    status_code: u16,
}

fn parse_query_map(uri: &axum::http::Uri) -> HashMap<String, String> {
    let mut map = HashMap::new();
    if let Some(q) = uri.query() {
        for (k, v) in url::form_urlencoded::parse(q.as_bytes()) {
            map.insert(k.into_owned(), v.into_owned());
        }
    }
    map
}

fn db_lock_error() -> Response {
    oauth::oauth_error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "server_error",
        Some("Database lock error."),
    )
}

async fn read_body_bytes(body: Body) -> Result<axum::body::Bytes, Response> {
    axum::body::to_bytes(body, MAX_BODY_BYTES)
        .await
        .map_err(|_| {
            oauth::oauth_error(
                StatusCode::PAYLOAD_TOO_LARGE,
                "invalid_request",
                Some("Request body too large."),
            )
        })
}

fn parse_json_object(bytes: &[u8]) -> Map<String, Value> {
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Map::new();
    }
    serde_json::from_slice::<Value>(bytes)
        .ok()
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default()
}

fn require_admin_bearer(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<AuthenticatedClient, Response> {
    let conn = state.db.lock().map_err(|_| db_lock_error())?;
    auth::require_permission(&conn, headers, &[Permission::Admin], None)
}

fn require_dashboard_sess(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<dashboard::DashboardSession, Response> {
    let conn = state.db.lock().map_err(|_| db_lock_error())?;
    dashboard::get_dashboard_session(&conn, headers)
        .ok_or_else(dashboard::dashboard_unauth_response)
}

// ---------------------------------------------------------------------------
// Health & Dashboard HTML / Login / Logout
// ---------------------------------------------------------------------------

async fn health_handler(State(state): State<AppState>) -> Response {
    let (db_status, schema_version, counts) = match state.db.lock() {
        Ok(conn) => db::query_health_db(&conn),
        Err(_) => ("error".to_string(), 0, db::ServerCounts::default()),
    };
    let body = HealthResponse {
        status: "ok",
        service: "omnigate",
        port: state.port,
        db: db_status,
        schema_version,
        version: env!("CARGO_PKG_VERSION"),
        uptime_seconds: state.started_at.elapsed().as_secs(),
        mcp_sessions: state.mcp_sessions.active_count(),
        servers: HealthServers {
            total: counts.total,
            active: counts.active,
            degraded: counts.degraded,
        },
    };
    guards::json_serialize_response(StatusCode::OK, &body)
}

async fn root_handler(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let Ok(conn) = state.db.lock() else {
        return db_lock_error();
    };
    dashboard::handle_root(
        &conn,
        &headers,
        state.public_url.as_deref(),
        env!("CARGO_PKG_VERSION"),
    )
}

async fn login_get_handler(State(state): State<AppState>, req: Request<Body>) -> Response {
    let query = parse_query_map(req.uri());
    let Ok(conn) = state.db.lock() else {
        return db_lock_error();
    };
    dashboard::handle_login_get(&conn, req.headers(), &query, env!("CARGO_PKG_VERSION"))
}

async fn login_post_handler(State(state): State<AppState>, req: Request<Body>) -> Response {
    let (parts, body) = req.into_parts();
    let query = parse_query_map(&parts.uri);
    let bytes = match read_body_bytes(body).await {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    let Ok(conn) = state.db.lock() else {
        return db_lock_error();
    };
    dashboard::handle_login_post(
        &conn,
        &parts.headers,
        &query,
        &bytes,
        state.public_url.as_deref(),
    )
}

async fn logout_post_handler(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let Ok(conn) = state.db.lock() else {
        return db_lock_error();
    };
    dashboard::handle_logout_post(&conn, &headers, state.public_url.as_deref())
}

// ---------------------------------------------------------------------------
// OAuth 2.0 Authorization Server (Full Wave 4)
// ---------------------------------------------------------------------------

async fn well_known_as_handler(State(state): State<AppState>) -> Response {
    guards::json_serialize_response(StatusCode::OK, &oauth::build_as_metadata(&state.issuer))
}

async fn well_known_pr_handler(State(state): State<AppState>) -> Response {
    guards::json_serialize_response(
        StatusCode::OK,
        &oauth::build_protected_resource_metadata(&state.issuer),
    )
}

async fn register_handler(State(state): State<AppState>, req: Request<Body>) -> Response {
    let (parts, body) = req.into_parts();
    let bytes = match read_body_bytes(body).await {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    let dcr_enabled = state.snapshot_cfg().oauth_dcr_enabled;
    let Ok(conn) = state.db.lock() else {
        return db_lock_error();
    };
    oauth::handle_register_with_dcr(&conn, &parts.headers, &bytes, dcr_enabled)
}

async fn authorize_get_handler(State(state): State<AppState>, req: Request<Body>) -> Response {
    let query = parse_query_map(req.uri());
    let req_url = req
        .uri()
        .path_and_query()
        .map_or("/authorize", |pq| pq.as_str())
        .to_string();

    let (params, has_session) = {
        let Ok(conn) = state.db.lock() else {
            return db_lock_error();
        };
        let validated = match oauth::validate_authorize_query(&conn, &query) {
            Ok(p) => p,
            Err(resp) => return resp,
        };
        let sess = dashboard::get_dashboard_session(&conn, req.headers()).is_some();
        (validated, sess)
    };

    if !has_session {
        let encoded_next: String =
            url::form_urlencoded::byte_serialize(req_url.as_bytes()).collect();
        return oauth::redirect_response(&format!("/login?next={encoded_next}"));
    }

    let csrf = state.consent_store.issue(&params);
    dashboard::html_response(oauth::consent_html(&params, &csrf))
}

async fn authorize_post_handler(State(state): State<AppState>, req: Request<Body>) -> Response {
    let (parts, body) = req.into_parts();
    let bytes = match read_body_bytes(body).await {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    let Ok(conn) = state.db.lock() else {
        return db_lock_error();
    };
    oauth::handle_authorize_post(&conn, &state.consent_store, &parts.headers, &bytes)
}

async fn token_handler(State(state): State<AppState>, req: Request<Body>) -> Response {
    let (parts, body) = req.into_parts();
    let bytes = match read_body_bytes(body).await {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    let Ok(conn) = state.db.lock() else {
        return db_lock_error();
    };
    oauth::handle_token_post(&conn, &parts.headers, &bytes)
}

// ---------------------------------------------------------------------------
// MCP Streamable HTTP & Legacy SSE
// ---------------------------------------------------------------------------

async fn mcp_handler(State(state): State<AppState>, req: Request<Body>) -> Response {
    let challenge = format!(
        "Bearer resource_metadata=\"{}\"",
        oauth::protected_resource_metadata_url(&state.issuer)
    );
    let (parts, body) = req.into_parts();
    let client = match state.db.lock() {
        Ok(conn) => match auth::require_permission(
            &conn,
            &parts.headers,
            &[Permission::Agent, Permission::Admin],
            Some(&challenge),
        ) {
            Ok(c) => c,
            Err(resp) => return resp,
        },
        Err(_) => return db_lock_error(),
    };

    let bytes = match read_body_bytes(body).await {
        Ok(b) => b,
        Err(resp) => return resp,
    };

    let cfg = state.snapshot_cfg();
    mcp::handle_mcp_http(
        &parts.method,
        &parts.headers,
        &bytes,
        &client,
        &state.mcp_sessions,
        &state.db,
        &state.registry,
        &state.builtin,
        &cfg,
    )
    .await
}

async fn sse_get_handler(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let challenge = format!(
        "Bearer resource_metadata=\"{}\"",
        oauth::protected_resource_metadata_url(&state.issuer)
    );
    let Ok(conn) = state.db.lock() else {
        return db_lock_error();
    };
    if let Err(resp) = auth::require_permission(
        &conn,
        &headers,
        &[Permission::Agent, Permission::Admin],
        Some(&challenge),
    ) {
        return resp;
    }
    guards::json_serialize_response(
        StatusCode::METHOD_NOT_ALLOWED,
        &json!({
            "error": "E_SSE_DEPRECATED",
            "message": "Legacy SSE transport is disabled in native Rust server; use Streamable HTTP POST /mcp."
        }),
    )
}

async fn sse_messages_post_handler(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let challenge = format!(
        "Bearer resource_metadata=\"{}\"",
        oauth::protected_resource_metadata_url(&state.issuer)
    );
    let Ok(conn) = state.db.lock() else {
        return db_lock_error();
    };
    if let Err(resp) = auth::require_permission(
        &conn,
        &headers,
        &[Permission::Agent, Permission::Admin],
        Some(&challenge),
    ) {
        return resp;
    }
    guards::json_serialize_response(
        StatusCode::NOT_FOUND,
        &json!({ "error": "E_SESSION_NOT_FOUND" }),
    )
}

// ---------------------------------------------------------------------------
// Admin Endpoints (/admin/* — Bearer ADMIN)
// ---------------------------------------------------------------------------

async fn admin_servers_list_handler(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(resp) = require_admin_bearer(&state, &headers) {
        return resp;
    }
    let Ok(conn) = state.db.lock() else {
        return db_lock_error();
    };
    let mut servers = Vec::new();
    if let Ok(mut stmt) = conn.prepare(
        "SELECT id, display_name, transport, url, status FROM servers ORDER BY display_name",
    ) && let Ok(rows) = stmt.query_map([], |r| {
        Ok(json!({
            "id": r.get::<_, String>(0)?,
            "display_name": r.get::<_, String>(1)?,
            "transport": r.get::<_, String>(2)?,
            "url": r.get::<_, Option<String>>(3)?,
            "status": r.get::<_, String>(4)?,
        }))
    }) {
        for row in rows.flatten() {
            servers.push(row);
        }
    }
    guards::json_serialize_response(StatusCode::OK, &json!({ "servers": servers }))
}

async fn admin_servers_add_handler(State(state): State<AppState>, req: Request<Body>) -> Response {
    let (parts, body) = req.into_parts();
    if let Err(resp) = require_admin_bearer(&state, &parts.headers) {
        return resp;
    }
    let bytes = match read_body_bytes(body).await {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    let obj = parse_json_object(&bytes);
    let id_opt = obj.get("id").and_then(Value::as_str);
    match state.registry.add(&state.db, id_opt, &obj).await {
        Ok(val) => guards::json_serialize_response(StatusCode::OK, &val),
        Err(msg) => guards::json_serialize_response(
            StatusCode::BAD_REQUEST,
            &json!({ "error": "E_SERVER_ADD_FAILED", "message": msg }),
        ),
    }
}

async fn admin_servers_patch_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
    req: Request<Body>,
) -> Response {
    let (parts, body) = req.into_parts();
    if let Err(resp) = require_admin_bearer(&state, &parts.headers) {
        return resp;
    }
    let bytes = match read_body_bytes(body).await {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    let obj = parse_json_object(&bytes);
    match state.registry.update(&state.db, &id, &obj).await {
        Ok(val) => guards::json_serialize_response(StatusCode::OK, &val),
        Err(msg) => {
            let status = if msg.contains("NOT_FOUND") {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::BAD_REQUEST
            };
            guards::json_serialize_response(
                status,
                &json!({ "error": "E_SERVER_UPDATE_FAILED", "message": msg }),
            )
        }
    }
}

async fn admin_servers_delete_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = require_admin_bearer(&state, &headers) {
        return resp;
    }
    match state.registry.remove(&state.db, &id).await {
        Ok(val) => guards::json_serialize_response(StatusCode::OK, &val),
        Err(msg) => guards::json_serialize_response(
            StatusCode::BAD_REQUEST,
            &json!({ "error": "E_SERVER_REMOVE_FAILED", "message": msg }),
        ),
    }
}

async fn admin_servers_enable_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = require_admin_bearer(&state, &headers) {
        return resp;
    }
    match state.registry.set_enabled(&state.db, &id, true).await {
        Ok(val) => guards::json_serialize_response(StatusCode::OK, &val),
        Err(msg) => guards::json_serialize_response(
            StatusCode::NOT_FOUND,
            &json!({ "error": "E_SERVER_ENABLE_FAILED", "message": msg }),
        ),
    }
}

async fn admin_servers_disable_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = require_admin_bearer(&state, &headers) {
        return resp;
    }
    match state.registry.set_enabled(&state.db, &id, false).await {
        Ok(val) => guards::json_serialize_response(StatusCode::OK, &val),
        Err(msg) => guards::json_serialize_response(
            StatusCode::NOT_FOUND,
            &json!({ "error": "E_SERVER_DISABLE_FAILED", "message": msg }),
        ),
    }
}

async fn admin_servers_history_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = require_admin_bearer(&state, &headers) {
        return resp;
    }
    guards::json_serialize_response(
        StatusCode::OK,
        &json!({ "history": state.registry.history() }),
    )
}

async fn admin_servers_rollback_handler(
    State(state): State<AppState>,
    req: Request<Body>,
) -> Response {
    let (parts, body) = req.into_parts();
    if let Err(resp) = require_admin_bearer(&state, &parts.headers) {
        return resp;
    }
    let bytes = match read_body_bytes(body).await {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    let obj = parse_json_object(&bytes);
    let Some(snap) = obj
        .get("snapshot")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    else {
        return guards::json_serialize_response(
            StatusCode::BAD_REQUEST,
            &json!({
                "error": "E_SNAPSHOT_REQUIRED",
                "message": "Body wajib { \"snapshot\": \"<file>.yaml\" }."
            }),
        );
    };
    match state.registry.rollback(&state.db, snap).await {
        Ok(val) => guards::json_serialize_response(StatusCode::OK, &val),
        Err(msg) => guards::json_serialize_response(
            StatusCode::BAD_REQUEST,
            &json!({ "error": "E_ROLLBACK_FAILED", "message": msg }),
        ),
    }
}

async fn admin_tools_list_handler(State(state): State<AppState>, req: Request<Body>) -> Response {
    let query = parse_query_map(req.uri());
    if let Err(resp) = require_admin_bearer(&state, req.headers()) {
        return resp;
    }
    let Ok(conn) = state.db.lock() else {
        return db_lock_error();
    };
    let status_filter = query
        .get("status")
        .map(String::as_str)
        .filter(|s| !s.is_empty());
    let mut tools = Vec::new();
    let map_row = |r: &rusqlite::Row<'_>| -> rusqlite::Result<Value> {
        Ok(json!({
            "id": r.get::<_, String>(0)?,
            "server_id": r.get::<_, String>(1)?,
            "name": r.get::<_, String>(2)?,
            "description_compact": r.get::<_, String>(3)?,
            "tier": r.get::<_, Option<i64>>(4)?,
            "status": r.get::<_, String>(5)?,
            "is_enabled": r.get::<_, i64>(6)?,
        }))
    };
    if let Some(st) = status_filter {
        if let Ok(mut stmt) = conn.prepare(
            "SELECT id, server_id, name, description_compact, tier, status, is_enabled
             FROM tools WHERE status = ?1 ORDER BY updated_at DESC",
        ) && let Ok(rows) = stmt.query_map(rusqlite::params![st], map_row)
        {
            for r in rows.flatten() {
                tools.push(r);
            }
        }
    } else if let Ok(mut stmt) = conn.prepare(
        "SELECT id, server_id, name, description_compact, tier, status, is_enabled
         FROM tools ORDER BY updated_at DESC LIMIT 500",
    ) && let Ok(rows) = stmt.query_map([], map_row)
    {
        for r in rows.flatten() {
            tools.push(r);
        }
    }
    guards::json_serialize_response(StatusCode::OK, &json!({ "tools": tools }))
}

async fn admin_tool_approve_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
    req: Request<Body>,
) -> Response {
    let (parts, body) = req.into_parts();
    if let Err(resp) = require_admin_bearer(&state, &parts.headers) {
        return resp;
    }
    let bytes = match read_body_bytes(body).await {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    let obj = parse_json_object(&bytes);
    let tier = match obj.get("tier") {
        None | Some(Value::Null) => None,
        Some(v) => match v.as_i64().and_then(ToolTier::from_i64) {
            Some(t) => Some(t),
            None => {
                return guards::json_serialize_response(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": "E_INVALID_TIER", "message": "tier must be 0, 1, or 2." }),
                );
            }
        },
    };
    let Ok(conn) = state.db.lock() else {
        return db_lock_error();
    };
    match dashboard::approve_tool(&conn, &id, tier) {
        Ok(()) => guards::json_serialize_response(
            StatusCode::OK,
            &json!({ "ok": true, "tool_id": id, "status": "ACTIVE" }),
        ),
        Err(msg) => guards::json_serialize_response(
            StatusCode::NOT_FOUND,
            &json!({ "error": "E_TOOL_NOT_FOUND", "message": msg }),
        ),
    }
}

async fn admin_tool_reject_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = require_admin_bearer(&state, &headers) {
        return resp;
    }
    let Ok(conn) = state.db.lock() else {
        return db_lock_error();
    };
    match dashboard::reject_tool(&conn, &id) {
        Ok(true) => guards::json_serialize_response(
            StatusCode::OK,
            &json!({ "ok": true, "tool_id": id, "status": "REJECTED" }),
        ),
        Ok(false) => guards::json_serialize_response(
            StatusCode::NOT_FOUND,
            &json!({ "error": "E_TOOL_NOT_FOUND" }),
        ),
        Err(msg) => guards::json_serialize_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &json!({ "error": "E_INTERNAL", "message": msg }),
        ),
    }
}

async fn admin_approvals_list_handler(
    State(state): State<AppState>,
    req: Request<Body>,
) -> Response {
    let query = parse_query_map(req.uri());
    if let Err(resp) = require_admin_bearer(&state, req.headers()) {
        return resp;
    }
    let Ok(conn) = state.db.lock() else {
        return db_lock_error();
    };
    let status = query
        .get("status")
        .map(String::as_str)
        .filter(|s| !s.is_empty());
    match dashboard::list_tier2_approvals(&conn, status) {
        Ok(approvals) => {
            guards::json_serialize_response(StatusCode::OK, &json!({ "approvals": approvals }))
        }
        Err(msg) => guards::json_serialize_response(
            StatusCode::BAD_REQUEST,
            &json!({ "error": "E_INVALID_APPROVAL_STATUS", "message": msg }),
        ),
    }
}

async fn admin_approval_decide(
    state: &AppState,
    headers: &HeaderMap,
    id: &str,
    decision: &'static str,
) -> Response {
    let client = match require_admin_bearer(state, headers) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    if client.is_oauth() {
        return guards::json_serialize_response(
            StatusCode::FORBIDDEN,
            &json!({
                "error": "E_PERMISSION_DENIED",
                "message": "OAuth clients cannot decide destructive approvals."
            }),
        );
    }
    let Ok(conn) = state.db.lock() else {
        return db_lock_error();
    };
    if !dashboard::approval_exists(&conn, id) {
        return guards::json_serialize_response(
            StatusCode::NOT_FOUND,
            &json!({
                "error": "E_APPROVAL_NOT_FOUND",
                "message": format!("Approval '{id}' tidak ditemukan.")
            }),
        );
    }
    match gateway::decide_tier2_approval(&conn, id, decision, &client.id) {
        Ok(true) => guards::json_serialize_response(
            StatusCode::OK,
            &json!({ "ok": true, "approval_id": id, "status": decision }),
        ),
        Ok(false) => guards::json_serialize_response(
            StatusCode::BAD_REQUEST,
            &json!({
                "error": "E_APPROVAL_NOT_PENDING",
                "message": "Approval sudah diputuskan atau kedaluwarsa."
            }),
        ),
        Err(msg) => guards::json_serialize_response(
            StatusCode::BAD_REQUEST,
            &json!({ "error": "E_APPROVAL_FAILED", "message": msg }),
        ),
    }
}

async fn admin_approval_approve_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    admin_approval_decide(&state, &headers, &id, "APPROVED").await
}

async fn admin_approval_reject_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    admin_approval_decide(&state, &headers, &id, "REJECTED").await
}

async fn admin_grants_list_handler(State(state): State<AppState>, req: Request<Body>) -> Response {
    let query = parse_query_map(req.uri());
    if let Err(resp) = require_admin_bearer(&state, req.headers()) {
        return resp;
    }
    let Ok(conn) = state.db.lock() else {
        return db_lock_error();
    };
    let cid = query
        .get("client_id")
        .map(String::as_str)
        .filter(|s| !s.is_empty());
    let grants = dashboard::list_client_grants(&conn, cid);
    guards::json_serialize_response(StatusCode::OK, &json!({ "grants": grants }))
}

async fn admin_grants_upsert_handler(
    State(state): State<AppState>,
    req: Request<Body>,
) -> Response {
    let (parts, body) = req.into_parts();
    let client = match require_admin_bearer(&state, &parts.headers) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    if client.is_oauth() {
        return guards::json_serialize_response(
            StatusCode::FORBIDDEN,
            &json!({
                "error": "E_PERMISSION_DENIED",
                "message": "OAuth clients cannot modify client_grants."
            }),
        );
    }
    let bytes = match read_body_bytes(body).await {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    let obj = parse_json_object(&bytes);
    let cid = obj
        .get("client_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let pat = obj
        .get("server_pattern")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let max_tier = obj.get("max_tier").and_then(Value::as_i64);
    let Some(tier) = max_tier else {
        return guards::json_serialize_response(
            StatusCode::BAD_REQUEST,
            &json!({
                "error": "E_INVALID_GRANT",
                "message": "Body wajib { client_id, server_pattern, max_tier }."
            }),
        );
    };
    if cid.is_empty() || pat.is_empty() {
        return guards::json_serialize_response(
            StatusCode::BAD_REQUEST,
            &json!({
                "error": "E_INVALID_GRANT",
                "message": "Body wajib { client_id, server_pattern, max_tier }."
            }),
        );
    }
    let Ok(conn) = state.db.lock() else {
        return db_lock_error();
    };
    match dashboard::upsert_client_grant(&conn, cid, pat, tier) {
        Ok(()) => guards::json_serialize_response(
            StatusCode::OK,
            &json!({
                "ok": true,
                "client_id": cid,
                "server_pattern": pat,
                "max_tier": tier,
            }),
        ),
        Err(msg) => guards::json_serialize_response(
            StatusCode::BAD_REQUEST,
            &json!({ "error": "E_INVALID_GRANT", "message": msg }),
        ),
    }
}

async fn admin_grants_delete_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let client = match require_admin_bearer(&state, &headers) {
        Ok(c) => c,
        Err(resp) => return resp,
    };
    if client.is_oauth() {
        return guards::json_serialize_response(
            StatusCode::FORBIDDEN,
            &json!({
                "error": "E_PERMISSION_DENIED",
                "message": "OAuth clients cannot modify client_grants."
            }),
        );
    }
    let Ok(conn) = state.db.lock() else {
        return db_lock_error();
    };
    match dashboard::delete_client_grant_by_id(&conn, &id) {
        Ok(true) => {
            guards::json_serialize_response(StatusCode::OK, &json!({ "ok": true, "grant_id": id }))
        }
        Ok(false) => guards::json_serialize_response(
            StatusCode::NOT_FOUND,
            &json!({
                "error": "E_GRANT_NOT_FOUND",
                "message": format!("Grant '{id}' tidak ditemukan.")
            }),
        ),
        Err(msg) => guards::json_serialize_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &json!({ "error": "E_INTERNAL", "message": msg }),
        ),
    }
}

// ---------------------------------------------------------------------------
// Dashboard API Endpoints (/dashboard/api/* — ogn_dash session cookie)
// ---------------------------------------------------------------------------

async fn dash_overview_handler(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(resp) = require_dashboard_sess(&state, &headers) {
        return resp;
    }
    let cfg = state.snapshot_cfg();
    let Ok(conn) = state.db.lock() else {
        return db_lock_error();
    };
    let transport = if guards::is_https_request(&headers, state.public_url.as_deref()) {
        "https"
    } else {
        "http"
    };
    let body = dashboard::collect_overview(
        &conn,
        env!("CARGO_PKG_VERSION"),
        transport,
        state.started_at.elapsed().as_secs(),
        state.mcp_sessions.active_count(),
        cfg.mcp_max_sessions,
        cfg.mcp_max_parallel_calls,
    );
    guards::json_serialize_response(StatusCode::OK, &body)
}

async fn dash_upstreams_handler(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(resp) = require_dashboard_sess(&state, &headers) {
        return resp;
    }
    let mut rows = {
        let Ok(conn) = state.db.lock() else {
            return db_lock_error();
        };
        dashboard::collect_upstreams(&conn)
    };
    let managed_entries = config::read_servers_doc(&state.servers_yaml_path).unwrap_or_default();
    for item in &mut rows {
        if let Some(obj) = item.as_object_mut()
            && let Some(id) = obj.get("id").and_then(Value::as_str).map(ToString::to_string)
        {
            let connected = match state.registry.get(&id).await {
                Some(c) => c.is_connected().await,
                None => builtin::BuiltinExecutor::is_builtin_server(&id),
            };
            obj.insert("connected".into(), Value::Bool(connected));
            obj.insert(
                "managed".into(),
                Value::Bool(managed_entries.contains_key(&id)),
            );
            obj.insert(
                "builtin".into(),
                Value::Bool(builtin::BuiltinExecutor::is_builtin_server(&id)),
            );
        }
    }
    guards::json_serialize_response(StatusCode::OK, &rows)
}

async fn dash_system_handler(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(resp) = require_dashboard_sess(&state, &headers) {
        return resp;
    }
    let info = tokio::task::spawn_blocking(dashboard::collect_system)
        .await
        .unwrap_or_else(|_| json!({}));
    guards::json_serialize_response(StatusCode::OK, &info)
}

async fn dash_tools_handler(State(state): State<AppState>, req: Request<Body>) -> Response {
    let query = parse_query_map(req.uri());
    if let Err(resp) = require_dashboard_sess(&state, req.headers()) {
        return resp;
    }
    let q = query.get("q").map(String::as_str);
    let server = query.get("server").map(String::as_str);
    let status = query.get("status").map(String::as_str);
    let tier = query.get("tier").and_then(|s| s.parse::<i64>().ok());
    let limit = query
        .get("limit")
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(500);
    let Ok(conn) = state.db.lock() else {
        return db_lock_error();
    };
    guards::json_serialize_response(
        StatusCode::OK,
        &dashboard::collect_tools_filtered(&conn, q, server, status, tier, limit),
    )
}

async fn dash_tool_get_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = require_dashboard_sess(&state, &headers) {
        return resp;
    }
    let Ok(conn) = state.db.lock() else {
        return db_lock_error();
    };
    match dashboard::get_tool_detail(&conn, &id) {
        Some(detail) => guards::json_serialize_response(StatusCode::OK, &detail),
        None => guards::json_serialize_response(
            StatusCode::NOT_FOUND,
            &json!({ "error": "E_TOOL_NOT_FOUND", "message": format!("Tool '{id}' not found.") }),
        ),
    }
}

async fn dash_tool_patch_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
    req: Request<Body>,
) -> Response {
    let (parts, body) = req.into_parts();
    if let Err(resp) = require_dashboard_sess(&state, &parts.headers) {
        return resp;
    }
    let bytes = match read_body_bytes(body).await {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    let obj = parse_json_object(&bytes);
    let tier = match obj.get("tier") {
        None | Some(Value::Null) => None,
        Some(v) => match v.as_i64().and_then(ToolTier::from_i64) {
            Some(t) => Some(t),
            None => {
                return guards::json_serialize_response(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": "E_INVALID_TIER", "message": "tier must be 0, 1, or 2." }),
                );
            }
        },
    };
    let is_enabled = obj.get("is_enabled").and_then(Value::as_bool);
    let is_pinned = obj.get("is_pinned").and_then(Value::as_bool);
    let Ok(conn) = state.db.lock() else {
        return db_lock_error();
    };
    match dashboard::patch_tool_settings(&conn, &id, tier, is_enabled, is_pinned) {
        Ok(true) => guards::json_serialize_response(
            StatusCode::OK,
            &json!({ "ok": true, "tool_id": id }),
        ),
        Ok(false) => guards::json_serialize_response(
            StatusCode::NOT_FOUND,
            &json!({ "error": "E_TOOL_NOT_FOUND" }),
        ),
        Err(msg) => guards::json_serialize_response(
            StatusCode::BAD_REQUEST,
            &json!({ "error": "E_TOOL_UPDATE_FAILED", "message": msg }),
        ),
    }
}

async fn dash_tool_test_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
    req: Request<Body>,
) -> Response {
    let (parts, body) = req.into_parts();
    let sess = match require_dashboard_sess(&state, &parts.headers) {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    let bytes = match read_body_bytes(body).await {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    let obj = parse_json_object(&bytes);
    let tool_args = obj
        .get("arguments")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let Ok((server_id, tool_name)) = gateway::parse_tool_id(&id) else {
        return guards::json_serialize_response(
            StatusCode::BAD_REQUEST,
            &json!({ "error": "E_INVALID_IDENTIFIER", "message": "Invalid tool ID format." }),
        );
    };
    let cfg = state.snapshot_cfg();
    match mcp::execute_tool_playground(
        &state.db,
        &state.registry,
        &state.builtin,
        &sess.client_id,
        server_id,
        tool_name,
        &tool_args,
        cfg.output_char_limit,
    )
    .await
    {
        Ok(val) => guards::json_serialize_response(StatusCode::OK, &val),
        Err(msg) => guards::json_serialize_response(
            StatusCode::BAD_REQUEST,
            &json!({ "error": "E_TOOL_EXEC_FAILED", "message": msg }),
        ),
    }
}

async fn dash_tool_approve_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
    req: Request<Body>,
) -> Response {
    let (parts, body) = req.into_parts();
    if let Err(resp) = require_dashboard_sess(&state, &parts.headers) {
        return resp;
    }
    let bytes = match read_body_bytes(body).await {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    let obj = parse_json_object(&bytes);
    let tier = match obj.get("tier") {
        None | Some(Value::Null) => None,
        Some(v) => match v.as_i64().and_then(ToolTier::from_i64) {
            Some(t) => Some(t),
            None => {
                return guards::json_serialize_response(
                    StatusCode::BAD_REQUEST,
                    &json!({ "error": "E_INVALID_TIER", "message": "tier must be 0, 1, or 2." }),
                );
            }
        },
    };
    let Ok(conn) = state.db.lock() else {
        return db_lock_error();
    };
    match dashboard::approve_tool(&conn, &id, tier) {
        Ok(()) => guards::json_serialize_response(
            StatusCode::OK,
            &json!({ "ok": true, "tool_id": id, "status": "ACTIVE" }),
        ),
        Err(msg) => guards::json_serialize_response(
            StatusCode::NOT_FOUND,
            &json!({ "error": "E_TOOL_NOT_FOUND", "message": msg }),
        ),
    }
}

async fn dash_tool_reject_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = require_dashboard_sess(&state, &headers) {
        return resp;
    }
    let Ok(conn) = state.db.lock() else {
        return db_lock_error();
    };
    match dashboard::reject_tool(&conn, &id) {
        Ok(true) => guards::json_serialize_response(
            StatusCode::OK,
            &json!({ "ok": true, "tool_id": id, "status": "REJECTED" }),
        ),
        Ok(false) => guards::json_serialize_response(
            StatusCode::NOT_FOUND,
            &json!({ "error": "E_TOOL_NOT_FOUND" }),
        ),
        Err(msg) => guards::json_serialize_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &json!({ "error": "E_INTERNAL", "message": msg }),
        ),
    }
}

async fn dash_audit_handler(State(state): State<AppState>, req: Request<Body>) -> Response {
    let query = parse_query_map(req.uri());
    if let Err(resp) = require_dashboard_sess(&state, req.headers()) {
        return resp;
    }
    let q = query.get("q").map(String::as_str);
    let status = query.get("status").map(String::as_str);
    let tier = query.get("tier").map(String::as_str);
    let limit = query
        .get("limit")
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(100);
    let Ok(conn) = state.db.lock() else {
        return db_lock_error();
    };
    guards::json_serialize_response(
        StatusCode::OK,
        &dashboard::collect_audit_filtered(&conn, q, status, tier, limit),
    )
}

async fn dash_settings_get_handler(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(resp) = require_dashboard_sess(&state, &headers) {
        return resp;
    }
    let cfg = state.snapshot_cfg();
    guards::json_serialize_response(
        StatusCode::OK,
        &json!({
            "settings": cfg,
            "default_mcp_instructions": mcp::MCP_INSTRUCTIONS,
        }),
    )
}

async fn dash_settings_patch_handler(State(state): State<AppState>, req: Request<Body>) -> Response {
    let (parts, body) = req.into_parts();
    if let Err(resp) = require_dashboard_sess(&state, &parts.headers) {
        return resp;
    }
    let bytes = match read_body_bytes(body).await {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    let patch = parse_json_object(&bytes);
    let updated = {
        let Ok(conn) = state.db.lock() else {
            return db_lock_error();
        };
        let Ok(mut cfg) = state.runtime_cfg.write() else {
            return db_lock_error();
        };
        if let Err(msg) = cfg.apply_patch(&conn, &patch, state.public_url.as_deref()) {
            return guards::json_serialize_response(
                StatusCode::BAD_REQUEST,
                &json!({ "error": "E_INVALID_SETTINGS", "message": msg }),
            );
        }
        cfg.clone()
    };
    state.mcp_sessions.update_limits(
        updated.mcp_max_sessions,
        updated.mcp_session_idle_ms,
        updated.mcp_max_sessions_per_client,
    );
    guards::json_serialize_response(StatusCode::OK, &json!({ "ok": true, "settings": updated }))
}

async fn dash_sessions_list_handler(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(resp) = require_dashboard_sess(&state, &headers) {
        return resp;
    }
    let (max_sessions, idle_ttl_ms, max_per_client) = state.mcp_sessions.get_limits();
    let sessions = state.mcp_sessions.list();
    guards::json_serialize_response(
        StatusCode::OK,
        &json!({
            "count": sessions.len(),
            "max_sessions": max_sessions,
            "idle_ttl_ms": idle_ttl_ms,
            "max_sessions_per_client": max_per_client,
            "sessions": sessions,
        }),
    )
}

async fn dash_sessions_clear_handler(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(resp) = require_dashboard_sess(&state, &headers) {
        return resp;
    }
    let cleared = state.mcp_sessions.clear_all();
    guards::json_serialize_response(StatusCode::OK, &json!({ "ok": true, "cleared": cleared }))
}

async fn dash_session_delete_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = require_dashboard_sess(&state, &headers) {
        return resp;
    }
    let deleted = state.mcp_sessions.delete(&id);
    guards::json_serialize_response(StatusCode::OK, &json!({ "ok": true, "deleted": deleted }))
}

async fn dash_sessions_delete_client_handler(
    State(state): State<AppState>,
    Path(client_id): Path<String>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = require_dashboard_sess(&state, &headers) {
        return resp;
    }
    let deleted = state.mcp_sessions.delete_by_client(&client_id);
    guards::json_serialize_response(StatusCode::OK, &json!({ "ok": true, "deleted": deleted }))
}

async fn dash_tokens_list_handler(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(resp) = require_dashboard_sess(&state, &headers) {
        return resp;
    }
    let Ok(conn) = state.db.lock() else {
        return db_lock_error();
    };
    guards::json_serialize_response(
        StatusCode::OK,
        &json!({ "tokens": dashboard::collect_client_tokens(&conn) }),
    )
}

async fn dash_tokens_create_handler(State(state): State<AppState>, req: Request<Body>) -> Response {
    let (parts, body) = req.into_parts();
    if let Err(resp) = require_dashboard_sess(&state, &parts.headers) {
        return resp;
    }
    let bytes = match read_body_bytes(body).await {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    let obj = parse_json_object(&bytes);
    let name = obj.get("client_name").and_then(Value::as_str).unwrap_or("");
    let perms = obj
        .get("permissions")
        .and_then(Value::as_str)
        .unwrap_or("AGENT");
    let Ok(conn) = state.db.lock() else {
        return db_lock_error();
    };
    match dashboard::create_static_client_token(&conn, name, perms) {
        Ok(created) => guards::json_serialize_response(StatusCode::CREATED, &created),
        Err(msg) => guards::json_serialize_response(
            StatusCode::BAD_REQUEST,
            &json!({ "error": "E_TOKEN_CREATE_FAILED", "message": msg }),
        ),
    }
}

async fn dash_tokens_patch_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
    req: Request<Body>,
) -> Response {
    let (parts, body) = req.into_parts();
    if let Err(resp) = require_dashboard_sess(&state, &parts.headers) {
        return resp;
    }
    let bytes = match read_body_bytes(body).await {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    let obj = parse_json_object(&bytes);
    let perms = obj
        .get("permissions")
        .and_then(Value::as_str)
        .unwrap_or("AGENT");
    let Ok(conn) = state.db.lock() else {
        return db_lock_error();
    };
    match dashboard::update_client_token_permissions(&conn, &id, perms) {
        Ok(true) => guards::json_serialize_response(StatusCode::OK, &json!({ "ok": true, "id": id })),
        Ok(false) => guards::json_serialize_response(
            StatusCode::NOT_FOUND,
            &json!({ "error": "E_TOKEN_NOT_FOUND" }),
        ),
        Err(msg) => guards::json_serialize_response(
            StatusCode::BAD_REQUEST,
            &json!({ "error": "E_TOKEN_UPDATE_FAILED", "message": msg }),
        ),
    }
}

async fn dash_tokens_delete_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let sess = match require_dashboard_sess(&state, &headers) {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    let Ok(conn) = state.db.lock() else {
        return db_lock_error();
    };
    match dashboard::delete_client_token(&conn, &id, &sess.client_id) {
        Ok(true) => guards::json_serialize_response(StatusCode::OK, &json!({ "ok": true, "id": id })),
        Ok(false) => guards::json_serialize_response(
            StatusCode::NOT_FOUND,
            &json!({ "error": "E_TOKEN_NOT_FOUND" }),
        ),
        Err(msg) => guards::json_serialize_response(
            StatusCode::BAD_REQUEST,
            &json!({ "error": "E_TOKEN_DELETE_FAILED", "message": msg }),
        ),
    }
}

async fn dash_servers_managed_reconnect_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = require_dashboard_sess(&state, &headers) {
        return resp;
    }
    match state.registry.reconnect_one(&state.db, &id).await {
        Ok(val) => guards::json_serialize_response(StatusCode::OK, &val),
        Err(msg) => guards::json_serialize_response(
            StatusCode::BAD_REQUEST,
            &json!({ "error": "E_SERVER_RECONNECT_FAILED", "message": msg }),
        ),
    }
}

async fn dash_servers_managed_sync_all_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = require_dashboard_sess(&state, &headers) {
        return resp;
    }
    let max_parallel = state.snapshot_cfg().mcp_max_parallel_calls.min(8);
    let summary = state.registry.sync_all(&state.db, max_parallel).await;
    guards::json_serialize_response(StatusCode::OK, &summary)
}

async fn dash_oauth_clients_list_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = require_dashboard_sess(&state, &headers) {
        return resp;
    }
    let Ok(conn) = state.db.lock() else {
        return db_lock_error();
    };
    guards::json_serialize_response(StatusCode::OK, &dashboard::collect_oauth_clients(&conn))
}

async fn dash_oauth_clients_create_handler(
    State(state): State<AppState>,
    req: Request<Body>,
) -> Response {
    let (parts, body) = req.into_parts();
    if let Err(resp) = require_dashboard_sess(&state, &parts.headers) {
        return resp;
    }
    let bytes = match read_body_bytes(body).await {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    let Ok(conn) = state.db.lock() else {
        return db_lock_error();
    };
    dashboard::create_oauth_client_dashboard(&conn, &bytes)
}

async fn dash_oauth_clients_delete_handler(
    State(state): State<AppState>,
    Path(client_id): Path<String>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = require_dashboard_sess(&state, &headers) {
        return resp;
    }
    let Ok(conn) = state.db.lock() else {
        return db_lock_error();
    };
    dashboard::delete_oauth_client_dashboard(&conn, &client_id)
}

async fn dash_approvals_list_handler(
    State(state): State<AppState>,
    req: Request<Body>,
) -> Response {
    let query = parse_query_map(req.uri());
    if let Err(resp) = require_dashboard_sess(&state, req.headers()) {
        return resp;
    }
    let Ok(conn) = state.db.lock() else {
        return db_lock_error();
    };
    let status = query
        .get("status")
        .map(String::as_str)
        .filter(|s| !s.is_empty());
    match dashboard::list_tier2_approvals(&conn, status) {
        Ok(approvals) => {
            guards::json_serialize_response(StatusCode::OK, &json!({ "approvals": approvals }))
        }
        Err(msg) => guards::json_serialize_response(
            StatusCode::BAD_REQUEST,
            &json!({ "error": "E_INVALID_APPROVAL_STATUS", "message": msg }),
        ),
    }
}

async fn dash_approval_decide(
    state: &AppState,
    headers: &HeaderMap,
    id: &str,
    decision: &'static str,
) -> Response {
    let sess = match require_dashboard_sess(state, headers) {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    let Ok(conn) = state.db.lock() else {
        return db_lock_error();
    };
    if !dashboard::approval_exists(&conn, id) {
        return guards::json_serialize_response(
            StatusCode::NOT_FOUND,
            &json!({
                "error": "E_APPROVAL_NOT_FOUND",
                "message": format!("Approval '{id}' tidak ditemukan.")
            }),
        );
    }
    match gateway::decide_tier2_approval(&conn, id, decision, &sess.client_id) {
        Ok(true) => guards::json_serialize_response(
            StatusCode::OK,
            &json!({ "ok": true, "approval_id": id, "status": decision }),
        ),
        Ok(false) => guards::json_serialize_response(
            StatusCode::BAD_REQUEST,
            &json!({
                "error": "E_APPROVAL_NOT_PENDING",
                "message": "Approval sudah diputuskan atau kedaluwarsa."
            }),
        ),
        Err(msg) => guards::json_serialize_response(
            StatusCode::BAD_REQUEST,
            &json!({ "error": "E_APPROVAL_FAILED", "message": msg }),
        ),
    }
}

async fn dash_approval_approve_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    dash_approval_decide(&state, &headers, &id, "APPROVED").await
}

async fn dash_approval_reject_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    dash_approval_decide(&state, &headers, &id, "REJECTED").await
}

async fn dash_grants_list_handler(State(state): State<AppState>, req: Request<Body>) -> Response {
    let query = parse_query_map(req.uri());
    if let Err(resp) = require_dashboard_sess(&state, req.headers()) {
        return resp;
    }
    let Ok(conn) = state.db.lock() else {
        return db_lock_error();
    };
    let cid = query
        .get("client_id")
        .map(String::as_str)
        .filter(|s| !s.is_empty());
    let grants = dashboard::list_client_grants(&conn, cid);
    guards::json_serialize_response(StatusCode::OK, &json!({ "grants": grants }))
}

async fn dash_grants_upsert_handler(State(state): State<AppState>, req: Request<Body>) -> Response {
    let (parts, body) = req.into_parts();
    if let Err(resp) = require_dashboard_sess(&state, &parts.headers) {
        return resp;
    }
    let bytes = match read_body_bytes(body).await {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    let obj = parse_json_object(&bytes);
    let cid = obj
        .get("client_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let pat = obj
        .get("server_pattern")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let Some(tier) = obj.get("max_tier").and_then(Value::as_i64) else {
        return guards::json_serialize_response(
            StatusCode::BAD_REQUEST,
            &json!({
                "error": "E_INVALID_GRANT",
                "message": "Body wajib { client_id: string, server_pattern: string, max_tier: 0|1|2 }."
            }),
        );
    };
    if cid.is_empty() || pat.is_empty() {
        return guards::json_serialize_response(
            StatusCode::BAD_REQUEST,
            &json!({
                "error": "E_INVALID_GRANT",
                "message": "Body wajib { client_id: string, server_pattern: string, max_tier: 0|1|2 }."
            }),
        );
    }
    let Ok(conn) = state.db.lock() else {
        return db_lock_error();
    };
    match dashboard::upsert_client_grant(&conn, cid, pat, tier) {
        Ok(()) => guards::json_serialize_response(
            StatusCode::OK,
            &json!({
                "ok": true,
                "client_id": cid,
                "server_pattern": pat,
                "max_tier": tier,
            }),
        ),
        Err(msg) => guards::json_serialize_response(
            StatusCode::BAD_REQUEST,
            &json!({ "error": "E_INVALID_GRANT", "message": msg }),
        ),
    }
}

async fn dash_grants_delete_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = require_dashboard_sess(&state, &headers) {
        return resp;
    }
    let Ok(conn) = state.db.lock() else {
        return db_lock_error();
    };
    match dashboard::delete_client_grant_by_id(&conn, &id) {
        Ok(true) => {
            guards::json_serialize_response(StatusCode::OK, &json!({ "ok": true, "grant_id": id }))
        }
        Ok(false) => guards::json_serialize_response(
            StatusCode::NOT_FOUND,
            &json!({
                "error": "E_GRANT_NOT_FOUND",
                "message": format!("Grant '{id}' tidak ditemukan.")
            }),
        ),
        Err(msg) => guards::json_serialize_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &json!({ "error": "E_INTERNAL", "message": msg }),
        ),
    }
}

async fn dash_servers_managed_list_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = require_dashboard_sess(&state, &headers) {
        return resp;
    }
    let servers = state.registry.list(&state.db).await;
    guards::json_serialize_response(StatusCode::OK, &json!({ "servers": servers }))
}

async fn dash_servers_managed_get_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = require_dashboard_sess(&state, &headers) {
        return resp;
    }
    let entry = config::read_servers_doc(&state.servers_yaml_path)
        .ok()
        .and_then(|doc| doc.get(&id).cloned());
    guards::json_serialize_response(StatusCode::OK, &json!({ "entry": entry }))
}

async fn dash_servers_managed_add_handler(
    State(state): State<AppState>,
    req: Request<Body>,
) -> Response {
    let (parts, body) = req.into_parts();
    if let Err(resp) = require_dashboard_sess(&state, &parts.headers) {
        return resp;
    }
    let bytes = match read_body_bytes(body).await {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    let obj = parse_json_object(&bytes);
    let id_opt = obj.get("id").and_then(Value::as_str);
    match state.registry.add(&state.db, id_opt, &obj).await {
        Ok(val) => guards::json_serialize_response(StatusCode::OK, &val),
        Err(msg) => guards::json_serialize_response(
            StatusCode::BAD_REQUEST,
            &json!({ "error": "E_SERVER_ADD_FAILED", "message": msg }),
        ),
    }
}

async fn dash_servers_managed_patch_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
    req: Request<Body>,
) -> Response {
    let (parts, body) = req.into_parts();
    if let Err(resp) = require_dashboard_sess(&state, &parts.headers) {
        return resp;
    }
    let bytes = match read_body_bytes(body).await {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    let obj = parse_json_object(&bytes);
    match state.registry.update(&state.db, &id, &obj).await {
        Ok(val) => guards::json_serialize_response(StatusCode::OK, &val),
        Err(msg) => {
            let status = if msg.contains("NOT_FOUND") {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::BAD_REQUEST
            };
            guards::json_serialize_response(
                status,
                &json!({ "error": "E_SERVER_UPDATE_FAILED", "message": msg }),
            )
        }
    }
}

async fn dash_servers_managed_delete_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = require_dashboard_sess(&state, &headers) {
        return resp;
    }
    match state.registry.remove(&state.db, &id).await {
        Ok(val) => guards::json_serialize_response(StatusCode::OK, &val),
        Err(msg) => guards::json_serialize_response(
            StatusCode::BAD_REQUEST,
            &json!({ "error": "E_SERVER_REMOVE_FAILED", "message": msg }),
        ),
    }
}

async fn dash_servers_managed_enable_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = require_dashboard_sess(&state, &headers) {
        return resp;
    }
    match state.registry.set_enabled(&state.db, &id, true).await {
        Ok(val) => guards::json_serialize_response(StatusCode::OK, &val),
        Err(msg) => guards::json_serialize_response(
            StatusCode::NOT_FOUND,
            &json!({ "error": "E_SERVER_ENABLE_FAILED", "message": msg }),
        ),
    }
}

async fn dash_servers_managed_disable_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = require_dashboard_sess(&state, &headers) {
        return resp;
    }
    match state.registry.set_enabled(&state.db, &id, false).await {
        Ok(val) => guards::json_serialize_response(StatusCode::OK, &val),
        Err(msg) => guards::json_serialize_response(
            StatusCode::NOT_FOUND,
            &json!({ "error": "E_SERVER_DISABLE_FAILED", "message": msg }),
        ),
    }
}

async fn dash_servers_history_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = require_dashboard_sess(&state, &headers) {
        return resp;
    }
    guards::json_serialize_response(
        StatusCode::OK,
        &json!({ "history": state.registry.history() }),
    )
}

async fn dash_servers_rollback_handler(
    State(state): State<AppState>,
    req: Request<Body>,
) -> Response {
    let (parts, body) = req.into_parts();
    if let Err(resp) = require_dashboard_sess(&state, &parts.headers) {
        return resp;
    }
    let bytes = match read_body_bytes(body).await {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    let obj = parse_json_object(&bytes);
    let Some(snap) = obj
        .get("snapshot")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    else {
        return guards::json_serialize_response(
            StatusCode::BAD_REQUEST,
            &json!({
                "error": "E_SNAPSHOT_REQUIRED",
                "message": "Body wajib { \"snapshot\": \"<file>.yaml\" }."
            }),
        );
    };
    match state.registry.rollback(&state.db, snap).await {
        Ok(val) => guards::json_serialize_response(StatusCode::OK, &val),
        Err(msg) => guards::json_serialize_response(
            StatusCode::BAD_REQUEST,
            &json!({ "error": "E_ROLLBACK_FAILED", "message": msg }),
        ),
    }
}

async fn fastify_not_found_handler(req: Request<Body>) -> Response {
    let method = req.method().as_str();
    let uri = req.uri().path_and_query().map_or("/", |pq| pq.as_str());
    guards::json_serialize_response(
        StatusCode::NOT_FOUND,
        &FastifyNotFoundBody {
            message: format!("Route {method}:{uri} not found"),
            error: "Not Found",
            status_code: 404,
        },
    )
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("a SIGTERM handler");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = term.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

#[tokio::main]
async fn main() {
    let host = std::env::var("OMNIGATE_HOST").unwrap_or_else(|_| "127.0.0.1".to_string());
    let port: u16 = std::env::var("PORT")
        .or_else(|_| std::env::var("OMNIGATE_PORT"))
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(8640);

    // Isolate DB & upstreams during rust-anything replay so production ~/.omnigate is untouched.
    let is_replay = std::env::var_os("RUST_ANYTHING_FALLBACK_LOG").is_some();
    let db_config = db::DatabaseConfig {
        db_path: std::env::var_os("OMNIGATE_DB_PATH").map(PathBuf::from),
        in_memory: is_replay,
    };
    let conn = db::init_database(&db_config).expect("initializing OmniGate SQLite database");
    db::seed_builtin_servers(&conn).expect("seeding built-in servers");
    let db_arc = Arc::new(Mutex::new(conn));

    let omnigate_dir = if is_replay {
        std::env::temp_dir().join(format!("omnigate-replay-{port}"))
    } else {
        db::get_omnigate_dir().unwrap_or_else(|_| std::env::temp_dir().join("omnigate"))
    };
    let servers_yaml_path = omnigate_dir.join("servers.yaml");
    let registry = upstream::UpstreamRegistry::new(
        servers_yaml_path.clone(),
        omnigate_dir.join("server-history"),
    );
    let builtin = builtin::BuiltinExecutor::new();

    if !is_replay {
        builtin.bootstrap(&db_arc);

        let home = std::env::var_os("HOME").map(PathBuf::from);
        let hermes_cfg = home.as_ref().map(|h| h.join(".hermes").join("config.yaml"));
        let mut extra_paths = Vec::new();
        if let Ok(cwd) = std::env::current_dir() {
            extra_paths.push(cwd.join("omnigate.servers.yaml"));
        }
        extra_paths.push(servers_yaml_path.clone());
        let loaded = config::load_upstream_configs(hermes_cfg.as_deref(), &extra_paths);
        registry.register_configs(loaded).await;
    }

    // Periodic housekeeping for expired dashboard sessions.
    let sweep_db = db_arc.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(600));
        loop {
            interval.tick().await;
            if let Ok(conn) = sweep_db.lock() {
                dashboard::prune_expired_sessions(&conn);
            }
        }
    });

    let public_url = std::env::var("OMNIGATE_PUBLIC_URL")
        .ok()
        .filter(|s| !s.is_empty());
    let initial_cfg = {
        let conn = db_arc.lock().expect("db lock for initial settings");
        db::GatewayRuntimeConfig::load_from_db(&conn, public_url.as_deref())
    };
    let mcp_sessions = mcp::McpSessionStore::with_limits(
        initial_cfg.mcp_max_sessions,
        initial_cfg.mcp_session_idle_ms,
        initial_cfg.mcp_max_sessions_per_client,
    );
    let runtime_cfg = Arc::new(RwLock::new(initial_cfg));
    let issuer = public_url
        .clone()
        .unwrap_or_else(|| format!("http://{host}:{port}"));

    let state = AppState {
        db: db_arc,
        mcp_sessions,
        registry: registry.clone(),
        builtin,
        consent_store: oauth::ConsentStore::default(),
        runtime_cfg: runtime_cfg.clone(),
        servers_yaml_path,
        port,
        issuer,
        public_url,
        started_at: Instant::now(),
    };

    let guard_cfg = runtime_cfg.clone();
    let rate_limiter = guards::RateLimiter::default();

    let app = Router::new()
        .route("/", get(root_handler))
        .route("/login", get(login_get_handler).post(login_post_handler))
        .route("/logout", post(logout_post_handler))
        .route("/health", get(health_handler))
        .route(
            "/.well-known/oauth-authorization-server",
            get(well_known_as_handler),
        )
        .route(
            "/.well-known/openid-configuration",
            get(well_known_as_handler),
        )
        .route(
            "/.well-known/oauth-protected-resource",
            get(well_known_pr_handler),
        )
        .route(
            "/.well-known/oauth-protected-resource/mcp",
            get(well_known_pr_handler),
        )
        .route("/register", post(register_handler))
        .route(
            "/authorize",
            get(authorize_get_handler).post(authorize_post_handler),
        )
        .route("/token", post(token_handler))
        .route("/mcp", any(mcp_handler))
        .route("/sse", get(sse_get_handler))
        .route("/sse/messages", post(sse_messages_post_handler))
        // Admin API (Bearer ADMIN)
        .route(
            "/admin/servers",
            get(admin_servers_list_handler).post(admin_servers_add_handler),
        )
        .route("/admin/servers/history", get(admin_servers_history_handler))
        .route(
            "/admin/servers/rollback",
            post(admin_servers_rollback_handler),
        )
        .route(
            "/admin/servers/{id}",
            patch(admin_servers_patch_handler).delete(admin_servers_delete_handler),
        )
        .route(
            "/admin/servers/{id}/enable",
            post(admin_servers_enable_handler),
        )
        .route(
            "/admin/servers/{id}/disable",
            post(admin_servers_disable_handler),
        )
        .route("/admin/tools", get(admin_tools_list_handler))
        .route(
            "/admin/tools/{id}/approve",
            post(admin_tool_approve_handler),
        )
        .route("/admin/tools/{id}/reject", post(admin_tool_reject_handler))
        .route("/admin/approvals", get(admin_approvals_list_handler))
        .route(
            "/admin/approvals/{id}/approve",
            post(admin_approval_approve_handler),
        )
        .route(
            "/admin/approvals/{id}/reject",
            post(admin_approval_reject_handler),
        )
        .route(
            "/admin/grants",
            get(admin_grants_list_handler).post(admin_grants_upsert_handler),
        )
        .route("/admin/grants/{id}", delete(admin_grants_delete_handler))
        // Dashboard API (ogn_dash session cookie)
        .route("/dashboard/api/overview", get(dash_overview_handler))
        .route("/dashboard/api/upstreams", get(dash_upstreams_handler))
        .route("/dashboard/api/system", get(dash_system_handler))
        .route("/dashboard/api/tools", get(dash_tools_handler))
        .route(
            "/dashboard/api/tools/{id}",
            get(dash_tool_get_handler).patch(dash_tool_patch_handler),
        )
        .route("/dashboard/api/tools/{id}/test", post(dash_tool_test_handler))
        .route(
            "/dashboard/api/tools/{id}/approve",
            post(dash_tool_approve_handler),
        )
        .route(
            "/dashboard/api/tools/{id}/reject",
            post(dash_tool_reject_handler),
        )
        .route("/dashboard/api/audit", get(dash_audit_handler))
        .route(
            "/dashboard/api/settings",
            get(dash_settings_get_handler).patch(dash_settings_patch_handler),
        )
        .route(
            "/dashboard/api/sessions",
            get(dash_sessions_list_handler).delete(dash_sessions_clear_handler),
        )
        .route(
            "/dashboard/api/sessions/{id}",
            delete(dash_session_delete_handler),
        )
        .route(
            "/dashboard/api/sessions/client/{client_id}",
            delete(dash_sessions_delete_client_handler),
        )
        .route(
            "/dashboard/api/tokens",
            get(dash_tokens_list_handler).post(dash_tokens_create_handler),
        )
        .route(
            "/dashboard/api/tokens/{id}",
            patch(dash_tokens_patch_handler).delete(dash_tokens_delete_handler),
        )
        .route(
            "/dashboard/api/oauth-clients",
            get(dash_oauth_clients_list_handler).post(dash_oauth_clients_create_handler),
        )
        .route(
            "/dashboard/api/oauth-clients/{client_id}",
            delete(dash_oauth_clients_delete_handler),
        )
        .route("/dashboard/api/approvals", get(dash_approvals_list_handler))
        .route(
            "/dashboard/api/approvals/{id}/approve",
            post(dash_approval_approve_handler),
        )
        .route(
            "/dashboard/api/approvals/{id}/reject",
            post(dash_approval_reject_handler),
        )
        .route(
            "/dashboard/api/grants",
            get(dash_grants_list_handler).post(dash_grants_upsert_handler),
        )
        .route(
            "/dashboard/api/grants/{id}",
            delete(dash_grants_delete_handler),
        )
        .route(
            "/dashboard/api/servers-managed",
            get(dash_servers_managed_list_handler).post(dash_servers_managed_add_handler),
        )
        .route(
            "/dashboard/api/servers-managed/sync-all",
            post(dash_servers_managed_sync_all_handler),
        )
        .route(
            "/dashboard/api/servers-managed/{id}",
            get(dash_servers_managed_get_handler)
                .patch(dash_servers_managed_patch_handler)
                .delete(dash_servers_managed_delete_handler),
        )
        .route(
            "/dashboard/api/servers-managed/{id}/reconnect",
            post(dash_servers_managed_reconnect_handler),
        )
        .route(
            "/dashboard/api/servers-managed/{id}/enable",
            post(dash_servers_managed_enable_handler),
        )
        .route(
            "/dashboard/api/servers-managed/{id}/disable",
            post(dash_servers_managed_disable_handler),
        )
        .route(
            "/dashboard/api/servers-history",
            get(dash_servers_history_handler),
        )
        .route(
            "/dashboard/api/servers-rollback",
            post(dash_servers_rollback_handler),
        )
        .fallback(fastify_not_found_handler)
        .with_state(state)
        .layer(middleware::from_fn(move |req, next| {
            let cfg_lock = guard_cfg.clone();
            let rl = rate_limiter.clone();
            async move {
                let (hosts, origins) = cfg_lock
                    .read()
                    .map(|g| (g.allowed_hosts.clone(), g.allowed_origins.clone()))
                    .unwrap_or_default();
                guards::host_origin_guard(req, next, &hosts, &origins, &rl).await
            }
        }));

    let bind_ip: std::net::IpAddr = host
        .parse()
        .unwrap_or(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST));
    let listener = tokio::net::TcpListener::bind(SocketAddr::new(bind_ip, port))
        .await
        .expect("binding the port");
    let listener = listener.tap_io(|tcp| {
        let _ = tcp.set_nodelay(true);
    });
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
        .expect("serving");
    registry.disconnect_all().await;
}
