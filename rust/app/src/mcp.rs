//! Wave 3 + Wave 4 port of `src/mcp/server.ts` + Streamable HTTP JSON-RPC 2.0 `/mcp`
//! session lifecycle, all 7 OmniGate meta-tools, live UpstreamRegistry + BuiltinExecutor dispatch.

#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::Response;
use rusqlite::Connection;
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::auth::{AuthenticatedClient, Permission};
use crate::builtin::BuiltinExecutor;
use crate::db;
use crate::gateway::{self, LexicalRetrievalEngine};
use crate::governor::OutputGovernor;
use crate::security::ToolTier;
use crate::upstream::UpstreamRegistry;

const MCP_PROTOCOL_VERSION: &str = "2025-03-26";
const TIER2_APPROVAL_TTL_MS: i64 = 5 * 60 * 1000;

const MCP_INSTRUCTIONS: &str = "\
OmniGate adalah gateway terpadu ke banyak upstream MCP server. Tidak ada tool upstream yang terekspos langsung — semua eksekusi lewat meta-tool di bawah.

ALUR KERJA WAJIB:
1. search_tools(query) untuk menemukan tool yang cocok di semua server.
2. describe_tool(tool_id) untuk melihat parameter schema persis (format id: server_id::tool_name).
3. invoke_read / invoke_write / invoke_destructive sesuai tier tool.

ATURAN TIER:
- invoke_read (Tier 0): tool read-only. Bila tool ternyata butuh write, panggil invoke_write.
- invoke_write (Tier 1): tool mengubah state (create/update).
- invoke_destructive (Tier 2): tool destruktif (delete/drop/purge/execute arbitrary code).
Memanggil tool dengan invoke_* yang salah tier akan ditolak (E_TIER_VIOLATION_*).

ALUR APPROVAL TIER-2 (PENTING):
- invoke_destructive pertama TANPA approval_id → response E_APPROVAL_PENDING berisi approval_id + expires_at (~5 menit). Belum ada eksekusi.
- Approval harus disetujui MANUSIA (admin) lewat dashboard OmniGate. Agent tidak bisa approve sendiri.
- Setelah user konfirmasi sudah approve, PANGGIL ULANG invoke_destructive dengan server_id, tool_name, dan arguments yang PERSIS SAMA + approval_id, sebelum expires_at.
- Approval single-use dan terikat hash arguments — mengubah satu argumen saja membuatnya invalid (E_APPROVAL_INVALID). Bila expired/gagal, panggil lagi tanpa approval_id untuk request baru.
- Selalu sampaikan ke user bahwa approval pending butuh tindakan admin di dashboard.

ERROR UMUM:
- E_GRANT_DENIED: client Anda tidak punya client_grants yang mengizinkan tier itu untuk server tsb — laporkan ke admin, jangan retry.
- E_APPROVAL_PENDING / E_APPROVAL_INVALID: ikuti alur approval di atas.
- E_SERVER_UNAVAILABLE / E_TOOL_NOT_FOUND: server non-ACTIVE atau tool tidak enabled — laporkan ke admin.

manage_server (khusus client ADMIN) untuk registrasi/enable/disable/rollback upstream server.
read_artifact(artifact_id, offset, limit) untuk membaca output tool besar yang di-govern (max 12.000 chars per call).";

#[derive(Debug, Clone)]
pub struct McpSession {
    pub id: String,
    pub client_id: String,
    pub is_admin: bool,
    pub last_seen: Instant,
}

#[derive(Clone)]
pub struct McpSessionStore {
    sessions: Arc<Mutex<HashMap<String, McpSession>>>,
    max_sessions: usize,
    idle_ttl: Duration,
}

impl Default for McpSessionStore {
    fn default() -> Self {
        let idle_ms = std::env::var("OMNIGATE_MCP_SESSION_IDLE_MS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|&v| v > 0)
            .unwrap_or(30 * 60 * 1000);
        let max_sessions = std::env::var("OMNIGATE_MCP_MAX_SESSIONS")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .filter(|&v| v > 0)
            .unwrap_or(100);
        Self {
            sessions: Arc::new(Mutex::new(HashMap::new())),
            max_sessions,
            idle_ttl: Duration::from_millis(idle_ms),
        }
    }
}

impl McpSessionStore {
    pub fn active_count(&self) -> usize {
        self.prune_idle();
        self.sessions.lock().map(|m| m.len()).unwrap_or(0)
    }

    pub fn prune_idle(&self) {
        let Ok(mut map) = self.sessions.lock() else {
            return;
        };
        let ttl = self.idle_ttl;
        map.retain(|_, s| s.last_seen.elapsed() < ttl);
    }

    pub fn create(&self, client: &AuthenticatedClient) -> Result<McpSession, &'static str> {
        self.prune_idle();
        let Ok(mut map) = self.sessions.lock() else {
            return Err("session store lock error");
        };
        if map.len() >= self.max_sessions {
            return Err("E_SESSION_LIMIT");
        }
        let id = Uuid::new_v4().to_string();
        let sess = McpSession {
            id: id.clone(),
            client_id: client.id.clone(),
            is_admin: client.has_any(&[Permission::Admin]),
            last_seen: Instant::now(),
        };
        map.insert(id, sess.clone());
        Ok(sess)
    }

    pub fn touch(&self, session_id: &str) -> Option<McpSession> {
        let Ok(mut map) = self.sessions.lock() else {
            return None;
        };
        let sess = map.get_mut(session_id)?;
        if sess.last_seen.elapsed() >= self.idle_ttl {
            map.remove(session_id);
            return None;
        }
        sess.last_seen = Instant::now();
        Some(sess.clone())
    }

    pub fn delete(&self, session_id: &str) -> bool {
        self.sessions
            .lock()
            .map(|mut m| m.remove(session_id).is_some())
            .unwrap_or(false)
    }
}

pub fn list_meta_tools(is_admin: bool) -> Vec<Value> {
    let mut tools = vec![
        json!({
            "name": "search_tools",
            "description": "Search available tools by keyword or capability across all connected upstream servers.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Search query describing needed action" },
                    "limit": { "type": "number", "description": "Max results to return (default: 5)" }
                },
                "required": ["query"]
            }
        }),
        json!({
            "name": "describe_tool",
            "description": "Fetch the full parameter JSON schema for a specific tool ID before invoking it.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "tool_id": { "type": "string", "description": "Format: server_id::tool_name" }
                },
                "required": ["tool_id"]
            }
        }),
        json!({
            "name": "invoke_read",
            "description": "Execute a read-only tool (Tier 0). Blocked if tool makes mutations or state changes.",
            "annotations": { "readOnlyHint": true, "destructiveHint": false },
            "inputSchema": {
                "type": "object",
                "properties": {
                    "server_id": { "type": "string", "description": "Target upstream server ID" },
                    "tool_name": { "type": "string", "description": "Tool name on target server" },
                    "arguments": { "type": "object", "description": "Arguments for the tool" }
                },
                "required": ["server_id", "tool_name", "arguments"]
            }
        }),
        json!({
            "name": "invoke_write",
            "description": "Execute a state-changing tool (Tier 1: write/create/update). Blocked if destructive.",
            "annotations": { "readOnlyHint": false, "destructiveHint": false },
            "inputSchema": {
                "type": "object",
                "properties": {
                    "server_id": { "type": "string", "description": "Target upstream server ID" },
                    "tool_name": { "type": "string", "description": "Tool name on target server" },
                    "arguments": { "type": "object", "description": "Arguments for the tool" }
                },
                "required": ["server_id", "tool_name", "arguments"]
            }
        }),
        json!({
            "name": "invoke_destructive",
            "description": "Execute a destructive tool (Tier 2: delete/drop/purge/arbitrary code exec). Requires a one-time HUMAN admin approval via the OmniGate dashboard: call WITHOUT approval_id first — returns E_APPROVAL_PENDING with approval_id + expires_at (~5 min) and does NOT execute. After the admin approves in the dashboard, re-call with the SAME server_id, tool_name, and arguments plus approval_id. Single-use; any argument change invalidates it.",
            "annotations": { "readOnlyHint": false, "destructiveHint": true },
            "inputSchema": {
                "type": "object",
                "properties": {
                    "server_id": { "type": "string", "description": "Target upstream server ID" },
                    "tool_name": { "type": "string", "description": "Tool name on target server" },
                    "arguments": { "type": "object", "description": "Arguments for the tool" },
                    "approval_id": { "type": "string", "description": "Optional approval ID from a previous E_APPROVAL_PENDING response. Must match client, tool, and exact arguments; single-use." }
                },
                "required": ["server_id", "tool_name", "arguments"]
            }
        }),
    ];

    if is_admin {
        tools.push(json!({
            "name": "manage_server",
            "description": "Manage upstream MCP server registrations. Actions: list, add, update, remove, enable, disable, history (list config snapshots), rollback (restore a snapshot by file name — resyncs connectors live). Mutations persist to servers.yaml and are snapshotted for rollback. ADMIN permission required.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["list", "add", "update", "remove", "enable", "disable", "history", "rollback"],
                        "description": "Management action"
                    },
                    "id": { "type": "string", "description": "Server ID (required for update/remove/enable/disable)" },
                    "snapshot": { "type": "string", "description": "Snapshot file name from history (required for rollback)" },
                    "server": {
                        "type": "object",
                        "description": "Server entry for add/update: {command|url, args, env, headers, cwd, displayName, defaultTier, autoApprove, requestTimeoutMs, enabled}. Exactly one of command (stdio) or url (streamable-http) required."
                    }
                },
                "required": ["action"]
            }
        }));
    }

    tools.push(json!({
        "name": "read_artifact",
        "description": "Read full content chunks of large tool outputs governed by OmniGate (max 12,000 chars per call).",
        "inputSchema": {
            "type": "object",
            "properties": {
                "artifact_id": { "type": "string", "description": "Artifact UUID" },
                "offset": { "type": "number", "description": "Starting character offset (default: 0)" },
                "limit": { "type": "number", "description": "Number of characters to read (max: 12000)" }
            },
            "required": ["artifact_id"]
        }
    }));

    tools
}

fn tool_text_result(text: String, is_error: bool) -> Value {
    if is_error {
        json!({
            "content": [{ "type": "text", "text": text }],
            "isError": true
        })
    } else {
        json!({
            "content": [{ "type": "text", "text": text }]
        })
    }
}

fn jsonrpc_ok(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result
    })
}

fn jsonrpc_err(id: Value, code: i64, message: impl Into<String>) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message.into()
        }
    })
}

pub struct McpCallContext<'a> {
    pub db: &'a Arc<Mutex<Connection>>,
    pub registry: &'a UpstreamRegistry,
    pub builtin: &'a BuiltinExecutor,
    pub governor: &'a OutputGovernor,
    pub client_id: &'a str,
    pub session_id: Option<&'a str>,
    pub is_admin: bool,
}

async fn execute_target(
    ctx: &McpCallContext<'_>,
    server_id: &str,
    tool_name: &str,
    tool_args: &Map<String, Value>,
) -> Result<String, String> {
    if BuiltinExecutor::is_builtin_server(server_id) {
        return ctx
            .builtin
            .execute(server_id, tool_name, tool_args, ctx.is_admin)
            .await;
    }
    ctx.registry
        .call_tool(ctx.db, server_id, tool_name, tool_args)
        .await
}

async fn finish_governed_execution(
    ctx: &McpCallContext<'_>,
    allowed: ToolTier,
    tool_id: &str,
    tool_args: &Map<String, Value>,
    exec_result: Result<String, String>,
    latency_ms: f64,
    err_prefix: Option<&str>,
) -> Value {
    let Ok(conn) = ctx.db.lock() else {
        return tool_text_result("Database lock error.".into(), true);
    };
    match exec_result {
        Ok(raw_output) => {
            let governed =
                ctx.governor
                    .govern(Some(&conn), &raw_output, "text/plain", Some(tool_id));
            let _ = gateway::log_audit(
                &conn,
                ctx.client_id,
                ctx.session_id,
                Some(tool_id),
                gateway::action_tier_label(allowed),
                tool_args,
                "SUCCESS",
                latency_ms,
                Some(governed.char_size as i64),
                governed.artifact_id.as_deref(),
            );
            tool_text_result(governed.content, false)
        }
        Err(err) => {
            let _ = gateway::log_audit(
                &conn,
                ctx.client_id,
                ctx.session_id,
                Some(tool_id),
                gateway::action_tier_label(allowed),
                tool_args,
                "ERROR",
                latency_ms,
                None,
                None,
            );
            let msg = match err_prefix {
                Some(prefix) => format!("{prefix}{err}"),
                None => err,
            };
            tool_text_result(msg, true)
        }
    }
}

pub async fn dispatch_meta_tool(
    ctx: &McpCallContext<'_>,
    name: &str,
    args: &Map<String, Value>,
) -> Result<Value, String> {
    match name {
        "search_tools" => {
            let query = args.get("query").and_then(Value::as_str).unwrap_or("");
            let limit = args
                .get("limit")
                .and_then(Value::as_u64)
                .map(|n| n as usize)
                .unwrap_or(5);
            let conn = ctx
                .db
                .lock()
                .map_err(|_| "Database lock error.".to_string())?;
            let mut engine = LexicalRetrievalEngine::default();
            engine.load_from_db(&conn);
            let results = engine.search(query, limit);
            let mut audit_args = Map::new();
            audit_args.insert("query".into(), Value::String(query.to_string()));
            audit_args.insert("limit".into(), Value::from(results.len()));
            let _ = gateway::log_audit(
                &conn,
                ctx.client_id,
                ctx.session_id,
                Some("omnigate::search_tools"),
                "ADMIN",
                &audit_args,
                "SUCCESS",
                0.0,
                None,
                None,
            );
            let text = serde_json::to_string_pretty(&results).unwrap_or_else(|_| "[]".into());
            Ok(tool_text_result(text, false))
        }
        "describe_tool" => {
            let tool_id = args.get("tool_id").and_then(Value::as_str).unwrap_or("");
            let conn = ctx
                .db
                .lock()
                .map_err(|_| "Database lock error.".to_string())?;
            match gateway::describe_tool(&conn, tool_id) {
                Ok(desc) => {
                    let text = serde_json::to_string_pretty(&desc).unwrap_or_else(|_| "{}".into());
                    Ok(tool_text_result(text, false))
                }
                Err(err) => Ok(tool_text_result(err, true)),
            }
        }
        "invoke_read" | "invoke_write" => {
            let allowed = if name == "invoke_read" {
                ToolTier::Read
            } else {
                ToolTier::Write
            };
            let server_id = args.get("server_id").and_then(Value::as_str).unwrap_or("");
            let tool_name = args.get("tool_name").and_then(Value::as_str).unwrap_or("");
            let tool_args = args
                .get("arguments")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();

            let validated = {
                let conn = ctx
                    .db
                    .lock()
                    .map_err(|_| "Database lock error.".to_string())?;
                gateway::validate_tool_execution(
                    &conn,
                    allowed,
                    server_id,
                    tool_name,
                    &tool_args,
                    ctx.client_id,
                    ctx.session_id,
                )
            };
            let (tool_id, srv, tname, _tier) = match validated {
                Ok(v) => v,
                Err(err) => return Ok(tool_text_result(err, true)),
            };

            let start = Instant::now();
            let exec_res = execute_target(ctx, &srv, &tname, &tool_args).await;
            let latency = start.elapsed().as_secs_f64() * 1000.0;
            Ok(finish_governed_execution(
                ctx, allowed, &tool_id, &tool_args, exec_res, latency, None,
            )
            .await)
        }
        "invoke_destructive" => {
            let server_id = args.get("server_id").and_then(Value::as_str).unwrap_or("");
            let tool_name = args.get("tool_name").and_then(Value::as_str).unwrap_or("");
            let tool_args = args
                .get("arguments")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            let approval_id = args
                .get("approval_id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty());

            let gate_result: Result<(String, String, String), Value> = {
                let conn = ctx
                    .db
                    .lock()
                    .map_err(|_| "Database lock error.".to_string())?;
                let desc = match gateway::describe_tool(&conn, &format!("{server_id}::{tool_name}"))
                {
                    Ok(d) => d,
                    Err(err) => {
                        return Ok(tool_text_result(
                            format!("[invoke_destructive Error] {err}"),
                            true,
                        ));
                    }
                };
                if desc.tier != 2 {
                    return Ok(tool_text_result(
                        format!(
                            "[E_TIER_MISMATCH] Tool '{}' is Tier {}, not Tier 2. Use invoke_read or invoke_write instead.",
                            desc.id, desc.tier
                        ),
                        true,
                    ));
                }

                if let Some(appr_id) = approval_id {
                    let args_hash = gateway::hash_tool_args(&tool_args);
                    if !gateway::consume_tier2_approval(
                        &conn,
                        appr_id,
                        ctx.client_id,
                        &desc.id,
                        &args_hash,
                    ) {
                        Err(tool_text_result(
                            format!(
                                "[E_APPROVAL_INVALID] approval_id '{appr_id}' is unknown, expired, rejected, already consumed, or does not match this client/tool/arguments. Call invoke_destructive without approval_id to request a new approval."
                            ),
                            true,
                        ))
                    } else {
                        match gateway::validate_tool_execution(
                            &conn,
                            ToolTier::Destructive,
                            server_id,
                            tool_name,
                            &tool_args,
                            ctx.client_id,
                            ctx.session_id,
                        ) {
                            Ok((tid, srv, tname, _)) => Ok((tid, srv, tname)),
                            Err(err) => Err(tool_text_result(err, true)),
                        }
                    }
                } else {
                    match gateway::request_tier2_approval(
                        &conn,
                        ctx.client_id,
                        server_id,
                        tool_name,
                        &tool_args,
                        TIER2_APPROVAL_TTL_MS,
                    ) {
                        Ok(pending) => {
                            let body = json!({
                                "code": "E_APPROVAL_PENDING",
                                "approval_id": pending.approval_id,
                                "expires_at": pending.expires_at,
                                "tool_id": desc.id,
                                "instructions": "An OmniGate admin must approve this destructive call (gateway.decideTier2Approval / admin tooling). Then re-call invoke_destructive with the SAME server_id, tool_name, and arguments plus approval_id before expires_at. The approval is single-use and bound to this client, tool, and argument hash."
                            });
                            Err(tool_text_result(
                                serde_json::to_string_pretty(&body).unwrap_or_else(|_| "{}".into()),
                                true,
                            ))
                        }
                        Err(err) => Err(tool_text_result(
                            format!("[invoke_destructive Error] {err}"),
                            true,
                        )),
                    }
                }
            };

            let (tool_id, srv, tname) = match gate_result {
                Ok(v) => v,
                Err(early_resp) => return Ok(early_resp),
            };

            let start = Instant::now();
            let exec_res = execute_target(ctx, &srv, &tname, &tool_args).await;
            let latency = start.elapsed().as_secs_f64() * 1000.0;
            Ok(finish_governed_execution(
                ctx,
                ToolTier::Destructive,
                &tool_id,
                &tool_args,
                exec_res,
                latency,
                Some("[invoke_destructive Error] "),
            )
            .await)
        }
        "manage_server" => {
            let action = args.get("action").and_then(Value::as_str).unwrap_or("");
            if !ctx.is_admin {
                if let Ok(conn) = ctx.db.lock() {
                    let mut audit_args = Map::new();
                    audit_args.insert("action".into(), Value::String(action.to_string()));
                    audit_args.insert("denied".into(), Value::Bool(true));
                    let _ = gateway::log_audit(
                        &conn,
                        ctx.client_id,
                        ctx.session_id,
                        Some("omnigate::manage_server"),
                        "ADMIN",
                        &audit_args,
                        "DENIED_PERMISSION",
                        0.0,
                        None,
                        None,
                    );
                }
                return Ok(tool_text_result(
                    "[E_PERMISSION_DENIED] manage_server requires ADMIN permission.".into(),
                    true,
                ));
            }

            let id_arg = args.get("id").and_then(Value::as_str).unwrap_or("");
            let server_obj = args
                .get("server")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();

            let res_val: Result<Value, String> = match action {
                "list" => {
                    let servers = ctx.registry.list(ctx.db).await;
                    Ok(json!({ "servers": servers }))
                }
                "history" => {
                    let history = ctx.registry.history();
                    Ok(json!({ "history": history }))
                }
                "add" => {
                    ctx.registry
                        .add(ctx.db, (!id_arg.is_empty()).then_some(id_arg), &server_obj)
                        .await
                }
                "update" => ctx.registry.update(ctx.db, id_arg, &server_obj).await,
                "remove" => ctx.registry.remove(ctx.db, id_arg).await,
                "enable" => ctx.registry.set_enabled(ctx.db, id_arg, true).await,
                "disable" => ctx.registry.set_enabled(ctx.db, id_arg, false).await,
                "rollback" => {
                    let snap = args.get("snapshot").and_then(Value::as_str).unwrap_or("");
                    ctx.registry.rollback(ctx.db, snap).await
                }
                _ => {
                    return Ok(tool_text_result(
                        format!("[E_INVALID_ACTION] Unknown manage_server action '{action}'."),
                        true,
                    ));
                }
            };

            let mut audit_args = Map::new();
            audit_args.insert("action".into(), Value::String(action.to_string()));
            if let Ok(conn) = ctx.db.lock() {
                let status = if res_val.is_ok() { "SUCCESS" } else { "ERROR" };
                let _ = gateway::log_audit(
                    &conn,
                    ctx.client_id,
                    ctx.session_id,
                    Some("omnigate::manage_server"),
                    "ADMIN",
                    &audit_args,
                    status,
                    0.0,
                    None,
                    None,
                );
            }
            match res_val {
                Ok(val) => {
                    let text = serde_json::to_string_pretty(&val).unwrap_or_else(|_| "{}".into());
                    Ok(tool_text_result(text, false))
                }
                Err(err) => Ok(tool_text_result(
                    format!("[ServerRuntime Error] {err}"),
                    true,
                )),
            }
        }
        "read_artifact" => {
            let artifact_id = args
                .get("artifact_id")
                .and_then(Value::as_str)
                .unwrap_or("");
            let offset = args.get("offset").and_then(Value::as_f64).unwrap_or(0.0);
            let limit = args
                .get("limit")
                .and_then(Value::as_f64)
                .unwrap_or(12_000.0);
            let conn = ctx
                .db
                .lock()
                .map_err(|_| "Database lock error.".to_string())?;
            match ctx
                .governor
                .read_artifact(Some(&conn), artifact_id, offset, limit)
            {
                Ok(chunk) => {
                    let body = json!({
                        "content": chunk.content,
                        "totalChars": chunk.total_chars,
                        "remainingChars": chunk.remaining_chars,
                    });
                    let text = serde_json::to_string_pretty(&body).unwrap_or_else(|_| "{}".into());
                    Ok(tool_text_result(text, false))
                }
                Err(err) => Ok(tool_text_result(err, true)),
            }
        }
        _ => Err(format!("Unknown tool: {name}")),
    }
}

fn json_http_response(status: StatusCode, payload: &Value, session_id: Option<&str>) -> Response {
    let text = serde_json::to_string(payload).unwrap_or_else(|_| "{}".into());
    let mut resp = Response::builder()
        .status(status)
        .header(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json; charset=utf-8"),
        )
        .body(Body::from(text))
        .unwrap_or_else(|_| Response::new(Body::empty()));
    if let Some(sid) = session_id
        && let Ok(hv) = HeaderValue::from_str(sid)
    {
        resp.headers_mut().insert("mcp-session-id", hv);
    }
    resp
}

#[allow(clippy::too_many_arguments)]
pub async fn handle_mcp_http(
    method: &Method,
    headers: &HeaderMap,
    body_bytes: &[u8],
    client: &AuthenticatedClient,
    store: &McpSessionStore,
    db: &Arc<Mutex<Connection>>,
    registry: &UpstreamRegistry,
    builtin: &BuiltinExecutor,
) -> Response {
    let req_session_id = headers
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .filter(|s| !s.is_empty());

    if *method == Method::DELETE {
        if let Some(sid) = req_session_id {
            store.delete(sid);
            return Response::builder()
                .status(StatusCode::NO_CONTENT)
                .body(Body::empty())
                .unwrap_or_else(|_| Response::new(Body::empty()));
        }
        return json_http_response(
            StatusCode::BAD_REQUEST,
            &jsonrpc_err(Value::Null, -32000, "Missing mcp-session-id header."),
            None,
        );
    }

    if *method == Method::GET {
        return json_http_response(
            StatusCode::METHOD_NOT_ALLOWED,
            &jsonrpc_err(
                Value::Null,
                -32000,
                "SSE GET stream on /mcp is not enabled; use POST JSON-RPC.",
            ),
            None,
        );
    }

    let req_val: Value = match serde_json::from_slice(body_bytes) {
        Ok(v) => v,
        Err(e) => {
            return json_http_response(
                StatusCode::BAD_REQUEST,
                &jsonrpc_err(Value::Null, -32700, format!("Parse error: {e}")),
                None,
            );
        }
    };

    let rpc_method = req_val.get("method").and_then(Value::as_str).unwrap_or("");
    let rpc_id = req_val.get("id").cloned();

    if rpc_id.is_none() {
        if let Some(sid) = req_session_id {
            let _ = store.touch(sid);
        }
        return Response::builder()
            .status(StatusCode::ACCEPTED)
            .body(Body::empty())
            .unwrap_or_else(|_| Response::new(Body::empty()));
    }
    let id = rpc_id.unwrap_or(Value::Null);

    if rpc_method == "initialize" {
        let sess = match store.create(client) {
            Ok(s) => s,
            Err(_) => {
                return json_http_response(
                    StatusCode::SERVICE_UNAVAILABLE,
                    &json!({
                        "error": "E_SESSION_LIMIT",
                        "message": "Too many active MCP sessions."
                    }),
                    None,
                );
            }
        };
        let requested_proto = req_val
            .pointer("/params/protocolVersion")
            .and_then(Value::as_str)
            .unwrap_or(MCP_PROTOCOL_VERSION);
        let res = json!({
            "protocolVersion": requested_proto,
            "capabilities": { "tools": {} },
            "serverInfo": {
                "name": "omnigate",
                "version": env!("CARGO_PKG_VERSION")
            },
            "instructions": MCP_INSTRUCTIONS
        });
        return json_http_response(StatusCode::OK, &jsonrpc_ok(id, res), Some(&sess.id));
    }

    let session = match req_session_id.and_then(|sid| store.touch(sid)) {
        Some(s) => s,
        None => {
            return json_http_response(
                StatusCode::BAD_REQUEST,
                &jsonrpc_err(
                    id,
                    -32000,
                    "Bad Request: No valid session ID provided. Call initialize first.",
                ),
                None,
            );
        }
    };

    match rpc_method {
        "ping" => json_http_response(
            StatusCode::OK,
            &jsonrpc_ok(id, json!({})),
            Some(&session.id),
        ),
        "tools/list" => {
            let tools = list_meta_tools(session.is_admin);
            json_http_response(
                StatusCode::OK,
                &jsonrpc_ok(id, json!({ "tools": tools })),
                Some(&session.id),
            )
        }
        "tools/call" => {
            let tool_name = req_val
                .pointer("/params/name")
                .and_then(Value::as_str)
                .unwrap_or("");
            let args = req_val
                .pointer("/params/arguments")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();

            let artifacts_dir = db::get_artifacts_dir()
                .unwrap_or_else(|_| std::env::temp_dir().join("omnigate-artifacts"));
            let governor = OutputGovernor::new(artifacts_dir);
            let ctx = McpCallContext {
                db,
                registry,
                builtin,
                governor: &governor,
                client_id: &session.client_id,
                session_id: Some(&session.id),
                is_admin: session.is_admin,
            };

            match dispatch_meta_tool(&ctx, tool_name, &args).await {
                Ok(result) => {
                    json_http_response(StatusCode::OK, &jsonrpc_ok(id, result), Some(&session.id))
                }
                Err(msg) => json_http_response(
                    StatusCode::OK,
                    &jsonrpc_err(id, -32602, msg),
                    Some(&session.id),
                ),
            }
        }
        other => json_http_response(
            StatusCode::OK,
            &jsonrpc_err(id, -32601, format!("Method not found: {other}")),
            Some(&session.id),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{DatabaseConfig, init_database, seed_builtin_servers};
    use crate::gateway::{RegisterToolOptions, decide_tier2_approval, register_tool};
    use crate::security::ToolDefinition;

    fn setup_db() -> Arc<Mutex<Connection>> {
        let conn = init_database(&DatabaseConfig {
            db_path: None,
            in_memory: true,
        })
        .unwrap();
        seed_builtin_servers(&conn).unwrap();
        conn.execute(
            "INSERT INTO client_tokens (id, client_name, token_hash, permissions)
             VALUES ('agent-1', 'Agent', 'h-agent', 'AGENT'),
                    ('admin-1', 'Admin', 'h-admin', 'ADMIN AGENT')",
            [],
        )
        .unwrap();

        for (name, desc, tier) in [
            ("system_info", "Host info.", ToolTier::Read),
            ("file_write", "Write a file to disk.", ToolTier::Write),
            ("file_purge", "Delete everything.", ToolTier::Destructive),
        ] {
            register_tool(
                &conn,
                "server-ops",
                &ToolDefinition {
                    name: name.into(),
                    description: Some(desc.into()),
                    input_schema: Some(json!({"type": "object"})),
                    annotations: None,
                },
                &RegisterToolOptions {
                    tier,
                    auto_approve: true,
                    ..Default::default()
                },
            )
            .unwrap();
        }
        Arc::new(Mutex::new(conn))
    }

    #[test]
    fn lists_7_tools_for_admin_and_6_for_agent() {
        let admin_tools = list_meta_tools(true);
        let agent_tools = list_meta_tools(false);
        assert_eq!(admin_tools.len(), 7);
        assert_eq!(agent_tools.len(), 6);
        assert!(admin_tools.iter().any(|t| t["name"] == "manage_server"));
        assert!(!agent_tools.iter().any(|t| t["name"] == "manage_server"));
    }

    #[tokio::test]
    async fn executes_builtin_server_ops_and_enforces_tier_gates() {
        let db = setup_db();
        let tmp = std::env::temp_dir().join(format!("omnigate-mcp-test-{}", Uuid::new_v4()));
        let gov = OutputGovernor::new(tmp.clone());
        let reg = UpstreamRegistry::new(tmp.join("servers.yaml"), tmp.join("history"));
        let builtin = BuiltinExecutor::new();
        let ctx = McpCallContext {
            db: &db,
            registry: &reg,
            builtin: &builtin,
            governor: &gov,
            client_id: "admin-1",
            session_id: Some("sess-1"),
            is_admin: true,
        };

        // 1. invoke_read server-ops::system_info -> native built-in execution succeeds
        let sys_args: Map<String, Value> = serde_json::from_value(json!({
            "server_id": "server-ops",
            "tool_name": "system_info",
            "arguments": {}
        }))
        .unwrap();
        let sys_res = dispatch_meta_tool(&ctx, "invoke_read", &sys_args)
            .await
            .unwrap();
        assert!(sys_res.get("isError").is_none());
        assert!(
            sys_res["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("hostname")
        );

        // 2. invoke_read on Tier 1 tool -> E_TIER_VIOLATION_READ_ONLY
        let wrong_tier_args: Map<String, Value> = serde_json::from_value(json!({
            "server_id": "server-ops",
            "tool_name": "file_write",
            "arguments": {}
        }))
        .unwrap();
        let blocked = dispatch_meta_tool(&ctx, "invoke_read", &wrong_tier_args)
            .await
            .unwrap();
        assert_eq!(blocked["isError"], true);
        assert!(
            blocked["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("E_TIER_VIOLATION_READ_ONLY")
        );

        // 3. invoke_destructive two-step approval flow
        let dest_args: Map<String, Value> = serde_json::from_value(json!({
            "server_id": "server-ops",
            "tool_name": "file_purge",
            "arguments": {"target": "/tmp/x"}
        }))
        .unwrap();
        let step1 = dispatch_meta_tool(&ctx, "invoke_destructive", &dest_args)
            .await
            .unwrap();
        let pending_json: Value =
            serde_json::from_str(step1["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(pending_json["code"], "E_APPROVAL_PENDING");
        let approval_id = pending_json["approval_id"].as_str().unwrap().to_string();
        assert!(
            decide_tier2_approval(&db.lock().unwrap(), &approval_id, "APPROVED", "admin-1")
                .unwrap()
        );

        let mut dest_args2 = dest_args.clone();
        dest_args2.insert("approval_id".into(), Value::String(approval_id));
        let step2 = dispatch_meta_tool(&ctx, "invoke_destructive", &dest_args2)
            .await
            .unwrap();
        assert!(
            step2["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("E_UNKNOWN_OPS_TOOL")
        );

        let replay = dispatch_meta_tool(&ctx, "invoke_destructive", &dest_args2)
            .await
            .unwrap();
        assert!(
            replay["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("E_APPROVAL_INVALID")
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
