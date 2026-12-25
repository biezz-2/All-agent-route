//! Wave 3 + Wave 4 port of full OAuth 2.0 Authorization Server (RFC 6749/7591/7636/9728)
//! from `src/transport/oauth.ts`, including DCR, Consent HTML + CSRF, PKCE S256, and `/token`.

#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::Response;
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use serde_json::{Value, json};
use url::Url;
use uuid::Uuid;

use crate::dashboard;
use crate::guards::json_serialize_response;
use crate::security::sha256_hex;

const ACCESS_TOKEN_TTL_MS: i64 = 60 * 60 * 1000; // 3600s
const REFRESH_TOKEN_TTL_MS: i64 = 30 * 24 * 60 * 60 * 1000; // 30 days
const AUTH_CODE_TTL_MS: i64 = 5 * 60 * 1000; // 5 min
const CONSENT_TTL_MS: i64 = 5 * 60 * 1000;

#[derive(Serialize)]
pub struct OAuthAsMetadata {
    pub issuer: String,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub registration_endpoint: String,
    pub response_types_supported: [&'static str; 1],
    pub grant_types_supported: [&'static str; 3],
    pub code_challenge_methods_supported: [&'static str; 1],
    pub token_endpoint_auth_methods_supported: [&'static str; 3],
    pub scopes_supported: [&'static str; 1],
    pub token_endpoint_auth_signing_alg_values_supported: [&'static str; 1],
}

#[derive(Serialize)]
pub struct OAuthProtectedResourceMetadata {
    pub resource: String,
    pub authorization_servers: [String; 1],
    pub bearer_methods_supported: [&'static str; 1],
    pub scopes_supported: [&'static str; 1],
}

#[derive(Serialize)]
struct OAuthErrorBody<'a> {
    error: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    error_description: Option<&'a str>,
}

fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn random_token(prefix: &str) -> String {
    format!(
        "{prefix}{}{}",
        Uuid::new_v4().simple(),
        Uuid::new_v4().simple()
    )
}

fn hex_to_bytes(hex: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(hex.len() / 2);
    let bytes = hex.as_bytes();
    let mut i = 0;
    while i + 1 < bytes.len() {
        let hi = (bytes[i] as char).to_digit(16).unwrap_or(0);
        let lo = (bytes[i + 1] as char).to_digit(16).unwrap_or(0);
        out.push(((hi << 4) | lo) as u8);
        i += 2;
    }
    out
}

pub(crate) fn base64url_encode(data: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    let mut i = 0;
    while i < data.len() {
        let b0 = data[i];
        let b1 = if i + 1 < data.len() { data[i + 1] } else { 0 };
        let b2 = if i + 2 < data.len() { data[i + 2] } else { 0 };
        out.push(TABLE[(b0 >> 2) as usize] as char);
        out.push(TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
        if i + 1 < data.len() {
            out.push(TABLE[(((b1 & 0x0f) << 2) | (b2 >> 6)) as usize] as char);
        }
        if i + 2 < data.len() {
            out.push(TABLE[(b2 & 0x3f) as usize] as char);
        }
        i += 3;
    }
    out
}

fn base64_decode(input: &str) -> Option<Vec<u8>> {
    let mut buf = 0u32;
    let mut bits = 0u8;
    let mut out = Vec::with_capacity((input.len() * 3) / 4);
    for b in input.bytes() {
        if b == b'=' || b.is_ascii_whitespace() {
            continue;
        }
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return None,
        };
        buf = (buf << 6) | u32::from(val);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xff) as u8);
        }
    }
    Some(out)
}

pub fn pkce_s256(verifier: &str) -> String {
    let digest_hex = sha256_hex(verifier.as_bytes());
    let digest_bytes = hex_to_bytes(&digest_hex);
    base64url_encode(&digest_bytes)
}

fn ct_eq(a: &str, b: &str) -> bool {
    let ba = a.as_bytes();
    let bb = b.as_bytes();
    if ba.len() != bb.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in ba.iter().zip(bb.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

pub fn oauth_error(status: StatusCode, error: &str, description: Option<&str>) -> Response {
    json_serialize_response(
        status,
        &OAuthErrorBody {
            error,
            error_description: description,
        },
    )
}

pub fn protected_resource_metadata_url(issuer: &str) -> String {
    format!(
        "{}/.well-known/oauth-protected-resource/mcp",
        issuer.trim_end_matches('/')
    )
}

pub fn build_as_metadata(issuer: &str) -> OAuthAsMetadata {
    let base = issuer.trim_end_matches('/');
    OAuthAsMetadata {
        issuer: base.to_string(),
        authorization_endpoint: format!("{base}/authorize"),
        token_endpoint: format!("{base}/token"),
        registration_endpoint: format!("{base}/register"),
        response_types_supported: ["code"],
        grant_types_supported: ["authorization_code", "client_credentials", "refresh_token"],
        code_challenge_methods_supported: ["S256"],
        token_endpoint_auth_methods_supported: [
            "client_secret_post",
            "client_secret_basic",
            "none",
        ],
        scopes_supported: ["agent"],
        token_endpoint_auth_signing_alg_values_supported: ["none"],
    }
}

pub fn build_protected_resource_metadata(issuer: &str) -> OAuthProtectedResourceMetadata {
    let base = issuer.trim_end_matches('/');
    OAuthProtectedResourceMetadata {
        resource: format!("{base}/mcp"),
        authorization_servers: [base.to_string()],
        bearer_methods_supported: ["header"],
        scopes_supported: ["agent"],
    }
}

pub fn is_allowed_redirect_uri(uri: &str) -> bool {
    let Ok(u) = Url::parse(uri) else {
        return false;
    };
    if u.scheme() != "http" {
        return true;
    }
    let Some(host) = u.host_str() else {
        return false;
    };
    let h = host.to_ascii_lowercase();
    h == "localhost" || h == "127.0.0.1" || h == "[::1]" || h == "::1" || h.ends_with(".localhost")
}

#[derive(Debug, Clone)]
pub struct OAuthClient {
    pub client_id: String,
    pub client_name: String,
    pub secret_hash: Option<String>,
    pub redirect_uris: Option<Vec<String>>,
    pub grant_types: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct AuthorizeParams {
    pub client_id: String,
    pub client: OAuthClient,
    pub redirect_uri: String,
    pub response_type: String,
    pub state: Option<String>,
    pub scope: Option<String>,
    pub code_challenge: String,
    pub code_challenge_method: String,
}

impl AuthorizeParams {
    fn fingerprint(&self) -> String {
        let arr = json!([
            self.client_id,
            self.redirect_uri,
            self.response_type,
            self.state.as_deref().unwrap_or(""),
            self.scope.as_deref().unwrap_or(""),
            self.code_challenge,
            self.code_challenge_method,
        ]);
        sha256_hex(arr.to_string().as_bytes())
    }
}

#[derive(Clone, Default)]
pub struct ConsentStore {
    tokens: Arc<Mutex<HashMap<String, (String, i64, String)>>>,
}

impl ConsentStore {
    pub fn issue(&self, params: &AuthorizeParams) -> String {
        let now = now_epoch_ms();
        let csrf = random_token("csrf_");
        if let Ok(mut map) = self.tokens.lock() {
            map.retain(|_, (_, exp, _)| *exp > now);
            if map.len() > 10_000 {
                map.clear();
            }
            map.insert(
                csrf.clone(),
                (
                    params.client_id.clone(),
                    now + CONSENT_TTL_MS,
                    params.fingerprint(),
                ),
            );
        }
        csrf
    }

    pub fn consume(&self, csrf: &str, params: &AuthorizeParams) -> bool {
        let Ok(mut map) = self.tokens.lock() else {
            return false;
        };
        let Some((cid, exp, fp)) = map.remove(csrf) else {
            return false;
        };
        exp > now_epoch_ms() && cid == params.client_id && ct_eq(&fp, &params.fingerprint())
    }
}

fn parse_static_clients() -> HashMap<String, (String, String)> {
    let mut map = HashMap::new();
    let raw = std::env::var("OMNIGATE_OAUTH_CLIENTS").unwrap_or_default();
    for entry in raw.split(',') {
        let trimmed = entry.trim();
        if let Some((id, secret)) = trimmed.split_once(':') {
            let id = id.trim();
            let secret = secret.trim();
            if !id.is_empty() && !secret.is_empty() {
                map.insert(id.to_string(), (secret.to_string(), format!("env:{id}")));
            }
        }
    }
    map
}

pub fn lookup_client(conn: &Connection, client_id: &str) -> Option<OAuthClient> {
    let statics = parse_static_clients();
    if let Some((secret, name)) = statics.get(client_id) {
        return Some(OAuthClient {
            client_id: client_id.to_string(),
            client_name: name.clone(),
            secret_hash: Some(sha256_hex(secret.as_bytes())),
            redirect_uris: None,
            grant_types: vec![
                "authorization_code".into(),
                "client_credentials".into(),
                "refresh_token".into(),
            ],
        });
    }

    let row: Option<(
        String,
        Option<String>,
        Option<String>,
        String,
        Option<String>,
    )> = conn
        .query_row(
            "SELECT client_id, client_secret_hash, client_name, redirect_uris, grant_types
             FROM oauth_clients WHERE client_id = ?1",
            params![client_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()
        .ok()
        .flatten();

    let (cid, secret_hash, client_name, redirect_uris_json, grant_types_raw) = row?;
    let redirect_uris: Vec<String> = serde_json::from_str::<Value>(&redirect_uris_json)
        .ok()
        .and_then(|v| v.as_array().cloned())
        .map(|arr| {
            arr.into_iter()
                .filter_map(|x| x.as_str().map(ToString::to_string))
                .collect()
        })
        .unwrap_or_default();
    let grant_types: Vec<String> = grant_types_raw
        .as_deref()
        .unwrap_or("authorization_code,client_credentials,refresh_token")
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect();

    Some(OAuthClient {
        client_id: cid.clone(),
        client_name: client_name.filter(|s| !s.is_empty()).unwrap_or(cid),
        secret_hash,
        redirect_uris: Some(redirect_uris),
        grant_types,
    })
}

fn verify_client_secret(client: &OAuthClient, secret: Option<&str>) -> bool {
    let Some(ref expected_hash) = client.secret_hash else {
        return true;
    };
    let Some(sec) = secret else {
        return false;
    };
    ct_eq(&sha256_hex(sec.as_bytes()), expected_hash)
}

fn extract_client_auth(
    headers: &HeaderMap,
    body: &HashMap<String, String>,
) -> (Option<String>, Option<String>) {
    if let Some(auth) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        && let Some(b64) = auth.strip_prefix("Basic ")
        && let Some(decoded) = base64_decode(b64.trim())
        && let Ok(text) = String::from_utf8(decoded)
        && let Some((id, sec)) = text.split_once(':')
    {
        return (Some(id.to_string()), Some(sec.to_string()));
    }
    (
        body.get("client_id").cloned().filter(|s| !s.is_empty()),
        body.get("client_secret").cloned().filter(|s| !s.is_empty()),
    )
}

fn valid_pkce_challenge(s: &str) -> bool {
    let len = s.len();
    (43..=128).contains(&len)
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~'))
}

pub fn handle_register(conn: &Connection, headers: &HeaderMap, body_bytes: &[u8]) -> Response {
    let dcr_enabled = std::env::var("OMNIGATE_OAUTH_DCR").as_deref() == Ok("true");
    handle_register_with_dcr(conn, headers, body_bytes, dcr_enabled)
}

pub fn handle_register_with_dcr(
    conn: &Connection,
    headers: &HeaderMap,
    body_bytes: &[u8],
    dcr_enabled: bool,
) -> Response {
    if !dcr_enabled {
        return oauth_error(
            StatusCode::FORBIDDEN,
            "registration_disabled",
            Some("Dynamic client registration is disabled."),
        );
    }

    if let Ok(dcr_token) = std::env::var("OMNIGATE_OAUTH_DCR_TOKEN")
        && !dcr_token.is_empty()
    {
        let bearer_ok = headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .map(str::trim)
            .is_some_and(|b| ct_eq(&sha256_hex(b.as_bytes()), &sha256_hex(dcr_token.as_bytes())));
        let session_ok = dashboard::get_dashboard_session(conn, headers).is_some();
        if !bearer_ok && !session_ok {
            return oauth_error(
                StatusCode::UNAUTHORIZED,
                "invalid_client",
                Some("DCR requires a valid Bearer token or an admin dashboard session."),
            );
        }
    }

    let input: Value = serde_json::from_slice(body_bytes).unwrap_or(Value::Null);
    let redirect_uris: Vec<String> = input
        .get("redirect_uris")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default();
    if redirect_uris.is_empty() {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_redirect_uri",
            Some("redirect_uris must be a non-empty array of URIs."),
        );
    }
    for uri in &redirect_uris {
        if !is_allowed_redirect_uri(uri) {
            return oauth_error(
                StatusCode::BAD_REQUEST,
                "invalid_redirect_uri",
                Some("Invalid or disallowed redirect_uri."),
            );
        }
    }

    let client_name = input
        .get("client_name")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("mcp-client")
        .to_string();
    let auth_method = input
        .get("token_endpoint_auth_method")
        .and_then(Value::as_str)
        .filter(|m| matches!(*m, "none" | "client_secret_post" | "client_secret_basic"))
        .unwrap_or("client_secret_post")
        .to_string();
    let grant_types: Vec<String> = input
        .get("grant_types")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(ToString::to_string)
                .collect()
        })
        .filter(|v: &Vec<String>| !v.is_empty())
        .unwrap_or_else(|| vec!["authorization_code".into(), "refresh_token".into()]);

    let client_id = random_token("oc_");
    let client_secret = (auth_method != "none").then(|| random_token("ocs_"));
    let secret_hash = client_secret.as_deref().map(|s| sha256_hex(s.as_bytes()));
    let redirect_json = serde_json::to_string(&redirect_uris).unwrap_or_else(|_| "[]".into());

    if let Err(e) = conn.execute(
        "INSERT INTO oauth_clients (client_id, client_secret_hash, client_name, redirect_uris, grant_types, token_endpoint_auth_method)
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
        return oauth_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "server_error",
            Some(&format!("Failed to persist OAuth client: {e}")),
        );
    }

    let mut body = json!({
        "client_id": client_id,
        "client_id_issued_at": now_epoch_ms() / 1000,
        "client_secret_expires_at": 0,
        "client_name": client_name,
        "redirect_uris": redirect_uris,
        "grant_types": grant_types,
        "token_endpoint_auth_method": auth_method,
        "response_types": ["code"],
    });
    if let Some(sec) = client_secret
        && let Some(obj) = body.as_object_mut()
    {
        obj.insert("client_secret".into(), Value::String(sec));
    }
    json_serialize_response(StatusCode::CREATED, &body)
}

pub fn validate_authorize_query(
    conn: &Connection,
    params_map: &HashMap<String, String>,
) -> Result<AuthorizeParams, Response> {
    let pick = |k: &str| {
        params_map
            .get(k)
            .map(String::as_str)
            .filter(|s| !s.is_empty())
    };
    let Some(client_id) = pick("client_id") else {
        return Err(oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            Some("client_id is required."),
        ));
    };
    let Some(client) = lookup_client(conn, client_id) else {
        return Err(oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_client",
            Some("Unknown client_id."),
        ));
    };
    if pick("response_type") != Some("code") {
        return Err(oauth_error(
            StatusCode::BAD_REQUEST,
            "unsupported_response_type",
            Some("Only response_type=code is supported."),
        ));
    }
    let Some(redirect_uri) = pick("redirect_uri") else {
        return Err(oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            Some("redirect_uri is required."),
        ));
    };
    if !is_allowed_redirect_uri(redirect_uri) {
        return Err(oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            Some("redirect_uri http: hanya diizinkan untuk loopback."),
        ));
    }
    if let Some(ref uris) = client.redirect_uris
        && !uris.iter().any(|u| u == redirect_uri)
    {
        return Err(oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            Some("redirect_uri is not registered for this client."),
        ));
    }
    let method = pick("code_challenge_method").unwrap_or("S256");
    if method != "S256" {
        return Err(oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            Some("code_challenge_method must be S256."),
        ));
    }
    let Some(challenge) = pick("code_challenge") else {
        return Err(oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            Some("code_challenge (PKCE S256, 43-128 char base64url) is required."),
        ));
    };
    if !valid_pkce_challenge(challenge) {
        return Err(oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            Some("code_challenge (PKCE S256, 43-128 char base64url) is required."),
        ));
    }
    Ok(AuthorizeParams {
        client_id: client_id.to_string(),
        client,
        redirect_uri: redirect_uri.to_string(),
        response_type: "code".to_string(),
        state: pick("state").map(ToString::to_string),
        scope: pick("scope").map(ToString::to_string),
        code_challenge: challenge.to_string(),
        code_challenge_method: "S256".to_string(),
    })
}

pub fn consent_html(p: &AuthorizeParams, csrf: &str) -> String {
    let hidden = [
        ("client_id", p.client_id.as_str()),
        ("redirect_uri", p.redirect_uri.as_str()),
        ("response_type", p.response_type.as_str()),
        ("state", p.state.as_deref().unwrap_or("")),
        ("scope", p.scope.as_deref().unwrap_or("")),
        ("code_challenge", p.code_challenge.as_str()),
        ("code_challenge_method", p.code_challenge_method.as_str()),
        ("csrf", csrf),
    ];
    let fields = hidden
        .iter()
        .map(|(k, v)| {
            format!(
                "<input type=\"hidden\" name=\"{k}\" value=\"{}\">",
                html_escape(v)
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        r#"<!DOCTYPE html>
<html lang="en"><head><meta charset="utf-8"><title>OMNIGATE // AUTHORIZE</title>
<style>body{{font-family:monospace;background:#111;color:#f3f0e6;display:grid;place-items:center;min-height:100vh;margin:0}}
.card{{border:2px solid #f3f0e6;padding:32px;max-width:560px;background:#1c1c1b}}
h1{{font-size:20px;letter-spacing:.1em;text-transform:uppercase;margin:0 0 16px}}
dl{{display:grid;grid-template-columns:auto 1fr;gap:6px 16px;font-size:13px}}
dt{{opacity:.6}}dd{{word-break:break-all;margin:0}}
.actions{{display:flex;gap:12px;margin-top:24px}}
button{{font-family:monospace;font-size:13px;font-weight:bold;letter-spacing:.1em;text-transform:uppercase;padding:12px 20px;cursor:pointer;border:2px solid #f3f0e6}}
.approve{{background:#f4f03a;color:#111}}.deny{{background:transparent;color:#f3f0e6}}</style></head>
<body><main class="card">
<h1>Authorize application</h1>
<p>An application requests access to your OmniGate MCP server:</p>
<dl>
<dt>Client</dt><dd>{} (<code>{}</code>)</dd>
<dt>Redirect</dt><dd>{}</dd>
<dt>Scope</dt><dd>{}</dd>
</dl>
<form method="POST" action="/authorize">
{fields}
<div class="actions">
<button type="submit" name="decision" value="approve" class="approve">Approve</button>
<button type="submit" name="decision" value="deny" class="deny">Deny</button>
</div></form>
</main></body></html>"#,
        html_escape(&p.client.client_name),
        html_escape(&p.client_id),
        html_escape(&p.redirect_uri),
        html_escape(p.scope.as_deref().unwrap_or("agent")),
    )
}

pub fn handle_authorize_post(
    conn: &Connection,
    consent: &ConsentStore,
    headers: &HeaderMap,
    body_bytes: &[u8],
) -> Response {
    let body_map = parse_form_or_json_body(headers, body_bytes);
    let params = match validate_authorize_query(conn, &body_map) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    let csrf = body_map.get("csrf").map(String::as_str).unwrap_or("");
    if !consent.consume(csrf, &params) {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            Some("Invalid or expired consent token."),
        );
    }

    let Ok(mut target) = Url::parse(&params.redirect_uri) else {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            Some("Invalid redirect_uri."),
        );
    };
    let decision = body_map.get("decision").map(String::as_str).unwrap_or("");
    if decision != "approve" {
        target
            .query_pairs_mut()
            .append_pair("error", "access_denied");
        if let Some(ref st) = params.state {
            target.query_pairs_mut().append_pair("state", st);
        }
        return redirect_response(target.as_str());
    }

    let code = random_token("oac_");
    let _ = conn.execute(
        "INSERT INTO oauth_codes (code, client_id, redirect_uri, code_challenge, code_challenge_method, scope, expires_at)
         VALUES (?1, ?2, ?3, ?4, 'S256', ?5, ?6)",
        params![
            code,
            params.client_id,
            params.redirect_uri,
            params.code_challenge,
            params.scope,
            now_epoch_ms() + AUTH_CODE_TTL_MS,
        ],
    );
    target.query_pairs_mut().append_pair("code", &code);
    if let Some(ref st) = params.state {
        target.query_pairs_mut().append_pair("state", st);
    }
    redirect_response(target.as_str())
}

pub fn parse_form_or_json_body(headers: &HeaderMap, bytes: &[u8]) -> HashMap<String, String> {
    let ct = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    let mut map = HashMap::new();
    if ct.starts_with("application/json") {
        if let Ok(Value::Object(obj)) = serde_json::from_slice::<Value>(bytes) {
            for (k, v) in obj {
                if let Some(s) = v.as_str() {
                    map.insert(k, s.to_string());
                }
            }
        }
        return map;
    }
    for (k, v) in url::form_urlencoded::parse(bytes) {
        map.insert(k.into_owned(), v.into_owned());
    }
    map
}

fn issue_token_pair(conn: &Connection, client: &OAuthClient, scope: Option<&str>) -> Value {
    let access_token = random_token("oat_");
    let refresh_token = random_token("ort_");
    let now = now_epoch_ms();
    let _ = conn.execute(
        "INSERT INTO oauth_tokens (id, client_id, client_name, kind, token_hash, scope, expires_at)
         VALUES (?1, ?2, ?3, 'access', ?4, ?5, ?6)",
        params![
            format!("oauth-at-{}", Uuid::new_v4()),
            client.client_id,
            client.client_name,
            sha256_hex(access_token.as_bytes()),
            scope,
            now + ACCESS_TOKEN_TTL_MS,
        ],
    );
    let _ = conn.execute(
        "INSERT INTO oauth_tokens (id, client_id, client_name, kind, token_hash, scope, expires_at)
         VALUES (?1, ?2, ?3, 'refresh', ?4, ?5, ?6)",
        params![
            format!("oauth-rt-{}", Uuid::new_v4()),
            client.client_id,
            client.client_name,
            sha256_hex(refresh_token.as_bytes()),
            scope,
            now + REFRESH_TOKEN_TTL_MS,
        ],
    );
    let mut obj = json!({
        "access_token": access_token,
        "token_type": "Bearer",
        "expires_in": ACCESS_TOKEN_TTL_MS / 1000,
        "refresh_token": refresh_token,
    });
    if let Some(s) = scope
        && let Some(m) = obj.as_object_mut()
    {
        m.insert("scope".into(), Value::String(s.to_string()));
    }
    obj
}

pub fn handle_token_post(conn: &Connection, headers: &HeaderMap, body_bytes: &[u8]) -> Response {
    let body_map = parse_form_or_json_body(headers, body_bytes);
    let now = now_epoch_ms();
    let _ = conn.execute(
        "DELETE FROM oauth_codes WHERE expires_at < ?1",
        params![now],
    );
    let _ = conn.execute(
        "DELETE FROM oauth_tokens WHERE expires_at < ?1",
        params![now],
    );

    let pick = |k: &str| {
        body_map
            .get(k)
            .map(String::as_str)
            .filter(|s| !s.is_empty())
    };
    let Some(grant_type) = pick("grant_type") else {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            Some("grant_type is required."),
        );
    };
    let scope_req = pick("scope");

    match grant_type {
        "authorization_code" => {
            let Some(code) = pick("code") else {
                return oauth_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_request",
                    Some("code is required."),
                );
            };
            let row: Option<(String, String, Option<String>, Option<String>, Option<String>, i64, i64)> = conn
                .query_row(
                    "SELECT client_id, redirect_uri, code_challenge, code_challenge_method, scope, expires_at, used
                     FROM oauth_codes WHERE code = ?1",
                    params![code],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)),
                )
                .optional()
                .ok()
                .flatten();
            let Some((cid, redir, challenge, method, row_scope, exp, used)) = row else {
                return oauth_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_grant",
                    Some("Authorization code is invalid, expired, or already used."),
                );
            };
            if used != 0 || exp < now {
                return oauth_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_grant",
                    Some("Authorization code is invalid, expired, or already used."),
                );
            }
            let Some(client) = lookup_client(conn, &cid) else {
                return oauth_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_client",
                    Some("Client no longer exists."),
                );
            };
            let (auth_cid, auth_sec) = extract_client_auth(headers, &body_map);
            if let Some(ref ac) = auth_cid
                && ac != &client.client_id
            {
                return oauth_error(
                    StatusCode::UNAUTHORIZED,
                    "invalid_client",
                    Some("client_id does not match the authorization code."),
                );
            }
            if !verify_client_secret(&client, auth_sec.as_deref()) {
                return oauth_error(
                    StatusCode::UNAUTHORIZED,
                    "invalid_client",
                    Some("Client authentication failed."),
                );
            }
            if let Some(r_in) = pick("redirect_uri")
                && r_in != redir
            {
                return oauth_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_grant",
                    Some("redirect_uri does not match the authorization request."),
                );
            }
            if let Some(ch) = challenge {
                let Some(verifier) = pick("code_verifier") else {
                    return oauth_error(
                        StatusCode::BAD_REQUEST,
                        "invalid_grant",
                        Some("code_verifier is required (PKCE)."),
                    );
                };
                let computed = if method.as_deref() == Some("S256") {
                    pkce_s256(verifier)
                } else {
                    verifier.to_string()
                };
                if !ct_eq(&computed, &ch) {
                    return oauth_error(
                        StatusCode::BAD_REQUEST,
                        "invalid_grant",
                        Some("PKCE verification failed."),
                    );
                }
            }
            let changed = conn
                .execute(
                    "UPDATE oauth_codes SET used = 1 WHERE code = ?1 AND used = 0",
                    params![code],
                )
                .unwrap_or(0);
            if changed == 0 {
                return oauth_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_grant",
                    Some("Authorization code already used."),
                );
            }
            let eff_scope = row_scope.as_deref().or(scope_req);
            json_serialize_response(StatusCode::OK, &issue_token_pair(conn, &client, eff_scope))
        }
        "client_credentials" => {
            let (auth_cid, auth_sec) = extract_client_auth(headers, &body_map);
            let Some(cid) = auth_cid else {
                return oauth_error(
                    StatusCode::UNAUTHORIZED,
                    "invalid_client",
                    Some("client_id is required."),
                );
            };
            let Some(client) = lookup_client(conn, &cid) else {
                return oauth_error(
                    StatusCode::UNAUTHORIZED,
                    "invalid_client",
                    Some("Unknown client_id."),
                );
            };
            if client.secret_hash.is_none() {
                return oauth_error(
                    StatusCode::UNAUTHORIZED,
                    "invalid_client",
                    Some("Public clients cannot use client_credentials."),
                );
            }
            if !verify_client_secret(&client, auth_sec.as_deref()) {
                return oauth_error(
                    StatusCode::UNAUTHORIZED,
                    "invalid_client",
                    Some("Client authentication failed."),
                );
            }
            if !client.grant_types.iter().any(|g| g == "client_credentials") {
                return oauth_error(
                    StatusCode::BAD_REQUEST,
                    "unauthorized_client",
                    Some("client_credentials grant not allowed for this client."),
                );
            }
            let access_token = random_token("oat_");
            let _ = conn.execute(
                "INSERT INTO oauth_tokens (id, client_id, client_name, kind, token_hash, scope, expires_at)
                 VALUES (?1, ?2, ?3, 'access', ?4, ?5, ?6)",
                params![
                    format!("oauth-at-{}", Uuid::new_v4()),
                    client.client_id,
                    client.client_name,
                    sha256_hex(access_token.as_bytes()),
                    scope_req,
                    now + ACCESS_TOKEN_TTL_MS,
                ],
            );
            let mut body = json!({
                "access_token": access_token,
                "token_type": "Bearer",
                "expires_in": ACCESS_TOKEN_TTL_MS / 1000,
            });
            if let Some(s) = scope_req
                && let Some(m) = body.as_object_mut()
            {
                m.insert("scope".into(), Value::String(s.to_string()));
            }
            json_serialize_response(StatusCode::OK, &body)
        }
        "refresh_token" => {
            let Some(rt) = pick("refresh_token") else {
                return oauth_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_request",
                    Some("refresh_token is required."),
                );
            };
            let rt_hash = sha256_hex(rt.as_bytes());
            let row: Option<(String, Option<String>, i64)> = conn
                .query_row(
                    "SELECT client_id, scope, expires_at FROM oauth_tokens WHERE token_hash = ?1 AND kind = 'refresh'",
                    params![rt_hash],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()
                .ok()
                .flatten();
            let Some((cid, row_scope, exp)) = row else {
                return oauth_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_grant",
                    Some("Refresh token is invalid or expired."),
                );
            };
            if exp < now {
                return oauth_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_grant",
                    Some("Refresh token is invalid or expired."),
                );
            }
            let Some(client) = lookup_client(conn, &cid) else {
                return oauth_error(
                    StatusCode::UNAUTHORIZED,
                    "invalid_client",
                    Some("Client no longer exists."),
                );
            };
            let (auth_cid, auth_sec) = extract_client_auth(headers, &body_map);
            if let Some(ref ac) = auth_cid
                && ac != &client.client_id
            {
                return oauth_error(
                    StatusCode::UNAUTHORIZED,
                    "invalid_client",
                    Some("client_id does not match the refresh token."),
                );
            }
            if !verify_client_secret(&client, auth_sec.as_deref()) {
                return oauth_error(
                    StatusCode::UNAUTHORIZED,
                    "invalid_client",
                    Some("Client authentication failed."),
                );
            }
            let _ = conn.execute(
                "DELETE FROM oauth_tokens WHERE token_hash = ?1",
                params![rt_hash],
            );
            let eff_scope = row_scope.as_deref().or(scope_req);
            json_serialize_response(StatusCode::OK, &issue_token_pair(conn, &client, eff_scope))
        }
        other => oauth_error(
            StatusCode::BAD_REQUEST,
            "unsupported_grant_type",
            Some(&format!("Unsupported grant_type: {other}")),
        ),
    }
}

pub fn redirect_response(location: &str) -> Response {
    let mut resp = Response::builder()
        .status(StatusCode::FOUND)
        .body(Body::empty())
        .unwrap_or_else(|_| Response::new(Body::empty()));
    if let Ok(hv) = HeaderValue::from_str(location) {
        resp.headers_mut().insert(header::LOCATION, hv);
    }
    resp
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{DatabaseConfig, init_database};

    #[test]
    fn pkce_s256_matches_rfc7636_vector() {
        // RFC 7636 Appendix B test vector
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        assert_eq!(
            pkce_s256(verifier),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[test]
    fn validates_redirect_uris_and_unknown_client() {
        assert!(is_allowed_redirect_uri("http://127.0.0.1/cb"));
        assert!(is_allowed_redirect_uri("http://localhost:3000/cb"));
        assert!(is_allowed_redirect_uri("https://gemini.google.com/cb"));
        assert!(!is_allowed_redirect_uri("http://evil.example.com/cb"));

        let conn = init_database(&DatabaseConfig {
            db_path: None,
            in_memory: true,
        })
        .unwrap();
        let mut q = HashMap::new();
        q.insert("client_id".into(), "unknown".into());
        let err = validate_authorize_query(&conn, &q).unwrap_err();
        assert_eq!(err.status(), StatusCode::BAD_REQUEST);
    }
}
