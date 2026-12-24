//! Upstream OAuth client flow (DESIGN.md §5-6, langkah 4-5):
//! RFC 9728 protected-resource discovery, RFC 8414 AS metadata,
//! RFC 7591 dynamic client registration, authorization-code + PKCE S256,
//! refresh with per-server single-flight. Secrets/tokens are only ever
//! stored encrypted (crypto.rs/store.rs) and never logged or returned
//! in errors; upstream error bodies are reduced to an allowlisted code.
#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::Connection;
use serde_json::{Value, json};
use url::Url;
use zeroize::Zeroizing;

use super::crypto::{Field, SecretBox, generate_code_verifier, generate_state, state_hash};
use super::store::{self, Client, Pending, Tokens};

pub const PENDING_TTL_MS: i64 = 600_000;
const REFRESH_SKEW_MS: i64 = 60_000;
const MAX_METADATA_BYTES: usize = 256 * 1024;

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn is_loopback(host: &str) -> bool {
    let h = host.trim_matches(['[', ']']).to_ascii_lowercase();
    h == "localhost" || h == "127.0.0.1" || h == "::1" || h.ends_with(".localhost")
}

/// Endpoints from discovery are untrusted input: https only (http only for
/// loopback, for local mock AS in tests), no userinfo, no fragment.
pub fn validate_endpoint(raw: &str) -> Result<Url, String> {
    let u = Url::parse(raw).map_err(|_| "E_UPSTREAM_OAUTH_DISCOVERY: endpoint URL tidak valid".to_string())?;
    let host = u.host_str().unwrap_or("");
    let ok_scheme = u.scheme() == "https" || (u.scheme() == "http" && is_loopback(host));
    if !ok_scheme || !u.username().is_empty() || u.password().is_some() || u.fragment().is_some() {
        return Err("E_UPSTREAM_OAUTH_DISCOVERY: endpoint harus https tanpa userinfo/fragment".into());
    }
    Ok(u)
}

fn origin_of(u: &Url) -> String {
    let mut s = format!("{}://{}", u.scheme(), u.host_str().unwrap_or(""));
    if let Some(p) = u.port() {
        s.push_str(&format!(":{p}"));
    }
    s
}

#[derive(Debug, Clone, PartialEq)]
pub struct Discovery {
    pub issuer: String,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub registration_endpoint: Option<String>,
    pub revocation_endpoint: Option<String>,
    pub scopes_supported: Vec<String>,
    pub token_endpoint_auth_methods_supported: Vec<String>,
    pub resource: Option<String>,
}

fn str_field(v: &Value, k: &str) -> Option<String> {
    v.get(k).and_then(Value::as_str).map(|s| s.to_string())
}
fn str_list(v: &Value, k: &str) -> Vec<String> {
    v.get(k)
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).map(|s| s.to_string()).collect())
        .unwrap_or_default()
}

async fn get_json(client: &reqwest::Client, url: &str) -> Result<Value, String> {
    let resp = client
        .get(url)
        .header("accept", "application/json")
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .map_err(|_| "E_UPSTREAM_OAUTH_DISCOVERY: metadata tidak terjangkau".to_string())?;
    if !resp.status().is_success() {
        return Err(format!(
            "E_UPSTREAM_OAUTH_DISCOVERY: metadata HTTP {}",
            resp.status().as_u16()
        ));
    }
    let bytes = resp
        .bytes()
        .await
        .map_err(|_| "E_UPSTREAM_OAUTH_DISCOVERY: metadata tidak terbaca".to_string())?;
    if bytes.len() > MAX_METADATA_BYTES {
        return Err("E_UPSTREAM_OAUTH_DISCOVERY: metadata terlalu besar".into());
    }
    serde_json::from_slice(&bytes)
        .map_err(|_| "E_UPSTREAM_OAUTH_DISCOVERY: metadata bukan JSON".to_string())
}

/// RFC 9728 -> authorization server, then RFC 8414 / OIDC metadata.
/// Falls back to treating the resource origin as issuer when no
/// protected-resource metadata exists.
pub async fn discover(client: &reqwest::Client, resource_url: &str) -> Result<Discovery, String> {
    let resource = validate_endpoint(resource_url)?;
    let origin = origin_of(&resource);
    let path = resource.path().trim_end_matches('/');
    let mut pr_candidates = Vec::new();
    if !path.is_empty() {
        pr_candidates.push(format!("{origin}/.well-known/oauth-protected-resource{path}"));
    }
    pr_candidates.push(format!("{origin}/.well-known/oauth-protected-resource"));

    let mut issuer: Option<String> = None;
    let mut pr_scopes: Vec<String> = Vec::new();
    let mut pr_resource: Option<String> = None;
    for cand in &pr_candidates {
        if let Ok(doc) = get_json(client, cand).await {
            if let Some(first) = str_list(&doc, "authorization_servers").into_iter().next() {
                validate_endpoint(&first)?;
                issuer = Some(first.trim_end_matches('/').to_string());
                pr_scopes = str_list(&doc, "scopes_supported");
                pr_resource = str_field(&doc, "resource");
                break;
            }
        }
    }
    let issuer = issuer.unwrap_or_else(|| origin.clone());
    let issuer_url = validate_endpoint(&issuer)?;
    let issuer_origin = origin_of(&issuer_url);
    let issuer_path = issuer_url.path().trim_end_matches('/');
    let as_candidates = [
        format!("{issuer_origin}/.well-known/oauth-authorization-server{issuer_path}"),
        format!("{issuer_origin}/.well-known/openid-configuration{issuer_path}"),
        format!("{issuer}/.well-known/openid-configuration"),
        format!("{issuer}/.well-known/oauth-authorization-server"),
    ];
    let mut last_err = String::new();
    for cand in &as_candidates {
        match get_json(client, cand).await {
            Ok(doc) => {
                if let Some(doc_issuer) = str_field(&doc, "issuer")
                    && doc_issuer.trim_end_matches('/') != issuer.trim_end_matches('/')
                {
                    last_err = "E_UPSTREAM_OAUTH_DISCOVERY: issuer metadata tidak cocok".into();
                    continue;
                }
                let auth_ep = str_field(&doc, "authorization_endpoint")
                    .ok_or("E_UPSTREAM_OAUTH_DISCOVERY: authorization_endpoint hilang")?;
                let token_ep = str_field(&doc, "token_endpoint")
                    .ok_or("E_UPSTREAM_OAUTH_DISCOVERY: token_endpoint hilang")?;
                validate_endpoint(&auth_ep)?;
                validate_endpoint(&token_ep)?;
                let reg_ep = str_field(&doc, "registration_endpoint");
                if let Some(ref r) = reg_ep {
                    validate_endpoint(r)?;
                }
                let rev_ep = str_field(&doc, "revocation_endpoint");
                if let Some(ref r) = rev_ep {
                    validate_endpoint(r)?;
                }
                let pkce = str_list(&doc, "code_challenge_methods_supported");
                if !pkce.is_empty() && !pkce.iter().any(|m| m == "S256") {
                    return Err("E_UPSTREAM_OAUTH_DISCOVERY: AS tidak mendukung PKCE S256".into());
                }
                let mut scopes = pr_scopes.clone();
                if scopes.is_empty() {
                    scopes = str_list(&doc, "scopes_supported");
                }
                return Ok(Discovery {
                    issuer,
                    authorization_endpoint: auth_ep,
                    token_endpoint: token_ep,
                    registration_endpoint: reg_ep,
                    revocation_endpoint: rev_ep,
                    scopes_supported: scopes,
                    token_endpoint_auth_methods_supported: str_list(
                        &doc,
                        "token_endpoint_auth_methods_supported",
                    ),
                    resource: pr_resource.or_else(|| Some(resource_url.to_string())),
                });
            }
            Err(e) => last_err = e,
        }
    }
    Err(if last_err.is_empty() {
        "E_UPSTREAM_OAUTH_DISCOVERY: metadata AS tidak ditemukan".into()
    } else {
        last_err
    })
}

fn choose_auth_method(supported: &[String]) -> &'static str {
    if supported.is_empty() || supported.iter().any(|m| m == "none") {
        "none"
    } else if supported.iter().any(|m| m == "client_secret_basic") {
        "client_secret_basic"
    } else {
        "client_secret_post"
    }
}

const KNOWN_ERROR_CODES: &[&str] = &[
    "invalid_request", "invalid_client", "invalid_grant", "unauthorized_client",
    "unsupported_grant_type", "invalid_scope", "access_denied", "server_error",
    "temporarily_unavailable", "unsupported_response_type", "invalid_redirect_uri",
    "invalid_client_metadata", "invalid_software_statement", "unapproved_software_statement",
];

/// Reduce an upstream error body to an allowlisted OAuth code; never echo it.
fn sanitized_error_code(body: &[u8]) -> &'static str {
    if let Ok(v) = serde_json::from_slice::<Value>(body)
        && let Some(code) = v.get("error").and_then(Value::as_str)
        && let Some(known) = KNOWN_ERROR_CODES.iter().find(|k| **k == code)
    {
        return known;
    }
    "server_error"
}

/// DCR failure message. A bare 403 (Figma MCP, verified live 2026-12-25)
/// means the authorization server only registers allowlisted/catalog
/// clients; "OmniGate" is not one, so retrying cannot succeed until the
/// client is listed (Figma MCP Catalog / waitlist) or a supported client
/// is used. Never echo the upstream body beyond the allowlisted code.
fn dcr_error(status: u16, body: &[u8]) -> String {
    if status == 403 {
        return "E_UPSTREAM_OAUTH_DCR: registrasi klien ditolak HTTP 403; penyedia hanya menerima klien terdaftar/allowlist (mis. Figma MCP Catalog), OmniGate belum terdaftar sehingga Connect tidak akan berhasil sampai klien didaftarkan atau memakai klien yang didukung".to_string();
    }
    format!("E_UPSTREAM_OAUTH_DCR: HTTP {status} {}", sanitized_error_code(body))
}

fn b64_std(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        out.push(T[(b[0] >> 2) as usize] as char);
        out.push(T[(((b[0] & 3) << 4) | (b[1] >> 4)) as usize] as char);
        out.push(if chunk.len() > 1 { T[(((b[1] & 15) << 2) | (b[2] >> 6)) as usize] as char } else { '=' });
        out.push(if chunk.len() > 2 { T[(b[2] & 63) as usize] as char } else { '=' });
    }
    out
}

struct TokenResponse {
    access_token: Zeroizing<String>,
    refresh_token: Option<Zeroizing<String>>,
    token_type: String,
    expires_at: Option<i64>,
    scope: Option<String>,
}

#[derive(Clone)]
pub struct OAuthManager {
    db: Arc<StdMutex<Connection>>,
    omnigate_dir: PathBuf,
    public_base: String,
    http: reqwest::Client,
    refresh_locks: Arc<StdMutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>>,
}

impl OAuthManager {
    pub fn new(db: Arc<StdMutex<Connection>>, omnigate_dir: PathBuf, public_base: String) -> Self {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(30))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            db,
            omnigate_dir,
            public_base: public_base.trim_end_matches('/').to_string(),
            http,
            refresh_locks: Arc::new(StdMutex::new(HashMap::new())),
        }
    }

    pub fn redirect_uri(&self) -> String {
        format!("{}/oauth/upstream/callback", self.public_base)
    }

    fn secret_box(&self) -> Result<SecretBox, String> {
        SecretBox::load(&self.omnigate_dir)
            .map_err(|_| "E_UPSTREAM_OAUTH_KEY: kunci enkripsi tidak valid/tidak tersedia".to_string())?
            .ok_or_else(|| {
                "E_UPSTREAM_OAUTH_KEY: kunci enkripsi tidak tersedia, perlu reconnect".to_string()
            })
    }

    /// Load key, creating it explicitly on first connect. Fails closed when
    /// encrypted rows exist but the key is gone (never re-encrypt over them).
    fn secret_box_for_connect(&self) -> Result<SecretBox, String> {
        if let Some(b) = SecretBox::load(&self.omnigate_dir)
            .map_err(|_| "E_UPSTREAM_OAUTH_KEY: kunci enkripsi tidak valid".to_string())?
        {
            return Ok(b);
        }
        let has_rows = {
            let conn = self.db.lock().map_err(|_| "db lock error".to_string())?;
            store::has_encrypted_rows(&conn)?
        };
        if has_rows {
            return Err(
                "E_UPSTREAM_OAUTH_KEY: kunci hilang tetapi kredensial terenkripsi ada; pulihkan kunci, jangan reconnect".into(),
            );
        }
        SecretBox::load_or_create(&self.omnigate_dir)
            .map_err(|_| "E_UPSTREAM_OAUTH_KEY: gagal membuat kunci enkripsi".to_string())
    }

    fn refresh_lock(&self, server_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut map = self.refresh_locks.lock().unwrap_or_else(|p| p.into_inner());
        map.entry(server_id.to_string())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    /// Discovery + DCR (reused when issuer/redirect unchanged) + pending
    /// state/verifier. Returns the authorization URL for the admin browser.
    pub async fn begin_connect(
        &self,
        server_id: &str,
        resource_url: &str,
        configured_scopes: Option<&str>,
    ) -> Result<String, String> {
        let secret_box = self.secret_box_for_connect()?;
        let disc = discover(&self.http, resource_url).await?;
        let redirect_uri = self.redirect_uri();
        let scope = configured_scopes
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                if disc.scopes_supported.is_empty() {
                    None
                } else {
                    Some(disc.scopes_supported.join(" "))
                }
            });

        let existing = {
            let conn = self.db.lock().map_err(|_| "db lock error".to_string())?;
            store::load_client(&conn, server_id)?
        };
        let client = match existing {
            Some(c)
                if c.issuer.trim_end_matches('/') == disc.issuer.trim_end_matches('/')
                    && c.redirect_uri == redirect_uri =>
            {
                // Refresh endpoints/scope from fresh discovery, keep registration.
                let updated = Client {
                    authorization_endpoint: disc.authorization_endpoint.clone(),
                    token_endpoint: disc.token_endpoint.clone(),
                    registration_endpoint: disc.registration_endpoint.clone(),
                    revocation_endpoint: disc.revocation_endpoint.clone(),
                    scope: scope.clone().or(c.scope.clone()),
                    resource: disc.resource.clone().or(c.resource.clone()),
                    ..c
                };
                let conn = self.db.lock().map_err(|_| "db lock error".to_string())?;
                store::save_client(&conn, server_id, &updated, now_ms())?;
                updated
            }
            _ => {
                let reg_ep = disc.registration_endpoint.clone().ok_or(
                    "E_UPSTREAM_OAUTH_DCR: AS tidak menyediakan registration_endpoint; client manual belum didukung",
                )?;
                let method = choose_auth_method(&disc.token_endpoint_auth_methods_supported);
                let mut body = json!({
                    "client_name": "OmniGate",
                    "redirect_uris": [redirect_uri],
                    "grant_types": ["authorization_code", "refresh_token"],
                    "response_types": ["code"],
                    "token_endpoint_auth_method": method,
                });
                if let Some(ref s) = scope {
                    body["scope"] = json!(s);
                }
                let resp = self
                    .http
                    .post(&reg_ep)
                    .header("content-type", "application/json")
                    .header("accept", "application/json")
                    .body(serde_json::to_vec(&body).unwrap_or_default())
                    .send()
                    .await
                    .map_err(|_| "E_UPSTREAM_OAUTH_DCR: registration tidak terjangkau".to_string())?;
                let status = resp.status().as_u16();
                let bytes = resp.bytes().await.unwrap_or_default();
                if !(200..300).contains(&status) {
                    return Err(dcr_error(status, &bytes));
                }
                let doc: Value = serde_json::from_slice(&bytes)
                    .map_err(|_| "E_UPSTREAM_OAUTH_DCR: respons bukan JSON".to_string())?;
                let client_id = str_field(&doc, "client_id")
                    .filter(|s| !s.is_empty())
                    .ok_or("E_UPSTREAM_OAUTH_DCR: client_id hilang")?;
                let client_secret_enc = match str_field(&doc, "client_secret") {
                    Some(secret) if !secret.is_empty() => Some(
                        secret_box
                            .encrypt(server_id, Field::ClientSecret, &secret)
                            .map_err(|_| "E_UPSTREAM_OAUTH_KEY: enkripsi gagal".to_string())?,
                    ),
                    _ => None,
                };
                let method = str_field(&doc, "token_endpoint_auth_method")
                    .filter(|m| ["none", "client_secret_basic", "client_secret_post"].contains(&m.as_str()))
                    .unwrap_or_else(|| method.to_string());
                let client = Client {
                    issuer: disc.issuer.clone(),
                    client_id,
                    client_secret_enc,
                    token_endpoint_auth_method: method,
                    authorization_endpoint: disc.authorization_endpoint.clone(),
                    token_endpoint: disc.token_endpoint.clone(),
                    registration_endpoint: disc.registration_endpoint.clone(),
                    revocation_endpoint: disc.revocation_endpoint.clone(),
                    scope: scope.clone(),
                    resource: disc.resource.clone(),
                    redirect_uri: redirect_uri.clone(),
                };
                let conn = self.db.lock().map_err(|_| "db lock error".to_string())?;
                store::save_client(&conn, server_id, &client, now_ms())?;
                client
            }
        };

        let verifier = generate_code_verifier()
            .map_err(|_| "E_UPSTREAM_OAUTH: CSPRNG gagal".to_string())?;
        let state = generate_state().map_err(|_| "E_UPSTREAM_OAUTH: CSPRNG gagal".to_string())?;
        let now = now_ms();
        {
            let conn = self.db.lock().map_err(|_| "db lock error".to_string())?;
            let _ = store::cleanup_pending(&conn, now);
            store::insert_pending(
                &conn,
                &state_hash(&state),
                &Pending {
                    server_id: server_id.to_string(),
                    issuer: client.issuer.clone(),
                    code_verifier_enc: secret_box
                        .encrypt(server_id, Field::CodeVerifier, &verifier)
                        .map_err(|_| "E_UPSTREAM_OAUTH_KEY: enkripsi gagal".to_string())?,
                    nonce_hash: None,
                    redirect_uri: redirect_uri.clone(),
                    created_at: now,
                    expires_at: now + PENDING_TTL_MS,
                },
            )?;
        }
        let mut url = Url::parse(&client.authorization_endpoint)
            .map_err(|_| "E_UPSTREAM_OAUTH_DISCOVERY: authorization_endpoint tidak valid".to_string())?;
        {
            let mut q = url.query_pairs_mut();
            q.append_pair("response_type", "code")
                .append_pair("client_id", &client.client_id)
                .append_pair("redirect_uri", &redirect_uri)
                .append_pair("state", &state)
                .append_pair("code_challenge", &crate::oauth::pkce_s256(&verifier))
                .append_pair("code_challenge_method", "S256");
            if let Some(ref s) = client.scope {
                q.append_pair("scope", s);
            }
            if let Some(ref r) = client.resource {
                q.append_pair("resource", r);
            }
        }
        Ok(url.to_string())
    }

    async fn token_request(
        &self,
        server_id: &str,
        client: &Client,
        secret_box: &SecretBox,
        mut form: Vec<(&str, String)>,
    ) -> Result<TokenResponse, String> {
        let mut req = self
            .http
            .post(&client.token_endpoint)
            .header("content-type", "application/x-www-form-urlencoded")
            .header("accept", "application/json");
        let secret = match &client.client_secret_enc {
            Some(enc) => Some(
                secret_box
                    .decrypt(server_id, Field::ClientSecret, enc)
                    .map_err(|_| "E_UPSTREAM_OAUTH_KEY: dekripsi client secret gagal".to_string())?,
            ),
            None => None,
        };
        match client.token_endpoint_auth_method.as_str() {
            "client_secret_basic" => {
                let raw = format!("{}:{}", client.client_id, secret.as_deref().map_or("", |v| v.as_str()));
                req = req.header("authorization", format!("Basic {}", b64_std(raw.as_bytes())));
            }
            "client_secret_post" => {
                form.push(("client_id", client.client_id.clone()));
                if let Some(s) = &secret {
                    form.push(("client_secret", s.to_string()));
                }
            }
            _ => form.push(("client_id", client.client_id.clone())),
        }
        if let Some(ref r) = client.resource {
            form.push(("resource", r.clone()));
        }
        let body: String = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(form.iter().map(|(k, v)| (*k, v.as_str())))
            .finish();
        let resp = req
            .body(body)
            .send()
            .await
            .map_err(|_| "E_UPSTREAM_OAUTH_TOKEN: token endpoint tidak terjangkau".to_string())?;
        let status = resp.status().as_u16();
        let bytes = resp.bytes().await.unwrap_or_default();
        if !(200..300).contains(&status) {
            return Err(format!(
                "E_UPSTREAM_OAUTH_TOKEN: HTTP {status} {}",
                sanitized_error_code(&bytes)
            ));
        }
        let doc: Value = serde_json::from_slice(&bytes)
            .map_err(|_| "E_UPSTREAM_OAUTH_TOKEN: respons bukan JSON".to_string())?;
        let access = str_field(&doc, "access_token")
            .filter(|s| !s.is_empty())
            .ok_or("E_UPSTREAM_OAUTH_TOKEN: access_token hilang")?;
        let token_type = str_field(&doc, "token_type").unwrap_or_else(|| "Bearer".into());
        if !token_type.eq_ignore_ascii_case("bearer") {
            return Err("E_UPSTREAM_OAUTH_TOKEN: token_type bukan Bearer".into());
        }
        let expires_at = doc
            .get("expires_in")
            .and_then(Value::as_i64)
            .filter(|s| *s > 0)
            .map(|s| now_ms() + s.saturating_mul(1000));
        Ok(TokenResponse {
            access_token: Zeroizing::new(access),
            refresh_token: str_field(&doc, "refresh_token")
                .filter(|s| !s.is_empty())
                .map(Zeroizing::new),
            token_type: "Bearer".into(),
            expires_at,
            scope: str_field(&doc, "scope"),
        })
    }

    fn save_token_response(
        &self,
        server_id: &str,
        secret_box: &SecretBox,
        tr: &TokenResponse,
    ) -> Result<(), String> {
        let now = now_ms();
        let tokens = Tokens {
            access_token_enc: secret_box
                .encrypt(server_id, Field::AccessToken, &tr.access_token)
                .map_err(|_| "E_UPSTREAM_OAUTH_KEY: enkripsi gagal".to_string())?,
            refresh_token_enc: match &tr.refresh_token {
                Some(r) => Some(
                    secret_box
                        .encrypt(server_id, Field::RefreshToken, r)
                        .map_err(|_| "E_UPSTREAM_OAUTH_KEY: enkripsi gagal".to_string())?,
                ),
                None => None,
            },
            token_type: tr.token_type.clone(),
            expires_at: tr.expires_at,
            scope: tr.scope.clone(),
            obtained_at: now,
            updated_at: now,
        };
        let conn = self.db.lock().map_err(|_| "db lock error".to_string())?;
        store::save_tokens(&conn, server_id, &tokens)
    }

    /// Callback: consume pending atomically (replay/expired/unknown are the
    /// same generic failure), exchange code, store tokens encrypted.
    pub async fn handle_callback(&self, code: &str, state: &str) -> Result<String, String> {
        if code.is_empty() || state.is_empty() {
            return Err("E_UPSTREAM_OAUTH_CALLBACK: code/state hilang".into());
        }
        let pending = {
            let conn = self.db.lock().map_err(|_| "db lock error".to_string())?;
            store::consume_pending(&conn, &state_hash(state), now_ms())?
        }
        .ok_or("E_UPSTREAM_OAUTH_CALLBACK: state tidak valid/kedaluwarsa/sudah dipakai")?;
        let server_id = pending.server_id.clone();
        let secret_box = self.secret_box()?;
        let client = {
            let conn = self.db.lock().map_err(|_| "db lock error".to_string())?;
            store::load_client(&conn, &server_id)?
        }
        .ok_or("E_UPSTREAM_OAUTH_CALLBACK: client tidak ditemukan")?;
        if client.issuer.trim_end_matches('/') != pending.issuer.trim_end_matches('/') {
            return Err("E_UPSTREAM_OAUTH_CALLBACK: issuer tidak cocok".into());
        }
        let verifier = secret_box
            .decrypt(&server_id, Field::CodeVerifier, &pending.code_verifier_enc)
            .map_err(|_| "E_UPSTREAM_OAUTH_KEY: dekripsi verifier gagal".to_string())?;
        let tr = self
            .token_request(
                &server_id,
                &client,
                &secret_box,
                vec![
                    ("grant_type", "authorization_code".into()),
                    ("code", code.to_string()),
                    ("redirect_uri", pending.redirect_uri.clone()),
                    ("code_verifier", verifier.to_string()),
                ],
            )
            .await?;
        self.save_token_response(&server_id, &secret_box, &tr)?;
        Ok(server_id)
    }

    fn load_decrypted_tokens(
        &self,
        server_id: &str,
    ) -> Result<Option<(Zeroizing<String>, Option<Zeroizing<String>>, Option<i64>)>, String> {
        let secret_box = self.secret_box()?;
        let tokens = {
            let conn = self.db.lock().map_err(|_| "db lock error".to_string())?;
            store::load_tokens(&conn, server_id)?
        };
        let Some(tokens) = tokens else { return Ok(None) };
        let access = secret_box
            .decrypt(server_id, Field::AccessToken, &tokens.access_token_enc)
            .map_err(|_| "E_UPSTREAM_OAUTH_KEY: dekripsi token gagal, perlu reconnect".to_string())?;
        let refresh = match &tokens.refresh_token_enc {
            Some(enc) => Some(
                secret_box
                    .decrypt(server_id, Field::RefreshToken, enc)
                    .map_err(|_| "E_UPSTREAM_OAUTH_KEY: dekripsi token gagal, perlu reconnect".to_string())?,
            ),
            None => None,
        };
        Ok(Some((access, refresh, tokens.expires_at)))
    }

    async fn refresh_locked(&self, server_id: &str) -> Result<Zeroizing<String>, String> {
        let secret_box = self.secret_box()?;
        let client = {
            let conn = self.db.lock().map_err(|_| "db lock error".to_string())?;
            store::load_client(&conn, server_id)?
        }
        .ok_or("E_UPSTREAM_OAUTH: belum terhubung, perlu reconnect")?;
        let (_, refresh, _) = self
            .load_decrypted_tokens(server_id)?
            .ok_or("E_UPSTREAM_OAUTH: belum terhubung, perlu reconnect")?;
        let refresh = refresh.ok_or("E_UPSTREAM_OAUTH: tidak ada refresh token, perlu reconnect")?;
        match self
            .token_request(
                server_id,
                &client,
                &secret_box,
                vec![
                    ("grant_type", "refresh_token".into()),
                    ("refresh_token", refresh.to_string()),
                ],
            )
            .await
        {
            Ok(tr) => {
                let access = tr.access_token.clone();
                self.save_token_response(server_id, &secret_box, &tr)?;
                Ok(access)
            }
            Err(e) => {
                let code = e.rsplit(' ').next().unwrap_or("server_error").to_string();
                if let Ok(conn) = self.db.lock() {
                    let _ = store::record_refresh_failure(&conn, server_id, &code, now_ms());
                }
                Err(format!("{e}; perlu reconnect"))
            }
        }
    }

    /// Bearer for one upstream request. Proactive refresh inside the skew
    /// window; concurrent callers share one refresh (single-flight).
    pub async fn bearer(&self, server_id: &str) -> Result<Zeroizing<String>, String> {
        let (access, _, expires_at) = self
            .load_decrypted_tokens(server_id)?
            .ok_or("E_UPSTREAM_OAUTH: belum terhubung, perlu reconnect")?;
        let needs_refresh = expires_at
            .map(|exp| exp - now_ms() <= REFRESH_SKEW_MS)
            .unwrap_or(false);
        if !needs_refresh {
            return Ok(access);
        }
        let lock = self.refresh_lock(server_id);
        let _guard = lock.lock().await;
        // Another caller may have refreshed while we waited.
        let (access2, _, expires2) = self
            .load_decrypted_tokens(server_id)?
            .ok_or("E_UPSTREAM_OAUTH: belum terhubung, perlu reconnect")?;
        if &*access2 != &*access
            || expires2.map(|exp| exp - now_ms() > REFRESH_SKEW_MS).unwrap_or(false)
        {
            return Ok(access2);
        }
        self.refresh_locked(server_id).await
    }

    /// Force refresh after a 401. If the stored token already differs from
    /// the stale one, someone else refreshed: reuse it, no second refresh.
    pub async fn refresh_after_401(
        &self,
        server_id: &str,
        stale_token: &str,
    ) -> Result<Zeroizing<String>, String> {
        let lock = self.refresh_lock(server_id);
        let _guard = lock.lock().await;
        if let Some((current, _, _)) = self.load_decrypted_tokens(server_id)?
            && &*current != stale_token
        {
            return Ok(current);
        }
        self.refresh_locked(server_id).await
    }

    pub fn status(&self, server_id: &str) -> Result<store::TokenStatus, String> {
        let conn = self.db.lock().map_err(|_| "db lock error".to_string())?;
        store::token_status(&conn, server_id)
    }

    /// Best-effort revocation, then local disconnect. Client registration is
    /// kept unless `delete_client` (reconnect then re-registers via DCR).
    pub async fn disconnect(&self, server_id: &str, delete_client: bool) -> Result<bool, String> {
        let mut revoked = false;
        if let Ok(secret_box) = self.secret_box()
            && let Ok(Some(client)) = ({
                let conn = self.db.lock().map_err(|_| "db lock error".to_string())?;
                store::load_client(&conn, server_id)
            })
            && let Some(rev_ep) = client.revocation_endpoint.clone()
            && let Ok(Some((access, refresh, _))) = self.load_decrypted_tokens(server_id)
        {
            let token = refresh.as_deref().unwrap_or(&access).to_string();
            let mut form: Vec<(&str, String)> = vec![
                ("token", token),
                (
                    "token_type_hint",
                    if refresh.is_some() { "refresh_token" } else { "access_token" }.into(),
                ),
            ];
            let mut req = self
                .http
                .post(&rev_ep)
                .header("content-type", "application/x-www-form-urlencoded");
            let secret = client
                .client_secret_enc
                .as_ref()
                .and_then(|enc| secret_box.decrypt(server_id, Field::ClientSecret, enc).ok());
            match client.token_endpoint_auth_method.as_str() {
                "client_secret_basic" => {
                    let raw = format!("{}:{}", client.client_id, secret.as_deref().map_or("", |v| v.as_str()));
                    req = req.header("authorization", format!("Basic {}", b64_std(raw.as_bytes())));
                }
                "client_secret_post" => {
                    form.push(("client_id", client.client_id.clone()));
                    if let Some(s) = &secret {
                        form.push(("client_secret", s.to_string()));
                    }
                }
                _ => form.push(("client_id", client.client_id.clone())),
            }
            let body: String = url::form_urlencoded::Serializer::new(String::new())
                .extend_pairs(form.iter().map(|(k, v)| (*k, v.as_str())))
                .finish();
            if let Ok(resp) = req.body(body).send().await {
                revoked = resp.status().is_success();
            }
        }
        let conn = self.db.lock().map_err(|_| "db lock error".to_string())?;
        store::disconnect(&conn, server_id)?;
        if delete_client {
            store::delete_client(&conn, server_id)?;
        }
        Ok(revoked)
    }
}

#[cfg(test)]
pub(crate) mod mock {
    use std::collections::HashSet;
    use std::sync::{Arc, Mutex as StdMutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[derive(Default)]
    pub struct MockState {
        pub challenge: String,
        pub register_calls: usize,
        pub token_calls: usize,
        pub refresh_calls: usize,
        pub revoke_calls: usize,
        pub mcp_calls: usize,
        pub access_seq: usize,
        pub current_refresh: String,
        pub valid_access: HashSet<String>,
        pub expires_in: i64,
        pub mcp_401_once: bool,
        pub mcp_always_401: bool,
        pub mcp_auth_headers: Vec<String>,
    }
    pub struct MockAs {
        pub base: String,
        pub state: Arc<StdMutex<MockState>>,
    }
    impl MockAs {
        pub async fn spawn() -> Self {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let state = Arc::new(StdMutex::new(MockState { expires_in: 3600, ..Default::default() }));
            let st = state.clone();
            let b = base.clone();
            tokio::spawn(async move {
                loop {
                    let Ok((mut sock, _)) = listener.accept().await else { break };
                    let st = st.clone();
                    let b = b.clone();
                    tokio::spawn(async move {
                        let mut buf = Vec::new();
                        let mut tmp = [0u8; 4096];
                        let (head, body) = loop {
                            let n = sock.read(&mut tmp).await.unwrap_or(0);
                            if n == 0 { return; }
                            buf.extend_from_slice(&tmp[..n]);
                            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                                let head = String::from_utf8_lossy(&buf[..pos]).to_string();
                                let len: usize = head.lines()
                                    .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse().unwrap_or(0)))
                                    .unwrap_or(0);
                                if buf.len() >= pos + 4 + len {
                                    break (head, String::from_utf8_lossy(&buf[pos + 4..pos + 4 + len]).to_string());
                                }
                            }
                        };
                        let mut parts = head.split_whitespace();
                        let method = parts.next().unwrap_or("").to_string();
                        let path = parts.next().unwrap_or("").split('?').next().unwrap_or("").to_string();
                        let auth = head.lines()
                            .find_map(|l| l.to_ascii_lowercase().strip_prefix("authorization:").map(|v| v.trim().to_string()))
                            .unwrap_or_default();
                        let (status, payload) = handle(&b, &st, &method, &path, &body, &auth).await;
                        let resp = format!("HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{payload}", payload.len());
                        let _ = sock.write_all(resp.as_bytes()).await;
                    });
                }
            });
            Self { base, state }
        }
    }
    fn form(body: &str) -> std::collections::HashMap<String, String> {
        url::form_urlencoded::parse(body.as_bytes()).into_owned().collect()
    }
    async fn handle(base: &str, st: &Arc<StdMutex<MockState>>, method: &str, path: &str, body: &str, auth: &str) -> (u16, String) {
        match (method, path) {
            ("GET", "/.well-known/oauth-protected-resource/mcp") => (200, serde_json::json!({
                "resource": format!("{base}/mcp"), "authorization_servers": [base],
                "scopes_supported": ["read"]}).to_string()),
            ("GET", "/.well-known/oauth-authorization-server") => (200, serde_json::json!({
                "issuer": base, "authorization_endpoint": format!("{base}/authorize"),
                "token_endpoint": format!("{base}/token"), "registration_endpoint": format!("{base}/register"),
                "revocation_endpoint": format!("{base}/revoke"), "scopes_supported": ["read"],
                "token_endpoint_auth_methods_supported": ["none", "client_secret_basic"],
                "code_challenge_methods_supported": ["S256"]}).to_string()),
            ("POST", "/register") => {
                let mut s = st.lock().unwrap();
                s.register_calls += 1;
                assert!(body.contains("/oauth/upstream/callback"), "redirect_uri: {body}");
                (201, serde_json::json!({"client_id": "mock-client", "token_endpoint_auth_method": "none"}).to_string())
            }
            ("POST", "/token") => {
                let f = form(body);
                let grant = f.get("grant_type").cloned().unwrap_or_default();
                if grant == "refresh_token" {
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                }
                let mut s = st.lock().unwrap();
                s.token_calls += 1;
                let ok = match grant.as_str() {
                    "authorization_code" => f.get("code").map(|c| c == "mock-code").unwrap_or(false)
                        && crate::oauth::pkce_s256(f.get("code_verifier").map(|v| v.as_str()).unwrap_or("")) == s.challenge,
                    "refresh_token" => {
                        s.refresh_calls += 1;
                        f.get("refresh_token").map(|r| *r == s.current_refresh && !r.is_empty()).unwrap_or(false)
                    }
                    _ => false,
                };
                if !ok {
                    return (400, serde_json::json!({"error": "invalid_grant", "error_description": "echo-secret-should-not-leak"}).to_string());
                }
                s.access_seq += 1;
                let access = format!("access-{}", s.access_seq);
                let refresh = format!("refresh-{}", s.access_seq);
                s.valid_access.insert(access.clone());
                s.current_refresh = refresh.clone();
                (200, serde_json::json!({"access_token": access, "refresh_token": refresh,
                    "token_type": "Bearer", "expires_in": s.expires_in, "scope": "read"}).to_string())
            }
            ("POST", "/revoke") => {
                st.lock().unwrap().revoke_calls += 1;
                (200, "{}".into())
            }
            ("POST", "/mcp") => {
                let mut s = st.lock().unwrap();
                s.mcp_calls += 1;
                s.mcp_auth_headers.push(auth.to_string());
                let token = auth.strip_prefix("bearer ").unwrap_or("");
                if s.mcp_always_401 {
                    return (401, serde_json::json!({"error": format!("bad token {token}")}).to_string());
                }
                if s.mcp_401_once {
                    s.mcp_401_once = false;
                    s.valid_access.remove(token);
                    return (401, serde_json::json!({"error": format!("bad token {token}")}).to_string());
                }
                if s.valid_access.contains(token) {
                    let req: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
                    (200, serde_json::json!({"jsonrpc": "2.0", "id": req.get("id").cloned().unwrap_or_default(),
                        "result": {"ok": true}}).to_string())
                } else {
                    (401, serde_json::json!({"error": "unauthorized"}).to_string())
                }
            }
            _ => (404, "{}".into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::mock::MockAs;
    use super::*;
    use crate::db::{DatabaseConfig, init_database};

    fn manager() -> (OAuthManager, PathBuf) {
        let dir = std::env::temp_dir().join(format!("og-oauth-test-{}-{}", std::process::id(), now_ms()));
        std::fs::create_dir_all(&dir).unwrap();
        let conn = init_database(&DatabaseConfig { db_path: None, in_memory: true }).unwrap();
        (OAuthManager::new(Arc::new(StdMutex::new(conn)), dir.clone(), "http://127.0.0.1:8640".into()), dir)
    }
    async fn connect(mgr: &OAuthManager, mock: &MockAs) -> (String, String) {
        let url = mgr.begin_connect("figma-official", &format!("{}/mcp", mock.base), None).await.unwrap();
        let parsed = Url::parse(&url).unwrap();
        let q: HashMap<String, String> = parsed.query_pairs().into_owned().collect();
        assert_eq!(q["code_challenge_method"], "S256");
        assert_eq!(q["scope"], "read");
        assert_eq!(q["resource"], format!("{}/mcp", mock.base));
        mock.state.lock().unwrap().challenge = q["code_challenge"].clone();
        let state = q["state"].clone();
        let sid = mgr.handle_callback("mock-code", &state).await.unwrap();
        assert_eq!(sid, "figma-official");
        (url, state)
    }

    #[test]
    fn dcr_403_message_explains_allowlist() {
        let e = dcr_error(403, b"Forbidden");
        assert!(e.contains("403") && e.contains("allowlist"), "{e}");
        assert!(dcr_error(500, br#"{"error":"server_error"}"#).contains("HTTP 500 server_error"));
    }

    #[tokio::test]
    async fn discovery_dcr_callback_replay_and_no_plaintext() {
        let mock = MockAs::spawn().await;
        let (mgr, dir) = manager();
        let (_url, state) = connect(&mgr, &mock).await;
        assert_eq!(mock.state.lock().unwrap().register_calls, 1);
        assert_eq!(&*mgr.bearer("figma-official").await.unwrap(), "access-1");
        // Replay: same state+code must fail generically.
        let err = mgr.handle_callback("mock-code", &state).await.unwrap_err();
        assert!(err.contains("state tidak valid"), "{err}");
        // No plaintext secret/state/token anywhere in upstream_oauth_* tables.
        let dump = {
            let conn = mgr.db.lock().unwrap();
            let mut out = String::new();
            for t in ["upstream_oauth_clients", "upstream_oauth_tokens", "upstream_oauth_pending"] {
                let mut stmt = conn.prepare(&format!("SELECT * FROM {t}")).unwrap();
                let cols = stmt.column_count();
                let rows = stmt.query_map([], |r| {
                    let mut s = String::new();
                    for i in 0..cols {
                        if let Ok(v) = r.get::<_, String>(i) { s.push_str(&v); }
                    }
                    Ok(s)
                }).unwrap();
                for r in rows { out.push_str(&r.unwrap()); }
            }
            out
        };
        for secret in ["access-1", "refresh-1", state.as_str()] {
            assert!(!dump.contains(secret), "plaintext leaked: {secret}");
        }
        assert!(mgr.status("figma-official").unwrap().connected);
        // Disconnect revokes + clears tokens, keeps client; delete_client drops it.
        assert!(mgr.disconnect("figma-official", false).await.unwrap());
        assert_eq!(mock.state.lock().unwrap().revoke_calls, 1);
        assert!(!mgr.status("figma-official").unwrap().connected);
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn proactive_refresh_single_flight() {
        let mock = MockAs::spawn().await;
        mock.state.lock().unwrap().expires_in = 30; // inside 60s skew
        let (mgr, dir) = manager();
        connect(&mgr, &mock).await;
        let mut joins = Vec::new();
        for _ in 0..8 {
            let m = mgr.clone();
            joins.push(tokio::spawn(async move { m.bearer("figma-official").await.unwrap().to_string() }));
        }
        let mut tokens = Vec::new();
        for j in joins { tokens.push(j.await.unwrap()); }
        assert!(tokens.iter().all(|t| t == "access-2"), "{tokens:?}");
        assert_eq!(mock.state.lock().unwrap().refresh_calls, 1);
        std::fs::remove_dir_all(dir).ok();
    }

    #[tokio::test]
    async fn refresh_failure_sanitized_and_recorded() {
        let mock = MockAs::spawn().await;
        let (mgr, dir) = manager();
        connect(&mgr, &mock).await;
        mock.state.lock().unwrap().current_refresh = "rotated-elsewhere".into();
        let err = mgr.refresh_after_401("figma-official", "access-1").await.unwrap_err();
        assert!(err.contains("invalid_grant") && err.contains("perlu reconnect"), "{err}");
        assert!(!err.contains("echo-secret") && !err.contains("refresh-1"), "{err}");
        let st = mgr.status("figma-official").unwrap();
        assert_eq!(st.refresh_failures, 1);
        assert_eq!(st.last_error_code.as_deref(), Some("invalid_grant"));
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn endpoint_validation() {
        assert!(validate_endpoint("https://mcp.example.com/mcp").is_ok());
        assert!(validate_endpoint("http://127.0.0.1:9999/mcp").is_ok());
        assert!(validate_endpoint("http://mcp.example.com/mcp").is_err());
        assert!(validate_endpoint("https://user:pass@mcp.example.com/mcp").is_err());
        assert!(validate_endpoint("https://mcp.example.com/mcp#frag").is_err());
    }
}
