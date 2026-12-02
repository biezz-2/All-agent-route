//! Port of Host, Origin, and sliding-window rate-limit guards from `src/transport/http.ts`.
//! Cloudflare Tunnel aware: respects `CF-Connecting-IP`, `X-Forwarded-For`, and `X-Forwarded-Proto`.

#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, Request, StatusCode, header};
use axum::middleware::Next;
use axum::response::Response;
use serde::Serialize;
use url::Url;

const LOOPBACK_HOSTNAMES: &[&str] = &["127.0.0.1", "localhost", "[::1]", "::1"];
const RATE_LIMITED_PATHS: &[&str] = &["/register", "/authorize", "/token", "/login"];

#[derive(Serialize)]
struct ErrorBody {
    error: &'static str,
    message: String,
}

#[derive(Clone)]
pub struct RateLimiter {
    max: usize,
    window: Duration,
    buckets: Arc<Mutex<HashMap<String, Vec<Instant>>>>,
}

impl Default for RateLimiter {
    fn default() -> Self {
        Self::new(30, Duration::from_secs(60))
    }
}

impl RateLimiter {
    pub fn new(max: usize, window: Duration) -> Self {
        Self {
            max,
            window,
            buckets: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn window_secs(&self) -> u64 {
        self.window.as_secs().max(1)
    }

    pub fn allow(&self, key: &str) -> bool {
        let now = Instant::now();
        let Ok(mut map) = self.buckets.lock() else {
            return true;
        };
        let arr = map.entry(key.to_string()).or_default();
        arr.retain(|&ts| now.duration_since(ts) < self.window);
        if arr.len() >= self.max {
            return false;
        }
        arr.push(now);
        if map.len() > 10_000 {
            map.retain(|_, v| {
                v.retain(|&ts| now.duration_since(ts) < self.window);
                !v.is_empty()
            });
        }
        true
    }
}

pub fn extract_client_ip(headers: &HeaderMap) -> String {
    if let Some(cf) = headers
        .get("cf-connecting-ip")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return cf.to_string();
    }
    if let Some(xff) = headers
        .get("x-forwarded-for")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(',').next())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return xff.to_string();
    }
    "127.0.0.1".to_string()
}

pub fn is_https_request(headers: &HeaderMap, public_url: Option<&str>) -> bool {
    if public_url.is_some_and(|u| u.starts_with("https://")) {
        return true;
    }
    headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("https"))
}

fn host_without_port(host_header: &str) -> &str {
    if host_header.starts_with('[') {
        return match host_header.find(']') {
            Some(end) => &host_header[..=end],
            None => host_header,
        };
    }
    if let Some(idx) = host_header.rfind(':') {
        let port_part = &host_header[idx + 1..];
        if !port_part.is_empty() && port_part.bytes().all(|b| b.is_ascii_digit()) {
            return &host_header[..idx];
        }
    }
    host_header
}

pub fn is_allowed_host(host_header: Option<&str>, allowed_hosts: &[String]) -> bool {
    let Some(raw) = host_header else {
        return false;
    };
    if raw.is_empty() {
        return false;
    }
    let host = host_without_port(raw).to_ascii_lowercase();
    if LOOPBACK_HOSTNAMES.contains(&host.as_str()) {
        return true;
    }
    allowed_hosts
        .iter()
        .any(|allowed| host_without_port(allowed).to_ascii_lowercase() == host)
}

pub fn is_allowed_origin(origin: Option<&str>, allowed_origins: &[String]) -> bool {
    let Some(raw) = origin else {
        return true;
    };
    if raw == "null" {
        return false;
    }
    let Ok(parsed) = Url::parse(raw) else {
        return false;
    };
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return false;
    }
    if let Some(host) = parsed.host_str()
        && LOOPBACK_HOSTNAMES.contains(&host.to_ascii_lowercase().as_str())
    {
        return true;
    }
    let normalized_origin = parsed.origin().ascii_serialization();
    allowed_origins.iter().any(|o| o == &normalized_origin)
}

pub fn json_serialize_response<T: Serialize>(status: StatusCode, body: &T) -> Response {
    let payload = serde_json::to_string(body).unwrap_or_else(|_| "{}".to_string());
    Response::builder()
        .status(status)
        .header(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json; charset=utf-8"),
        )
        .body(Body::from(payload))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

pub async fn host_origin_guard(
    req: Request<Body>,
    next: Next,
    allowed_hosts: &[String],
    allowed_origins: &[String],
    rate_limiter: &RateLimiter,
) -> Response {
    let host = req
        .headers()
        .get(header::HOST)
        .and_then(|v| v.to_str().ok());
    if !is_allowed_host(host, allowed_hosts) {
        let host_str = host.unwrap_or("");
        return json_serialize_response(
            StatusCode::FORBIDDEN,
            &ErrorBody {
                error: "E_DNS_REBINDING",
                message: format!("Host '{host_str}' is not an allowed authority."),
            },
        );
    }

    let origin = req
        .headers()
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok());
    if !is_allowed_origin(origin, allowed_origins) {
        let origin_str = origin.unwrap_or("");
        return json_serialize_response(
            StatusCode::FORBIDDEN,
            &ErrorBody {
                error: "E_BAD_ORIGIN",
                message: format!("Origin '{origin_str}' is not an allowed origin."),
            },
        );
    }

    let path_only = req.uri().path();
    let client_ip = extract_client_ip(req.headers());
    if RATE_LIMITED_PATHS.contains(&path_only) && !rate_limiter.allow(&client_ip) {
        let payload = serde_json::to_string(&ErrorBody {
            error: "E_RATE_LIMITED",
            message: "Too many requests.".to_string(),
        })
        .unwrap_or_else(|_| "{}".to_string());
        let retry_after = rate_limiter.window_secs().to_string();
        let mut resp = Response::builder()
            .status(StatusCode::TOO_MANY_REQUESTS)
            .header(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/json; charset=utf-8"),
            )
            .body(Body::from(payload))
            .unwrap_or_else(|_| Response::new(Body::empty()));
        if let Ok(val) = HeaderValue::from_str(&retry_after) {
            resp.headers_mut().insert(header::RETRY_AFTER, val);
        }
        return resp;
    }

    next.run(req).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_hosts_origins_and_cf_headers() {
        assert!(is_allowed_host(Some("127.0.0.1:8640"), &[]));
        assert!(is_allowed_host(Some("localhost:3000"), &[]));
        assert!(is_allowed_host(Some("[::1]:8640"), &[]));
        assert!(!is_allowed_host(Some("evil.example.com"), &[]));
        assert!(is_allowed_host(
            Some("aimcp.biezz.my.id"),
            &["aimcp.biezz.my.id".into()]
        ));

        assert!(is_allowed_origin(None, &[]));
        assert!(!is_allowed_origin(Some("null"), &[]));
        assert!(!is_allowed_origin(Some("https://evil.example.com"), &[]));
        assert!(is_allowed_origin(Some("http://127.0.0.1:8640"), &[]));
        assert!(is_allowed_origin(
            Some("https://mcp.biezz.my.id"),
            &["https://mcp.biezz.my.id".into()]
        ));

        let mut h = HeaderMap::new();
        h.insert("cf-connecting-ip", HeaderValue::from_static("203.0.113.5"));
        h.insert("x-forwarded-proto", HeaderValue::from_static("https"));
        assert_eq!(extract_client_ip(&h), "203.0.113.5");
        assert!(is_https_request(&h, None));
    }

    #[test]
    fn rate_limiter_blocks_after_max() {
        let rl = RateLimiter::new(2, Duration::from_secs(60));
        assert!(rl.allow("127.0.0.1"));
        assert!(rl.allow("127.0.0.1"));
        assert!(!rl.allow("127.0.0.1"));
    }
}
