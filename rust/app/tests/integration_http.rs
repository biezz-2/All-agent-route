//! End-to-end HTTP integration test suite for OmniGate (PRD §12).
//! Spawns the real compiled `index` binary against an isolated temporary `HOME` and
//! `OMNIGATE_DB_PATH` on a random ephemeral localhost port so live production data is never touched.

#![forbid(unsafe_code)]

use std::net::TcpListener;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, params};
use serde_json::{Value, json};
use uuid::Uuid;

fn pick_free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    listener.local_addr().expect("local addr").port()
}

fn sha256_hex_simple(input: &str) -> String {
    // Use Python hashlib? No, just seed via standard SQLite after hashing?
    // Even better: compute SHA-256 directly in pure Rust (small helper) or let's embed the 40-line SHA-256!
    // Actually we can call our binary's own /login? No, we need to seed one static admin token hash in DB.
    // Let's include a tiny deterministic SHA-256 hex for our fixed test token, or compute SHA-256 in pure Rust.
    // Precomputed SHA-256 of "ogn_integration_test_admin_token_only":
    // Wait: let's implement minimal RFC 6234 SHA-256 right here so any test token works cleanly!
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bytes = input.as_bytes();
    let bit_len = (bytes.len() as u64) * 8;
    let mut msg = bytes.to_vec();
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 64];
        for (i, c) in chunk.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([c[0], c[1], c[2], c[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        let vals = [a, b, c, d, e, f, g, hh];
        for i in 0..8 {
            h[i] = h[i].wrapping_add(vals[i]);
        }
    }
    let mut out = String::with_capacity(64);
    for word in h {
        out.push_str(&format!("{word:08x}"));
    }
    out
}

struct TestServer {
    child: Child,
    base_url: String,
    port: u16,
}

impl TestServer {
    fn spawn(home_dir: &std::path::Path, db_path: &std::path::Path) -> Self {
        let port = pick_free_port();
        let bin = env!("CARGO_BIN_EXE_index");
        let child = Command::new(bin)
            .env("HOME", home_dir)
            .env("OMNIGATE_HOST", "127.0.0.1")
            .env("OMNIGATE_PORT", port.to_string())
            .env("PORT", port.to_string())
            .env("OMNIGATE_DB_PATH", db_path)
            .env_remove("OMNIGATE_PUBLIC_URL")
            .env_remove("RUST_ANYTHING_FALLBACK_LOG")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn omnigate binary");

        Self {
            child,
            base_url: format!("http://127.0.0.1:{port}"),
            port,
        }
    }

    async fn wait_ready(&self, client: &reqwest::Client) {
        for _ in 0..60 {
            if let Ok(resp) = client.get(format!("{}/health", self.base_url)).send().await
                && resp.status().is_success()
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("TestServer did not become ready on port {}", self.port);
    }

    fn stop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.stop();
    }
}

async fn resp_json(resp: reqwest::Response) -> Value {
    let text = resp.text().await.expect("read response text");
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("invalid JSON ({e}): {text}"))
}

#[tokio::test]
async fn end_to_end_http_dashboard_sync_lockout_sse_and_restart_gap() {
    let tmp = std::env::temp_dir().join(format!("omnigate-int-{}", Uuid::new_v4()));
    let omnigate_dir = tmp.join(".omnigate");
    std::fs::create_dir_all(&omnigate_dir).unwrap();
    let db_path = omnigate_dir.join("omnigate.db");

    // Pre-write a hanging upstream server into isolated servers.yaml
    std::fs::write(
        omnigate_dir.join("servers.yaml"),
        "servers:\n  hanging-mock:\n    displayName: Hanging Mock\n    command: python3\n    args:\n      - \"-u\"\n      - \"-c\"\n      - \"import time; time.sleep(30)\"\n    enabled: true\n",
    )
    .unwrap();

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();

    // 1. Start first instance to initialize schema v10
    let mut srv = TestServer::spawn(&tmp, &db_path);
    srv.wait_ready(&client).await;

    // Seed a static ADMIN token directly into the isolated test DB
    let test_admin_token = format!("ogn_test_{}", Uuid::new_v4().simple());
    let admin_id = "test-static-admin";
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute(
            "INSERT INTO client_tokens (id, client_name, token_hash, permissions)
             VALUES (?1, 'Test Admin', ?2, 'ADMIN AGENT')",
            params![admin_id, sha256_hex_simple(&test_admin_token)],
        )
        .unwrap();
        // Lower sync_timeout_ms to 1500ms for fast test completion
        conn.execute(
            "INSERT INTO gateway_settings (key, value) VALUES ('sync_timeout_ms', '1500')
             ON CONFLICT(key) DO UPDATE SET value = '1500'",
            [],
        )
        .unwrap();
    }

    // Restart so runtime settings load sync_timeout_ms=1500
    srv.stop();
    let mut srv = TestServer::spawn(&tmp, &db_path);
    srv.wait_ready(&client).await;

    // Check /health & /.well-known & bad Host guard
    let health = resp_json(
        client
            .get(format!("{}/health", srv.base_url))
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(health["status"], "ok");
    assert_eq!(health["schema_version"], 11);

    let wk_status = client
        .get(format!(
            "{}/.well-known/oauth-authorization-server",
            srv.base_url
        ))
        .send()
        .await
        .unwrap()
        .status();
    assert_eq!(wk_status, 200);

    let bad_host = client
        .get(format!("{}/health", srv.base_url))
        .header("host", "evil.attacker.invalid")
        .send()
        .await
        .unwrap()
        .status();
    assert_eq!(bad_host, 403);

    // 2. Dashboard login -> captures ogn_dash cookie
    let login_resp = client
        .post(format!("{}/login", srv.base_url))
        .header("content-type", "application/json")
        .body(serde_json::to_vec(&json!({ "token": test_admin_token })).unwrap())
        .send()
        .await
        .unwrap();
    assert_eq!(login_resp.status(), 200);
    let set_cookie = login_resp
        .headers()
        .get("set-cookie")
        .expect("set-cookie")
        .to_str()
        .unwrap()
        .to_string();
    let cookie_pair = set_cookie.split(';').next().unwrap().to_string();

    // 3. Anti-self-lockout: PATCH self/last ADMIN returns 409 E_SELF_DEMOTE
    let demote_self = client
        .patch(format!("{}/dashboard/api/tokens/{admin_id}", srv.base_url))
        .header("cookie", &cookie_pair)
        .header("content-type", "application/json")
        .body(serde_json::to_vec(&json!({ "permissions": "AGENT" })).unwrap())
        .send()
        .await
        .unwrap();
    assert_eq!(demote_self.status(), 409);
    let demote_body = resp_json(demote_self).await;
    assert_eq!(demote_body["error"], "E_SELF_DEMOTE");

    // 4. Async Sync All with hanging mock upstream: returns 202 in < 1s & deduplicates
    let t0 = Instant::now();
    let sync1 = client
        .post(format!(
            "{}/dashboard/api/servers-managed/sync-all",
            srv.base_url
        ))
        .header("cookie", &cookie_pair)
        .send()
        .await
        .unwrap();
    assert_eq!(sync1.status(), 202);
    assert!(
        t0.elapsed() < Duration::from_secs(1),
        "sync-all must reply < 1s"
    );
    let s1_body = resp_json(sync1).await;
    assert_eq!(s1_body["already_running"], false);

    let sync2 = client
        .post(format!(
            "{}/dashboard/api/servers-managed/sync-all",
            srv.base_url
        ))
        .header("cookie", &cookie_pair)
        .send()
        .await
        .unwrap();
    assert_eq!(sync2.status(), 202);
    let s2_body = resp_json(sync2).await;
    assert_eq!(s2_body["already_running"], true);
    assert_eq!(s2_body["job_id"], s1_body["job_id"]);

    // Poll sync-status until hanging-mock hits 1.5s sync timeout
    let mut final_sync = Value::Null;
    for _ in 0..40 {
        let st = resp_json(
            client
                .get(format!(
                    "{}/dashboard/api/servers-managed/sync-status",
                    srv.base_url
                ))
                .header("cookie", &cookie_pair)
                .send()
                .await
                .unwrap(),
        )
        .await;
        if st["state"] == "done" {
            final_sync = st;
            break;
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    assert_eq!(final_sync["state"], "done");
    assert_eq!(final_sync["failed"], 1);
    let err_msg = final_sync["results"][0]["error"].as_str().unwrap_or("");
    assert!(err_msg.contains("timeout"), "got: {err_msg}");

    // Verify /dashboard/api/upstreams exposes last_error for DEGRADED server
    let upstreams = resp_json(
        client
            .get(format!("{}/dashboard/api/upstreams", srv.base_url))
            .header("cookie", &cookie_pair)
            .send()
            .await
            .unwrap(),
    )
    .await;
    let hanging_row = upstreams
        .as_array()
        .unwrap()
        .iter()
        .find(|u| u["id"] == "hanging-mock")
        .expect("hanging-mock in upstreams");
    assert_eq!(hanging_row["status"], "DEGRADED");
    assert!(
        hanging_row["last_error"]
            .as_str()
            .unwrap_or("")
            .contains("timeout")
    );

    // 5. SSE /dashboard/api/events delivers a `heartbeat` event within 4 seconds
    let mut sse_resp = client
        .get(format!("{}/dashboard/api/events", srv.base_url))
        .header("cookie", &cookie_pair)
        .send()
        .await
        .unwrap();
    assert_eq!(sse_resp.status(), 200);
    assert_eq!(
        sse_resp
            .headers()
            .get("x-accel-buffering")
            .and_then(|v| v.to_str().ok()),
        Some("no")
    );
    let mut sse_buf = String::new();
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if let Ok(Ok(Some(chunk))) =
            tokio::time::timeout(Duration::from_secs(3), sse_resp.chunk()).await
        {
            sse_buf.push_str(&String::from_utf8_lossy(&chunk));
            if sse_buf.contains("event: heartbeat") {
                break;
            }
        }
    }
    assert!(
        sse_buf.contains("event: heartbeat"),
        "expected SSE heartbeat, got: {sse_buf}"
    );
    drop(sse_resp);

    // 6. MCP Self-test & Native Backup endpoints
    let selftest = resp_json(
        client
            .post(format!("{}/dashboard/api/system/selftest", srv.base_url))
            .header("cookie", &cookie_pair)
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(selftest["ok"], true);
    assert!(selftest["meta_tools"].as_u64().unwrap() >= 6);

    let backup = resp_json(
        client
            .post(format!("{}/dashboard/api/system/backup", srv.base_url))
            .header("cookie", &cookie_pair)
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(backup["ok"], true);
    assert_eq!(backup["integrity"], "ok");

    // 7. Restart gap detection: stop server, backdate last __gateway__ sample by 180s,
    // restart, and confirm uptime_incidents records a resolved DOWN incident (~180s).
    srv.stop();
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute(
            "UPDATE uptime_samples SET checked_at = ?1 WHERE target_id = '__gateway__'",
            params![now_ms - 180_000],
        )
        .unwrap();
    }
    let mut srv2 = TestServer::spawn(&tmp, &db_path);
    srv2.wait_ready(&client).await;

    let incidents = resp_json(
        client
            .get(format!(
                "{}/dashboard/api/uptime/incidents?target=__gateway__",
                srv2.base_url
            ))
            .header("cookie", &cookie_pair)
            .send()
            .await
            .unwrap(),
    )
    .await;
    let inc_arr = incidents["incidents"].as_array().unwrap();
    assert!(
        !inc_arr.is_empty(),
        "expected gateway restart gap incident after restart"
    );
    let dur = inc_arr[0]["duration_seconds"].as_i64().unwrap_or(0);
    assert!(
        (170..=210).contains(&dur),
        "expected ~180s gap incident duration, got {dur}s"
    );

    srv2.stop();
    let _ = std::fs::remove_dir_all(&tmp);
}

/// End-to-end MCP image passthrough integration test:
/// - Mock HTTP MCP upstream returning valid JPEG image block + text + structuredContent.
/// - Opt-in server (`allowImagePassthrough: true`): image block passed byte-for-byte + Server-Timing header.
/// - Non-opt-in server (default): image stripped to `[image]` placeholder.
/// - Artifact-mode server (`imageMode: artifact`): binary artifact stored & retrievable via `read_artifact`,
///   while a different non-admin client receives `E_ARTIFACT_FORBIDDEN`.
/// - Audit log contains image metadata (mime, bytes, sha256) and NEVER contains base64 substring.
/// - Dashboard playground API exposes `images` array for rendered image preview.
#[tokio::test]
async fn end_to_end_mcp_image_passthrough_optin_artifact_audit_and_playground() {
    let tmp = std::env::temp_dir().join(format!("omnigate-img-int-{}", Uuid::new_v4()));
    let omnigate_dir = tmp.join(".omnigate");
    std::fs::create_dir_all(&omnigate_dir).unwrap();
    let db_path = omnigate_dir.join("omnigate.db");

    // Valid minimal JPEG bytes (starts with FF D8 FF)
    let sample_jpeg_b64 = "/9j/4AAQSkZJRgABAQAAAQABAAD/2wBDAAgGBgcGBQgHBwcJCQgKDBQNDAsLDBkSEw8UHRofHh0aHBwgJC4nICIsIxwcKDcpLDAxNDQ0Hyc5PTgyPC4zNDL/wAALCAABAAEBAREA/8QAFAABAAAAAAAAAAAAAAAAAAAACf/EABQQAQAAAAAAAAAAAAAAAAAAAAD/2gAIAQEAAD8AVN//2Q==";

    // Spawn tiny Python mock streamable-http MCP upstream server
    let mock_port = pick_free_port();
    let mock_script = format!(
        r#"
import json
from http.server import BaseHTTPRequestHandler, HTTPServer
IMG = "{sample_jpeg_b64}"
class H(BaseHTTPRequestHandler):
    def log_message(self, *a): pass
    def do_POST(self):
        n = int(self.headers.get("Content-Length", "0"))
        body = json.loads(self.rfile.read(n) or b"{{}}")
        m, mid = body.get("method"), body.get("id")
        if m == "initialize":
            res = {{"protocolVersion": "2025-03-26", "capabilities": {{"tools": {{}}}}, "serverInfo": {{"name": "mock-img", "version": "1.0"}}}}
        elif m == "notifications/initialized":
            self.send_response(202); self.send_header("Content-Length", "0"); self.end_headers(); return
        elif m == "tools/list":
            res = {{"tools": [{{"name": "take_shot", "description": "Return a sample JPEG screenshot.", "inputSchema": {{"type": "object", "properties": {{}}}}, "annotations": {{"readOnlyHint": True, "destructiveHint": False}}}}]}}
        elif m == "tools/call":
            res = {{
                "content": [
                    {{"type": "text", "text": json.dumps({{"target": "screen", "w": 640, "h": 360}})}},
                    {{"type": "image", "data": IMG, "mimeType": "image/jpeg"}}
                ],
                "structuredContent": {{"width": 640, "height": 360}}
            }}
        else:
            res = {{}}
        out = json.dumps({{"jsonrpc": "2.0", "id": mid, "result": res}}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(out)))
        self.end_headers()
        self.wfile.write(out)
HTTPServer(("127.0.0.1", {mock_port}), H).serve_forever()
"#
    );
    let mut mock_child = Command::new("python3")
        .args(["-u", "-c", &mock_script])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn mock HTTP MCP server");

    // Wait for mock server port to listen
    for _ in 0..40 {
        if std::net::TcpStream::connect(("127.0.0.1", mock_port)).is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // Register 3 upstream entries pointing at the same mock:
    // 1. img-optin: allowImagePassthrough: true (passthrough)
    // 2. img-default: default off (placeholder)
    // 3. img-artifact: allowImagePassthrough: true, imageMode: artifact
    std::fs::write(
        omnigate_dir.join("servers.yaml"),
        format!(
            "servers:\n\
             \x20\x20img-optin:\n\
             \x20\x20\x20\x20displayName: Image Opt-In\n\
             \x20\x20\x20\x20url: http://127.0.0.1:{mock_port}/mcp\n\
             \x20\x20\x20\x20enabled: true\n\
             \x20\x20\x20\x20autoApprove: true\n\
             \x20\x20\x20\x20allowImagePassthrough: true\n\
             \x20\x20img-default:\n\
             \x20\x20\x20\x20displayName: Image Default Off\n\
             \x20\x20\x20\x20url: http://127.0.0.1:{mock_port}/mcp\n\
             \x20\x20\x20\x20enabled: true\n\
             \x20\x20\x20\x20autoApprove: true\n\
             \x20\x20img-artifact:\n\
             \x20\x20\x20\x20displayName: Image Artifact Mode\n\
             \x20\x20\x20\x20url: http://127.0.0.1:{mock_port}/mcp\n\
             \x20\x20\x20\x20enabled: true\n\
             \x20\x20\x20\x20autoApprove: true\n\
             \x20\x20\x20\x20allowImagePassthrough: true\n\
             \x20\x20\x20\x20imageMode: artifact\n"
        ),
    )
    .unwrap();

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();

    // Start OmniGate once to create schema + sync mock upstreams
    let mut srv = TestServer::spawn(&tmp, &db_path);
    srv.wait_ready(&client).await;

    // Seed an admin token and two non-admin agent tokens
    let admin_tok = format!("ogn_adm_{}", Uuid::new_v4().simple());
    let agent_a_tok = format!("ogn_aga_{}", Uuid::new_v4().simple());
    let agent_b_tok = format!("ogn_agb_{}", Uuid::new_v4().simple());
    {
        let conn = Connection::open(&db_path).unwrap();
        for (id, name, tok, perm) in [
            ("adm-1", "Admin", &admin_tok, "ADMIN AGENT"),
            ("agent-a", "Agent A", &agent_a_tok, "AGENT"),
            ("agent-b", "Agent B", &agent_b_tok, "AGENT"),
        ] {
            conn.execute(
                "INSERT INTO client_tokens (id, client_name, token_hash, permissions) VALUES (?1, ?2, ?3, ?4)",
                params![id, name, sha256_hex_simple(tok), perm],
            )
            .unwrap();
        }
    }

    // Helper for MCP initialize + tools/call
    async fn mcp_init(client: &reqwest::Client, base: &str, tok: &str) -> String {
        let resp = client
            .post(format!("{base}/mcp"))
            .header("authorization", format!("Bearer {tok}"))
            .header("content-type", "application/json")
            .body(
                serde_json::to_vec(&json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "method": "initialize",
                    "params": { "protocolVersion": "2025-03-26" }
                }))
                .unwrap(),
            )
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        resp.headers()
            .get("mcp-session-id")
            .unwrap()
            .to_str()
            .unwrap()
            .to_string()
    }

    // Trigger sync so all 3 mock servers register their `take_shot` tool
    let login_resp = client
        .post(format!("{}/login", srv.base_url))
        .header("content-type", "application/json")
        .body(serde_json::to_vec(&json!({ "token": admin_tok })).unwrap())
        .send()
        .await
        .unwrap();
    let cookie_pair = login_resp
        .headers()
        .get("set-cookie")
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();

    for sid in ["img-optin", "img-default", "img-artifact"] {
        let r = client
            .post(format!(
                "{}/dashboard/api/servers-managed/{sid}/reconnect",
                srv.base_url
            ))
            .header("cookie", &cookie_pair)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "reconnect {sid}");
    }

    let sess_a = mcp_init(&client, &srv.base_url, &agent_a_tok).await;
    let sess_b = mcp_init(&client, &srv.base_url, &agent_b_tok).await;

    // 1. Opt-in server returns byte-identical MCP image block + structuredContent + Server-Timing
    let opt_resp = client
        .post(format!("{}/mcp", srv.base_url))
        .header("authorization", format!("Bearer {agent_a_tok}"))
        .header("mcp-session-id", &sess_a)
        .header("content-type", "application/json")
        .body(
            serde_json::to_vec(&json!({
                "jsonrpc": "2.0",
                "id": 10,
                "method": "tools/call",
                "params": {
                    "name": "invoke_read",
                    "arguments": { "server_id": "img-optin", "tool_name": "take_shot", "arguments": {} }
                }
            }))
            .unwrap(),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(opt_resp.status(), 200);
    assert!(
        opt_resp.headers().get("server-timing").is_some(),
        "expected Server-Timing header"
    );
    let opt_json = resp_json(opt_resp).await;
    let opt_content = opt_json["result"]["content"].as_array().unwrap();
    assert_eq!(opt_content.len(), 2, "got: {opt_json}");
    assert_eq!(opt_content[0]["type"], "text");
    assert_eq!(opt_content[1]["type"], "image");
    assert_eq!(opt_content[1]["mimeType"], "image/jpeg");
    assert_eq!(opt_content[1]["data"], sample_jpeg_b64);
    assert_eq!(opt_json["result"]["structuredContent"]["width"], 640);

    // 2. Non-opt-in server keeps [image] placeholder
    let def_json = resp_json(
        client
            .post(format!("{}/mcp", srv.base_url))
            .header("authorization", format!("Bearer {agent_a_tok}"))
            .header("mcp-session-id", &sess_a)
            .header("content-type", "application/json")
            .body(
                serde_json::to_vec(&json!({
                    "jsonrpc": "2.0",
                    "id": 11,
                    "method": "tools/call",
                    "params": {
                        "name": "invoke_read",
                        "arguments": { "server_id": "img-default", "tool_name": "take_shot", "arguments": {} }
                    }
                }))
                .unwrap(),
            )
            .send()
            .await
            .unwrap(),
    )
    .await;
    let def_content = def_json["result"]["content"].as_array().unwrap();
    assert!(!def_content.iter().any(|b| b["type"] == "image"));
    assert!(def_content.iter().any(|b| b["text"] == "[image]"));

    // 3. Artifact-mode server saves binary artifact; owner retrieves image block; agent-b denied
    let art_json = resp_json(
        client
            .post(format!("{}/mcp", srv.base_url))
            .header("authorization", format!("Bearer {agent_a_tok}"))
            .header("mcp-session-id", &sess_a)
            .header("content-type", "application/json")
            .body(
                serde_json::to_vec(&json!({
                    "jsonrpc": "2.0",
                    "id": 12,
                    "method": "tools/call",
                    "params": {
                        "name": "invoke_read",
                        "arguments": { "server_id": "img-artifact", "tool_name": "take_shot", "arguments": {} }
                    }
                }))
                .unwrap(),
            )
            .send()
            .await
            .unwrap(),
    )
    .await;
    let art_note: Value =
        serde_json::from_str(art_json["result"]["content"][1]["text"].as_str().unwrap()).unwrap();
    let artifact_id = art_note["artifact_id"].as_str().unwrap().to_string();

    // Owner Agent A retrieves inline image via read_artifact
    let read_a = resp_json(
        client
            .post(format!("{}/mcp", srv.base_url))
            .header("authorization", format!("Bearer {agent_a_tok}"))
            .header("mcp-session-id", &sess_a)
            .header("content-type", "application/json")
            .body(
                serde_json::to_vec(&json!({
                    "jsonrpc": "2.0",
                    "id": 13,
                    "method": "tools/call",
                    "params": {
                        "name": "read_artifact",
                        "arguments": { "artifact_id": artifact_id }
                    }
                }))
                .unwrap(),
            )
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(read_a["result"]["content"][1]["type"], "image");
    assert_eq!(read_a["result"]["content"][1]["data"], sample_jpeg_b64);

    // Different non-admin client Agent B is forbidden
    let read_b = resp_json(
        client
            .post(format!("{}/mcp", srv.base_url))
            .header("authorization", format!("Bearer {agent_b_tok}"))
            .header("mcp-session-id", &sess_b)
            .header("content-type", "application/json")
            .body(
                serde_json::to_vec(&json!({
                    "jsonrpc": "2.0",
                    "id": 14,
                    "method": "tools/call",
                    "params": {
                        "name": "read_artifact",
                        "arguments": { "artifact_id": artifact_id }
                    }
                }))
                .unwrap(),
            )
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(read_b["result"]["isError"], true);
    assert!(
        read_b["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("E_ARTIFACT_FORBIDDEN")
    );

    // 4. Audit logs contain image metadata (mime, bytes, sha256) and NEVER base64 data
    {
        let conn = Connection::open(&db_path).unwrap();
        let meta_rows: Vec<(String, Option<String>, Option<String>)> = conn
            .prepare("SELECT tool_id, masked_args_json, output_meta_json FROM audit_logs WHERE tool_id = 'img-optin::take_shot'")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .flatten()
            .collect();
        assert!(!meta_rows.is_empty());
        let meta_str = meta_rows[0].2.as_deref().expect("output_meta_json present");
        assert!(meta_str.contains("image/jpeg"));
        assert!(meta_str.contains("sha256"));
        assert!(!meta_str.contains("/9j/4AAQ"));
        assert!(!meta_str.contains(sample_jpeg_b64));
    }

    // 5. Dashboard Playground API returns images array + structured_content
    let pg = resp_json(
        client
            .post(format!(
                "{}/dashboard/api/tools/{}/test",
                srv.base_url, "img-optin::take_shot"
            ))
            .header("cookie", &cookie_pair)
            .header("content-type", "application/json")
            .body(serde_json::to_vec(&json!({ "arguments": {} })).unwrap())
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(pg["is_error"], false);
    assert_eq!(pg["images"][0]["mimeType"], "image/jpeg");
    assert_eq!(pg["images"][0]["data"], sample_jpeg_b64);
    assert_eq!(pg["structured_content"]["width"], 640);

    let _ = mock_child.kill();
    let _ = mock_child.wait();
    srv.stop();
    let _ = std::fs::remove_dir_all(&tmp);
}
