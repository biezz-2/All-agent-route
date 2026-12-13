//! Wave 4 port of `src/upstream/connector.ts` and `src/core/serverRuntime.ts`.
//! Supports both `stdio` (child process JSON-RPC 2.0) and `streamable-http`
//! (POST JSON-RPC 2.0 with JSON / SSE response parsing and `mcp-session-id`).

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use rusqlite::{Connection, params};
use serde::Serialize;
use serde_json::{Map, Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{Mutex, RwLock, Semaphore, oneshot};
use tokio::task::JoinSet;
use url::Url;

use crate::config::{
    self, ServerYamlEntry, UpstreamServerConfig, UpstreamTransportConfig, entry_to_config,
    expand_entry_env, load_expansion_env, read_servers_doc, restore_servers_yaml_snapshot,
    snapshot_servers_yaml, write_servers_doc,
};
use crate::gateway::{self, RegisterToolOptions};
use crate::security::{ToolDefinition, ToolTier};

const MCP_CLIENT_PROTOCOL_VERSION: &str = "2025-03-26";
const MAX_LIST_TOOLS_PAGES: usize = 200;

#[derive(Debug, Clone)]
pub struct UpstreamToolInfo {
    pub name: String,
    pub description: Option<String>,
    pub input_schema: Option<Value>,
    pub annotations: Option<Value>,
}

#[derive(Debug, Clone)]
pub struct UpstreamCallResult {
    pub text: String,
    pub is_error: bool,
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

fn format_call_tool_result(result: &Value) -> UpstreamCallResult {
    let is_error = result
        .get("isError")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut parts = Vec::new();
    if let Some(Value::Array(items)) = result.get("content") {
        for item in items {
            let kind = item
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            if kind == "text" {
                parts.push(
                    item.get("text")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                );
            } else {
                parts.push(format!("[{kind}]"));
            }
        }
    }
    let text = parts.join("\n");
    let final_text = if !text.is_empty() {
        text
    } else if let Some(structured) = result.get("structuredContent") {
        serde_json::to_string(structured).unwrap_or_default()
    } else {
        String::new()
    };
    UpstreamCallResult {
        text: final_text,
        is_error,
    }
}

type PendingRpcMap = Arc<StdMutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>>;

struct StdioTransport {
    child: Mutex<Child>,
    stdin: Mutex<ChildStdin>,
    pending: PendingRpcMap,
    reader_abort: tokio::task::AbortHandle,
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
            .stderr(Stdio::null())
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

        let pending: PendingRpcMap = Arc::new(StdMutex::new(HashMap::new()));
        let reader_pending = pending.clone();
        let reader_handle = tokio::spawn(async move {
            let mut reader = BufReader::new(stdout);
            let mut buf = String::new();
            let exit_err = loop {
                buf.clear();
                match reader.read_line(&mut buf).await {
                    Ok(0) => break "stdio upstream closed stdout unexpectedly".to_string(),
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
            reader_abort: reader_handle.abort_handle(),
            next_id: AtomicU64::new(1),
        })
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
}

impl HttpTransport {
    fn new(
        url: String,
        headers: BTreeMap<String, String>,
        timeout: Duration,
    ) -> Result<Self, String> {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .timeout(timeout)
            .build()
            .map_err(|e| format!("build http client failed: {e}"))?;
        Ok(Self {
            url,
            headers,
            client,
            session_id: RwLock::new(None),
            next_id: AtomicU64::new(1),
        })
    }

    async fn send_raw(
        &self,
        payload: &Value,
        timeout: Duration,
    ) -> Result<(u16, String, String), String> {
        let body = serde_json::to_vec(payload).map_err(|e| e.to_string())?;
        let current_sid = self.session_id.read().await.clone();
        let mut req = self
            .client
            .post(&self.url)
            .timeout(timeout)
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .body(body);
        for (k, v) in &self.headers {
            req = req.header(k.as_str(), v.as_str());
        }
        if let Some(ref sid) = current_sid {
            req = req.header("mcp-session-id", sid.as_str());
        }
        let resp = req
            .send()
            .await
            .map_err(|e| format!("http upstream '{}' request failed: {e}", self.url))?;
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
            .map_err(|e| format!("read http upstream body failed: {e}"))?;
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
            return Err(format!(
                "http upstream '{}' returned HTTP {status}: {}",
                self.url,
                text.chars().take(400).collect::<String>()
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
}

pub struct UpstreamConnector {
    pub config: UpstreamServerConfig,
    transport: RwLock<Option<Arc<ActiveTransport>>>,
    connect_lock: Mutex<()>,
}

impl UpstreamConnector {
    pub fn new(config: UpstreamServerConfig) -> Self {
        Self {
            config,
            transport: RwLock::new(None),
            connect_lock: Mutex::new(()),
        }
    }

    pub async fn is_connected(&self) -> bool {
        self.transport.read().await.is_some()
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
        if self.transport.read().await.is_some() {
            return Ok(0);
        }
        let _guard = self.connect_lock.lock().await;
        if self.transport.read().await.is_some() {
            return Ok(0);
        }

        let timeout = Duration::from_millis(self.config.effective_timeout_ms());
        let active = Arc::new(match &self.config.transport {
            UpstreamTransportConfig::Stdio {
                command,
                args,
                env,
                cwd,
            } => ActiveTransport::Stdio(
                StdioTransport::spawn(command, args, env, cwd.as_deref()).await?,
            ),
            UpstreamTransportConfig::StreamableHttp { url, headers } => {
                ActiveTransport::Http(HttpTransport::new(url.clone(), headers.clone(), timeout)?)
            }
        });

        let init_params = json!({
            "protocolVersion": MCP_CLIENT_PROTOCOL_VERSION,
            "capabilities": {},
            "clientInfo": {
                "name": "omnigate-upstream",
                "version": env!("CARGO_PKG_VERSION")
            }
        });
        if let Err(err) = active.request("initialize", init_params, timeout).await {
            active.close().await;
            self.upsert_server_row(db, "DEGRADED");
            return Err(err);
        }
        active
            .notify("notifications/initialized", json!({}), timeout)
            .await;

        self.upsert_server_row(db, "ACTIVE");
        let tools_res = Self::fetch_all_tools(&active, &self.config.id, timeout).await;
        match tools_res {
            Ok(tools) => {
                let count = self.register_fetched_tools(db, &tools);
                *self.transport.write().await = Some(active);
                Ok(count)
            }
            Err(err) => {
                active.close().await;
                self.upsert_server_row(db, "DEGRADED");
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
        let mut active = match self.transport.read().await.clone() {
            Some(t) => t,
            None => {
                self.connect(db).await?;
                self.transport.read().await.clone().ok_or_else(|| {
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
        match active.request("tools/call", params.clone(), timeout).await {
            Ok(res) => Ok(format_call_tool_result(&res)),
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
                let res = active.request("tools/call", params, timeout).await?;
                Ok(format_call_tool_result(&res))
            }
            Err(err) => Err(err),
        }
    }

    pub async fn reconnect(&self, db: &Arc<StdMutex<Connection>>) -> Result<usize, String> {
        self.disconnect().await;
        self.connect(db).await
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
}

impl UpstreamRegistry {
    pub fn new(yaml_path: PathBuf, history_dir: PathBuf) -> Self {
        Self {
            connectors: Arc::new(RwLock::new(HashMap::new())),
            yaml_path,
            history_dir,
        }
    }

    pub async fn register_configs(&self, configs: Vec<UpstreamServerConfig>) {
        let mut map = self.connectors.write().await;
        for cfg in configs {
            map.insert(cfg.id.clone(), Arc::new(UpstreamConnector::new(cfg)));
        }
    }

    pub async fn get(&self, server_id: &str) -> Option<Arc<UpstreamConnector>> {
        self.connectors.read().await.get(server_id).cloned()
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
    ) -> Result<String, String> {
        let Some(connector) = self.get(server_id).await else {
            return Err(format!(
                "E_UPSTREAM_UNKNOWN_SERVER: Tidak ada connector untuk server '{server_id}'."
            ));
        };
        let res = connector.call_tool(db, tool_name, args).await?;
        if res.is_error {
            let truncated: String = res.text.chars().take(4000).collect();
            return Err(format!(
                "UPSTREAM_TOOL_ERROR [{server_id}::{tool_name}]: {truncated}"
            ));
        }
        Ok(res.text)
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
            let connector = Arc::new(UpstreamConnector::new(cfg));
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
            let connector = Arc::new(UpstreamConnector::new(cfg));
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
                let connector = Arc::new(UpstreamConnector::new(cfg));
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
}
