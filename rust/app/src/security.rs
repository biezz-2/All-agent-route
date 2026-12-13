//! Wave 2 port of `src/core/security.ts` — RFC 8785 canonical JSON, SHA-256
//! tool hashing, compact description extraction, and sensitive arg masking.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u8)]
pub enum ToolTier {
    Read = 0,
    Write = 1,
    Destructive = 2,
}

impl ToolTier {
    pub fn from_i64(v: i64) -> Option<Self> {
        match v {
            0 => Some(Self::Read),
            1 => Some(Self::Write),
            2 => Some(Self::Destructive),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ToolDefinition {
    pub name: String,
    pub description: Option<String>,
    pub input_schema: Option<Value>,
    pub annotations: Option<Value>,
}

/// Pure-Rust FIPS 180-4 SHA-256 (lowercase hex), zero external dependencies.
pub fn sha256_hex(input: &[u8]) -> String {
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

    let bit_len = (input.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity((input.len() + 9).div_ceil(64) * 64);
    padded.extend_from_slice(input);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    let (blocks, _) = padded.as_chunks::<64>();
    for block in blocks {
        let mut w = [0u32; 64];
        for (i, word) in block.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*word);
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
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = String::with_capacity(64);
    for word in h {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{word:08x}");
    }
    out
}

/// RFC 8785 subset canonical JSON serializer matching `canonicalizeJson`.
pub fn canonicalize_json(val: &Value) -> String {
    match val {
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {
            serde_json::to_string(val).unwrap_or_else(|_| "null".to_string())
        }
        Value::Array(items) => {
            let parts: Vec<String> = items.iter().map(canonicalize_json).collect();
            format!("[{}]", parts.join(","))
        }
        Value::Object(map) => {
            let sorted: BTreeMap<&String, &Value> = map.iter().collect();
            let parts: Vec<String> = sorted
                .into_iter()
                .map(|(k, v)| {
                    let key_json = serde_json::to_string(k).unwrap_or_else(|_| "\"\"".to_string());
                    format!("{key_json}:{}", canonicalize_json(v))
                })
                .collect();
            format!("{{{}}}", parts.join(","))
        }
    }
}

/// Calculates SHA-256 hash using canonical JSON representation.
pub fn compute_canonical_tool_hash(tool: &ToolDefinition) -> String {
    let mut obj = Map::new();
    obj.insert("name".into(), Value::String(tool.name.clone()));
    obj.insert(
        "description".into(),
        Value::String(tool.description.clone().unwrap_or_default()),
    );
    obj.insert(
        "inputSchema".into(),
        tool.input_schema
            .clone()
            .filter(Value::is_object)
            .unwrap_or_else(|| Value::Object(Map::new())),
    );
    obj.insert(
        "annotations".into(),
        tool.annotations
            .clone()
            .filter(Value::is_object)
            .unwrap_or_else(|| Value::Object(Map::new())),
    );
    let canonical = canonicalize_json(&Value::Object(obj));
    sha256_hex(canonical.as_bytes())
}

/// Extracts compact description deterministically (first sentence, max 180 chars).
pub fn extract_compact_description(description: Option<&str>) -> String {
    let Some(raw) = description else {
        return String::new();
    };
    if raw.is_empty() {
        return String::new();
    }
    let stripped: String = raw
        .chars()
        .filter(|c| !matches!(c, '#' | '*' | '`' | '_' | '[' | ']' | '(' | ')'))
        .collect();
    let cleaned = stripped.split_whitespace().collect::<Vec<_>>().join(" ");
    let sentence = match cleaned.find(['.', '?', '!']) {
        Some(idx) if idx > 0 => cleaned[..=idx].trim().to_string(),
        _ => cleaned,
    };
    let units: Vec<u16> = sentence.encode_utf16().collect();
    if units.len() > 180 {
        format!("{}...", String::from_utf16_lossy(&units[..177]))
    } else {
        sentence
    }
}

const SENSITIVE_KEY_SEGMENTS: &[&str] = &[
    "token",
    "key",
    "secret",
    "password",
    "passwd",
    "auth",
    "authorization",
    "credential",
    "cert",
    "apikey",
];

const MAX_MASK_DEPTH: usize = 20;

fn is_sensitive_key(key: &str) -> bool {
    let mut normalized = String::with_capacity(key.len() + 4);
    let mut prev: Option<char> = None;
    for ch in key.chars() {
        if let Some(p) = prev
            && (p.is_ascii_lowercase() || p.is_ascii_digit())
            && ch.is_ascii_uppercase()
        {
            normalized.push('_');
        }
        normalized.push(ch.to_ascii_lowercase());
        prev = Some(ch);
    }
    normalized
        .split(|c: char| matches!(c, '_' | '-' | '.') || c.is_whitespace())
        .any(|seg| SENSITIVE_KEY_SEGMENTS.contains(&seg))
}

fn is_token_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

fn count_while(bytes: &[u8], pred: impl Fn(u8) -> bool) -> usize {
    bytes.iter().take_while(|&&b| pred(b)).count()
}

fn contains_sensitive_value(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let len = bytes.len();

    for i in 0..len {
        let rest = &bytes[i..];

        // sk-[a-zA-Z0-9_-]{20,}
        if rest.starts_with(b"sk-") && count_while(&rest[3..], is_token_char) >= 20 {
            return true;
        }
        // gh[pousr]_[a-zA-Z0-9]{20,}
        if rest.len() >= 24
            && rest.starts_with(b"gh")
            && matches!(rest[2], b'p' | b'o' | b'u' | b's' | b'r')
            && rest[3] == b'_'
            && count_while(&rest[4..], |b| b.is_ascii_alphanumeric()) >= 20
        {
            return true;
        }
        // github_pat_[a-zA-Z0-9_]{20,}
        if rest.starts_with(b"github_pat_")
            && count_while(&rest[11..], |b| b.is_ascii_alphanumeric() || b == b'_') >= 20
        {
            return true;
        }
        // sbp_[a-zA-Z0-9]{20,}
        if rest.starts_with(b"sbp_") && count_while(&rest[4..], |b| b.is_ascii_alphanumeric()) >= 20
        {
            return true;
        }
        // xox[baprs]-[a-zA-Z0-9-]{10,}
        if rest.len() >= 15
            && rest.starts_with(b"xox")
            && matches!(rest[3], b'b' | b'a' | b'p' | b'r' | b's')
            && rest[4] == b'-'
            && count_while(&rest[5..], |b| b.is_ascii_alphanumeric() || b == b'-') >= 10
        {
            return true;
        }
        // (?:AKIA|ASIA)[A-Z0-9]{16} (case-insensitive)
        if rest.len() >= 20
            && (rest.starts_with(b"akia") || rest.starts_with(b"asia"))
            && count_while(&rest[4..], |b| b.is_ascii_alphanumeric()) >= 16
        {
            return true;
        }
        // eyJ[a-zA-Z0-9_-]{10,}\.[a-zA-Z0-9_-]{10,}\.[a-zA-Z0-9_-]{5,}
        if rest.starts_with(b"eyj") {
            let p1 = count_while(&rest[3..], is_token_char);
            if p1 >= 10 && rest.get(3 + p1) == Some(&b'.') {
                let off2 = 4 + p1;
                let p2 = count_while(&rest[off2..], is_token_char);
                if p2 >= 10 && rest.get(off2 + p2) == Some(&b'.') {
                    let off3 = off2 + p2 + 1;
                    if count_while(&rest[off3..], is_token_char) >= 5 {
                        return true;
                    }
                }
            }
        }
        // Bearer\s+[a-zA-Z0-9._-]{20,}
        if rest.starts_with(b"bearer") {
            let ws = count_while(&rest[6..], |b| b.is_ascii_whitespace());
            if ws >= 1 && count_while(&rest[6 + ws..], |b| is_token_char(b) || b == b'.') >= 20 {
                return true;
            }
        }
    }
    false
}

fn mask_value(val: &Value, depth: usize) -> Value {
    match val {
        Value::String(s) => {
            if contains_sensitive_value(s) {
                Value::String("***REDACTED_BY_VALUE***".into())
            } else {
                val.clone()
            }
        }
        Value::Array(items) => {
            if depth >= MAX_MASK_DEPTH {
                return Value::String("[DepthLimit]".into());
            }
            Value::Array(items.iter().map(|x| mask_value(x, depth + 1)).collect())
        }
        Value::Object(map) => {
            if depth >= MAX_MASK_DEPTH {
                return Value::String("[DepthLimit]".into());
            }
            Value::Object(mask_object(map, depth + 1))
        }
        _ => val.clone(),
    }
}

fn mask_object(map: &Map<String, Value>, depth: usize) -> Map<String, Value> {
    let mut out = Map::with_capacity(map.len());
    for (k, v) in map {
        if is_sensitive_key(k) {
            out.insert(k.clone(), Value::String("***REDACTED***".into()));
        } else {
            out.insert(k.clone(), mask_value(v, depth));
        }
    }
    out
}

pub fn mask_sensitive_args(args: &Map<String, Value>) -> Map<String, Value> {
    mask_object(args, 0)
}

/// Sanitizes arbitrary error text (e.g., upstream failures or stderr lines) by
/// redacting embedded secrets/tokens/URL credentials and truncating to `max_chars`.
pub fn sanitize_error_string(raw: &str, max_chars: usize) -> String {
    let mut cleaned_tokens = Vec::new();
    for tok in raw.split_whitespace() {
        if contains_sensitive_value(tok) {
            cleaned_tokens.push("***REDACTED***".to_string());
        } else if let Some(scheme_idx) = tok.find("://") {
            let mut url_tok = tok.to_string();
            let after_scheme = &url_tok[scheme_idx + 3..];
            let authority_end = after_scheme
                .find(['/', '?', '#'])
                .unwrap_or(after_scheme.len());
            if let Some(at_idx) = after_scheme[..authority_end].find('@') {
                let prefix = &url_tok[..scheme_idx + 3];
                let host_rest = &after_scheme[at_idx + 1..];
                url_tok = format!("{prefix}***@{host_rest}");
            }
            if let Some((base, query)) = url_tok.split_once('?') {
                let masked_q: Vec<String> = query
                    .split('&')
                    .map(|pair| {
                        if let Some((k, v)) = pair.split_once('=') {
                            if is_sensitive_key(k) || contains_sensitive_value(v) {
                                format!("{k}=***REDACTED***")
                            } else {
                                pair.to_string()
                            }
                        } else {
                            pair.to_string()
                        }
                    })
                    .collect();
                url_tok = format!("{base}?{}", masked_q.join("&"));
            }
            cleaned_tokens.push(url_tok);
        } else if let Some((k, v)) = tok.split_once('=')
            && (is_sensitive_key(k) || contains_sensitive_value(v))
        {
            cleaned_tokens.push(format!("{k}=***REDACTED***"));
        } else {
            cleaned_tokens.push(tok.to_string());
        }
    }
    let joined = cleaned_tokens.join(" ");
    let final_str = if contains_sensitive_value(&joined) {
        // Catch multi-token patterns like "Bearer <token>"
        let mut out = Vec::new();
        let words: Vec<&str> = joined.split_whitespace().collect();
        let mut i = 0;
        while i < words.len() {
            if words[i].eq_ignore_ascii_case("bearer") && i + 1 < words.len() {
                out.push("Bearer");
                out.push("***REDACTED***");
                i += 2;
            } else {
                out.push(words[i]);
                i += 1;
            }
        }
        out.join(" ")
    } else {
        joined
    };
    let count = final_str.chars().count();
    if count > max_chars && max_chars > 3 {
        let trunc: String = final_str.chars().take(max_chars - 3).collect();
        format!("{trunc}...")
    } else {
        final_str
    }
}

pub fn mask_yaml_secret_value(key: &str, value: &str) -> String {
    let trimmed = value.trim();
    if trimmed.contains("${") && trimmed.contains('}') {
        return value.to_string();
    }
    if is_sensitive_key(key) || contains_sensitive_value(value) {
        "***REDACTED***".to_string()
    } else {
        value.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn sha256_matches_standard_vector() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn canonicalize_and_tool_hash_are_deterministic() {
        let a = json!({"b": 1, "a": [2, {"z": true, "y": null}]});
        assert_eq!(
            canonicalize_json(&a),
            "{\"a\":[2,{\"y\":null,\"z\":true}],\"b\":1}"
        );

        let t1 = ToolDefinition {
            name: "read".into(),
            description: Some("Read file.".into()),
            input_schema: Some(json!({"type": "object", "properties": {"b": 1, "a": 2}})),
            annotations: None,
        };
        let t2 = ToolDefinition {
            name: "read".into(),
            description: Some("Read file.".into()),
            input_schema: Some(json!({"properties": {"a": 2, "b": 1}, "type": "object"})),
            annotations: Some(json!({})),
        };
        assert_eq!(
            compute_canonical_tool_hash(&t1),
            compute_canonical_tool_hash(&t2)
        );
    }

    #[test]
    fn compact_description_and_masking_work() {
        assert_eq!(
            extract_compact_description(Some("**Hello** `world`! Second sentence.")),
            "Hello world!"
        );
        let input: Map<String, Value> = serde_json::from_value(json!({
            "apiKey": "plain",
            "safe": "hello",
            "nested": ["Bearer abcdefghijklmnopqrstuvwxyz1234", "sk-123456789012345678901234"]
        }))
        .unwrap();
        let masked = mask_sensitive_args(&input);
        assert_eq!(masked["apiKey"], "***REDACTED***");
        assert_eq!(masked["safe"], "hello");
        assert_eq!(masked["nested"][0], "***REDACTED_BY_VALUE***");
        assert_eq!(masked["nested"][1], "***REDACTED_BY_VALUE***");
    }
}
