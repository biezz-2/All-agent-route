//! Wave 3 + Wave 4 port of `src/mcp/server.ts` + Streamable HTTP JSON-RPC 2.0 `/mcp`
//! session lifecycle, all 7 OmniGate meta-tools, live UpstreamRegistry + BuiltinExecutor dispatch.

#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::Response;
use rusqlite::Connection;
use serde_json::{Map, Value, json};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use uuid::Uuid;

use crate::auth::{AuthenticatedClient, Permission};
use crate::builtin::BuiltinExecutor;
use crate::db::{self, GatewayRuntimeConfig};
use crate::gateway::{self, LexicalRetrievalEngine};
use crate::governor::{ImagePolicy, OutputGovernor};
use crate::security::ToolTier;
use crate::upstream::{ContentBlock, UpstreamCallOutcome, UpstreamRegistry};

const MCP_PROTOCOL_VERSION: &str = "2025-03-26";
const TIER2_APPROVAL_TTL_MS: i64 = 5 * 60 * 1000;

pub const MCP_INSTRUCTIONS: &str = "\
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

fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[derive(Debug, Clone)]
pub struct McpSession {
    pub id: String,
    pub client_id: String,
    pub client_name: String,
    pub is_admin: bool,
    pub created_at_ms: i64,
    pub last_seen: Instant,
    pub last_seen_ms: i64,
    pub request_count: u64,
}

#[derive(Debug, Clone, Copy)]
struct SessionLimits {
    max_sessions: usize,
    idle_ttl: Duration,
    max_sessions_per_client: usize,
}

#[derive(Clone)]
pub struct McpSessionStore {
    sessions: Arc<Mutex<HashMap<String, McpSession>>>,
    limits: Arc<RwLock<SessionLimits>>,
}

impl Default for McpSessionStore {
    fn default() -> Self {
        let idle_ms = std::env::var("OMNIGATE_MCP_SESSION_IDLE_MS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|&v| v > 0)
            .unwrap_or(15 * 60 * 1000);
        let max_sessions = std::env::var("OMNIGATE_MCP_MAX_SESSIONS")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .filter(|&v| v > 0)
            .unwrap_or(1000);
        let max_per_client = std::env::var("OMNIGATE_MCP_MAX_SESSIONS_PER_CLIENT")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(50);
        Self::with_limits(max_sessions, idle_ms, max_per_client)
    }
}

impl McpSessionStore {
    pub fn with_limits(max_sessions: usize, idle_ms: u64, max_sessions_per_client: usize) -> Self {
        Self {
            sessions: Arc::new(Mutex::new(HashMap::new())),
            limits: Arc::new(RwLock::new(SessionLimits {
                max_sessions: max_sessions.max(1),
                idle_ttl: Duration::from_millis(idle_ms.max(10_000)),
                max_sessions_per_client,
            })),
        }
    }

    pub fn update_limits(&self, max_sessions: usize, idle_ms: u64, max_sessions_per_client: usize) {
        if let Ok(mut lim) = self.limits.write() {
            lim.max_sessions = max_sessions.max(1);
            lim.idle_ttl = Duration::from_millis(idle_ms.max(10_000));
            lim.max_sessions_per_client = max_sessions_per_client;
        }
        self.prune_idle();
    }

    pub fn get_limits(&self) -> (usize, u64, usize) {
        let lim = self
            .limits
            .read()
            .map(|g| *g)
            .unwrap_or(SessionLimits {
                max_sessions: 1000,
                idle_ttl: Duration::from_millis(900_000),
                max_sessions_per_client: 50,
            });
        (
            lim.max_sessions,
            lim.idle_ttl.as_millis() as u64,
            lim.max_sessions_per_client,
        )
    }

    pub fn active_count(&self) -> usize {
        self.prune_idle();
        self.sessions.lock().map(|m| m.len()).unwrap_or(0)
    }

    pub fn prune_idle(&self) {
        let ttl = self
            .limits
            .read()
            .map(|l| l.idle_ttl)
            .unwrap_or(Duration::from_millis(900_000));
        let Ok(mut map) = self.sessions.lock() else {
            return;
        };
        map.retain(|_, s| s.last_seen.elapsed() < ttl);
    }

    pub fn create(&self, client: &AuthenticatedClient) -> Result<McpSession, &'static str> {
        let lim = self
            .limits
            .read()
            .map(|l| *l)
            .unwrap_or(SessionLimits {
                max_sessions: 1000,
                idle_ttl: Duration::from_millis(900_000),
                max_sessions_per_client: 50,
            });
        let Ok(mut map) = self.sessions.lock() else {
            return Err("session store lock error");
        };
        map.retain(|_, s| s.last_seen.elapsed() < lim.idle_ttl);

        // Fair per-client eviction so stateless/bursty clients cannot starve others.
        if lim.max_sessions_per_client > 0 {
            loop {
                let client_count = map
                    .values()
                    .filter(|s| s.client_id == client.id)
                    .count();
                if client_count < lim.max_sessions_per_client {
                    break;
                }
                let oldest_for_client = map
                    .iter()
                    .filter(|(_, s)| s.client_id == client.id)
                    .min_by_key(|(_, s)| s.last_seen)
                    .map(|(k, _)| k.clone());
                match oldest_for_client {
                    Some(old_id) => {
                        map.remove(&old_id);
                    }
                    None => break,
                }
            }
        }

        // Global LRU eviction if still at capacity so new clients never hit hard 503.
        while map.len() >= lim.max_sessions {
            let oldest = map
                .iter()
                .min_by_key(|(_, s)| s.last_seen)
                .map(|(k, _)| k.clone());
            match oldest {
                Some(old_id) => {
                    map.remove(&old_id);
                }
                None => break,
            }
        }

        let id = Uuid::new_v4().to_string();
        let now_ms = now_epoch_ms();
        let sess = McpSession {
            id: id.clone(),
            client_id: client.id.clone(),
            client_name: client.client_name.clone(),
            is_admin: client.has_any(&[Permission::Admin]),
            created_at_ms: now_ms,
            last_seen: Instant::now(),
            last_seen_ms: now_ms,
            request_count: 1,
        };
        map.insert(id, sess.clone());
        Ok(sess)
    }

    pub fn touch(&self, session_id: &str) -> Option<McpSession> {
        let ttl = self
            .limits
            .read()
            .map(|l| l.idle_ttl)
            .unwrap_or(Duration::from_millis(900_000));
        let Ok(mut map) = self.sessions.lock() else {
            return None;
        };
        let sess = map.get_mut(session_id)?;
        if sess.last_seen.elapsed() >= ttl {
            map.remove(session_id);
            return None;
        }
        sess.last_seen = Instant::now();
        sess.last_seen_ms = now_epoch_ms();
        sess.request_count = sess.request_count.saturating_add(1);
        Some(sess.clone())
    }

    pub fn delete(&self, session_id: &str) -> bool {
        self.sessions
            .lock()
            .map(|mut m| m.remove(session_id).is_some())
            .unwrap_or(false)
    }

    pub fn delete_by_client(&self, client_id: &str) -> usize {
        let Ok(mut map) = self.sessions.lock() else {
            return 0;
        };
        let before = map.len();
        map.retain(|_, s| s.client_id != client_id);
        before.saturating_sub(map.len())
    }

    pub fn clear_all(&self) -> usize {
        let Ok(mut map) = self.sessions.lock() else {
            return 0;
        };
        let n = map.len();
        map.clear();
        n
    }

    pub fn list(&self) -> Vec<Value> {
        self.prune_idle();
        let Ok(map) = self.sessions.lock() else {
            return Vec::new();
        };
        let mut items: Vec<&McpSession> = map.values().collect();
        items.sort_by(|a, b| b.last_seen_ms.cmp(&a.last_seen_ms));
        items
            .into_iter()
            .map(|s| {
                json!({
                    "id": s.id,
                    "client_id": s.client_id,
                    "client_name": s.client_name,
                    "is_admin": s.is_admin,
                    "created_at_ms": s.created_at_ms,
                    "last_seen_ms": s.last_seen_ms,
                    "idle_seconds": s.last_seen.elapsed().as_secs(),
                    "request_count": s.request_count,
                })
            })
            .collect()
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
                        "description": "Server entry for add/update: {command|url, args, env, headers, cwd, displayName, defaultTier, autoApprove, requestTimeoutMs, enabled, allowImagePassthrough, imageMode}. Exactly one of command (stdio) or url (streamable-http) required."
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

fn build_tool_result(
    content: &[ContentBlock],
    structured_content: Option<&Value>,
    is_error: bool,
) -> Value {
    let mut obj = Map::new();
    obj.insert(
        "content".into(),
        serde_json::to_value(content).unwrap_or_else(|_| json!([])),
    );
    if let Some(sc) = structured_content {
        obj.insert("structuredContent".into(), sc.clone());
    }
    if is_error {
        obj.insert("isError".into(), Value::Bool(true));
    }
    Value::Object(obj)
}

#[derive(Debug, Clone, Default)]
struct CallTiming {
    validate_ms: f64,
    upstream_ms: f64,
    govern_ms: f64,
    total_ms: f64,
}

impl CallTiming {
    fn to_server_timing_header(&self) -> String {
        format!(
            "validate;dur={:.2}, upstream;dur={:.2}, govern;dur={:.2}, total;dur={:.2}",
            self.validate_ms, self.upstream_ms, self.govern_ms, self.total_ms
        )
    }
}

fn image_policy_from_cfg(cfg: &GatewayRuntimeConfig) -> ImagePolicy {
    ImagePolicy {
        max_bytes_per_image: cfg.image_max_bytes,
        max_count: cfg.image_max_count,
        max_total_bytes: cfg.image_total_max_bytes,
    }
}

fn timing_logging_enabled() -> bool {
    matches!(
        std::env::var("OMNIGATE_TIMING_LOG").as_deref(),
        Ok("1") | Ok("true") | Ok("TRUE")
    )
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
) -> Result<UpstreamCallOutcome, String> {
    if BuiltinExecutor::is_builtin_server(server_id) {
        return ctx
            .builtin
            .execute_outcome(server_id, tool_name, tool_args, ctx.is_admin)
            .await;
    }
    ctx.registry
        .call_tool(ctx.db, server_id, tool_name, tool_args)
        .await
}

#[allow(clippy::too_many_arguments)]
async fn finish_governed_execution(
    ctx: &McpCallContext<'_>,
    allowed: ToolTier,
    tool_id: &str,
    tool_args: &Map<String, Value>,
    exec_result: Result<UpstreamCallOutcome, String>,
    validate_ms: f64,
    upstream_ms: f64,
    err_prefix: Option<&str>,
) -> (Value, CallTiming) {
    let gov_start = Instant::now();
    let Ok(conn) = ctx.db.lock() else {
        let timing = CallTiming {
            validate_ms,
            upstream_ms,
            govern_ms: gov_start.elapsed().as_secs_f64() * 1000.0,
            total_ms: validate_ms + upstream_ms,
        };
        return (tool_text_result("Database lock error.".into(), true), timing);
    };
    match exec_result {
        Ok(outcome) => {
            let governed = ctx.governor.govern_blocks(
                Some(&conn),
                &outcome.result.content,
                outcome.result.structured_content.as_ref(),
                outcome.image_mode,
                Some(tool_id),
                Some(ctx.client_id),
                ctx.session_id,
            );
            let govern_ms = gov_start.elapsed().as_secs_f64() * 1000.0;
            let total_ms = validate_ms + upstream_ms + govern_ms;

            let output_meta_json = if governed.image_meta.is_empty() {
                None
            } else {
                serde_json::to_string(&json!({
                    "image_count": governed.image_meta.len(),
                    "image_passthrough_count": governed.image_passthrough_count,
                    "image_passthrough_bytes": governed.image_passthrough_bytes,
                    "images": governed.image_meta,
                }))
                .ok()
            };

            let audit_status = if outcome.result.is_error {
                "ERROR"
            } else {
                "SUCCESS"
            };

            let _ = gateway::log_audit_with_meta(
                &conn,
                ctx.client_id,
                ctx.session_id,
                Some(tool_id),
                gateway::action_tier_label(allowed),
                tool_args,
                audit_status,
                upstream_ms,
                Some(governed.text_char_size as i64),
                governed.artifact_id.as_deref(),
                output_meta_json.as_deref(),
            );

            if timing_logging_enabled() || total_ms >= 500.0 {
                eprintln!(
                    "[omnigate:timing] tool={tool_id} status={audit_status} validate_ms={validate_ms:.2} upstream_ms={upstream_ms:.2} govern_ms={govern_ms:.2} total_ms={total_ms:.2} out_chars={} images={} img_bytes={}",
                    governed.text_char_size,
                    governed.image_passthrough_count,
                    governed.image_passthrough_bytes
                );
            }

            let mut content = governed.content;
            if outcome.result.is_error
                && let Some(prefix) = err_prefix
                && let Some(ContentBlock::Text { text }) = content.first_mut()
            {
                *text = format!("{prefix}{text}");
            }

            let timing = CallTiming {
                validate_ms,
                upstream_ms,
                govern_ms,
                total_ms,
            };
            (
                build_tool_result(
                    &content,
                    governed.structured_content.as_ref(),
                    outcome.result.is_error,
                ),
                timing,
            )
        }
        Err(err) => {
            let govern_ms = gov_start.elapsed().as_secs_f64() * 1000.0;
            let total_ms = validate_ms + upstream_ms + govern_ms;
            let _ = gateway::log_audit(
                &conn,
                ctx.client_id,
                ctx.session_id,
                Some(tool_id),
                gateway::action_tier_label(allowed),
                tool_args,
                "ERROR",
                upstream_ms,
                None,
                None,
            );
            if timing_logging_enabled() || total_ms >= 500.0 {
                eprintln!(
                    "[omnigate:timing] tool={tool_id} status=ERROR validate_ms={validate_ms:.2} upstream_ms={upstream_ms:.2} govern_ms={govern_ms:.2} total_ms={total_ms:.2}"
                );
            }
            let msg = match err_prefix {
                Some(prefix) => format!("{prefix}{err}"),
                None => err,
            };
            let timing = CallTiming {
                validate_ms,
                upstream_ms,
                govern_ms,
                total_ms,
            };
            (tool_text_result(msg, true), timing)
        }
    }
}

pub async fn dispatch_meta_tool(
    ctx: &McpCallContext<'_>,
    name: &str,
    args: &Map<String, Value>,
) -> Result<Value, String> {
    dispatch_meta_tool_timed(ctx, name, args)
        .await
        .map(|(val, _)| val)
}

async fn dispatch_meta_tool_timed(
    ctx: &McpCallContext<'_>,
    name: &str,
    args: &Map<String, Value>,
) -> Result<(Value, Option<CallTiming>), String> {
    let call_start = Instant::now();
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
            Ok((tool_text_result(text, false), None))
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
                    Ok((tool_text_result(text, false), None))
                }
                Err(err) => Ok((tool_text_result(err, true), None)),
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
            let validate_ms = call_start.elapsed().as_secs_f64() * 1000.0;
            let (tool_id, srv, tname, _tier) = match validated {
                Ok(v) => v,
                Err(err) => return Ok((tool_text_result(err, true), None)),
            };

            let start = Instant::now();
            let exec_res = execute_target(ctx, &srv, &tname, &tool_args).await;
            let upstream_ms = start.elapsed().as_secs_f64() * 1000.0;
            let (resp_val, timing) = finish_governed_execution(
                ctx,
                allowed,
                &tool_id,
                &tool_args,
                exec_res,
                validate_ms,
                upstream_ms,
                None,
            )
            .await;
            Ok((resp_val, Some(timing)))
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
                        return Ok((
                            tool_text_result(format!("[invoke_destructive Error] {err}"), true),
                            None,
                        ));
                    }
                };
                if desc.tier != 2 {
                    return Ok((
                        tool_text_result(
                            format!(
                                "[E_TIER_MISMATCH] Tool '{}' is Tier {}, not Tier 2. Use invoke_read or invoke_write instead.",
                                desc.id, desc.tier
                            ),
                            true,
                        ),
                        None,
                    ));
                }

                if let Some(appr_id) = approval_id {
                    // H2: Validate grant, tier, and server status BEFORE consuming approval so failures never burn a human approval.
                    match gateway::validate_tool_execution(
                        &conn,
                        ToolTier::Destructive,
                        server_id,
                        tool_name,
                        &tool_args,
                        ctx.client_id,
                        ctx.session_id,
                    ) {
                        Err(err) => Err(tool_text_result(err, true)),
                        Ok((tid, srv, tname, _)) => {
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
                                Ok((tid, srv, tname))
                            }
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
            let validate_ms = call_start.elapsed().as_secs_f64() * 1000.0;

            let (tool_id, srv, tname) = match gate_result {
                Ok(v) => v,
                Err(early_resp) => return Ok((early_resp, None)),
            };

            let start = Instant::now();
            let exec_res = execute_target(ctx, &srv, &tname, &tool_args).await;
            let upstream_ms = start.elapsed().as_secs_f64() * 1000.0;
            let (resp_val, timing) = finish_governed_execution(
                ctx,
                ToolTier::Destructive,
                &tool_id,
                &tool_args,
                exec_res,
                validate_ms,
                upstream_ms,
                Some("[invoke_destructive Error] "),
            )
            .await;
            Ok((resp_val, Some(timing)))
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
                return Ok((
                    tool_text_result(
                        "[E_PERMISSION_DENIED] manage_server requires ADMIN permission.".into(),
                        true,
                    ),
                    None,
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
                    let server_id = server_obj.get("id").and_then(Value::as_str).unwrap_or("");
                    let effective_id = if !id_arg.is_empty() { id_arg } else { server_id };
                    ctx.registry
                        .add(ctx.db, (!effective_id.is_empty()).then_some(effective_id), &server_obj)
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
                    return Ok((
                        tool_text_result(
                            format!("[E_INVALID_ACTION] Unknown manage_server action '{action}'."),
                            true,
                        ),
                        None,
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
                    Ok((tool_text_result(text, false), None))
                }
                Err(err) => Ok((
                    tool_text_result(format!("[ServerRuntime Error] {err}"), true),
                    None,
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
            match ctx.governor.read_artifact_for_caller(
                Some(&conn),
                artifact_id,
                offset,
                limit,
                Some(ctx.client_id),
                ctx.is_admin,
            ) {
                Ok(chunk) => {
                    let body = if chunk.is_binary {
                        json!({
                            "content": chunk.content,
                            "totalChars": chunk.total_chars,
                            "remainingChars": chunk.remaining_chars,
                            "isBinary": true,
                            "mimeType": chunk.mime_type,
                            "byteSize": chunk.byte_size,
                            "encoding": chunk.encoding,
                        })
                    } else {
                        json!({
                            "content": chunk.content,
                            "totalChars": chunk.total_chars,
                            "remainingChars": chunk.remaining_chars,
                        })
                    };
                    let text = serde_json::to_string_pretty(&body).unwrap_or_else(|_| "{}".into());
                    let mut blocks = vec![ContentBlock::Text { text }];
                    if let Some(img_block) = chunk.inline_image {
                        blocks.push(img_block);
                    }
                    Ok((build_tool_result(&blocks, None, false), None))
                }
                Err(err) => Ok((tool_text_result(err, true), None)),
            }
        }
        _ => Err(format!("Unknown tool: {name}")),
    }
}

fn json_http_response(status: StatusCode, payload: &Value, session_id: Option<&str>) -> Response {
    json_http_response_with_timing(status, payload, session_id, None)
}

fn json_http_response_with_timing(
    status: StatusCode,
    payload: &Value,
    session_id: Option<&str>,
    server_timing: Option<&str>,
) -> Response {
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
    if let Some(st) = server_timing
        && let Ok(hv) = HeaderValue::from_str(st)
    {
        resp.headers_mut().insert("server-timing", hv);
    }
    resp
}

#[allow(clippy::too_many_arguments)]
async fn dispatch_single_rpc(
    req_val: &Value,
    req_session_id: Option<&str>,
    client: &AuthenticatedClient,
    store: &McpSessionStore,
    db: &Arc<Mutex<Connection>>,
    registry: &UpstreamRegistry,
    builtin: &BuiltinExecutor,
    runtime_cfg: &GatewayRuntimeConfig,
) -> (StatusCode, Option<Value>, Option<String>, Option<CallTiming>) {
    let rpc_method = req_val.get("method").and_then(Value::as_str).unwrap_or("");
    let rpc_id = req_val.get("id").cloned();

    if rpc_id.is_none() {
        if let Some(sid) = req_session_id {
            let _ = store.touch(sid);
        }
        return (StatusCode::ACCEPTED, None, None, None);
    }
    let id = rpc_id.unwrap_or(Value::Null);

    if rpc_method == "initialize" {
        let sess = match store.create(client) {
            Ok(s) => s,
            Err(_) => {
                return (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Some(json!({
                        "error": "E_SESSION_LIMIT",
                        "message": "Too many active MCP sessions."
                    })),
                    None,
                    None,
                );
            }
        };
        let requested_proto = req_val
            .pointer("/params/protocolVersion")
            .and_then(Value::as_str)
            .unwrap_or(MCP_PROTOCOL_VERSION);
        let instructions = runtime_cfg
            .mcp_instructions
            .as_deref()
            .unwrap_or(MCP_INSTRUCTIONS);
        let res = json!({
            "protocolVersion": requested_proto,
            "capabilities": { "tools": {} },
            "serverInfo": {
                "name": "omnigate",
                "version": env!("CARGO_PKG_VERSION")
            },
            "instructions": instructions
        });
        return (
            StatusCode::OK,
            Some(jsonrpc_ok(id, res)),
            Some(sess.id),
            None,
        );
    }

    let session = match req_session_id.and_then(|sid| store.touch(sid)) {
        Some(s) => s,
        None => {
            return (
                StatusCode::BAD_REQUEST,
                Some(jsonrpc_err(
                    id,
                    -32000,
                    "Bad Request: No valid session ID provided. Call initialize first.",
                )),
                None,
                None,
            );
        }
    };

    match rpc_method {
        "ping" => (
            StatusCode::OK,
            Some(jsonrpc_ok(id, json!({}))),
            Some(session.id),
            None,
        ),
        "tools/list" => {
            let tools = list_meta_tools(session.is_admin);
            (
                StatusCode::OK,
                Some(jsonrpc_ok(id, json!({ "tools": tools }))),
                Some(session.id),
                None,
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
            let governor = OutputGovernor::with_policy(
                artifacts_dir,
                runtime_cfg.output_char_limit,
                image_policy_from_cfg(runtime_cfg),
            );
            let ctx = McpCallContext {
                db,
                registry,
                builtin,
                governor: &governor,
                client_id: &session.client_id,
                session_id: Some(&session.id),
                is_admin: session.is_admin,
            };

            match dispatch_meta_tool_timed(&ctx, tool_name, &args).await {
                Ok((result, timing)) => (
                    StatusCode::OK,
                    Some(jsonrpc_ok(id, result)),
                    Some(session.id),
                    timing,
                ),
                Err(msg) => (
                    StatusCode::OK,
                    Some(jsonrpc_err(id, -32602, msg)),
                    Some(session.id),
                    None,
                ),
            }
        }
        other => (
            StatusCode::OK,
            Some(jsonrpc_err(id, -32601, format!("Method not found: {other}"))),
            Some(session.id),
            None,
        ),
    }
}

/// Direct admin playground execution for the Web Dashboard (respects Output Governor & audit log).
#[allow(clippy::too_many_arguments)]
pub async fn execute_tool_playground(
    db: &Arc<Mutex<Connection>>,
    registry: &UpstreamRegistry,
    builtin: &BuiltinExecutor,
    client_id: &str,
    server_id: &str,
    tool_name: &str,
    tool_args: &Map<String, Value>,
    runtime_cfg: &GatewayRuntimeConfig,
) -> Result<Value, String> {
    let tool_id = format!("{server_id}::{tool_name}");
    let val_start = Instant::now();
    let tier = {
        let conn = db.lock().map_err(|_| "Database lock error.".to_string())?;
        let desc = gateway::describe_tool(&conn, &tool_id)?;
        ToolTier::from_i64(desc.tier).unwrap_or(ToolTier::Write)
    };
    let validate_ms = val_start.elapsed().as_secs_f64() * 1000.0;
    let artifacts_dir =
        db::get_artifacts_dir().unwrap_or_else(|_| std::env::temp_dir().join("omnigate-artifacts"));
    let governor = OutputGovernor::with_policy(
        artifacts_dir,
        runtime_cfg.output_char_limit,
        image_policy_from_cfg(runtime_cfg),
    );
    let ctx = McpCallContext {
        db,
        registry,
        builtin,
        governor: &governor,
        client_id,
        session_id: Some("dashboard-playground"),
        is_admin: true,
    };
    let start = Instant::now();
    let exec_res = execute_target(&ctx, server_id, tool_name, tool_args).await;
    let latency_ms = start.elapsed().as_secs_f64() * 1000.0;
    let (result_val, _timing) = finish_governed_execution(
        &ctx,
        tier,
        &tool_id,
        tool_args,
        exec_res,
        validate_ms,
        latency_ms,
        None,
    )
    .await;

    let mut text_parts: Vec<&str> = Vec::new();
    let mut images: Vec<Value> = Vec::new();
    if let Some(items) = result_val.get("content").and_then(Value::as_array) {
        for item in items {
            match item.get("type").and_then(Value::as_str) {
                Some("text") => {
                    if let Some(t) = item.get("text").and_then(Value::as_str) {
                        text_parts.push(t);
                    }
                }
                Some("image") => {
                    if let (Some(mime), Some(data)) = (
                        item.get("mimeType").and_then(Value::as_str),
                        item.get("data").and_then(Value::as_str),
                    ) {
                        images.push(json!({ "mimeType": mime, "data": data }));
                    }
                }
                _ => {}
            }
        }
    }
    let combined_text = text_parts.join("\n");
    Ok(json!({
        "tool_id": tool_id,
        "tier": tier as u8,
        "latency_ms": latency_ms,
        "is_error": result_val.get("isError").and_then(Value::as_bool).unwrap_or(false),
        "output": combined_text,
        "content": result_val.get("content").cloned().unwrap_or_else(|| json!([])),
        "images": images,
        "structured_content": result_val.get("structuredContent").cloned(),
    }))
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
    runtime_cfg: &GatewayRuntimeConfig,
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

    // JSON-RPC 2.0 batch support: execute every call in the batch in parallel.
    if let Value::Array(items) = req_val {
        if items.is_empty() {
            return json_http_response(
                StatusCode::BAD_REQUEST,
                &jsonrpc_err(Value::Null, -32600, "Invalid Request: empty batch."),
                None,
            );
        }
        let sem = Arc::new(Semaphore::new(runtime_cfg.mcp_max_parallel_calls.clamp(1, 256)));
        let mut set = JoinSet::new();
        for (idx, item) in items.into_iter().enumerate() {
            let sid_owned = req_session_id.map(ToString::to_string);
            let client_c = client.clone();
            let store_c = store.clone();
            let db_c = db.clone();
            let reg_c = registry.clone();
            let builtin_c = builtin.clone();
            let cfg_c = runtime_cfg.clone();
            let sem_c = sem.clone();
            set.spawn(async move {
                let _permit = sem_c.acquire_owned().await.ok();
                let (_status, resp_opt, out_sid, _timing) = dispatch_single_rpc(
                    &item,
                    sid_owned.as_deref(),
                    &client_c,
                    &store_c,
                    &db_c,
                    &reg_c,
                    &builtin_c,
                    &cfg_c,
                )
                .await;
                (idx, resp_opt, out_sid)
            });
        }

        let mut indexed: Vec<(usize, Value)> = Vec::new();
        let mut resp_sid: Option<String> = req_session_id.map(ToString::to_string);
        while let Some(res) = set.join_next().await {
            if let Ok((idx, resp_opt, out_sid)) = res {
                if resp_sid.is_none() && out_sid.is_some() {
                    resp_sid = out_sid;
                }
                if let Some(val) = resp_opt {
                    indexed.push((idx, val));
                }
            }
        }
        if indexed.is_empty() {
            return Response::builder()
                .status(StatusCode::ACCEPTED)
                .body(Body::empty())
                .unwrap_or_else(|_| Response::new(Body::empty()));
        }
        indexed.sort_by_key(|(idx, _)| *idx);
        let ordered: Vec<Value> = indexed.into_iter().map(|(_, v)| v).collect();
        return json_http_response(StatusCode::OK, &Value::Array(ordered), resp_sid.as_deref());
    }

    let (status, payload_opt, out_sid, timing_opt) = dispatch_single_rpc(
        &req_val,
        req_session_id,
        client,
        store,
        db,
        registry,
        builtin,
        runtime_cfg,
    )
    .await;
    let timing_hdr = timing_opt.map(|t| t.to_server_timing_header());
    match payload_opt {
        Some(payload) => json_http_response_with_timing(
            status,
            &payload,
            out_sid.as_deref(),
            timing_hdr.as_deref(),
        ),
        None => Response::builder()
            .status(status)
            .body(Body::empty())
            .unwrap_or_else(|_| Response::new(Body::empty())),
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

    #[test]
    fn session_store_enforces_per_client_cap_and_lru_eviction() {
        let store = McpSessionStore::with_limits(5, 60_000, 3);
        let gemini = AuthenticatedClient {
            id: "oauth:gemini".into(),
            client_name: "Google".into(),
            permissions: vec![Permission::Admin, Permission::Agent],
        };
        let muse = AuthenticatedClient {
            id: "oauth:muse".into(),
            client_name: "Muse".into(),
            permissions: vec![Permission::Agent],
        };

        let g_sess = store.create(&gemini).unwrap();
        // Muse opens 20 sessions without closing any: per-client cap (3) keeps Muse bounded and never evicts Gemini.
        for _ in 0..20 {
            store.create(&muse).unwrap();
        }
        assert_eq!(store.active_count(), 4);
        assert!(store.touch(&g_sess.id).is_some());

        // Creating more clients past max_sessions=5 LRU-evicts oldest without returning E_SESSION_LIMIT.
        for i in 0..5 {
            let other = AuthenticatedClient {
                id: format!("oauth:other-{i}"),
                client_name: format!("Other {i}"),
                permissions: vec![Permission::Agent],
            };
            store.create(&other).unwrap();
        }
        assert_eq!(store.active_count(), 5);
    }

    #[tokio::test]
    async fn handles_parallel_jsonrpc_batch_requests() {
        let db = setup_db();
        let tmp = std::env::temp_dir().join(format!("omnigate-batch-test-{}", Uuid::new_v4()));
        let reg = UpstreamRegistry::new(tmp.join("servers.yaml"), tmp.join("history"));
        let builtin = BuiltinExecutor::new();
        let store = McpSessionStore::with_limits(50, 60_000, 10);
        let cfg = GatewayRuntimeConfig::from_env(None);
        let client = AuthenticatedClient {
            id: "admin-1".into(),
            client_name: "Admin".into(),
            permissions: vec![Permission::Admin, Permission::Agent],
        };
        let sess = store.create(&client).unwrap();

        let mut headers = HeaderMap::new();
        headers.insert("mcp-session-id", HeaderValue::from_str(&sess.id).unwrap());

        let batch = json!([
            {"jsonrpc": "2.0", "id": 1, "method": "ping"},
            {"jsonrpc": "2.0", "id": 2, "method": "tools/list"},
            {"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {
                "name": "invoke_read",
                "arguments": {"server_id": "server-ops", "tool_name": "system_info", "arguments": {}}
            }}
        ]);
        let body = serde_json::to_vec(&batch).unwrap();
        let resp = handle_mcp_http(
            &Method::POST,
            &headers,
            &body,
            &client,
            &store,
            &db,
            &reg,
            &builtin,
            &cfg,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let resp_bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let arr: Vec<Value> = serde_json::from_slice(&resp_bytes).unwrap();
        assert_eq!(arr.len(), 3);
        assert_eq!(arr[0]["id"], 1);
        assert_eq!(arr[1]["id"], 2);
        assert_eq!(arr[2]["id"], 3);
        assert!(arr[2]["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("hostname"));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn builtin_file_read_image_returns_validated_image_block_and_clean_audit() {
        let db = setup_db();
        let tmp = std::env::temp_dir().join(format!("omnigate-fimg-test-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();
        let img_path = tmp.join("sample.png");
        let png_bytes = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 1, 2, 3, 4, 5];
        std::fs::write(&img_path, &png_bytes).unwrap();
        let expected_b64 = crate::governor::encode_base64(&png_bytes);

        register_tool(
            &db.lock().unwrap(),
            "server-ops",
            &ToolDefinition {
                name: "file_read_image".into(),
                description: Some("Read image file.".into()),
                input_schema: Some(json!({"type": "object"})),
                annotations: Some(json!({"readOnlyHint": true})),
            },
            &RegisterToolOptions {
                tier: ToolTier::Read,
                auto_approve: true,
                ..Default::default()
            },
        )
        .unwrap();

        let gov = OutputGovernor::new(tmp.join("artifacts"));
        let reg = UpstreamRegistry::new(tmp.join("servers.yaml"), tmp.join("history"));
        let builtin = BuiltinExecutor::new();
        let ctx = McpCallContext {
            db: &db,
            registry: &reg,
            builtin: &builtin,
            governor: &gov,
            client_id: "admin-1",
            session_id: Some("sess-img"),
            is_admin: true,
        };

        let args: Map<String, Value> = serde_json::from_value(json!({
            "server_id": "server-ops",
            "tool_name": "file_read_image",
            "arguments": { "path": img_path.to_string_lossy() }
        }))
        .unwrap();
        let res = dispatch_meta_tool(&ctx, "invoke_read", &args).await.unwrap();
        assert!(res.get("isError").is_none());
        let blocks = res["content"].as_array().unwrap();
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0]["type"], "text");
        assert!(!blocks[0]["text"].as_str().unwrap().contains(&expected_b64));
        assert_eq!(blocks[1]["type"], "image");
        assert_eq!(blocks[1]["mimeType"], "image/png");
        assert_eq!(blocks[1]["data"], expected_b64);

        // Verify audit contains metadata but zero base64
        let meta_json: String = db
            .lock()
            .unwrap()
            .query_row(
                "SELECT COALESCE(output_meta_json, '') FROM audit_logs WHERE tool_id = 'server-ops::file_read_image' ORDER BY created_at DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(meta_json.contains("image/png"));
        assert!(!meta_json.contains(&expected_b64));

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
