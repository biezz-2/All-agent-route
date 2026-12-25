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
#[allow(dead_code)]
mod upstream_oauth;
#[allow(dead_code)]
mod uptime;

use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Body;
use axum::extract::{Path, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware;
use axum::response::sse::{KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, delete, get, patch, post};
use axum::serve::ListenerExt;
use rusqlite::Connection;
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::auth::{AuthenticatedClient, Permission};
use crate::security::ToolTier;

const MAX_BODY_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone, Default, Serialize)]
struct LiveServerCounts {
    active: usize,
    degraded: usize,
    down: usize,
    idle: usize,
    ongoing_incidents: usize,
    gateway_db_latency_ms: Option<i64>,
}

#[derive(Clone)]
struct AppState {
    db: Arc<Mutex<Connection>>,
    mcp_sessions: mcp::McpSessionStore,
    registry: upstream::UpstreamRegistry,
    builtin: builtin::BuiltinExecutor,
    consent_store: oauth::ConsentStore,
    runtime_cfg: Arc<RwLock<db::GatewayRuntimeConfig>>,
    event_hub: uptime::EventHub,
    uptime_tracker: uptime::UptimeTracker,
    live_counts: Arc<RwLock<LiveServerCounts>>,
    servers_yaml_path: PathBuf,
    hermes_config_path: Option<PathBuf>,
    db_path: Option<PathBuf>,
    omnigate_dir: PathBuf,
    port: u16,
    issuer: String,
    upstream_oauth: upstream_oauth::flow::OAuthManager,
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

fn require_admin_or_dashboard(state: &AppState, headers: &HeaderMap) -> Result<(), Response> {
    if require_admin_bearer(state, headers).is_ok() {
        return Ok(());
    }
    // Dashboard cookie session is accepted only with a custom header (CSRF guard).
    if headers.contains_key("x-omnigate-dashboard") {
        require_dashboard_sess(state, headers)?;
        return Ok(());
    }
    Err(oauth::oauth_error(StatusCode::UNAUTHORIZED, "unauthorized", Some("Admin authentication required.")))
}

fn upstream_oauth_entry(state: &AppState, id: &str) -> Result<(String, Option<String>), Response> {
    let doc = config::read_servers_doc(&state.servers_yaml_path).unwrap_or_default();
    let env_map = config::load_expansion_env();
    for (key, entry) in &doc {
        let expanded = config::expand_entry_env(entry, &env_map);
        if config::sanitize_server_id(expanded.id.as_deref().unwrap_or(key)) != id {
            continue;
        }
        if expanded.auth.as_deref().map(|a| a.trim().eq_ignore_ascii_case("oauth")) != Some(true) {
            return Err(oauth::oauth_error(StatusCode::BAD_REQUEST, "invalid_request", Some("Server tidak dikonfigurasi auth: oauth.")));
        }
        let url = expanded.url.clone().ok_or_else(|| oauth::oauth_error(StatusCode::BAD_REQUEST, "invalid_request", Some("Server oauth wajib punya url.")))?;
        return Ok((url, expanded.oauth_scopes.clone()));
    }
    Err(oauth::oauth_error(StatusCode::NOT_FOUND, "not_found", Some("Server tidak ditemukan di servers.yaml.")))
}

async fn admin_upstream_oauth_connect_handler(State(state): State<AppState>, Path(id): Path<String>, headers: HeaderMap) -> Response {
    if let Err(resp) = require_admin_or_dashboard(&state, &headers) { return resp; }
    let (url, scopes) = match upstream_oauth_entry(&state, &id) { Ok(v) => v, Err(r) => return r };
    match state.upstream_oauth.begin_connect(&id, &url, scopes.as_deref()).await {
        Ok(authorize_url) => guards::json_serialize_response(StatusCode::OK, &json!({
            "ok": true, "server_id": id, "authorize_url": authorize_url,
            "redirect_uri": state.upstream_oauth.redirect_uri(),
        })),
        Err(e) => {
            // Not 502: Cloudflare replaces origin 502 bodies with its own
            // error page, hiding the reason from the dashboard.
            eprintln!("[omnigate:upstream-oauth] connect {id} gagal: {}", security::sanitize_error_string(&e, 300));
            guards::json_serialize_response(StatusCode::UNPROCESSABLE_ENTITY, &json!({
                "ok": false, "error": security::sanitize_error_string(&e, 300),
            }))
        }
    }
}

async fn upstream_oauth_callback_handler(State(state): State<AppState>, req: Request<Body>) -> Response {
    // No admin session here by design: the single-use hashed state issued to
    // an admin-gated connect is the credential (DESIGN.md langkah 4).
    let q = parse_query_map(req.uri());
    let html = |status: StatusCode, msg: &str| {
        let mut resp = Response::new(Body::from(format!("<!doctype html><html lang=\"id\"><meta charset=\"utf-8\"><title>OmniGate OAuth</title><body><p>{msg}</p></body></html>")));
        *resp.status_mut() = status;
        resp.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html; charset=utf-8"));
        resp.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        resp
    };
    if q.contains_key("error") {
        return html(StatusCode::BAD_REQUEST, "Koneksi OAuth ditolak/dibatalkan di penyedia. Tutup tab ini dan coba lagi dari dashboard.");
    }
    let (Some(code), Some(st)) = (q.get("code"), q.get("state")) else {
        return html(StatusCode::BAD_REQUEST, "Callback OAuth tidak lengkap.");
    };
    match state.upstream_oauth.handle_callback(code, st).await {
        Ok(server_id) => {
            let mut note = "Token tersimpan terenkripsi.".to_string();
            if let Some(conn) = state.registry.get(&server_id).await {
                match conn.reconnect(&state.db).await {
                    Ok(n) => note = format!("Terhubung, {n} tool terdaftar."),
                    Err(e) => note = format!("Token tersimpan, reconnect belum berhasil: {}", security::sanitize_error_string(&e, 200)),
                }
            }
            html(StatusCode::OK, &format!("OAuth upstream '{server_id}' selesai. {note} Tutup tab ini."))
        }
        Err(e) => html(StatusCode::BAD_REQUEST, &format!("Callback OAuth gagal: {}", security::sanitize_error_string(&e, 200))),
    }
}

async fn admin_upstream_oauth_disconnect_handler(State(state): State<AppState>, Path(id): Path<String>, req: Request<Body>) -> Response {
    let (parts, body) = req.into_parts();
    if let Err(resp) = require_admin_or_dashboard(&state, &parts.headers) { return resp; }
    let bytes = match read_body_bytes(body).await { Ok(b) => b, Err(r) => return r };
    let delete_client = parse_json_object(&bytes).get("delete_client").and_then(Value::as_bool).unwrap_or(false);
    match state.upstream_oauth.disconnect(&id, delete_client).await {
        Ok(revoked) => {
            if let Some(conn) = state.registry.get(&id).await {
                conn.disconnect().await;
                conn.mark_degraded(&state.db, "OAuth upstream terputus, perlu reconnect");
            }
            guards::json_serialize_response(StatusCode::OK, &json!({"ok": true, "server_id": id, "revoked": revoked, "delete_client": delete_client}))
        }
        Err(e) => guards::json_serialize_response(StatusCode::INTERNAL_SERVER_ERROR, &json!({"ok": false, "error": security::sanitize_error_string(&e, 300)})),
    }
}

async fn admin_upstream_oauth_status_handler(State(state): State<AppState>, Path(id): Path<String>, headers: HeaderMap) -> Response {
    if let Err(resp) = require_admin_or_dashboard(&state, &headers) { return resp; }
    match state.upstream_oauth.status(&id) {
        Ok(st) => guards::json_serialize_response(StatusCode::OK, &json!({
            "server_id": id, "connected": st.connected, "expires_at": st.expires_at,
            "scope": st.scope, "has_refresh_token": st.has_refresh_token,
            "refresh_failures": st.refresh_failures, "last_error_code": st.last_error_code,
        })),
        Err(e) => guards::json_serialize_response(StatusCode::INTERNAL_SERVER_ERROR, &json!({"ok": false, "error": security::sanitize_error_string(&e, 300)})),
    }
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

    let watch_audit =
        parts.method == axum::http::Method::POST && state.event_hub.active_subscribers() > 0;
    let pre_audit_rowid: i64 = if watch_audit {
        state
            .db
            .lock()
            .ok()
            .and_then(|c| {
                c.query_row("SELECT COALESCE(MAX(rowid), 0) FROM audit_logs", [], |r| {
                    r.get(0)
                })
                .ok()
            })
            .unwrap_or(0)
    } else {
        0
    };

    let _in_flight = state.event_hub.enter_call();
    let cfg = state.snapshot_cfg();
    let resp = mcp::handle_mcp_http(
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
    .await;

    if watch_audit && state.event_hub.active_subscribers() > 0 {
        let new_rows: Vec<Value> = state
            .db
            .lock()
            .ok()
            .and_then(|c| {
                let mut stmt = c
                    .prepare(
                        "SELECT a.id, a.created_at, a.client_id, ct.client_name, a.tool_id,
                                a.status, a.latency_ms, a.action_tier, a.masked_args_json,
                                a.output_chars, a.session_id
                         FROM audit_logs a
                         LEFT JOIN client_tokens ct ON ct.id = a.client_id
                         WHERE a.rowid > ?1
                         ORDER BY a.rowid ASC LIMIT 20",
                    )
                    .ok()?;
                let mapped = stmt
                    .query_map(rusqlite::params![pre_audit_rowid], |r| {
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
                    .ok()?;
                Some(mapped.flatten().collect())
            })
            .unwrap_or_default();

        for row in new_rows {
            if row.get("status").and_then(Value::as_str) == Some("APPROVAL_REQUIRED") {
                state.event_hub.emit(
                    "approval_pending",
                    &json!({
                        "tool_id": row.get("tool_id").cloned().unwrap_or(Value::Null),
                        "client_id": row.get("client_id").cloned().unwrap_or(Value::Null),
                        "client_name": row.get("client_name").cloned().unwrap_or(Value::Null),
                    }),
                );
            }
            state.event_hub.emit("audit_event", &row);
        }
    }

    resp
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
    let hermes_ids: HashSet<String> = state
        .hermes_config_path
        .as_deref()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .map(|raw| {
            config::parse_servers_yaml(&raw, "mcp_servers")
                .into_iter()
                .map(|(k, entry)| config::sanitize_server_id(entry.id.as_deref().unwrap_or(&k)))
                .collect()
        })
        .unwrap_or_default();
    let health_map = state.registry.health_snapshot().await;

    for item in &mut rows {
        if let Some(obj) = item.as_object_mut()
            && let Some(id) = obj.get("id").and_then(Value::as_str).map(ToString::to_string)
        {
            let is_builtin = builtin::BuiltinExecutor::is_builtin_server(&id);
            let (connected, health) = match health_map.get(&id) {
                Some((c, h)) => (*c, h.clone()),
                None => (is_builtin, upstream::ConnectorHealth::default()),
            };
            let managed = managed_entries.contains_key(&id);
            let auth_oauth = managed_entries.iter().any(|(k, e)| {
                config::sanitize_server_id(e.id.as_deref().unwrap_or(k)) == id
                    && e.auth.as_deref().map(|a| a.trim().eq_ignore_ascii_case("oauth")) == Some(true)
            });
            let oauth_connected = auth_oauth
                && state.upstream_oauth.status(&id).map(|st| st.connected).unwrap_or(false);
            let from_hermes = !managed && !is_builtin && hermes_ids.contains(&id);
            obj.insert("connected".into(), Value::Bool(connected));
            obj.insert("managed".into(), Value::Bool(managed));
            obj.insert("auth_oauth".into(), Value::Bool(auth_oauth));
            obj.insert("oauth_connected".into(), Value::Bool(oauth_connected));
            obj.insert("builtin".into(), Value::Bool(is_builtin));
            obj.insert("from_hermes".into(), Value::Bool(from_hermes));
            obj.insert(
                "last_error".into(),
                health.last_error.map(Value::String).unwrap_or(Value::Null),
            );
            obj.insert(
                "last_error_at".into(),
                health
                    .last_error_at
                    .map(Value::from)
                    .unwrap_or(Value::Null),
            );
            obj.insert(
                "last_latency_ms".into(),
                health
                    .last_latency_ms
                    .map(Value::from)
                    .unwrap_or(Value::Null),
            );
            obj.insert(
                "consecutive_failures".into(),
                Value::from(health.consecutive_failures),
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
        &cfg,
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
    let sess = match require_dashboard_sess(&state, &headers) {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    let Ok(conn) = state.db.lock() else {
        return db_lock_error();
    };
    guards::json_serialize_response(
        StatusCode::OK,
        &json!({ "tokens": dashboard::collect_client_tokens(&conn, Some(&sess.client_id)) }),
    )
}

async fn dash_tokens_create_handler(State(state): State<AppState>, req: Request<Body>) -> Response {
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
    let name = obj.get("client_name").and_then(Value::as_str).unwrap_or("");
    let perms = obj
        .get("permissions")
        .and_then(Value::as_str)
        .unwrap_or("AGENT");
    let Ok(conn) = state.db.lock() else {
        return db_lock_error();
    };
    match dashboard::create_static_client_token(&conn, name, perms) {
        Ok(created) => {
            let mut a = Map::new();
            a.insert("action".into(), Value::String("token_create".into()));
            a.insert(
                "target_id".into(),
                created.get("id").cloned().unwrap_or(Value::Null),
            );
            a.insert("permissions".into(), Value::String(perms.to_string()));
            let _ = gateway::log_audit(
                &conn,
                &sess.client_id,
                None,
                Some("omnigate::tokens"),
                "ADMIN",
                &a,
                "SUCCESS",
                0.0,
                None,
                None,
            );
            guards::json_serialize_response(StatusCode::CREATED, &created)
        }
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
    let sess = match require_dashboard_sess(&state, &parts.headers) {
        Ok(s) => s,
        Err(resp) => return resp,
    };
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
    match dashboard::update_client_token_permissions(&conn, &id, perms, &sess.client_id) {
        Ok(true) => {
            let mut a = Map::new();
            a.insert("action".into(), Value::String("token_patch".into()));
            a.insert("target_id".into(), Value::String(id.clone()));
            a.insert("permissions".into(), Value::String(perms.to_string()));
            let _ = gateway::log_audit(
                &conn,
                &sess.client_id,
                None,
                Some("omnigate::tokens"),
                "ADMIN",
                &a,
                "SUCCESS",
                0.0,
                None,
                None,
            );
            guards::json_serialize_response(StatusCode::OK, &json!({ "ok": true, "id": id }))
        }
        Ok(false) => guards::json_serialize_response(
            StatusCode::NOT_FOUND,
            &json!({ "error": "E_TOKEN_NOT_FOUND" }),
        ),
        Err(err) => guards::json_serialize_response(
            err.status,
            &json!({ "error": err.code, "message": err.message }),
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
        Ok(true) => {
            let mut a = Map::new();
            a.insert("action".into(), Value::String("token_delete".into()));
            a.insert("target_id".into(), Value::String(id.clone()));
            let _ = gateway::log_audit(
                &conn,
                &sess.client_id,
                None,
                Some("omnigate::tokens"),
                "ADMIN",
                &a,
                "SUCCESS",
                0.0,
                None,
                None,
            );
            guards::json_serialize_response(StatusCode::OK, &json!({ "ok": true, "id": id }))
        }
        Ok(false) => guards::json_serialize_response(
            StatusCode::NOT_FOUND,
            &json!({ "error": "E_TOKEN_NOT_FOUND" }),
        ),
        Err(err) => guards::json_serialize_response(
            err.status,
            &json!({ "error": err.code, "message": err.message }),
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
    let sess = match require_dashboard_sess(&state, &headers) {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    let cfg = state.snapshot_cfg();
    let max_parallel = cfg.mcp_max_parallel_calls.min(8);
    let started = state
        .registry
        .start_sync_all(
            state.db.clone(),
            max_parallel,
            cfg.sync_timeout_ms,
            Some(state.event_hub.clone()),
            sess.client_id,
        )
        .await;
    guards::json_serialize_response(StatusCode::ACCEPTED, &started)
}

async fn dash_servers_managed_sync_status_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = require_dashboard_sess(&state, &headers) {
        return resp;
    }
    let status = state.registry.sync_status();
    guards::json_serialize_response(StatusCode::OK, &status)
}

async fn dash_servers_managed_adopt_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let sess = match require_dashboard_sess(&state, &headers) {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    match state
        .registry
        .adopt_from_hermes(
            &state.db,
            &id,
            state.hermes_config_path.as_deref(),
            &sess.client_id,
        )
        .await
    {
        Ok(val) => guards::json_serialize_response(StatusCode::OK, &val),
        Err(msg) => {
            let status = if msg.contains("NOT_IN_HERMES") || msg.contains("NOT_FOUND") {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::BAD_REQUEST
            };
            guards::json_serialize_response(
                status,
                &json!({ "error": "E_SERVER_ADOPT_FAILED", "message": msg }),
            )
        }
    }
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
    req: Request<Body>,
) -> Response {
    let query = parse_query_map(req.uri());
    let sess = match require_dashboard_sess(&state, req.headers()) {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    let purge_db = query
        .get("purge_db")
        .is_some_and(|v| v == "true" || v == "1");
    if purge_db {
        return match state
            .registry
            .purge_from_db(&state.db, &id, &sess.client_id)
            .await
        {
            Ok(val) => guards::json_serialize_response(StatusCode::OK, &val),
            Err(msg) => {
                let status = if msg.contains("E_PURGE_FORBIDDEN") {
                    StatusCode::CONFLICT
                } else if msg.contains("E_SERVER_NOT_FOUND") {
                    StatusCode::NOT_FOUND
                } else {
                    StatusCode::BAD_REQUEST
                };
                guards::json_serialize_response(
                    status,
                    &json!({ "error": "E_SERVER_PURGE_FAILED", "message": msg }),
                )
            }
        };
    }
    match state.registry.remove(&state.db, &id).await {
        Ok(val) => guards::json_serialize_response(StatusCode::OK, &val),
        Err(msg) => guards::json_serialize_response(
            StatusCode::BAD_REQUEST,
            &json!({ "error": "E_SERVER_REMOVE_FAILED", "message": msg }),
        ),
    }
}

// ---------------------------------------------------------------------------
// Fase 2: Realtime SSE / Heartbeat / Uptime & Incidents
// ---------------------------------------------------------------------------

fn read_proc_metrics() -> (Option<f64>, Option<f64>, Option<f64>) {
    let rss_mb = std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines().find_map(|l| {
                l.strip_prefix("VmRSS:")
                    .and_then(|rest| rest.split_whitespace().next())
                    .and_then(|n| n.parse::<f64>().ok())
                    .map(|kb| ((kb / 1024.0) * 10.0).round() / 10.0)
            })
        });
    let load_1m = std::fs::read_to_string("/proc/loadavg")
        .ok()
        .and_then(|s| s.split_whitespace().next()?.parse::<f64>().ok());
    let mem_used_pct = std::fs::read_to_string("/proc/meminfo").ok().and_then(|s| {
        let mut total_kb = None;
        let mut avail_kb = None;
        for line in s.lines() {
            if let Some(rest) = line.strip_prefix("MemTotal:") {
                total_kb = rest.split_whitespace().next()?.parse::<f64>().ok();
            } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
                avail_kb = rest.split_whitespace().next()?.parse::<f64>().ok();
            }
        }
        match (total_kb, avail_kb) {
            (Some(t), Some(a)) if t > 0.0 => {
                Some((((t - a) / t * 100.0) * 10.0).round() / 10.0)
            }
            _ => None,
        }
    });
    (rss_mb, load_1m, mem_used_pct)
}

/// Pure in-memory heartbeat snapshot: ZERO DB reads or writes (PRD §7.1 & §4).
fn build_heartbeat_payload(state: &AppState) -> Value {
    let counts = state
        .live_counts
        .read()
        .map(|g| g.clone())
        .unwrap_or_default();
    let (rss_mb, load_1m, mem_used_pct) = read_proc_metrics();
    json!({
        "now_ms": uptime::now_epoch_ms(),
        "uptime_seconds": state.started_at.elapsed().as_secs(),
        "mcp_sessions": state.mcp_sessions.active_count(),
        "in_flight_calls": state.event_hub.in_flight_count(),
        "sse_subscribers": state.event_hub.active_subscribers(),
        "servers": {
            "active": counts.active,
            "degraded": counts.degraded,
            "down": counts.down,
            "idle": counts.idle,
        },
        "ongoing_incidents": counts.ongoing_incidents,
        "gateway_db_latency_ms": counts.gateway_db_latency_ms,
        "rss_mb": rss_mb,
        "load_1m": load_1m,
        "mem_used_pct": mem_used_pct,
    })
}

async fn dash_events_sse_handler(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(resp) = require_dashboard_sess(&state, &headers) {
        return resp;
    }
    let Some(stream) = state.event_hub.try_subscribe() else {
        return guards::json_serialize_response(
            StatusCode::TOO_MANY_REQUESTS,
            &json!({
                "error": "E_SSE_LIMIT",
                "message": "Terlalu banyak koneksi dashboard SSE aktif (maks 20)."
            }),
        );
    };

    // Emit an immediate heartbeat so the client gets state right away
    let initial = build_heartbeat_payload(&state);
    state.event_hub.emit("heartbeat", &initial);

    let sse = Sse::new(stream).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(15))
            .text("keepalive"),
    );
    let mut resp = sse.into_response();
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-cache, no-transform"),
    );
    resp.headers_mut().insert(
        header::HeaderName::from_static("x-accel-buffering"),
        HeaderValue::from_static("no"),
    );
    resp
}

async fn dash_heartbeat_handler(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(resp) = require_dashboard_sess(&state, &headers) {
        return resp;
    }
    guards::json_serialize_response(StatusCode::OK, &build_heartbeat_payload(&state))
}

async fn dash_uptime_summary_handler(
    State(state): State<AppState>,
    req: Request<Body>,
) -> Response {
    let query = parse_query_map(req.uri());
    if let Err(resp) = require_dashboard_sess(&state, req.headers()) {
        return resp;
    }
    let window = query.get("window").map(String::as_str).unwrap_or("24h");
    let Ok(conn) = state.db.lock() else {
        return db_lock_error();
    };
    let summary = uptime::query_uptime_summary(&conn, window, uptime::now_epoch_ms());
    guards::json_serialize_response(StatusCode::OK, &summary)
}

async fn dash_uptime_timeline_handler(
    State(state): State<AppState>,
    req: Request<Body>,
) -> Response {
    let query = parse_query_map(req.uri());
    if let Err(resp) = require_dashboard_sess(&state, req.headers()) {
        return resp;
    }
    let target = query
        .get("target")
        .map(String::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(uptime::GATEWAY_TARGET_ID);
    let window = query.get("window").map(String::as_str).unwrap_or("24h");
    let Ok(conn) = state.db.lock() else {
        return db_lock_error();
    };
    let tl = uptime::query_uptime_timeline(&conn, target, window, uptime::now_epoch_ms());
    guards::json_serialize_response(StatusCode::OK, &tl)
}

async fn dash_uptime_incidents_handler(
    State(state): State<AppState>,
    req: Request<Body>,
) -> Response {
    let query = parse_query_map(req.uri());
    if let Err(resp) = require_dashboard_sess(&state, req.headers()) {
        return resp;
    }
    let target = query
        .get("target")
        .map(String::as_str)
        .filter(|s| !s.is_empty());
    let ongoing = query
        .get("ongoing")
        .is_some_and(|v| v == "true" || v == "1");
    let limit = query
        .get("limit")
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(50);
    let before = query.get("before").and_then(|s| s.parse::<i64>().ok());
    let Ok(conn) = state.db.lock() else {
        return db_lock_error();
    };
    let inc =
        uptime::query_uptime_incidents(&conn, target, ongoing, limit, before, uptime::now_epoch_ms());
    guards::json_serialize_response(StatusCode::OK, &inc)
}

async fn dash_upstream_probe_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let sess = match require_dashboard_sess(&state, &headers) {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    let cfg = state.snapshot_cfg();
    match state
        .registry
        .probe_one(&state.db, &id, cfg.sync_timeout_ms)
        .await
    {
        Ok(sample) => {
            let now_ms = uptime::now_epoch_ms();
            if let Ok(conn) = state.db.lock() {
                let _ = state.uptime_tracker.record_batch(&conn, &[sample.clone()], now_ms);
                let mut a = Map::new();
                a.insert("action".into(), Value::String("probe_now".into()));
                a.insert("server_id".into(), Value::String(id.clone()));
                a.insert("status".into(), Value::String(sample.status.into()));
                let _ = gateway::log_audit(
                    &conn,
                    &sess.client_id,
                    None,
                    Some(&format!("omnigate::probe::{id}")),
                    "ADMIN",
                    &a,
                    "SUCCESS",
                    sample.latency_ms.unwrap_or(0) as f64,
                    None,
                    None,
                );
            }
            state.event_hub.emit(
                "server_status",
                &json!({
                    "id": sample.target_id,
                    "status": sample.status,
                    "latency_ms": sample.latency_ms,
                    "error": sample.error,
                }),
            );
            guards::json_serialize_response(
                StatusCode::OK,
                &json!({
                    "ok": true,
                    "target_id": sample.target_id,
                    "status": sample.status,
                    "latency_ms": sample.latency_ms,
                    "error": sample.error,
                }),
            )
        }
        Err(msg) => guards::json_serialize_response(
            StatusCode::NOT_FOUND,
            &json!({ "error": "E_PROBE_FAILED", "message": msg }),
        ),
    }
}

// ---------------------------------------------------------------------------
// Fase 3: Bulk Tools, Artifacts, Local Skills, Audit Export, Backup & Selftest
// ---------------------------------------------------------------------------

async fn dash_tools_bulk_handler(State(state): State<AppState>, req: Request<Body>) -> Response {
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
    let action = obj.get("action").and_then(Value::as_str).unwrap_or("");
    let ids: Vec<String> = obj
        .get("ids")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default();
    let Ok(conn) = state.db.lock() else {
        return db_lock_error();
    };
    match dashboard::bulk_review_tools(&conn, action, &ids, &sess.client_id) {
        Ok(res) => guards::json_serialize_response(StatusCode::OK, &res),
        Err(msg) => guards::json_serialize_response(
            StatusCode::BAD_REQUEST,
            &json!({ "error": "E_BULK_TOOLS_FAILED", "message": msg }),
        ),
    }
}

async fn dash_artifacts_list_handler(
    State(state): State<AppState>,
    req: Request<Body>,
) -> Response {
    let query = parse_query_map(req.uri());
    if let Err(resp) = require_dashboard_sess(&state, req.headers()) {
        return resp;
    }
    let status_filter = query
        .get("status")
        .map(String::as_str)
        .filter(|s| !s.is_empty());
    let limit = query
        .get("limit")
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(50);
    let offset = query
        .get("offset")
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(0);
    let gov = governor::OutputGovernor::new(state.omnigate_dir.join("artifacts"));
    let Ok(conn) = state.db.lock() else {
        return db_lock_error();
    };
    let res = gov.list_artifacts(&conn, status_filter, limit, offset);
    guards::json_serialize_response(StatusCode::OK, &res)
}

async fn dash_artifact_get_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
    req: Request<Body>,
) -> Response {
    let query = parse_query_map(req.uri());
    if let Err(resp) = require_dashboard_sess(&state, req.headers()) {
        return resp;
    }
    let offset = query
        .get("offset")
        .and_then(|s| s.parse::<f64>().ok())
        .unwrap_or(0.0);
    let limit = query
        .get("limit")
        .and_then(|s| s.parse::<f64>().ok())
        .unwrap_or(12_000.0);
    let cfg = state.snapshot_cfg();
    let gov = governor::OutputGovernor::with_policy(
        state.omnigate_dir.join("artifacts"),
        cfg.output_char_limit,
        governor::ImagePolicy {
            max_bytes_per_image: cfg.image_max_bytes,
            max_count: cfg.image_max_count,
            max_total_bytes: cfg.image_total_max_bytes,
        },
    );
    let Ok(conn) = state.db.lock() else {
        return db_lock_error();
    };
    match gov.read_artifact(Some(&conn), &id, offset, limit) {
        Ok(chunk) => guards::json_serialize_response(
            StatusCode::OK,
            &json!({
                "id": id,
                "content": chunk.content,
                "total_chars": chunk.total_chars,
                "remaining_chars": chunk.remaining_chars,
                "is_binary": chunk.is_binary,
                "mime_type": chunk.mime_type,
                "byte_size": chunk.byte_size,
                "encoding": chunk.encoding,
            }),
        ),
        Err(msg) => {
            let status = if msg.contains("E_INVALID_ARTIFACT_ID") || msg.contains("E_SECURITY") {
                StatusCode::BAD_REQUEST
            } else {
                StatusCode::NOT_FOUND
            };
            guards::json_serialize_response(
                status,
                &json!({ "error": "E_ARTIFACT_READ_FAILED", "message": msg }),
            )
        }
    }
}

async fn dash_artifact_delete_handler(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let sess = match require_dashboard_sess(&state, &headers) {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    let gov = governor::OutputGovernor::new(state.omnigate_dir.join("artifacts"));
    let Ok(conn) = state.db.lock() else {
        return db_lock_error();
    };
    match gov.delete_artifact(&conn, &id) {
        Ok(true) => {
            let mut a = Map::new();
            a.insert("action".into(), Value::String("artifact_delete".into()));
            a.insert("artifact_id".into(), Value::String(id.clone()));
            let _ = gateway::log_audit(
                &conn,
                &sess.client_id,
                None,
                Some("omnigate::artifacts"),
                "ADMIN",
                &a,
                "SUCCESS",
                0.0,
                None,
                None,
            );
            guards::json_serialize_response(StatusCode::OK, &json!({ "ok": true, "id": id }))
        }
        Ok(false) => guards::json_serialize_response(
            StatusCode::NOT_FOUND,
            &json!({ "error": "E_ARTIFACT_NOT_FOUND" }),
        ),
        Err(msg) => guards::json_serialize_response(
            StatusCode::BAD_REQUEST,
            &json!({ "error": "E_ARTIFACT_DELETE_FAILED", "message": msg }),
        ),
    }
}

async fn dash_artifacts_cleanup_handler(
    State(state): State<AppState>,
    req: Request<Body>,
) -> Response {
    let (parts, body) = req.into_parts();
    let query = parse_query_map(&parts.uri);
    let sess = match require_dashboard_sess(&state, &parts.headers) {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    let bytes = match read_body_bytes(body).await {
        Ok(b) => b,
        Err(resp) => return resp,
    };
    let obj = parse_json_object(&bytes);
    let dry_run = obj
        .get("dry_run")
        .and_then(Value::as_bool)
        .unwrap_or_else(|| {
            query
                .get("dry_run")
                .is_some_and(|v| v == "true" || v == "1")
        });
    let artifacts_dir = state.omnigate_dir.join("artifacts");
    let db_c = state.db.clone();
    let actor = sess.client_id;
    let res = tokio::task::spawn_blocking(move || {
        let gov = governor::OutputGovernor::new(artifacts_dir);
        let Ok(conn) = db_c.lock() else {
            return Err("Database lock error".to_string());
        };
        let out = gov.cleanup_artifacts(&conn, dry_run);
        if !dry_run {
            let mut a = Map::new();
            a.insert("action".into(), Value::String("artifact_cleanup".into()));
            a.insert(
                "removed".into(),
                out.get("removed").cloned().unwrap_or(Value::from(0)),
            );
            a.insert(
                "freed_bytes".into(),
                out.get("freed_bytes").cloned().unwrap_or(Value::from(0)),
            );
            let _ = gateway::log_audit(
                &conn,
                &actor,
                None,
                Some("omnigate::artifacts"),
                "ADMIN",
                &a,
                "SUCCESS",
                0.0,
                None,
                None,
            );
        }
        Ok(out)
    })
    .await
    .unwrap_or_else(|e| Err(format!("cleanup join error: {e}")));

    match res {
        Ok(val) => guards::json_serialize_response(StatusCode::OK, &val),
        Err(msg) => guards::json_serialize_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &json!({ "error": "E_CLEANUP_FAILED", "message": msg }),
        ),
    }
}

async fn dash_skills_list_handler(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Err(resp) = require_dashboard_sess(&state, &headers) {
        return resp;
    }
    let db_c = state.db.clone();
    let builtin_c = state.builtin.clone();
    let res = tokio::task::spawn_blocking(move || {
        let Ok(conn) = db_c.lock() else {
            return Vec::new();
        };
        builtin_c.list_skills(&conn)
    })
    .await
    .unwrap_or_default();
    guards::json_serialize_response(
        StatusCode::OK,
        &json!({ "count": res.len(), "skills": res }),
    )
}

async fn dash_skill_content_handler(
    State(state): State<AppState>,
    Path(name): Path<String>,
    req: Request<Body>,
) -> Response {
    let query = parse_query_map(req.uri());
    if let Err(resp) = require_dashboard_sess(&state, req.headers()) {
        return resp;
    }
    let offset = query
        .get("offset")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(0);
    let limit = query
        .get("limit")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(12_000);
    let builtin_c = state.builtin.clone();
    let res = tokio::task::spawn_blocking(move || builtin_c.read_skill_content(&name, offset, limit))
        .await
        .unwrap_or_else(|e| Err(format!("skill read join error: {e}")));
    match res {
        Ok(val) => guards::json_serialize_response(StatusCode::OK, &val),
        Err(msg) => {
            let status = if msg.contains("E_SECURITY") {
                StatusCode::FORBIDDEN
            } else {
                StatusCode::NOT_FOUND
            };
            guards::json_serialize_response(
                status,
                &json!({ "error": "E_SKILL_READ_FAILED", "message": msg }),
            )
        }
    }
}

async fn dash_skills_rescan_handler(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let sess = match require_dashboard_sess(&state, &headers) {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    let db_c = state.db.clone();
    let builtin_c = state.builtin.clone();
    let actor = sess.client_id;
    let res = tokio::task::spawn_blocking(move || {
        let out = builtin_c.rescan_skills(&db_c);
        if let Ok(conn) = db_c.lock() {
            let mut a = Map::new();
            a.insert("action".into(), Value::String("skills_rescan".into()));
            a.insert(
                "added".into(),
                out.get("added").cloned().unwrap_or(Value::from(0)),
            );
            a.insert(
                "removed".into(),
                out.get("removed").cloned().unwrap_or(Value::from(0)),
            );
            let _ = gateway::log_audit(
                &conn,
                &actor,
                None,
                Some("omnigate::skills"),
                "ADMIN",
                &a,
                "SUCCESS",
                out.get("duration_ms").and_then(Value::as_f64).unwrap_or(0.0),
                None,
                None,
            );
        }
        out
    })
    .await
    .unwrap_or_else(|e| json!({ "error": format!("rescan join error: {e}") }));
    guards::json_serialize_response(StatusCode::OK, &res)
}

async fn dash_audit_export_handler(State(state): State<AppState>, req: Request<Body>) -> Response {
    let query = parse_query_map(req.uri());
    if let Err(resp) = require_dashboard_sess(&state, req.headers()) {
        return resp;
    }
    let format = query.get("format").map(String::as_str).unwrap_or("csv");
    let from = query.get("from").map(String::as_str);
    let to = query.get("to").map(String::as_str);
    let limit = query
        .get("limit")
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(10_000);
    let Ok(conn) = state.db.lock() else {
        return db_lock_error();
    };
    match dashboard::export_audit(&conn, format, from, to, limit) {
        Ok((body, content_type)) => {
            let ext = if format == "ndjson" { "ndjson" } else { "csv" };
            Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, HeaderValue::from_static(content_type))
                .header(
                    header::CONTENT_DISPOSITION,
                    HeaderValue::from_str(&format!(
                        "attachment; filename=\"omnigate-audit.{ext}\""
                    ))
                    .unwrap_or_else(|_| HeaderValue::from_static("attachment")),
                )
                .body(Body::from(body))
                .unwrap_or_else(|_| Response::new(Body::empty()))
        }
        Err(msg) => guards::json_serialize_response(
            StatusCode::BAD_REQUEST,
            &json!({ "error": "E_AUDIT_EXPORT_FAILED", "message": msg }),
        ),
    }
}

async fn dash_system_backup_handler(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let sess = match require_dashboard_sess(&state, &headers) {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    let Some(db_path) = state.db_path.clone() else {
        return guards::json_serialize_response(
            StatusCode::BAD_REQUEST,
            &json!({
                "error": "E_BACKUP_UNSUPPORTED",
                "message": "Backup tidak tersedia untuk database in-memory."
            }),
        );
    };
    let backups_dir = state.omnigate_dir.join("backups");
    let res =
        tokio::task::spawn_blocking(move || dashboard::backup_database_native(&db_path, &backups_dir))
            .await
            .unwrap_or_else(|e| Err(format!("backup join error: {e}")));

    match res {
        Ok(val) => {
            if let Ok(conn) = state.db.lock() {
                let mut a = Map::new();
                a.insert("action".into(), Value::String("db_backup".into()));
                a.insert(
                    "bytes".into(),
                    val.get("bytes").cloned().unwrap_or(Value::from(0)),
                );
                let _ = gateway::log_audit(
                    &conn,
                    &sess.client_id,
                    None,
                    Some("omnigate::backup"),
                    "ADMIN",
                    &a,
                    "SUCCESS",
                    0.0,
                    None,
                    None,
                );
            }
            guards::json_serialize_response(StatusCode::OK, &val)
        }
        Err(msg) => guards::json_serialize_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &json!({ "error": "E_BACKUP_FAILED", "message": msg }),
        ),
    }
}

async fn dash_system_selftest_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    let sess = match require_dashboard_sess(&state, &headers) {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    let synthetic_client = AuthenticatedClient {
        id: sess.client_id.clone(),
        client_name: format!("{} (selftest)", sess.client_name),
        permissions: vec![Permission::Admin, Permission::Agent],
    };
    let cfg = state.snapshot_cfg();
    let mut steps = Vec::new();
    let mut req_headers = HeaderMap::new();
    req_headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    req_headers.insert(
        header::ACCEPT,
        HeaderValue::from_static("application/json, text/event-stream"),
    );

    // Step 1: MCP initialize
    let t1 = Instant::now();
    let init_body = serde_json::to_vec(&json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "clientInfo": { "name": "omnigate-selftest", "version": env!("CARGO_PKG_VERSION") }
        }
    }))
    .unwrap_or_default();
    let r1 = mcp::handle_mcp_http(
        &axum::http::Method::POST,
        &req_headers,
        &init_body,
        &synthetic_client,
        &state.mcp_sessions,
        &state.db,
        &state.registry,
        &state.builtin,
        &cfg,
    )
    .await;
    let init_ms = t1.elapsed().as_millis() as u64;
    let sid = r1
        .headers()
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .map(ToString::to_string);
    let init_ok = r1.status().is_success() && sid.is_some();
    steps.push(json!({
        "step": "initialize",
        "ok": init_ok,
        "status": r1.status().as_u16(),
        "latency_ms": init_ms,
    }));

    // Step 2: tools/list
    let mut tools_ok = false;
    let mut meta_tools_count = 0usize;
    if let Some(ref session_id) = sid {
        let mut h2 = req_headers.clone();
        if let Ok(hv) = HeaderValue::from_str(session_id) {
            h2.insert(header::HeaderName::from_static("mcp-session-id"), hv);
        }
        let t2 = Instant::now();
        let list_body = serde_json::to_vec(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/list",
            "params": {}
        }))
        .unwrap_or_default();
        let r2 = mcp::handle_mcp_http(
            &axum::http::Method::POST,
            &h2,
            &list_body,
            &synthetic_client,
            &state.mcp_sessions,
            &state.db,
            &state.registry,
            &state.builtin,
            &cfg,
        )
        .await;
        let list_ms = t2.elapsed().as_millis() as u64;
        let r2_status = r2.status();
        if let Ok(b) = axum::body::to_bytes(r2.into_body(), 256 * 1024).await
            && let Ok(v) = serde_json::from_slice::<Value>(&b)
            && let Some(arr) = v.pointer("/result/tools").and_then(Value::as_array)
        {
            meta_tools_count = arr.len();
            tools_ok = r2_status.is_success() && meta_tools_count >= 6;
        }
        steps.push(json!({
            "step": "tools/list",
            "ok": tools_ok,
            "status": r2_status.as_u16(),
            "latency_ms": list_ms,
            "meta_tools": meta_tools_count,
        }));
        // Clean up temporary selftest session
        state.mcp_sessions.delete(session_id);
    }

    guards::json_serialize_response(
        StatusCode::OK,
        &json!({
            "ok": init_ok && tools_ok,
            "steps": steps,
            "meta_tools": meta_tools_count,
        }),
    )
}

async fn dash_system_servers_export_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = require_dashboard_sess(&state, &headers) {
        return resp;
    }
    match dashboard::export_servers_yaml_masked(&state.servers_yaml_path) {
        Ok(yaml) => Response::builder()
            .status(StatusCode::OK)
            .header(
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/yaml; charset=utf-8"),
            )
            .header(
                header::CONTENT_DISPOSITION,
                HeaderValue::from_static("attachment; filename=\"servers.masked.yaml\""),
            )
            .body(Body::from(yaml))
            .unwrap_or_else(|_| Response::new(Body::empty())),
        Err(msg) => guards::json_serialize_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &json!({ "error": "E_SERVERS_EXPORT_FAILED", "message": msg }),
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
    let resolved_db_path = if is_replay {
        None
    } else {
        Some(
            db_config
                .db_path
                .clone()
                .unwrap_or_else(|| omnigate_dir.join("omnigate.db")),
        )
    };
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let hermes_cfg = home.as_ref().map(|h| h.join(".hermes").join("config.yaml"));
    let servers_yaml_path = omnigate_dir.join("servers.yaml");
    let registry = upstream::UpstreamRegistry::new(
        servers_yaml_path.clone(),
        omnigate_dir.join("server-history"),
    );
    let builtin = builtin::BuiltinExecutor::new();

    if !is_replay {
        builtin.bootstrap(&db_arc);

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
    // Detect downtime gap on startup & write initial __gateway__ boot sample (PRD §7.2)
    if !is_replay
        && let Ok(conn) = db_arc.lock()
    {
        let _ = uptime::detect_gateway_startup_gap(
            &conn,
            uptime::now_epoch_ms(),
            initial_cfg.health_probe_interval_sec,
        );
    }

    let mcp_sessions = mcp::McpSessionStore::with_limits(
        initial_cfg.mcp_max_sessions,
        initial_cfg.mcp_session_idle_ms,
        initial_cfg.mcp_max_sessions_per_client,
    );
    let runtime_cfg = Arc::new(RwLock::new(initial_cfg));
    let issuer = public_url
        .clone()
        .unwrap_or_else(|| format!("http://{host}:{port}"));

    let event_hub = uptime::EventHub::default();
    let uptime_tracker = uptime::UptimeTracker::default();
    let live_counts = Arc::new(RwLock::new(LiveServerCounts::default()));

    let upstream_oauth = upstream_oauth::flow::OAuthManager::new(db_arc.clone(), omnigate_dir.clone(), issuer.clone());
    registry.set_oauth_manager(upstream_oauth.clone()).await;
    let state = AppState {
        db: db_arc.clone(),
        mcp_sessions,
        registry: registry.clone(),
        builtin,
        consent_store: oauth::ConsentStore::default(),
        runtime_cfg: runtime_cfg.clone(),
        event_hub: event_hub.clone(),
        uptime_tracker: uptime_tracker.clone(),
        live_counts: live_counts.clone(),
        servers_yaml_path,
        hermes_config_path: hermes_cfg,
        db_path: resolved_db_path,
        omnigate_dir,
        port,
        issuer,
        upstream_oauth,
        public_url,
        started_at: Instant::now(),
    };

    // Fase 2: 2-second in-memory heartbeat broadcaster (ZERO DB writes!)
    if !is_replay {
        let hb_state = state.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(2));
            loop {
                interval.tick().await;
                if hb_state.event_hub.active_subscribers() > 0 {
                    let payload = build_heartbeat_payload(&hb_state);
                    hb_state.event_hub.emit("heartbeat", &payload);
                }
            }
        });

        // Fase 2: Non-invasive background health prober + hourly retention pruner
        let probe_state = state.clone();
        tokio::spawn(async move {
            let backoff_map: Mutex<HashMap<String, (u32, i64)>> = Mutex::new(HashMap::new());
            let mut last_prune = Instant::now();
            tokio::time::sleep(Duration::from_secs(45)).await;
            loop {
                let cfg = probe_state.snapshot_cfg();
                let mut samples = probe_state
                    .registry
                    .probe_cycle(
                        &probe_state.db,
                        cfg.sync_timeout_ms.min(15_000),
                        &backoff_map,
                    )
                    .await;

                let db_c = probe_state.db.clone();
                let tracker_c = probe_state.uptime_tracker.clone();
                let ret_days = cfg.uptime_retention_days;
                let do_prune = last_prune.elapsed() >= Duration::from_secs(3600);
                let now_ms = uptime::now_epoch_ms();

                let batch_res = tokio::task::spawn_blocking(move || {
                    let t0 = Instant::now();
                    let Ok(conn) = db_c.lock() else {
                        return Err("db lock failed".to_string());
                    };
                    let db_ok = conn
                        .query_row("SELECT 1", [], |r| r.get::<_, i64>(0))
                        .is_ok();
                    let gw_lat = t0.elapsed().as_millis() as i64;
                    samples.push(uptime::ProbeSample {
                        target_id: uptime::GATEWAY_TARGET_ID.to_string(),
                        target_name: uptime::GATEWAY_TARGET_NAME.to_string(),
                        status: if db_ok { "UP" } else { "DEGRADED" },
                        latency_ms: Some(gw_lat),
                        error: if db_ok {
                            None
                        } else {
                            Some("SELECT 1 failed".to_string())
                        },
                    });

                    let mut active = 0usize;
                    let mut degraded = 0usize;
                    let mut down = 0usize;
                    let mut idle = 0usize;
                    for s in &samples {
                        if s.target_id == uptime::GATEWAY_TARGET_ID {
                            continue;
                        }
                        match s.status {
                            "UP" => active += 1,
                            "DEGRADED" => degraded += 1,
                            "DOWN" => down += 1,
                            _ => idle += 1,
                        }
                    }

                    let transitions = tracker_c.record_batch(&conn, &samples, now_ms)?;
                    let ongoing_incidents: usize = conn
                        .query_row(
                            "SELECT COUNT(*) FROM uptime_incidents WHERE resolved_at IS NULL",
                            [],
                            |r| r.get::<_, i64>(0),
                        )
                        .unwrap_or(0) as usize;

                    if do_prune {
                        let _ = uptime::prune_old_samples(&conn, ret_days, now_ms);
                    }

                    Ok((
                        transitions,
                        LiveServerCounts {
                            active,
                            degraded,
                            down,
                            idle,
                            ongoing_incidents,
                            gateway_db_latency_ms: Some(gw_lat),
                        },
                    ))
                })
                .await;

                if do_prune {
                    last_prune = Instant::now();
                }

                if let Ok(Ok((transitions, counts))) = batch_res {
                    if let Ok(mut lc) = probe_state.live_counts.write() {
                        *lc = counts;
                    }
                    for tr in transitions {
                        probe_state.event_hub.emit(
                            "server_status",
                            &json!({
                                "id": tr.target_id,
                                "name": tr.target_name,
                                "old_status": tr.old_status,
                                "status": tr.new_status,
                                "latency_ms": tr.latency_ms,
                                "error": tr.error,
                            }),
                        );
                    }
                }

                let sleep_sec = probe_state
                    .snapshot_cfg()
                    .health_probe_interval_sec
                    .clamp(5, 3600);
                tokio::time::sleep(Duration::from_secs(sleep_sec)).await;
            }
        });
    }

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
        .route("/oauth/upstream/callback", get(upstream_oauth_callback_handler))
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
        .route("/admin/servers/{id}/oauth/connect", post(admin_upstream_oauth_connect_handler))
        .route("/admin/servers/{id}/oauth/disconnect", post(admin_upstream_oauth_disconnect_handler))
        .route("/admin/servers/{id}/oauth/status", get(admin_upstream_oauth_status_handler))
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
            "/dashboard/api/servers-managed/sync-status",
            get(dash_servers_managed_sync_status_handler),
        )
        .route(
            "/dashboard/api/servers-managed/{id}",
            get(dash_servers_managed_get_handler)
                .patch(dash_servers_managed_patch_handler)
                .delete(dash_servers_managed_delete_handler),
        )
        .route(
            "/dashboard/api/servers-managed/{id}/adopt",
            post(dash_servers_managed_adopt_handler),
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
        // Fase 2: Realtime SSE, Heartbeat, Uptime & Probe
        .route("/dashboard/api/events", get(dash_events_sse_handler))
        .route("/dashboard/api/heartbeat", get(dash_heartbeat_handler))
        .route(
            "/dashboard/api/uptime/summary",
            get(dash_uptime_summary_handler),
        )
        .route(
            "/dashboard/api/uptime/timeline",
            get(dash_uptime_timeline_handler),
        )
        .route(
            "/dashboard/api/uptime/incidents",
            get(dash_uptime_incidents_handler),
        )
        .route(
            "/dashboard/api/upstreams/{id}/probe",
            post(dash_upstream_probe_handler),
        )
        // Fase 3: Bulk Tools, Artifacts, Skills, Audit Export, Backup & Selftest
        .route("/dashboard/api/tools/bulk", post(dash_tools_bulk_handler))
        .route("/dashboard/api/artifacts", get(dash_artifacts_list_handler))
        .route(
            "/dashboard/api/artifacts/cleanup",
            post(dash_artifacts_cleanup_handler),
        )
        .route(
            "/dashboard/api/artifacts/{id}",
            get(dash_artifact_get_handler).delete(dash_artifact_delete_handler),
        )
        .route("/dashboard/api/skills", get(dash_skills_list_handler))
        .route(
            "/dashboard/api/skills/rescan",
            post(dash_skills_rescan_handler),
        )
        .route(
            "/dashboard/api/skills/{name}/content",
            get(dash_skill_content_handler),
        )
        .route("/dashboard/api/audit/export", get(dash_audit_export_handler))
        .route(
            "/dashboard/api/system/backup",
            post(dash_system_backup_handler),
        )
        .route(
            "/dashboard/api/system/selftest",
            post(dash_system_selftest_handler),
        )
        .route(
            "/dashboard/api/system/servers-export",
            get(dash_system_servers_export_handler),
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
    if !is_replay
        && let Ok(conn) = db_arc.lock()
    {
        uptime::record_gateway_shutdown(&conn, uptime::now_epoch_ms());
    }
    registry.disconnect_all().await;
}
