//! Wave 3 port of Bearer token authentication & permission checks from `src/transport/http.ts`.

#![forbid(unsafe_code)]

use std::time::{SystemTime, UNIX_EPOCH};

use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::Response;
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use url::Url;

use crate::security::sha256_hex;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Permission {
    Agent,
    Admin,
}

impl Permission {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Agent => "AGENT",
            Self::Admin => "ADMIN",
        }
    }
}

#[derive(Debug, Clone)]
pub struct AuthenticatedClient {
    pub id: String,
    pub client_name: String,
    pub permissions: Vec<Permission>,
}

impl AuthenticatedClient {
    pub fn has_any(&self, allowed: &[Permission]) -> bool {
        self.permissions.iter().any(|p| allowed.contains(p))
    }

    pub fn is_oauth(&self) -> bool {
        self.id.starts_with("oauth:")
    }
}

#[derive(Serialize)]
struct AuthErrorBody {
    error: &'static str,
    message: String,
}

fn parse_permissions(raw: &str) -> Vec<Permission> {
    let mut perms = Vec::new();
    for part in raw.split(|c: char| c.is_whitespace() || c == ',') {
        match part.trim().to_ascii_uppercase().as_str() {
            "AGENT" if !perms.contains(&Permission::Agent) => perms.push(Permission::Agent),
            "ADMIN" if !perms.contains(&Permission::Admin) => perms.push(Permission::Admin),
            _ => {}
        }
    }
    if perms.is_empty() {
        perms.push(Permission::Agent);
    }
    perms
}

fn is_gemini_redirect_uri(uri: &str) -> bool {
    let Ok(parsed) = Url::parse(uri) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let h = host.to_ascii_lowercase();
    h == "gemini.google.com"
        || h == "googleusercontent.com"
        || h.ends_with(".googleusercontent.com")
}

fn oauth_default_permissions(client_id: &str, redirect_uris_json: Option<&str>) -> &'static str {
    let admin_env = std::env::var("OMNIGATE_OAUTH_ADMIN_CLIENTS").unwrap_or_default();
    if admin_env
        .split(',')
        .map(str::trim)
        .any(|id| !id.is_empty() && id == client_id)
    {
        return "ADMIN AGENT";
    }
    if let Some(raw) = redirect_uris_json
        && let Ok(serde_json::Value::Array(uris)) = serde_json::from_str::<serde_json::Value>(raw)
        && uris
            .iter()
            .filter_map(serde_json::Value::as_str)
            .any(is_gemini_redirect_uri)
    {
        return "ADMIN AGENT";
    }
    "AGENT"
}

fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn authenticate_request(
    conn: &Connection,
    authorization_header: Option<&str>,
) -> Option<AuthenticatedClient> {
    let header_val = authorization_header?;
    let token = header_val.strip_prefix("Bearer ")?.trim();
    if token.is_empty() {
        return None;
    }
    let token_hash = sha256_hex(token.as_bytes());

    if let Ok(Some((id, client_name, perms_raw))) = conn
        .query_row(
            "SELECT id, client_name, permissions FROM client_tokens WHERE token_hash = ?1",
            params![token_hash],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            },
        )
        .optional()
    {
        let _ = conn.execute(
            "UPDATE client_tokens SET last_used_at = CURRENT_TIMESTAMP WHERE id = ?1",
            params![id],
        );
        return Some(AuthenticatedClient {
            id,
            client_name,
            permissions: parse_permissions(&perms_raw),
        });
    }

    let now_ms = now_epoch_ms();
    let oauth_row: Option<(String, Option<String>, Option<String>)> = conn
        .query_row(
            "SELECT ot.client_id, ot.client_name, oc.redirect_uris
             FROM oauth_tokens ot
             LEFT JOIN oauth_clients oc ON oc.client_id = ot.client_id
             WHERE ot.token_hash = ?1 AND ot.kind = 'access' AND ot.expires_at > ?2",
            params![token_hash, now_ms],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .ok()
        .flatten();

    let (client_id, client_name_opt, redirect_uris_json) = oauth_row?;
    let oauth_client_id = format!("oauth:{client_id}");
    let display_name = client_name_opt
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| client_id.clone());
    let default_perms = oauth_default_permissions(&client_id, redirect_uris_json.as_deref());

    let _ = conn.execute(
        "INSERT OR IGNORE INTO client_tokens (id, client_name, token_hash, permissions)
         VALUES (?1, ?2, ?3, ?4)",
        params![
            oauth_client_id,
            display_name,
            format!("oauth-internal:{client_id}"),
            default_perms,
        ],
    );

    let stored_perms: Option<String> = conn
        .query_row(
            "SELECT permissions FROM client_tokens WHERE id = ?1",
            params![oauth_client_id],
            |r| r.get(0),
        )
        .optional()
        .ok()
        .flatten();

    Some(AuthenticatedClient {
        id: oauth_client_id,
        client_name: display_name,
        permissions: parse_permissions(stored_perms.as_deref().unwrap_or(default_perms)),
    })
}

pub fn require_permission(
    conn: &Connection,
    headers: &HeaderMap,
    allowed: &[Permission],
    www_authenticate: Option<&str>,
) -> Result<AuthenticatedClient, Response> {
    let auth_header = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok());
    let Some(client) = authenticate_request(conn, auth_header) else {
        let payload = serde_json::to_string(&AuthErrorBody {
            error: "E_UNAUTHORIZED",
            message: "Missing or invalid bearer token.".to_string(),
        })
        .unwrap_or_else(|_| "{}".to_string());
        let mut resp = Response::builder()
            .status(StatusCode::UNAUTHORIZED)
            .header(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/json; charset=utf-8"),
            )
            .body(Body::from(payload))
            .unwrap_or_else(|_| Response::new(Body::empty()));
        if let Some(challenge) = www_authenticate
            && let Ok(hv) = HeaderValue::from_str(challenge)
        {
            resp.headers_mut().insert(header::WWW_AUTHENTICATE, hv);
        }
        return Err(resp);
    };

    if !client.has_any(allowed) {
        let needed: Vec<&str> = allowed.iter().map(|p| p.as_str()).collect();
        let payload = serde_json::to_string(&AuthErrorBody {
            error: "E_FORBIDDEN",
            message: format!("Requires permission: {}", needed.join("|")),
        })
        .unwrap_or_else(|_| "{}".to_string());
        let resp = Response::builder()
            .status(StatusCode::FORBIDDEN)
            .header(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/json; charset=utf-8"),
            )
            .body(Body::from(payload))
            .unwrap_or_else(|_| Response::new(Body::empty()));
        return Err(resp);
    }

    Ok(client)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{DatabaseConfig, init_database};

    #[test]
    fn authenticates_bearer_tokens_and_checks_permissions() {
        let conn = init_database(&DatabaseConfig {
            db_path: None,
            in_memory: true,
        })
        .unwrap();

        let raw_token = "ogn_test_admin_secret_123";
        conn.execute(
            "INSERT INTO client_tokens (id, client_name, token_hash, permissions)
             VALUES ('adm', 'Admin', ?1, 'ADMIN')",
            params![sha256_hex(raw_token.as_bytes())],
        )
        .unwrap();

        assert!(authenticate_request(&conn, None).is_none());
        assert!(authenticate_request(&conn, Some("Bearer wrong")).is_none());
        let client = authenticate_request(&conn, Some("Bearer ogn_test_admin_secret_123"))
            .expect("should authenticate");
        assert_eq!(client.id, "adm");
        assert!(client.has_any(&[Permission::Admin]));
        assert!(!client.is_oauth());
    }
}
