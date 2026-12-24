//! Wave 4 port of `src/upstream/connector.ts` and `src/core/serverRuntime.ts`.
//! Supports both `stdio` (child process JSON-RPC 2.0) and `streamable-http`
//! (POST JSON-RPC 2.0 with JSON / SSE response parsing and `mcp-session-id`).

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{Mutex, RwLock, Semaphore, oneshot};
use tokio::task::JoinSet;
use url::Url;
use uuid::Uuid;

use crate::config::{
    self, ServerImageMode, ServerYamlEntry, UpstreamServerConfig,
    UpstreamTransportConfig, entry_auth, entry_to_config, expand_entry_env, load_expansion_env, read_servers_doc,
    restore_servers_yaml_snapshot, snapshot_servers_yaml, write_servers_doc,
};
use crate::gateway::{self, RegisterToolOptions};
use crate::security::{ToolDefinition, ToolTier, sanitize_error_string};
use crate::upstream_oauth::flow::OAuthManager;
use crate::uptime::{EventHub, ProbeSample};

const MCP_CLIENT_PROTOCOL_VERSION: &str = "2025-03-26";
const MAX_LIST_TOOLS_PAGES: usize = 200;
const STDERR_RING_CAPACITY: usize = 10;

fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct ConnectorHealth {
    pub last_error: Option<String>,
    pub last_error_at: Option<i64>,
    pub last_latency_ms: Option<u64>,
    pub consecutive_failures: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SyncState {
    Idle,
    Running,
    Done,
    Failed,
}

#[derive(Debug, Clone, Serialize)]
pub struct SyncResult {
    pub id: String,
    pub status: String,
    pub error: Option<String>,
    pub duration_ms: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct SyncJob {
    pub job_id: String,
    pub state: SyncState,
    pub total: usize,
    pub completed: usize,
    pub ok: usize,
    pub failed: usize,
    pub current: Vec<String>,
    pub started_at: i64,
    pub finished_at: Option<i64>,
    pub results: Vec<SyncResult>,
}

impl Default for SyncJob {
    fn default() -> Self {
        Self {
            job_id: String::new(),
            state: SyncState::Idle,
            total: 0,
            completed: 0,
            ok: 0,
            failed: 0,
            current: Vec::new(),
            started_at: 0,
            finished_at: None,
            results: Vec::new(),
        }
    }
}

struct SyncDropGuard {
    state: Arc<StdMutex<SyncJob>>,
    finished: bool,
}

impl Drop for SyncDropGuard {
    fn drop(&mut self) {
        if !self.finished
            && let Ok(mut job) = self.state.lock()
            && job.state == SyncState::Running
        {
            job.state = SyncState::Failed;
            job.current.clear();
            job.finished_at = Some(now_epoch_ms());
        }
    }
}

#[derive(Debug, Clone)]
pub struct UpstreamToolInfo {
    pub name: String,
    pub description: Option<String>,
    pub input_schema: Option<Value>,
    pub annotations: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum ContentBlock {
    #[serde(rename = "text")]
    Text { text: String },
    #[serde(rename = "image")]
    Image {
        data: String,
        #[serde(rename = "mimeType")]
        mime_type: String,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct UpstreamCallResult {
    pub content: Vec<ContentBlock>,
    pub structured_content: Option<Value>,
    pub is_error: bool,
}

impl UpstreamCallResult {
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            content: vec![ContentBlock::Text { text: text.into() }],
            structured_content: None,
            is_error: false,
        }
    }

    pub fn combined_text(&self) -> String {
        let mut parts = Vec::new();
        for block in &self.content {
            if let ContentBlock::Text { text } = block {
                parts.push(text.as_str());
            }
        }
        parts.join("\n")
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct UpstreamCallOutcome {
    pub result: UpstreamCallResult,
    pub image_mode: ServerImageMode,
}

#[derive(Debug, Clone, Serialize)]
pub struct ServerListItem {
    pub id: String,
    pub display_name: String,
    pub transport: Option<String>,
    pub url: Option<String>,
    pub status: String,
    pub connected: bool,
    pub managed: bool,
}

pub fn derive_tier(info: &UpstreamToolInfo, fallback: ToolTier) -> ToolTier {
    if let Some(Value::Object(ann)) = &info.annotations {
        if ann.get("destructiveHint").and_then(Value::as_bool) == Some(true) {
            return ToolTier::Destructive;
        }
        if ann.get("readOnlyHint").and_then(Value::as_bool) == Some(true) {
            return ToolTier::Read;
        }
    }
    fallback
}

/// Parses a Streamable HTTP response body that is either plain JSON or `text/event-stream`.
pub fn parse_jsonrpc_http_body(content_type: &str, body: &str) -> Result<Value, String> {
    let ct = content_type.to_ascii_lowercase();
    if ct.contains("text/event-stream")
        || body.trim_start().starts_with("event:")
        || body.trim_start().starts_with("data:")
    {
        let mut last_json: Option<Value> = None;
        for line in body.lines() {
            let trimmed = line.trim();
            if let Some(data) = trimmed.strip_prefix("data:") {
                let payload = data.trim();
                if payload.is_empty() || payload == "[DONE]" {
                    continue;
                }
                if let Ok(val) = serde_json::from_str::<Value>(payload)
                    && (val.get("result").is_some() || val.get("error").is_some())
                {
                    last_json = Some(val);
                }
            }
        }
        return last_json.ok_or_else(|| "SSE stream contained no JSON-RPC response".to_string());
    }
    serde_json::from_str::<Value>(body).map_err(|e| format!("invalid JSON-RPC response: {e}"))
}

pub fn format_call_tool_result(result: &Value) -> UpstreamCallResult {
    let is_error = result
        .get("isError")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut content = Vec::new();
    if let Some(Value::Array(items)) = result.get("content") {
        for item in items {
            let kind = item
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            match kind {
                "text" => {
                    let text = item
                        .get("text")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    content.push(ContentBlock::Text { text });
                }
                "image" => {
                    let data = item
                        .get("data")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let mime_type = item
                        .get("mimeType")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    content.push(ContentBlock::Image { data, mime_type });
                }
                other => {
                    content.push(ContentBlock::Text {
                        text: format!("[{other}]"),
                    });
                }
            }
        }
    }
    let structured_content = result.get("structuredContent").cloned();
    UpstreamCallResult {
        content,
        structured_content,
        is_error,
    }
}

type PendingRpcMap = Arc<StdMutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>>;
type StderrRing = Arc<StdMutex<VecDeque<String>>>;

struct StdioTransport {
    child: Mutex<Child>,
    stdin: Mutex<ChildStdin>,
    pending: PendingRpcMap,
    stderr_ring: StderrRing,
    reader_abort: tokio::task::AbortHandle,
    stderr_abort: Option<tokio::task::AbortHandle>,
    next_id: AtomicU64,
}

impl StdioTransport {
    async fn spawn(
        command: &str,
        args: &[String],
        env: &BTreeMap<String, String>,
        cwd: Option<&str>,
    ) -> Result<Self, String> {
        let mut cmd = Command::new(command);
        cmd.args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if let Some(dir) = cwd {
            cmd.current_dir(dir);
        }
        for (k, v) in env {
            cmd.env(k, v);
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("spawn stdio '{command}' failed: {e}"))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "stdio child missing stdin".to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "stdio child missing stdout".to_string())?;
        let stderr = child.stderr.take();

        let stderr_ring: StderrRing = Arc::new(StdMutex::new(VecDeque::with_capacity(
            STDERR_RING_CAPACITY,
        )));
        let stderr_abort = stderr.map(|se| {
            let ring_c = stderr_ring.clone();
            tokio::spawn(async move {
                let mut reader = BufReader::new(se);
                let mut line = String::new();
                while let Ok(n) = reader.read_line(&mut line).await {
                    if n == 0 {
                        break;
                    }
                    let trimmed = line.trim();
                    if !trimmed.is_empty()
                        && let Ok(mut q) = ring_c.lock()
                    {
                        if q.len() >= STDERR_RING_CAPACITY {
                            q.pop_front();
                        }
                        let clipped: String = trimmed.chars().take(300).collect();
                        q.push_back(clipped);
                    }
                    line.clear();
                }
            })
            .abort_handle()
        });

        let pending: PendingRpcMap = Arc::new(StdMutex::new(HashMap::new()));
        let reader_pending = pending.clone();
        let reader_stderr = stderr_ring.clone();
        let reader_handle = tokio::spawn(async move {
            let mut reader = BufReader::new(stdout);
            let mut buf = String::new();
            let exit_err = loop {
                buf.clear();
                match reader.read_line(&mut buf).await {
                    Ok(0) => {
                        let tail = reader_stderr
                            .lock()
                            .ok()
                            .filter(|q| !q.is_empty())
                            .map(|q| {
                                let lines: Vec<&str> =
                                    q.iter().rev().take(3).rev().map(String::as_str).collect();
                                format!(" (stderr: {})", lines.join(" | "))
                            })
                            .unwrap_or_default();
                        break format!("stdio upstream closed stdout unexpectedly{tail}");
                    }
                    Ok(_) => {
                        let trimmed = buf.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
                            continue;
                        };
                        let Some(id) = val.get("id").and_then(Value::as_u64) else {
                            continue;
                        };
                        let tx_opt = reader_pending.lock().ok().and_then(|mut m| m.remove(&id));
                        if let Some(tx) = tx_opt {
                            if let Some(err) = val.get("error") {
                                let msg = err
                                    .get("message")
                                    .and_then(Value::as_str)
                                    .unwrap_or("JSON-RPC error");
                                let _ = tx.send(Err(format!("UPSTREAM_RPC_ERROR: {msg}")));
                            } else {
                                let _ = tx.send(Ok(val.get("result").cloned().unwrap_or(Value::Null)));
                            }
                        }
                    }
                    Err(e) => break format!("stdio read failed: {e}"),
                }
            };
            if let Ok(mut map) = reader_pending.lock() {
                for (_, tx) in map.drain() {
                    let _ = tx.send(Err(exit_err.clone()));
                }
            }
        });

        Ok(Self {
            child: Mutex::new(child),
            stdin: Mutex::new(stdin),
            pending,
            stderr_ring,
            reader_abort: reader_handle.abort_handle(),
            stderr_abort,
            next_id: AtomicU64::new(1),
        })
    }

    fn stderr_tail(&self) -> Option<String> {
        let q = self.stderr_ring.lock().ok()?;
        if q.is_empty() {
            return None;
        }
        let lines: Vec<&str> = q.iter().rev().take(3).rev().map(String::as_str).collect();
        Some(lines.join(" | "))
    }

    async fn is_alive(&self) -> bool {
        let mut child = self.child.lock().await;
        matches!(child.try_wait(), Ok(None))
    }

    async fn send_notification(&self, method: &str, params: Value) -> Result<(), String> {
        let msg = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params
        });
        let mut line = serde_json::to_string(&msg).map_err(|e| e.to_string())?;
        line.push('\n');
        let mut stdin = self.stdin.lock().await;
        stdin
            .write_all(line.as_bytes())
            .await
            .map_err(|e| format!("stdio write failed: {e}"))?;
        stdin
            .flush()
            .await
            .map_err(|e| format!("stdio flush failed: {e}"))
    }

    async fn request(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let msg = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params
        });
        let mut line = serde_json::to_string(&msg).map_err(|e| e.to_string())?;
        line.push('\n');

        let (tx, rx) = oneshot::channel();
        {
            let mut map = self
                .pending
                .lock()
                .map_err(|_| "stdio pending map lock poisoned".to_string())?;
            map.insert(id, tx);
        }

        let write_res = {
            let mut stdin = self.stdin.lock().await;
            match stdin.write_all(line.as_bytes()).await {
                Ok(()) => stdin.flush().await,
                Err(e) => Err(e),
            }
        };
        if let Err(e) = write_res {
            if let Ok(mut map) = self.pending.lock() {
                map.remove(&id);
            }
            return Err(format!("stdio write failed: {e}"));
        }

        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => Err("stdio upstream closed stdout unexpectedly".to_string()),
            Err(_) => {
                if let Ok(mut map) = self.pending.lock() {
                    map.remove(&id);
                }
                Err(format!(
                    "stdio request '{method}' timed out after {}ms",
                    timeout.as_millis()
                ))
            }
        }
    }

    async fn close(&self) {
        self.reader_abort.abort();
        if let Some(ref sa) = self.stderr_abort {
            sa.abort();
        }
        if let Ok(mut map) = self.pending.lock() {
            for (_, tx) in map.drain() {
                let _ = tx.send(Err("stdio upstream disconnected".to_string()));
            }
        }
        let mut child = self.child.lock().await;
        let _ = child.kill().await;
        let _ = child.wait().await;
    }
}

struct HttpTransport {
    url: String,
    headers: BTreeMap<String, String>,
    client: reqwest::Client,
    session_id: RwLock<Option<String>>,
    next_id: AtomicU64,
    /// (manager, server_id) when auth: oauth; Bearer is fetched per request.
    oauth: Option<(OAuthManager, String)>,
}

impl HttpTransport {
    fn new(
        url: String,
        headers: BTreeMap<String, String>,
        timeout: Duration,
    ) -> Result<Self, String> {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .pool_max_idle_per_host(0)
            .timeout(timeout)
            .build()
            .map_err(|e| format!("build http client failed: {e}"))?;
        Ok(Self {
            url,
            headers,
            client,
            session_id: RwLock::new(None),
            next_id: AtomicU64::new(1),
            oauth: None,
        })
    }

    fn new_with_oauth(
        url: String,
        headers: BTreeMap<String, String>,
        timeout: Duration,
        manager: OAuthManager,
        server_id: String,
    ) -> Result<Self, String> {
        let mut t = Self::new(url, headers, timeout)?;
        t.oauth = Some((manager, server_id));
        Ok(t)
    }

    async fn send_once(
        &self,
        body: &[u8],
        timeout: Duration,
        bearer: Option<&str>,
    ) -> Result<(u16, String, String), String> {
        let current_sid = self.session_id.read().await.clone();
        let mut req = self
            .client
            .post(&self.url)
            .timeout(timeout)
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .body(body.to_vec());
        for (k, v) in &self.headers {
            req = req.header(k.as_str(), v.as_str());
        }
        if let Some(token) = bearer {
            req = req.header("authorization", format!("Bearer {token}"));
        }
        if let Some(ref sid) = current_sid {
            req = req.header("mcp-session-id", sid.as_str());
        }
        let resp = req.send().await.map_err(|e| {
            if self.oauth.is_some() {
                format!("http upstream '{}' request failed (oauth)", self.url)
            } else {
                format!("http upstream '{}' request failed: {e}", self.url)
            }
        })?;
        let status = resp.status().as_u16();
        if let Some(sid) = resp
            .headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
            .filter(|s| !s.is_empty())
        {
            *self.session_id.write().await = Some(sid.to_string());
        }
        let ct = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        let text = resp
            .text()
            .await
            .map_err(|_| "read http upstream body failed".to_string())?;
        Ok((status, ct, text))
    }

    async fn send_raw(
        &self,
        payload: &Value,
        timeout: Duration,
    ) -> Result<(u16, String, String), String> {
        let body = serde_json::to_vec(payload).map_err(|e| e.to_string())?;
        let Some((manager, server_id)) = &self.oauth else {
            return self.send_once(&body, timeout, None).await;
        };
        let token = manager.bearer(server_id).await?;
        let (status, ct, text) = self.send_once(&body, timeout, Some(&token)).await?;
        if status != 401 {
            return Ok((status, ct, text));
        }
        // One refresh + one retry, then DEGRADED/perlu reconnect (no loop).
        let fresh = manager.refresh_after_401(server_id, &token).await?;
        *self.session_id.write().await = None;
        let (status, ct, text) = self.send_once(&body, timeout, Some(&fresh)).await?;
        if status == 401 {
            return Err(format!(
                "E_UPSTREAM_OAUTH: upstream '{}' tetap 401 sesudah refresh, perlu reconnect (DEGRADED)",
                self.url
            ));
        }
        Ok((status, ct, text))
    }

    async fn send_notification(&self, method: &str, params: Value, timeout: Duration) {
        let msg = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params
        });
        let _ = self.send_raw(&msg, timeout).await;
    }

    async fn request(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let msg = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params
        });
        let (status, ct, text) = self.send_raw(&msg, timeout).await?;
        if !(200..300).contains(&status) {
            if self.oauth.is_some() {
                // Upstream may echo the bearer token; never include its body.
                return Err(format!(
                    "http upstream '{}' returned HTTP {status} (oauth, body disanitasi)",
                    self.url
                ));
            }
            return Err(format!(
                "http upstream '{}' returned HTTP {status}: {}",
                self.url,
                sanitize_error_string(&text.chars().take(400).collect::<String>(), 400)
            ));
        }
        let val = parse_jsonrpc_http_body(&ct, &text)?;
        if let Some(err) = val.get("error") {
            let msg = err
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("JSON-RPC error");
            return Err(format!("UPSTREAM_RPC_ERROR: {msg}"));
        }
        Ok(val.get("result").cloned().unwrap_or(Value::Null))
    }

    async fn close(&self) {
        let sid_opt = self.session_id.write().await.take();
        if let Some(sid) = sid_opt {
            let mut req = self
                .client
                .delete(&self.url)
                .header("mcp-session-id", sid.as_str());
            for (k, v) in &self.headers {
                req = req.header(k.as_str(), v.as_str());
            }
            if let Some((manager, server_id)) = &self.oauth
                && let Ok(token) = manager.bearer(server_id).await
            {
                req = req.header("authorization", format!("Bearer {}", &*token));
            }
            let _ = req.send().await;
        }
    }
}

enum ActiveTransport {
    Stdio(StdioTransport),
    Http(HttpTransport),
}

impl ActiveTransport {
    async fn request(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        match self {
            Self::Stdio(t) => t.request(method, params, timeout).await,
            Self::Http(t) => t.request(method, params, timeout).await,
        }
    }

    async fn notify(&self, method: &str, params: Value, timeout: Duration) {
        match self {
            Self::Stdio(t) => {
                let _ = t.send_notification(method, params).await;
            }
            Self::Http(t) => t.send_notification(method, params, timeout).await,
        }
    }

    async fn close(&self) {
        match self {
            Self::Stdio(t) => t.close().await,
            Self::Http(t) => t.close().await,
        }
    }

    fn stderr_tail(&self) -> Option<String> {
        match self {
            Self::Stdio(t) => t.stderr_tail(),
            Self::Http(_) => None,
        }
    }

    async fn is_alive_fallback(&self) -> bool {
        match self {
            Self::Stdio(t) => t.is_alive().await,
            Self::Http(_) => true,
        }
    }
}

pub struct UpstreamConnector {
    pub config: UpstreamServerConfig,
    transport: RwLock<Option<Arc<ActiveTransport>>>,
    connect_lock: Mutex<()>,
    health: StdMutex<ConnectorHealth>,
    oauth_manager: StdMutex<Option<OAuthManager>>,
}

impl UpstreamConnector {
    pub fn new(config: UpstreamServerConfig) -> Self {
        Self {
            config,
            transport: RwLock::new(None),
            connect_lock: Mutex::new(()),
            health: StdMutex::new(ConnectorHealth::default()),
            oauth_manager: StdMutex::new(None),
        }
    }

    pub fn set_oauth_manager(&self, manager: OAuthManager) {
        if let Ok(mut m) = self.oauth_manager.lock() {
            *m = Some(manager);
        }
    }

    pub fn mark_degraded(&self, db: &Arc<StdMutex<Connection>>, msg: &str) {
        self.upsert_server_row(db, "DEGRADED");
        self.record_error(msg, None);
    }

    pub async fn is_connected(&self) -> bool {
        self.transport.read().await.is_some()
    }

    pub fn health(&self) -> ConnectorHealth {
        self.health
            .lock()
            .map(|h| h.clone())
            .unwrap_or_default()
    }

    pub fn record_success(&self, latency_ms: u64) {
        if let Ok(mut h) = self.health.lock() {
            h.last_error = None;
            h.last_error_at = None;
            h.last_latency_ms = Some(latency_ms);
            h.consecutive_failures = 0;
        }
    }

    pub fn record_error(&self, raw_error: &str, latency_ms: Option<u64>) {
        let sanitized = sanitize_error_string(raw_error, 500);
        if let Ok(mut h) = self.health.lock() {
            h.last_error = Some(sanitized);
            h.last_error_at = Some(now_epoch_ms());
            if latency_ms.is_some() {
                h.last_latency_ms = latency_ms;
            }
            h.consecutive_failures = h.consecutive_failures.saturating_add(1);
        }
    }

    fn upsert_server_row(&self, db: &Arc<StdMutex<Connection>>, status: &str) {
        let Ok(conn) = db.lock() else {
            return;
        };
        let (command, args_json, url) = match &self.config.transport {
            UpstreamTransportConfig::Stdio { command, args, .. } => (
                Some(command.as_str()),
                Some(serde_json::to_string(args).unwrap_or_else(|_| "[]".into())),
                None,
            ),
            UpstreamTransportConfig::StreamableHttp { url, .. } => (None, None, Some(url.as_str())),
        };
        let _ = conn.execute(
            "INSERT INTO servers (id, display_name, transport, command, args, url, status)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(id) DO UPDATE SET
               display_name = excluded.display_name,
               transport = excluded.transport,
               command = excluded.command,
               args = excluded.args,
               url = excluded.url,
               status = excluded.status,
               updated_at = CURRENT_TIMESTAMP",
            params![
                self.config.id,
                self.config.display_name,
                self.config.transport_name(),
                command,
                args_json,
                url,
                status,
            ],
        );
    }

    pub async fn connect(&self, db: &Arc<StdMutex<Connection>>) -> Result<usize, String> {
        self.connect_with_timeout(db, None).await
    }

    pub async fn connect_with_timeout(
        &self,
        db: &Arc<StdMutex<Connection>>,
        timeout_override: Option<Duration>,
    ) -> Result<usize, String> {
        if self.transport.read().await.is_some() {
            return Ok(0);
        }
        let _guard = self.connect_lock.lock().await;
        if self.transport.read().await.is_some() {
            return Ok(0);
        }

        let started = Instant::now();
        let timeout = timeout_override
            .unwrap_or_else(|| Duration::from_millis(self.config.effective_timeout_ms()))
            .min(Duration::from_secs(10));
        let active_res = match &self.config.transport {
            UpstreamTransportConfig::Stdio {
                command,
                args,
                env,
                cwd,
            } => StdioTransport::spawn(command, args, env, cwd.as_deref())
                .await
                .map(ActiveTransport::Stdio),
            UpstreamTransportConfig::StreamableHttp { url, headers } => {
                if self.config.auth.is_oauth() {
                    match self.oauth_manager.lock().ok().and_then(|m| m.clone()) {
                        Some(manager) => HttpTransport::new_with_oauth(
                            url.clone(),
                            headers.clone(),
                            timeout,
                            manager,
                            self.config.id.clone(),
                        )
                        .map(ActiveTransport::Http),
                        None => Err(
                            "E_UPSTREAM_OAUTH: oauth manager belum terpasang (DEGRADED)".into(),
                        ),
                    }
                } else {
                    HttpTransport::new(url.clone(), headers.clone(), timeout)
                        .map(ActiveTransport::Http)
                }
            }
        };
        let active = match active_res {
            Ok(a) => Arc::new(a),
            Err(err) => {
                self.upsert_server_row(db, "DEGRADED");
                self.record_error(&err, Some(started.elapsed().as_millis() as u64));
                return Err(err);
            }
        };

        let init_params = json!({
            "protocolVersion": MCP_CLIENT_PROTOCOL_VERSION,
            "capabilities": {},
            "clientInfo": {
                "name": "omnigate-upstream",
                "version": env!("CARGO_PKG_VERSION")
            }
        });
        if let Err(mut err) = active.request("initialize", init_params, timeout).await {
            if !err.contains("stderr:")
                && let Some(tail) = active.stderr_tail()
            {
                err.push_str(&format!(" (stderr: {tail})"));
            }
            active.close().await;
            self.upsert_server_row(db, "DEGRADED");
            self.record_error(&err, Some(started.elapsed().as_millis() as u64));
            return Err(err);
        }
        active
            .notify("notifications/initialized", json!({}), timeout)
            .await;

        self.upsert_server_row(db, "ACTIVE");
        let tools_res = Self::fetch_all_tools(&active, &self.config.id, timeout).await;
        match tools_res {
            Ok(tools) => {
                *self.transport.write().await = Some(active);
                let count = self.register_fetched_tools(db, &tools);
                self.record_success(started.elapsed().as_millis() as u64);
                Ok(count)
            }
            Err(mut err) => {
                if !err.contains("stderr:")
                    && let Some(tail) = active.stderr_tail()
                {
                    err.push_str(&format!(" (stderr: {tail})"));
                }
                active.close().await;
                self.upsert_server_row(db, "DEGRADED");
                self.record_error(&err, Some(started.elapsed().as_millis() as u64));
                Err(err)
            }
        }
    }

    async fn fetch_all_tools(
        active: &ActiveTransport,
        server_id: &str,
        timeout: Duration,
    ) -> Result<Vec<UpstreamToolInfo>, String> {
        let mut all = Vec::new();
        let mut seen_cursors = HashSet::new();
        let mut cursor: Option<String> = None;
        let mut pages = 0usize;

        loop {
            pages += 1;
            if pages > MAX_LIST_TOOLS_PAGES {
                return Err(format!(
                    "E_UPSTREAM_CURSOR_LOOP: '{server_id}' melebihi {MAX_LIST_TOOLS_PAGES} halaman listTools."
                ));
            }
            let params = match &cursor {
                Some(c) => json!({ "cursor": c }),
                None => json!({}),
            };
            let page = active.request("tools/list", params, timeout).await?;
            if let Some(Value::Array(items)) = page.get("tools") {
                for item in items {
                    let Some(name) = item.get("name").and_then(Value::as_str) else {
                        continue;
                    };
                    if name.is_empty() {
                        continue;
                    }
                    all.push(UpstreamToolInfo {
                        name: name.to_string(),
                        description: item
                            .get("description")
                            .and_then(Value::as_str)
                            .map(ToString::to_string),
                        input_schema: item.get("inputSchema").cloned(),
                        annotations: item.get("annotations").cloned(),
                    });
                }
            }
            let next = page
                .get("nextCursor")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            match next {
                Some(n) => {
                    if !seen_cursors.insert(n.clone()) {
                        return Err(format!(
                            "E_UPSTREAM_CURSOR_LOOP: '{server_id}' mengembalikan cursor berulang."
                        ));
                    }
                    cursor = Some(n);
                }
                None => break,
            }
        }
        Ok(all)
    }

    fn register_fetched_tools(
        &self,
        db: &Arc<StdMutex<Connection>>,
        tools: &[UpstreamToolInfo],
    ) -> usize {
        let Ok(conn) = db.lock() else {
            return 0;
        };
        let mut seen = HashSet::new();
        let mut registered = 0usize;
        for info in tools {
            seen.insert(info.name.as_str());
            let tier = derive_tier(info, self.config.default_tier);
            let def = ToolDefinition {
                name: info.name.clone(),
                description: info.description.clone(),
                input_schema: info.input_schema.clone(),
                annotations: info.annotations.clone(),
            };
            if gateway::register_tool(
                &conn,
                &self.config.id,
                &def,
                &RegisterToolOptions {
                    tier,
                    is_pinned: false,
                    auto_approve: self.config.auto_approve,
                    revive_disabled: true,
                },
            )
            .is_ok()
            {
                registered += 1;
            }
        }

        // Disable stale tools removed by upstream
        let existing: Vec<String> = conn
            .prepare("SELECT name FROM tools WHERE server_id = ?1")
            .and_then(|mut s| {
                let rows = s.query_map(params![self.config.id], |r| r.get::<_, String>(0))?;
                Ok(rows.flatten().collect())
            })
            .unwrap_or_default();
        for old_name in existing {
            if !seen.contains(old_name.as_str()) {
                let _ = conn.execute(
                    "UPDATE tools SET is_enabled = 0, status = 'DISABLED', updated_at = CURRENT_TIMESTAMP
                     WHERE server_id = ?1 AND name = ?2",
                    params![self.config.id, old_name],
                );
            }
        }
        registered
    }

    pub async fn call_tool(
        &self,
        db: &Arc<StdMutex<Connection>>,
        tool_name: &str,
        args: &Map<String, Value>,
    ) -> Result<UpstreamCallResult, String> {
        let existing = { self.transport.read().await.clone() };
        let mut active = match existing {
            Some(t) => t,
            None => {
                self.connect(db).await?;
                { self.transport.read().await.clone() }.ok_or_else(|| {
                    format!(
                        "E_UPSTREAM_NOT_CONNECTED: Connector '{}' belum connect.",
                        self.config.id
                    )
                })?
            }
        };
        let timeout = Duration::from_millis(self.config.effective_timeout_ms());
        let params = json!({
            "name": tool_name,
            "arguments": args
        });
        let started = Instant::now();
        match active.request("tools/call", params.clone(), timeout).await {
            Ok(res) => {
                self.record_success(started.elapsed().as_millis() as u64);
                Ok(format_call_tool_result(&res))
            }
            Err(err)
                if err.contains("closed stdout")
                    || err.contains("returned HTTP 404")
                    || err.contains("returned HTTP 410") =>
            {
                // Auto-recover from stale HTTP session or crashed stdio child once.
                self.disconnect().await;
                self.connect(db).await?;
                active = self.transport.read().await.clone().ok_or_else(|| {
                    format!(
                        "E_UPSTREAM_NOT_CONNECTED: Connector '{}' gagal reconnect.",
                        self.config.id
                    )
                })?;
                match active.request("tools/call", params, timeout).await {
                    Ok(res) => {
                        self.record_success(started.elapsed().as_millis() as u64);
                        Ok(format_call_tool_result(&res))
                    }
                    Err(retry_err) => {
                        self.record_error(&retry_err, Some(started.elapsed().as_millis() as u64));
                        Err(retry_err)
                    }
                }
            }
            Err(err) => {
                if !err.starts_with("UPSTREAM_RPC_ERROR:") {
                    self.record_error(&err, Some(started.elapsed().as_millis() as u64));
                } else {
                    self.record_success(started.elapsed().as_millis() as u64);
                }
                Err(err)
            }
        }
    }

    pub async fn reconnect(&self, db: &Arc<StdMutex<Connection>>) -> Result<usize, String> {
        self.reconnect_with_timeout(db, None).await
    }

    pub async fn reconnect_with_timeout(
        &self,
        db: &Arc<StdMutex<Connection>>,
        timeout_override: Option<Duration>,
    ) -> Result<usize, String> {
        self.disconnect().await;
        self.connect_with_timeout(db, timeout_override).await
    }

    /// Pings an ALREADY-CONNECTED transport without opening a new connection for IDLE servers.
    pub async fn ping_if_connected(&self, timeout: Duration) -> Option<Result<u64, String>> {
        let active = self.transport.read().await.clone()?;
        let started = Instant::now();
        match active.request("ping", json!({}), timeout).await {
            Ok(_) => {
                let ms = started.elapsed().as_millis() as u64;
                self.record_success(ms);
                Some(Ok(ms))
            }
            Err(err) if err.starts_with("UPSTREAM_RPC_ERROR:") => {
                // Server responded over JSON-RPC even if `ping` method is unsupported.
                let ms = started.elapsed().as_millis() as u64;
                if active.is_alive_fallback().await {
                    self.record_success(ms);
                    Some(Ok(ms))
                } else {
                    let msg = "stdio child exited".to_string();
                    self.record_error(&msg, Some(ms));
                    Some(Err(msg))
                }
            }
            Err(err) => {
                let ms = started.elapsed().as_millis() as u64;
                self.record_error(&err, Some(ms));
                Some(Err(err))
            }
        }
    }

    /// Explicit probe requested by admin (`Probe Now`): allowed to connect an IDLE server.
    pub async fn probe_explicit(
        &self,
        db: &Arc<StdMutex<Connection>>,
        timeout: Duration,
    ) -> Result<u64, String> {
        if let Some(ping_res) = self.ping_if_connected(timeout).await {
            if let Ok(ms) = ping_res {
                return Ok(ms);
            }
            // Transport failed on ping -> attempt clean reconnect
            self.disconnect().await;
        }
        let started = Instant::now();
        self.connect_with_timeout(db, Some(timeout)).await?;
        Ok(started.elapsed().as_millis() as u64)
    }

    pub async fn disconnect(&self) {
        let old = self.transport.write().await.take();
        if let Some(active) = old {
            active.close().await;
        }
    }
}

/// Manages all upstream connectors + `servers.yaml` persistence & rollback.
#[derive(Clone)]
pub struct UpstreamRegistry {
    connectors: Arc<RwLock<HashMap<String, Arc<UpstreamConnector>>>>,
    yaml_path: PathBuf,
    history_dir: PathBuf,
    sync_job: Arc<StdMutex<SyncJob>>,
    oauth_manager: Arc<RwLock<Option<OAuthManager>>>,
}

impl UpstreamRegistry {
    pub fn new(yaml_path: PathBuf, history_dir: PathBuf) -> Self {
        Self {
            connectors: Arc::new(RwLock::new(HashMap::new())),
            yaml_path,
            history_dir,
            sync_job: Arc::new(StdMutex::new(SyncJob::default())),
            oauth_manager: Arc::new(RwLock::new(None)),
        }
    }

    pub async fn set_oauth_manager(&self, manager: OAuthManager) {
        *self.oauth_manager.write().await = Some(manager.clone());
        for conn in self.connectors.read().await.values() {
            conn.set_oauth_manager(manager.clone());
        }
    }

    async fn make_connector(&self, cfg: UpstreamServerConfig) -> Arc<UpstreamConnector> {
        let conn = Arc::new(UpstreamConnector::new(cfg));
        if let Some(manager) = self.oauth_manager.read().await.clone() {
            conn.set_oauth_manager(manager);
        }
        conn
    }

    pub async fn register_configs(&self, configs: Vec<UpstreamServerConfig>) {
        let mut map = self.connectors.write().await;
        for cfg in configs {
            let conn = self.make_connector(cfg).await;
            map.insert(conn.config.id.clone(), conn);
        }
    }

    pub async fn get(&self, server_id: &str) -> Option<Arc<UpstreamConnector>> {
        self.connectors.read().await.get(server_id).cloned()
    }

    pub async fn health_snapshot(&self) -> HashMap<String, (bool, ConnectorHealth)> {
        let list: Vec<(String, Arc<UpstreamConnector>)> = self
            .connectors
            .read()
            .await
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let mut out = HashMap::with_capacity(list.len());
        for (id, conn) in list {
            let connected = conn.is_connected().await;
            let health = conn.health();
            out.insert(id, (connected, health));
        }
        out
    }

    pub fn sync_status(&self) -> Value {
        let job = self
            .sync_job
            .lock()
            .map(|j| j.clone())
            .unwrap_or_default();
        serde_json::to_value(job).unwrap_or_else(|_| json!({ "state": "idle" }))
    }

    /// Starts an asynchronous background sync-all job (PRD §6.1).
    /// Immediately returns `{ job_id, total, already_running }` (HTTP 202).
    pub async fn start_sync_all(
        &self,
        db: Arc<StdMutex<Connection>>,
        max_parallel: usize,
        sync_timeout_ms: u64,
        event_hub: Option<EventHub>,
        actor_id: String,
    ) -> Value {
        let list: Vec<Arc<UpstreamConnector>> =
            self.connectors.read().await.values().cloned().collect();
        let total = list.len();

        let job_id = {
            let mut job = match self.sync_job.lock() {
                Ok(j) => j,
                Err(poisoned) => poisoned.into_inner(),
            };
            if job.state == SyncState::Running {
                return json!({
                    "job_id": job.job_id,
                    "total": job.total,
                    "already_running": true,
                });
            }
            let new_id = Uuid::new_v4().to_string();
            *job = SyncJob {
                job_id: new_id.clone(),
                state: SyncState::Running,
                total,
                completed: 0,
                ok: 0,
                failed: 0,
                current: Vec::new(),
                started_at: now_epoch_ms(),
                finished_at: None,
                results: Vec::with_capacity(total),
            };
            new_id
        };

        // Single audit entry on job start
        if let Ok(conn) = db.lock() {
            let mut args = Map::new();
            args.insert("action".into(), Value::String("sync_all_start".into()));
            args.insert("job_id".into(), Value::String(job_id.clone()));
            args.insert("total".into(), Value::from(total as u64));
            let _ = gateway::log_audit(
                &conn,
                &actor_id,
                None,
                Some("omnigate::sync_all"),
                "ADMIN",
                &args,
                "SUCCESS",
                0.0,
                None,
                None,
            );
        }

        let job_state = self.sync_job.clone();
        let job_id_spawn = job_id.clone();
        let timeout_dur = Duration::from_millis(sync_timeout_ms.clamp(1_000, 120_000));
        let eff_parallel = max_parallel.clamp(1, 32);

        tokio::spawn(async move {
            let mut drop_guard = SyncDropGuard {
                state: job_state.clone(),
                finished: false,
            };
            let job_started = Instant::now();
            let sem = Arc::new(Semaphore::new(eff_parallel));
            let mut set = JoinSet::new();

            for conn in list {
                let db_c = db.clone();
                let sem_c = sem.clone();
                let js_c = job_state.clone();
                let hub_c = event_hub.clone();
                let jid_c = job_id_spawn.clone();
                set.spawn(async move {
                    let _permit = sem_c.acquire_owned().await.ok();
                    let id = conn.config.id.clone();
                    if let Ok(mut j) = js_c.lock()
                        && !j.current.contains(&id)
                    {
                        j.current.push(id.clone());
                    }

                    let srv_started = Instant::now();
                    let res = tokio::time::timeout(
                        timeout_dur,
                        conn.reconnect_with_timeout(&db_c, Some(timeout_dur)),
                    )
                    .await;
                    let duration_ms = srv_started.elapsed().as_millis() as u64;

                    let (status_str, ok, err_opt) = match res {
                        Ok(Ok(_tools)) => ("ACTIVE".to_string(), true, None),
                        Ok(Err(e)) => {
                            let clean = sanitize_error_string(&e, 500);
                            ("DEGRADED".to_string(), false, Some(clean))
                        }
                        Err(_) => {
                            conn.disconnect().await;
                            conn.upsert_server_row(&db_c, "DEGRADED");
                            let msg = format!(
                                "sync timeout after {}s",
                                (timeout_dur.as_millis() as f64 / 1000.0).round() as u64
                            );
                            conn.record_error(&msg, Some(duration_ms));
                            ("DEGRADED".to_string(), false, Some(msg))
                        }
                    };

                    let (completed_now, total_now, ok_now, failed_now) = {
                        let mut j = match js_c.lock() {
                            Ok(g) => g,
                            Err(p) => p.into_inner(),
                        };
                        j.current.retain(|x| x != &id);
                        j.completed += 1;
                        if ok {
                            j.ok += 1;
                        } else {
                            j.failed += 1;
                        }
                        j.results.push(SyncResult {
                            id: id.clone(),
                            status: status_str.clone(),
                            error: err_opt.clone(),
                            duration_ms,
                        });
                        (j.completed, j.total, j.ok, j.failed)
                    };

                    if let Some(ref hub) = hub_c {
                        hub.emit(
                            "sync_progress",
                            &json!({
                                "job_id": jid_c,
                                "completed": completed_now,
                                "total": total_now,
                                "ok": ok_now,
                                "failed": failed_now,
                                "server_id": id,
                                "status": status_str,
                                "error": err_opt,
                                "duration_ms": duration_ms,
                            }),
                        );
                        hub.emit(
                            "server_status",
                            &json!({
                                "id": id,
                                "status": status_str,
                                "latency_ms": duration_ms,
                                "error": err_opt,
                            }),
                        );
                    }
                });
            }

            while set.join_next().await.is_some() {}

            let (ok_count, failed_count) = {
                let mut j = match job_state.lock() {
                    Ok(g) => g,
                    Err(p) => p.into_inner(),
                };
                j.state = SyncState::Done;
                j.current.clear();
                j.finished_at = Some(now_epoch_ms());
                (j.ok, j.failed)
            };
            drop_guard.finished = true;

            if let Some(ref hub) = event_hub {
                hub.emit(
                    "sync_progress",
                    &json!({
                        "job_id": job_id_spawn,
                        "state": "done",
                        "completed": total,
                        "total": total,
                        "ok": ok_count,
                        "failed": failed_count,
                    }),
                );
            }

            // Single audit entry on job finish
            if let Ok(conn) = db.lock() {
                let mut args = Map::new();
                args.insert("action".into(), Value::String("sync_all_finish".into()));
                args.insert("job_id".into(), Value::String(job_id_spawn));
                args.insert("total".into(), Value::from(total as u64));
                args.insert("ok".into(), Value::from(ok_count as u64));
                args.insert("failed".into(), Value::from(failed_count as u64));
                let _ = gateway::log_audit(
                    &conn,
                    &actor_id,
                    None,
                    Some("omnigate::sync_all"),
                    "ADMIN",
                    &args,
                    "SUCCESS",
                    job_started.elapsed().as_millis() as f64,
                    None,
                    None,
                );
            }
        });

        json!({
            "job_id": job_id,
            "total": total,
            "already_running": false,
        })
    }

    /// Adopts an unmanaged server from `~/.hermes/config.yaml` into `~/.omnigate/servers.yaml`,
    /// preserving raw `${VAR}` placeholders so secrets are NEVER expanded into YAML (PRD §6.5).
    pub async fn adopt_from_hermes(
        &self,
        db: &Arc<StdMutex<Connection>>,
        id: &str,
        hermes_config_path: Option<&Path>,
        actor_id: &str,
    ) -> Result<Value, String> {
        let id = gateway::assert_identifier_component(id.trim(), "server ID")?.to_string();
        let Some(hpath) = hermes_config_path else {
            return Err("E_HERMES_CONFIG_NOT_FOUND: Path ~/.hermes/config.yaml tidak tersedia.".into());
        };
        let raw = std::fs::read_to_string(hpath)
            .map_err(|e| format!("E_HERMES_CONFIG_READ_FAILED: Gagal membaca config Hermes: {e}"))?;
        let hermes_entries = config::parse_servers_yaml(&raw, "mcp_servers");

        let found_raw = hermes_entries
            .into_iter()
            .find(|(k, entry)| {
                k == &id || config::sanitize_server_id(entry.id.as_deref().unwrap_or(k)) == id
            })
            .map(|(_, entry)| entry);

        let Some(mut raw_entry) = found_raw else {
            return Err(format!(
                "E_SERVER_NOT_IN_HERMES: Server '{id}' tidak ditemukan di ~/.hermes/config.yaml."
            ));
        };
        raw_entry.id = Some(id.clone());
        if raw_entry.enabled.is_none() {
            raw_entry.enabled = Some(true);
        }

        let _ = snapshot_servers_yaml(&format!("adopt_{id}"), &self.yaml_path, &self.history_dir);
        let mut doc = read_servers_doc(&self.yaml_path)?;
        doc.insert(id.clone(), raw_entry.clone());
        write_servers_doc(&doc, &self.yaml_path)?;

        // Register connector using expanded in-memory env (never written to disk)
        let env_map = load_expansion_env();
        let expanded = expand_entry_env(&raw_entry, &env_map);
        if let Some(cfg) = entry_to_config(&id, &expanded) {
            let conn = self.make_connector(cfg).await;
            let mut map = self.connectors.write().await;
            map.entry(id.clone()).or_insert(conn);
        }

        if let Ok(conn) = db.lock() {
            let mut args = Map::new();
            args.insert("action".into(), Value::String("adopt".into()));
            args.insert("server_id".into(), Value::String(id.clone()));
            args.insert("source".into(), Value::String("hermes".into()));
            let _ = gateway::log_audit(
                &conn,
                actor_id,
                None,
                Some(&format!("omnigate::adopt::{id}")),
                "ADMIN",
                &args,
                "SUCCESS",
                0.0,
                None,
                None,
            );
        }

        Ok(json!({
            "ok": true,
            "id": id,
            "source": "hermes",
        }))
    }

    /// Permanently deletes an inactive unmanaged (or disabled) server row and its tools
    /// (FK CASCADE) from SQLite (PRD §6.5). Rejects builtin or active/connected servers with
    /// `E_PURGE_FORBIDDEN`.
    pub async fn purge_from_db(
        &self,
        db: &Arc<StdMutex<Connection>>,
        id: &str,
        actor_id: &str,
    ) -> Result<Value, String> {
        let id = gateway::assert_identifier_component(id.trim(), "server ID")?.to_string();
        if crate::builtin::BuiltinExecutor::is_builtin_server(&id) {
            return Err(format!(
                "E_PURGE_FORBIDDEN: Server builtin '{id}' tidak boleh di-purge."
            ));
        }

        if let Some(conn_arc) = self.get(&id).await
            && conn_arc.is_connected().await
        {
            return Err(format!(
                "E_PURGE_FORBIDDEN: Server '{id}' sedang terhubung. Nonaktifkan/putuskan dulu sebelum purge."
            ));
        }

        let (status_opt, tool_count) = {
            let conn = db
                .lock()
                .map_err(|_| "E_DB_LOCK: Gagal mengunci database.".to_string())?;
            let status_opt: Option<String> = conn
                .query_row(
                    "SELECT status FROM servers WHERE id = ?1",
                    params![id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|e| format!("query server failed: {e}"))?;
            let tool_count: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM tools WHERE server_id = ?1",
                    params![id],
                    |r| r.get(0),
                )
                .unwrap_or(0);
            (status_opt, tool_count)
        };

        let Some(status) = status_opt else {
            return Err(format!(
                "E_SERVER_NOT_FOUND: Server '{id}' tidak ditemukan di database."
            ));
        };
        if status.eq_ignore_ascii_case("ACTIVE") {
            return Err(format!(
                "E_PURGE_FORBIDDEN: Server '{id}' berstatus ACTIVE. Nonaktifkan dulu sebelum purge."
            ));
        }

        // Remove from servers.yaml if present
        if let Ok(mut doc) = read_servers_doc(&self.yaml_path)
            && doc.remove(&id).is_some()
        {
            let _ = snapshot_servers_yaml(&format!("purge_{id}"), &self.yaml_path, &self.history_dir);
            let _ = write_servers_doc(&doc, &self.yaml_path);
        }

        if let Some(old) = self.connectors.write().await.remove(&id) {
            old.disconnect().await;
        }

        {
            let conn = db
                .lock()
                .map_err(|_| "E_DB_LOCK: Gagal mengunci database.".to_string())?;
            conn.execute("DELETE FROM servers WHERE id = ?1", params![id])
                .map_err(|e| format!("delete server failed: {e}"))?;
            let mut args = Map::new();
            args.insert("action".into(), Value::String("purge_db".into()));
            args.insert("server_id".into(), Value::String(id.clone()));
            args.insert("removed_tools".into(), Value::from(tool_count));
            let _ = gateway::log_audit(
                &conn,
                actor_id,
                None,
                Some(&format!("omnigate::purge::{id}")),
                "ADMIN",
                &args,
                "SUCCESS",
                0.0,
                None,
                None,
            );
        }

        Ok(json!({
            "ok": true,
            "id": id,
            "removed_tools": tool_count,
        }))
    }

    /// Explicit `Probe Now` for a single server (allowed to connect IDLE servers).
    pub async fn probe_one(
        &self,
        db: &Arc<StdMutex<Connection>>,
        server_id: &str,
        timeout_ms: u64,
    ) -> Result<ProbeSample, String> {
        if crate::builtin::BuiltinExecutor::is_builtin_server(server_id) {
            return Ok(ProbeSample {
                target_id: server_id.to_string(),
                target_name: server_id.to_string(),
                status: "UP",
                latency_ms: Some(0),
                error: None,
            });
        }
        let Some(connector) = self.get(server_id).await else {
            return Err(format!(
                "E_UPSTREAM_UNKNOWN_SERVER: Tidak ada connector untuk server '{server_id}'."
            ));
        };
        let dur = Duration::from_millis(timeout_ms.clamp(1_000, 120_000));
        match tokio::time::timeout(dur, connector.probe_explicit(db, dur)).await {
            Ok(Ok(ms)) => Ok(ProbeSample {
                target_id: connector.config.id.clone(),
                target_name: connector.config.display_name.clone(),
                status: "UP",
                latency_ms: Some(ms as i64),
                error: None,
            }),
            Ok(Err(err)) => {
                let clean = sanitize_error_string(&err, 500);
                let status = if connector.health().consecutive_failures >= 3 {
                    "DOWN"
                } else {
                    "DEGRADED"
                };
                Ok(ProbeSample {
                    target_id: connector.config.id.clone(),
                    target_name: connector.config.display_name.clone(),
                    status,
                    latency_ms: connector.health().last_latency_ms.map(|v| v as i64),
                    error: Some(clean),
                })
            }
            Err(_) => {
                connector.disconnect().await;
                connector.upsert_server_row(db, "DEGRADED");
                let msg = format!("probe timeout after {}s", dur.as_secs());
                connector.record_error(&msg, Some(dur.as_millis() as u64));
                let status = if connector.health().consecutive_failures >= 3 {
                    "DOWN"
                } else {
                    "DEGRADED"
                };
                Ok(ProbeSample {
                    target_id: connector.config.id.clone(),
                    target_name: connector.config.display_name.clone(),
                    status,
                    latency_ms: Some(dur.as_millis() as i64),
                    error: Some(msg),
                })
            }
        }
    }

    /// Non-invasive background probe cycle (PRD §7.1):
    /// - NEVER spawns child processes or opens connections for IDLE servers.
    /// - Pings already-connected upstreams.
    /// - Retries DEGRADED upstreams with exponential backoff (30s -> 60s -> 120s -> 240s -> 300s max).
    pub async fn probe_cycle(
        &self,
        db: &Arc<StdMutex<Connection>>,
        timeout_ms: u64,
        backoff_map: &StdMutex<HashMap<String, (u32, i64)>>,
    ) -> Vec<ProbeSample> {
        let now_ms = now_epoch_ms();
        let dur = Duration::from_millis(timeout_ms.clamp(1_000, 60_000));

        // Read DB statuses in a single quick lock
        let db_statuses: HashMap<String, String> = db
            .lock()
            .ok()
            .and_then(|conn| {
                let mut stmt = conn.prepare("SELECT id, status FROM servers").ok()?;
                let rows = stmt
                    .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
                    .ok()?;
                Some(rows.flatten().collect())
            })
            .unwrap_or_default();

        let list: Vec<Arc<UpstreamConnector>> =
            self.connectors.read().await.values().cloned().collect();
        let mut samples = Vec::with_capacity(list.len() + 2);

        // Builtin servers are in-process and always UP
        for bid in ["server-ops", "local-skills"] {
            samples.push(ProbeSample {
                target_id: bid.to_string(),
                target_name: bid.to_string(),
                status: "UP",
                latency_ms: Some(0),
                error: None,
            });
        }

        let sem = Arc::new(Semaphore::new(6));
        let mut set = JoinSet::new();
        for conn in list {
            let id = conn.config.id.clone();
            let display_name = conn.config.display_name.clone();
            let db_st = db_statuses.get(&id).cloned().unwrap_or_default();
            let connected = conn.is_connected().await;

            if connected {
                let sem_c = sem.clone();
                let db_c = db.clone();
                set.spawn(async move {
                    let _permit = sem_c.acquire_owned().await.ok();
                    match conn.ping_if_connected(dur).await {
                        Some(Ok(ms)) => ProbeSample {
                            target_id: id,
                            target_name: display_name,
                            status: "UP",
                            latency_ms: Some(ms as i64),
                            error: None,
                        },
                        Some(Err(err)) => {
                            conn.upsert_server_row(&db_c, "DEGRADED");
                            let st = if conn.health().consecutive_failures >= 3 {
                                "DOWN"
                            } else {
                                "DEGRADED"
                            };
                            ProbeSample {
                                target_id: id,
                                target_name: display_name,
                                status: st,
                                latency_ms: conn.health().last_latency_ms.map(|v| v as i64),
                                error: Some(sanitize_error_string(&err, 500)),
                            }
                        }
                        None => ProbeSample {
                            target_id: id,
                            target_name: display_name,
                            status: "IDLE",
                            latency_ms: None,
                            error: None,
                        },
                    }
                });
            } else if db_st.eq_ignore_ascii_case("DEGRADED") || db_st.eq_ignore_ascii_case("DOWN") {
                let should_retry = {
                    let mut bm = match backoff_map.lock() {
                        Ok(g) => g,
                        Err(p) => p.into_inner(),
                    };
                    let entry = bm.entry(id.clone()).or_insert((0, 0));
                    if now_ms >= entry.1 {
                        let shift = entry.0.min(4);
                        let wait_sec = (30i64 * (1i64 << shift)).min(300);
                        entry.0 = entry.0.saturating_add(1);
                        entry.1 = now_ms + wait_sec * 1000;
                        true
                    } else {
                        false
                    }
                };
                if should_retry {
                    let sem_c = sem.clone();
                    let db_c = db.clone();
                    set.spawn(async move {
                        let _permit = sem_c.acquire_owned().await.ok();
                        let started = Instant::now();
                        match tokio::time::timeout(
                            dur,
                            conn.connect_with_timeout(&db_c, Some(dur)),
                        )
                        .await
                        {
                            Ok(Ok(_)) => ProbeSample {
                                target_id: id,
                                target_name: display_name,
                                status: "UP",
                                latency_ms: Some(started.elapsed().as_millis() as i64),
                                error: None,
                            },
                            Ok(Err(err)) => {
                                let st = if conn.health().consecutive_failures >= 3 {
                                    "DOWN"
                                } else {
                                    "DEGRADED"
                                };
                                ProbeSample {
                                    target_id: id,
                                    target_name: display_name,
                                    status: st,
                                    latency_ms: Some(started.elapsed().as_millis() as i64),
                                    error: Some(sanitize_error_string(&err, 500)),
                                }
                            }
                            Err(_) => {
                                conn.disconnect().await;
                                let msg = format!("probe reconnect timeout after {}s", dur.as_secs());
                                conn.record_error(&msg, Some(dur.as_millis() as u64));
                                let st = if conn.health().consecutive_failures >= 3 {
                                    "DOWN"
                                } else {
                                    "DEGRADED"
                                };
                                ProbeSample {
                                    target_id: id,
                                    target_name: display_name,
                                    status: st,
                                    latency_ms: Some(dur.as_millis() as i64),
                                    error: Some(msg),
                                }
                            }
                        }
                    });
                } else {
                    let h = conn.health();
                    let st = if h.consecutive_failures >= 3 || db_st.eq_ignore_ascii_case("DOWN") {
                        "DOWN"
                    } else {
                        "DEGRADED"
                    };
                    samples.push(ProbeSample {
                        target_id: id,
                        target_name: display_name,
                        status: st,
                        latency_ms: h.last_latency_ms.map(|v| v as i64),
                        error: h.last_error,
                    });
                }
            } else {
                // Lazy IDLE server: never spawn a process!
                samples.push(ProbeSample {
                    target_id: id,
                    target_name: display_name,
                    status: "IDLE",
                    latency_ms: None,
                    error: None,
                });
            }
        }

        while let Some(res) = set.join_next().await {
            if let Ok(sample) = res {
                if sample.status == "UP"
                    && let Ok(mut bm) = backoff_map.lock()
                {
                    bm.remove(&sample.target_id);
                }
                samples.push(sample);
            }
        }

        samples
    }

    pub async fn disconnect_all(&self) {
        let list: Vec<Arc<UpstreamConnector>> =
            self.connectors.read().await.values().cloned().collect();
        let mut set = JoinSet::new();
        for conn in list {
            set.spawn(async move {
                conn.disconnect().await;
            });
        }
        while set.join_next().await.is_some() {}
    }

    pub async fn reconnect_one(
        &self,
        db: &Arc<StdMutex<Connection>>,
        server_id: &str,
    ) -> Result<Value, String> {
        let Some(connector) = self.get(server_id).await else {
            return Err(format!(
                "E_UPSTREAM_UNKNOWN_SERVER: Tidak ada connector untuk server '{server_id}'."
            ));
        };
        match connector.reconnect(db).await {
            Ok(tools_count) => Ok(json!({
                "id": server_id,
                "status": "ACTIVE",
                "tools_synced": tools_count,
            })),
            Err(err) => Err(err),
        }
    }

    pub async fn sync_all(
        &self,
        db: &Arc<StdMutex<Connection>>,
        max_parallel: usize,
    ) -> Value {
        let list: Vec<Arc<UpstreamConnector>> =
            self.connectors.read().await.values().cloned().collect();
        let sem = Arc::new(Semaphore::new(max_parallel.clamp(1, 32)));
        let mut set = JoinSet::new();
        for conn in list {
            let db_c = db.clone();
            let sem_c = sem.clone();
            set.spawn(async move {
                let _permit = sem_c.acquire_owned().await.ok();
                let id = conn.config.id.clone();
                match conn.reconnect(&db_c).await {
                    Ok(tools) => (id, true, tools, None),
                    Err(e) => (id, false, 0, Some(e)),
                }
            });
        }
        let mut synced = 0usize;
        let mut failed = Vec::new();
        while let Some(res) = set.join_next().await {
            if let Ok((id, ok, _tools, err)) = res {
                if ok {
                    synced += 1;
                } else {
                    failed.push(json!({ "id": id, "error": err.unwrap_or_default() }));
                }
            }
        }
        json!({
            "synced": synced,
            "failed_count": failed.len(),
            "failed": failed,
        })
    }

    pub async fn call_tool(
        &self,
        db: &Arc<StdMutex<Connection>>,
        server_id: &str,
        tool_name: &str,
        args: &Map<String, Value>,
    ) -> Result<UpstreamCallOutcome, String> {
        let Some(connector) = self.get(server_id).await else {
            return Err(format!(
                "E_UPSTREAM_UNKNOWN_SERVER: Tidak ada connector untuk server '{server_id}'."
            ));
        };
        let image_mode = connector.config.image_mode;
        let res = connector.call_tool(db, tool_name, args).await?;
        Ok(UpstreamCallOutcome {
            result: res,
            image_mode,
        })
    }

    pub async fn list(&self, db: &Arc<StdMutex<Connection>>) -> Vec<ServerListItem> {
        let rows: Vec<(String, String, Option<String>, Option<String>, String)> = db
            .lock()
            .ok()
            .and_then(|conn| {
                let mut stmt = conn
                    .prepare(
                        "SELECT id, display_name, transport, url, status FROM servers ORDER BY id",
                    )
                    .ok()?;
                let mapped = stmt
                    .query_map([], |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, Option<String>>(2)?,
                            r.get::<_, Option<String>>(3)?,
                            r.get::<_, String>(4)?,
                        ))
                    })
                    .ok()?;
                Some(mapped.flatten().collect())
            })
            .unwrap_or_default();

        let yaml_entries = read_servers_doc(&self.yaml_path).unwrap_or_default();
        let connectors = self.connectors.read().await;
        let mut out = Vec::with_capacity(rows.len());
        for (id, display_name, transport, url, status) in rows {
            let connected = match connectors.get(&id) {
                Some(c) => c.is_connected().await,
                None => false,
            };
            out.push(ServerListItem {
                managed: yaml_entries.contains_key(&id),
                id,
                display_name,
                transport,
                url,
                status,
                connected,
            });
        }
        out
    }

    pub fn history(&self) -> Vec<config::HistoryEntry> {
        config::list_server_history(&self.history_dir)
    }

    fn normalize_entry(
        body: &Map<String, Value>,
        existing: Option<&ServerYamlEntry>,
    ) -> Result<ServerYamlEntry, String> {
        let mut entry = existing.cloned().unwrap_or_default();
        let pick_str = |k: &str| {
            body.get(k)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
        };
        if body.contains_key("displayName") {
            entry.display_name = pick_str("displayName");
        }
        if body.contains_key("command") {
            entry.command = pick_str("command");
        }
        if body.contains_key("cwd") {
            entry.cwd = pick_str("cwd");
        }
        if body.contains_key("url") {
            entry.url = pick_str("url");
        }
        if body.contains_key("auth") {
            entry.auth = pick_str("auth");
        }
        if body.contains_key("oauthScopes") {
            entry.oauth_scopes = pick_str("oauthScopes");
        }
        if body.contains_key("type") {
            entry.transport_type = pick_str("type");
        }
        if let Some(b) = body.get("enabled").and_then(Value::as_bool) {
            entry.enabled = Some(b);
        }
        if let Some(b) = body.get("autoApprove").and_then(Value::as_bool) {
            entry.auto_approve = Some(b);
        }
        if let Some(n) = body.get("requestTimeoutMs").and_then(Value::as_u64) {
            entry.request_timeout_ms = Some(n);
        }
        if let Some(n) = body.get("timeout").and_then(Value::as_u64) {
            entry.timeout = Some(n);
        }
        if let Some(b) = body.get("allowImagePassthrough").and_then(Value::as_bool) {
            entry.allow_image_passthrough = Some(b);
        }
        if body.contains_key("imageMode") {
            match pick_str("imageMode") {
                None => entry.image_mode = None,
                Some(raw) => {
                    let Some(parsed) = ServerImageMode::parse(&raw) else {
                        return Err(
                            "E_INVALID_SERVER_CONFIG: imageMode harus passthrough, artifact, atau placeholder."
                                .into(),
                        );
                    };
                    entry.image_mode = Some(parsed.as_str().to_string());
                }
            }
        }
        if let Some(t) = body.get("defaultTier").and_then(Value::as_u64) {
            if t > 2 {
                return Err("E_INVALID_SERVER_CONFIG: defaultTier harus 0, 1, atau 2.".into());
            }
            entry.default_tier = Some(t as u8);
        }
        if let Some(arr) = body.get("args") {
            let Some(list) = arr.as_array() else {
                return Err("E_INVALID_SERVER_CONFIG: args harus array of string.".into());
            };
            let mut out = Vec::with_capacity(list.len());
            for item in list {
                let Some(s) = item.as_str() else {
                    return Err("E_INVALID_SERVER_CONFIG: args harus array of string.".into());
                };
                out.push(s.to_string());
            }
            entry.args = Some(out);
        }
        if let Some(Value::Object(map)) = body.get("env") {
            let mut out = BTreeMap::new();
            for (k, v) in map {
                if let Some(s) = v.as_str() {
                    out.insert(k.clone(), s.to_string());
                }
            }
            entry.env = Some(out);
        }
        if let Some(Value::Object(map)) = body.get("headers") {
            let mut out = BTreeMap::new();
            for (k, v) in map {
                if let Some(s) = v.as_str() {
                    out.insert(k.clone(), s.to_string());
                }
            }
            entry.headers = Some(out);
        }

        let has_cmd = entry.command.is_some();
        let has_url = entry.url.is_some();
        if has_cmd == has_url {
            return Err("E_INVALID_SERVER_CONFIG: tepat satu dari `command` (stdio) atau `url` (streamable-http) wajib diisi.".into());
        }
        entry_auth(&entry)?;
        if let Some(ref url_str) = entry.url {
            let parsed = Url::parse(url_str).map_err(|_| {
                format!("E_INVALID_SERVER_CONFIG: url '{url_str}' bukan http(s) URL valid.")
            })?;
            if parsed.scheme() != "http" && parsed.scheme() != "https" {
                return Err(format!(
                    "E_INVALID_SERVER_CONFIG: url '{url_str}' bukan http(s) URL valid."
                ));
            }
        }
        Ok(entry)
    }

    pub async fn add(
        &self,
        db: &Arc<StdMutex<Connection>>,
        id_opt: Option<&str>,
        body: &Map<String, Value>,
    ) -> Result<Value, String> {
        let mut entry = Self::normalize_entry(body, None)?;
        let id = match id_opt.filter(|s| !s.trim().is_empty()) {
            Some(raw) => gateway::assert_identifier_component(raw.trim(), "server ID")?.to_string(),
            None => {
                let raw = match (&entry.command, &entry.url) {
                    (Some(c), _) => format!(
                        "stdio:{}:{}",
                        c,
                        entry.args.as_deref().unwrap_or(&[]).join(" ")
                    ),
                    (_, Some(u)) => format!("http:{u}"),
                    _ => "server".to_string(),
                };
                config::sanitize_server_id(&raw)
            }
        };
        entry.id = Some(id.clone());
        if entry.enabled.is_none() {
            entry.enabled = Some(true);
        }

        let _ = snapshot_servers_yaml(&format!("add_{id}"), &self.yaml_path, &self.history_dir);
        let mut doc = read_servers_doc(&self.yaml_path)?;
        doc.insert(id.clone(), entry.clone());
        write_servers_doc(&doc, &self.yaml_path)?;

        let env_map = load_expansion_env();
        let expanded = expand_entry_env(&entry, &env_map);
        let mut status = "DISABLED".to_string();
        if let Some(cfg) = entry_to_config(&id, &expanded) {
            let connector = self.make_connector(cfg).await;
            self.connectors
                .write()
                .await
                .insert(id.clone(), connector.clone());
            status = match connector.connect(db).await {
                Ok(_) => "ACTIVE".to_string(),
                Err(_) => "DEGRADED".to_string(),
            };
        }
        Ok(json!({ "id": id, "status": status, "managed": true }))
    }

    pub async fn update(
        &self,
        db: &Arc<StdMutex<Connection>>,
        id: &str,
        body: &Map<String, Value>,
    ) -> Result<Value, String> {
        let id = gateway::assert_identifier_component(id.trim(), "server ID")?.to_string();
        let mut doc = read_servers_doc(&self.yaml_path)?;
        let existing = doc.get(&id).ok_or_else(|| {
            format!("E_SERVER_NOT_FOUND: Server '{id}' tidak ada di servers.yaml.")
        })?;
        let mut updated = Self::normalize_entry(body, Some(existing))?;
        updated.id = Some(id.clone());

        let _ = snapshot_servers_yaml(&format!("update_{id}"), &self.yaml_path, &self.history_dir);
        doc.insert(id.clone(), updated.clone());
        write_servers_doc(&doc, &self.yaml_path)?;

        if let Some(old) = self.connectors.write().await.remove(&id) {
            old.disconnect().await;
        }

        let env_map = load_expansion_env();
        let expanded = expand_entry_env(&updated, &env_map);
        let status = if let Some(cfg) = entry_to_config(&id, &expanded) {
            let connector = self.make_connector(cfg).await;
            self.connectors
                .write()
                .await
                .insert(id.clone(), connector.clone());
            match connector.connect(db).await {
                Ok(_) => "ACTIVE".to_string(),
                Err(_) => "DEGRADED".to_string(),
            }
        } else {
            "DISABLED".to_string()
        };
        Ok(json!({ "id": id, "status": status, "managed": true }))
    }

    pub async fn remove(&self, db: &Arc<StdMutex<Connection>>, id: &str) -> Result<Value, String> {
        let id = gateway::assert_identifier_component(id.trim(), "server ID")?.to_string();
        let _ = snapshot_servers_yaml(&format!("remove_{id}"), &self.yaml_path, &self.history_dir);
        let mut doc = read_servers_doc(&self.yaml_path)?;
        doc.remove(&id);
        write_servers_doc(&doc, &self.yaml_path)?;

        if let Some(old) = self.connectors.write().await.remove(&id) {
            old.disconnect().await;
        }
        if let Ok(conn) = db.lock() {
            let _ = conn.execute(
                "UPDATE tools SET is_enabled = 0, status = 'DISABLED', updated_at = CURRENT_TIMESTAMP WHERE server_id = ?1",
                params![id],
            );
            let _ = conn.execute(
                "UPDATE servers SET status = 'DISABLED', updated_at = CURRENT_TIMESTAMP WHERE id = ?1",
                params![id],
            );
        }
        Ok(json!({ "id": id, "removed": true }))
    }

    pub async fn set_enabled(
        &self,
        db: &Arc<StdMutex<Connection>>,
        id: &str,
        enabled: bool,
    ) -> Result<Value, String> {
        let id = gateway::assert_identifier_component(id.trim(), "server ID")?.to_string();
        let action = if enabled { "enable" } else { "disable" };
        let _ = snapshot_servers_yaml(
            &format!("{action}_{id}"),
            &self.yaml_path,
            &self.history_dir,
        );
        let mut doc = read_servers_doc(&self.yaml_path)?;
        if let Some(entry) = doc.get_mut(&id) {
            entry.enabled = Some(enabled);
            let cloned = entry.clone();
            write_servers_doc(&doc, &self.yaml_path)?;
            if !enabled {
                if let Some(old) = self.connectors.write().await.remove(&id) {
                    old.disconnect().await;
                }
                if let Ok(conn) = db.lock() {
                    let _ = conn.execute(
                        "UPDATE servers SET status = 'DISABLED', updated_at = CURRENT_TIMESTAMP WHERE id = ?1",
                        params![id],
                    );
                }
                return Ok(json!({ "id": id, "status": "DISABLED" }));
            }
            let env_map = load_expansion_env();
            let expanded = expand_entry_env(&cloned, &env_map);
            let status = if let Some(cfg) = entry_to_config(&id, &expanded) {
                let connector = self.make_connector(cfg).await;
                self.connectors
                    .write()
                    .await
                    .insert(id.clone(), connector.clone());
                match connector.connect(db).await {
                    Ok(_) => "ACTIVE".to_string(),
                    Err(_) => "DEGRADED".to_string(),
                }
            } else {
                "DISABLED".to_string()
            };
            return Ok(json!({ "id": id, "status": status }));
        }
        Err(format!(
            "E_SERVER_NOT_FOUND: Server '{id}' tidak ditemukan."
        ))
    }

    pub async fn rollback(
        &self,
        db: &Arc<StdMutex<Connection>>,
        snapshot_file: &str,
    ) -> Result<Value, String> {
        let _ = snapshot_servers_yaml(
            &format!("rollback_{snapshot_file}"),
            &self.yaml_path,
            &self.history_dir,
        );
        let bytes =
            restore_servers_yaml_snapshot(snapshot_file, &self.yaml_path, &self.history_dir)?;
        let after = read_servers_doc(&self.yaml_path)?;
        let env_map = load_expansion_env();

        self.disconnect_all().await;
        self.connectors.write().await.clear();

        let mut loaded = Vec::new();
        for (id, entry) in after {
            let expanded = expand_entry_env(&entry, &env_map);
            if let Some(cfg) = entry_to_config(&id, &expanded) {
                loaded.push(cfg);
            }
        }
        self.register_configs(loaded).await;
        let servers = self.list(db).await;
        Ok(json!({ "restored": snapshot_file, "bytes": bytes, "servers": servers }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{DatabaseConfig, init_database};
    use uuid::Uuid;

    #[test]
    fn derives_tier_from_mcp_annotations() {
        let base = UpstreamToolInfo {
            name: "t".into(),
            description: None,
            input_schema: None,
            annotations: None,
        };
        assert_eq!(derive_tier(&base, ToolTier::Write), ToolTier::Write);

        let ro = UpstreamToolInfo {
            annotations: Some(json!({"readOnlyHint": true})),
            ..base.clone()
        };
        assert_eq!(derive_tier(&ro, ToolTier::Write), ToolTier::Read);

        let dest = UpstreamToolInfo {
            annotations: Some(json!({"readOnlyHint": true, "destructiveHint": true})),
            ..base
        };
        assert_eq!(derive_tier(&dest, ToolTier::Read), ToolTier::Destructive);
    }

    #[test]
    fn parses_json_and_sse_http_responses() {
        let plain = r#"{"jsonrpc":"2.0","id":1,"result":{"tools":[]}}"#;
        let v1 = parse_jsonrpc_http_body("application/json", plain).unwrap();
        assert!(v1["result"]["tools"].is_array());

        let sse =
            "event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"ok\":true}}\n\n";
        let v2 = parse_jsonrpc_http_body("text/event-stream", sse).unwrap();
        assert_eq!(v2["result"]["ok"], true);
    }

    #[tokio::test]
    async fn registry_validates_and_persists_crud_with_rollback() {
        let tmp = std::env::temp_dir().join(format!("omnigate-up-test-{}", Uuid::new_v4()));
        let yaml = tmp.join("servers.yaml");
        let hist = tmp.join("history");
        let conn = init_database(&DatabaseConfig {
            db_path: None,
            in_memory: true,
        })
        .unwrap();
        let db = Arc::new(StdMutex::new(conn));
        let reg = UpstreamRegistry::new(yaml.clone(), hist);

        // Both command and url -> rejected
        let bad: Map<String, Value> =
            serde_json::from_value(json!({"command": "echo", "url": "http://127.0.0.1:1"}))
                .unwrap();
        assert!(reg.add(&db, Some("bad"), &bad).await.is_err());

        // Valid disabled entry -> persisted without connecting
        let body: Map<String, Value> = serde_json::from_value(json!({
            "url": "http://127.0.0.1:9999/mcp",
            "displayName": "Demo",
            "enabled": false
        }))
        .unwrap();
        let added = reg.add(&db, Some("demo"), &body).await.unwrap();
        assert_eq!(added["id"], "demo");
        assert_eq!(added["status"], "DISABLED");
        assert!(read_servers_doc(&yaml).unwrap().contains_key("demo"));

        // Remove -> disappears from servers.yaml
        let removed = reg.remove(&db, "demo").await.unwrap();
        assert_eq!(removed["removed"], true);
        assert!(!read_servers_doc(&yaml).unwrap().contains_key("demo"));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn stdio_transport_multiplexes_parallel_requests_out_of_order() {
        let script = r#"
import sys, json, time, threading
lock = threading.Lock()
def respond(msg):
    with lock:
        sys.stdout.write(json.dumps(msg) + "\n")
        sys.stdout.flush()
def handle(req):
    delay = (req.get("params") or {}).get("delay", 0)
    if delay:
        time.sleep(delay)
    respond({"jsonrpc": "2.0", "id": req["id"], "result": {"echo": req["id"], "delay": delay}})
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    req = json.loads(line)
    if "id" in req:
        threading.Thread(target=handle, args=(req,), daemon=True).start()
"#;
        let t = Arc::new(
            StdioTransport::spawn(
                "python3",
                &["-u".into(), "-c".into(), script.into()],
                &BTreeMap::new(),
                None,
            )
            .await
            .expect("spawn python3 mock mcp"),
        );

        let t1 = t.clone();
        let t2 = t.clone();
        let start = std::time::Instant::now();
        let (r1, r2) = tokio::join!(
            t1.request("slow", json!({"delay": 0.2}), Duration::from_secs(5)),
            t2.request("fast", json!({"delay": 0.0}), Duration::from_secs(5)),
        );
        let elapsed = start.elapsed();
        let v1 = r1.expect("slow ok");
        let v2 = r2.expect("fast ok");
        assert_eq!(v1["delay"], 0.2);
        assert_eq!(v2["delay"], 0.0);
        // Both ran concurrently (~200ms total), not serially.
        assert!(elapsed < Duration::from_millis(1500));
        t.close().await;
    }

    #[test]
    fn connector_health_sanitizes_secrets_and_resets_on_success() {
        let cfg = UpstreamServerConfig {
            id: "demo".into(),
            display_name: "Demo".into(),
            default_tier: ToolTier::Read,
            auto_approve: true,
            request_timeout_ms: Some(5000),
            allow_image_passthrough: false,
            image_mode: ServerImageMode::Placeholder,
            auth: crate::config::UpstreamAuth::None,
            transport: UpstreamTransportConfig::StreamableHttp {
                url: "http://127.0.0.1:1/mcp".into(),
                headers: BTreeMap::new(),
            },
        };
        let conn = UpstreamConnector::new(cfg);
        conn.record_error(
            "failed Authorization: Bearer ogn_super_secret_token12345 at https://user:pass@host/mcp?token=abc123",
            Some(42),
        );
        let h = conn.health();
        assert_eq!(h.consecutive_failures, 1);
        assert_eq!(h.last_latency_ms, Some(42));
        let err = h.last_error.unwrap();
        assert!(!err.contains("ogn_super_secret"));
        assert!(!err.contains("user:pass"));
        assert!(!err.contains("abc123"));

        conn.record_success(15);
        let h2 = conn.health();
        assert_eq!(h2.consecutive_failures, 0);
        assert_eq!(h2.last_latency_ms, Some(15));
        assert!(h2.last_error.is_none());
    }

    #[test]
    fn sync_drop_guard_releases_running_state_on_panic_or_drop() {
        let state = Arc::new(StdMutex::new(SyncJob {
            job_id: "j1".into(),
            state: SyncState::Running,
            total: 3,
            current: vec!["s1".into()],
            ..Default::default()
        }));
        {
            let _guard = SyncDropGuard {
                state: state.clone(),
                finished: false,
            };
        }
        let after = state.lock().unwrap();
        assert_eq!(after.state, SyncState::Failed);
        assert!(after.current.is_empty());
        assert!(after.finished_at.is_some());
    }

    #[tokio::test]
    async fn async_sync_all_deduplicates_and_enforces_per_server_timeout() {
        let tmp = std::env::temp_dir().join(format!("omnigate-sync-test-{}", Uuid::new_v4()));
        let yaml = tmp.join("servers.yaml");
        let hist = tmp.join("history");
        let conn = init_database(&DatabaseConfig {
            db_path: None,
            in_memory: true,
        })
        .unwrap();
        let db = Arc::new(StdMutex::new(conn));
        let reg = UpstreamRegistry::new(yaml, hist);

        // Register a hanging stdio upstream that never answers initialize
        reg.register_configs(vec![UpstreamServerConfig {
            id: "hang-srv".into(),
            display_name: "Hanging Server".into(),
            default_tier: ToolTier::Read,
            auto_approve: true,
            request_timeout_ms: Some(60_000),
            allow_image_passthrough: false,
            image_mode: ServerImageMode::Placeholder,
            auth: crate::config::UpstreamAuth::None,
            transport: UpstreamTransportConfig::Stdio {
                command: "python3".into(),
                args: vec!["-u".into(), "-c".into(), "import time; time.sleep(30)".into()],
                env: BTreeMap::new(),
                cwd: None,
            },
        }])
        .await;

        let t0 = Instant::now();
        let first = reg
            .start_sync_all(db.clone(), 4, 1_000, None, "system".into())
            .await;
        assert!(t0.elapsed() < Duration::from_secs(1));
        assert_eq!(first["already_running"], false);
        assert_eq!(first["total"], 1);

        // Second immediate call deduplicates
        let second = reg
            .start_sync_all(db.clone(), 4, 1_000, None, "system".into())
            .await;
        assert_eq!(second["already_running"], true);
        assert_eq!(second["job_id"], first["job_id"]);

        // Wait for 1s sync timeout to complete
        for _ in 0..40 {
            let st = reg.sync_status();
            if st["state"] == "done" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let final_st = reg.sync_status();
        assert_eq!(final_st["state"], "done");
        assert_eq!(final_st["failed"], 1);
        let err = final_st["results"][0]["error"].as_str().unwrap_or("");
        assert!(err.contains("timeout"), "expected timeout error, got: {err}");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn adopt_preserves_env_placeholders_and_purge_rejects_builtin_and_active() {
        let tmp = std::env::temp_dir().join(format!("omnigate-adopt-test-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();
        let yaml = tmp.join("servers.yaml");
        let hist = tmp.join("history");
        let hermes_cfg = tmp.join("hermes.yaml");
        std::fs::write(
            &hermes_cfg,
            "mcp_servers:\n  ext-demo:\n    url: http://127.0.0.1:9999/mcp\n    headers:\n      Authorization: \"Bearer ${MY_SECRET_TOKEN}\"\n",
        )
        .unwrap();

        let conn = init_database(&DatabaseConfig {
            db_path: None,
            in_memory: true,
        })
        .unwrap();
        crate::db::seed_builtin_servers(&conn).unwrap();
        conn.execute(
            "INSERT INTO servers (id, display_name, transport, status) VALUES ('orphan-old', 'Old', 'stdio', 'DISABLED')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO servers (id, display_name, transport, status) VALUES ('active-srv', 'Active', 'stdio', 'ACTIVE')",
            [],
        )
        .unwrap();
        let db = Arc::new(StdMutex::new(conn));
        let reg = UpstreamRegistry::new(yaml.clone(), hist);

        // Adopt preserves ${MY_SECRET_TOKEN} literally in servers.yaml
        let res = reg
            .adopt_from_hermes(&db, "ext-demo", Some(&hermes_cfg), "system")
            .await
            .unwrap();
        assert_eq!(res["ok"], true);
        let written = std::fs::read_to_string(&yaml).unwrap();
        assert!(written.contains("${MY_SECRET_TOKEN}"));

        // Purge rejects builtin and ACTIVE
        let err_builtin = reg.purge_from_db(&db, "server-ops", "system").await.unwrap_err();
        assert!(err_builtin.contains("E_PURGE_FORBIDDEN"));
        let err_active = reg.purge_from_db(&db, "active-srv", "system").await.unwrap_err();
        assert!(err_active.contains("E_PURGE_FORBIDDEN"));

        // Purge succeeds on DISABLED orphan
        let purged = reg.purge_from_db(&db, "orphan-old", "system").await.unwrap();
        assert_eq!(purged["ok"], true);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn formats_typed_content_blocks_and_structured_content() {
        // 1. Text only
        let r_text = format_call_tool_result(&json!({
            "content": [{ "type": "text", "text": "hello" }]
        }));
        assert!(!r_text.is_error);
        assert_eq!(
            r_text.content,
            vec![ContentBlock::Text {
                text: "hello".into()
            }]
        );
        assert!(r_text.structured_content.is_none());

        // 2. Valid image preserved (not stripped to [image])
        let r_img = format_call_tool_result(&json!({
            "content": [{ "type": "image", "data": "AAAA", "mimeType": "image/png" }]
        }));
        assert_eq!(
            r_img.content,
            vec![ContentBlock::Image {
                data: "AAAA".into(),
                mime_type: "image/png".into()
            }]
        );

        // 3. Mixed text + image + unknown type
        let r_mix = format_call_tool_result(&json!({
            "content": [
                { "type": "text", "text": "meta" },
                { "type": "image", "data": "BBBB", "mimeType": "image/jpeg" },
                { "type": "audio", "data": "CCCC", "mimeType": "audio/mpeg" }
            ]
        }));
        assert_eq!(r_mix.content.len(), 3);
        assert_eq!(
            r_mix.content[0],
            ContentBlock::Text {
                text: "meta".into()
            }
        );
        assert_eq!(
            r_mix.content[1],
            ContentBlock::Image {
                data: "BBBB".into(),
                mime_type: "image/jpeg".into()
            }
        );
        assert_eq!(
            r_mix.content[2],
            ContentBlock::Text {
                text: "[audio]".into()
            }
        );

        // 4. structuredContent without text stays separate (not flattened into text)
        let r_sc_only = format_call_tool_result(&json!({
            "content": [],
            "structuredContent": { "x": 1 }
        }));
        assert!(r_sc_only.content.is_empty());
        assert_eq!(r_sc_only.structured_content, Some(json!({ "x": 1 })));

        // 5. structuredContent WITH text is NOT dropped
        let r_sc_both = format_call_tool_result(&json!({
            "content": [{ "type": "text", "text": "summary" }],
            "structuredContent": { "ok": true }
        }));
        assert_eq!(r_sc_both.content.len(), 1);
        assert_eq!(r_sc_both.structured_content, Some(json!({ "ok": true })));

        // 6. isError with image preserved
        let r_err_img = format_call_tool_result(&json!({
            "isError": true,
            "content": [
                { "type": "text", "text": "clicked wrong element" },
                { "type": "image", "data": "DDDD", "mimeType": "image/webp" }
            ]
        }));
        assert!(r_err_img.is_error);
        assert_eq!(r_err_img.content.len(), 2);
        assert!(matches!(r_err_img.content[1], ContentBlock::Image { .. }));
    }

    #[tokio::test]
    async fn oauth_transport_bearer_injection_401_refresh_retry_once() {
        use crate::db::{DatabaseConfig, init_database};
        use crate::upstream_oauth::flow::mock::MockAs;
        use std::collections::HashMap as StdHashMap;
        let mock = MockAs::spawn().await;
        let dir = std::env::temp_dir().join(format!("og-oauth-e2e-{}-{}", std::process::id(), now_epoch_ms()));
        std::fs::create_dir_all(&dir).unwrap();
        let conn = init_database(&DatabaseConfig { db_path: None, in_memory: true }).unwrap();
        let mgr = OAuthManager::new(
            Arc::new(StdMutex::new(conn)),
            dir.clone(),
            "http://127.0.0.1:8640".into(),
        );
        let url = mgr.begin_connect("figma-official", &format!("{}/mcp", mock.base), None).await.unwrap();
        let q: StdHashMap<String, String> = Url::parse(&url).unwrap().query_pairs().into_owned().collect();
        mock.state.lock().unwrap().challenge = q["code_challenge"].clone();
        mgr.handle_callback("mock-code", &q["state"]).await.unwrap();

        let transport = HttpTransport::new_with_oauth(
            format!("{}/mcp", mock.base),
            BTreeMap::new(),
            Duration::from_secs(5),
            mgr.clone(),
            "figma-official".into(),
        ).unwrap();
        // Bearer injected per request.
        let ok = transport.request("ping", json!({}), Duration::from_secs(5)).await.unwrap();
        assert_eq!(ok["ok"], true);
        assert_eq!(mock.state.lock().unwrap().mcp_auth_headers.last().unwrap(), "bearer access-1");
        // 401 -> one refresh -> one retry succeeds with the fresh token.
        mock.state.lock().unwrap().mcp_401_once = true;
        let ok = transport.request("ping", json!({}), Duration::from_secs(5)).await.unwrap();
        assert_eq!(ok["ok"], true);
        {
            let st = mock.state.lock().unwrap();
            assert_eq!(st.refresh_calls, 1);
            assert_eq!(st.mcp_auth_headers.last().unwrap(), "bearer access-2");
        }
        // Persistent 401: exactly one more refresh+retry, then DEGRADED error
        // that never echoes the token the upstream sent back.
        mock.state.lock().unwrap().mcp_always_401 = true;
        let err = transport.request("ping", json!({}), Duration::from_secs(5)).await.unwrap_err();
        assert!(err.contains("perlu reconnect"), "{err}");
        assert!(!err.contains("access-"), "{err}");
        assert_eq!(mock.state.lock().unwrap().refresh_calls, 2);
        std::fs::remove_dir_all(dir).ok();
    }
}
