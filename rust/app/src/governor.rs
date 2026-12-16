//! Wave 1 port of `src/governor/output.ts` — Output Governor & Artifact Store.

#![forbid(unsafe_code)]

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use chrono::{DateTime, NaiveDateTime, Utc};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::config::ServerImageMode;
use crate::db::{DEFAULT_IMAGE_MAX_BYTES, DEFAULT_IMAGE_MAX_COUNT, DEFAULT_IMAGE_TOTAL_MAX_BYTES};
use crate::security::sha256_hex;
use crate::upstream::ContentBlock;

pub const OUTPUT_CHAR_LIMIT: usize = 12_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImagePolicy {
    pub max_bytes_per_image: usize,
    pub max_count: usize,
    pub max_total_bytes: usize,
}

impl Default for ImagePolicy {
    fn default() -> Self {
        Self {
            max_bytes_per_image: DEFAULT_IMAGE_MAX_BYTES,
            max_count: DEFAULT_IMAGE_MAX_COUNT,
            max_total_bytes: DEFAULT_IMAGE_TOTAL_MAX_BYTES,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ImageAuditMeta {
    pub mime_type: String,
    pub byte_size: usize,
    pub sha256: String,
    pub disposition: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artifact_id: Option<String>,
}

#[derive(Debug, Clone)]
pub struct GovernedBlocksResult {
    pub content: Vec<ContentBlock>,
    pub structured_content: Option<Value>,
    pub text_char_size: usize,
    pub artifact_id: Option<String>,
    pub image_meta: Vec<ImageAuditMeta>,
    pub image_passthrough_count: usize,
    pub image_passthrough_bytes: usize,
}

#[derive(Debug, Clone)]
pub struct ArtifactChunk {
    pub content: String,
    pub total_chars: usize,
    pub remaining_chars: usize,
    pub is_binary: bool,
    pub mime_type: String,
    pub byte_size: usize,
    pub encoding: String,
    pub inline_image: Option<ContentBlock>,
}

pub fn normalize_allowed_image_mime(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "image/png" => Some("image/png"),
        "image/jpeg" => Some("image/jpeg"),
        "image/webp" => Some("image/webp"),
        "image/gif" => Some("image/gif"),
        _ => None,
    }
}

pub fn detect_allowed_image_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        Some("image/png")
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

pub fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

/// Strict RFC 4648 base64 decoder: rejects whitespace, invalid alphabet, bad length,
/// misplaced padding, and non-zero canonical padding bits.
pub fn decode_base64_strict(input: &str) -> Result<Vec<u8>, &'static str> {
    let bytes = input.as_bytes();
    if bytes.is_empty() {
        return Err("empty base64");
    }
    if bytes.len() % 4 != 0 {
        return Err("base64 length must be a multiple of 4");
    }
    let val = |b: u8| -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    };
    let mut out = Vec::with_capacity((bytes.len() / 4) * 3);
    let total_chunks = bytes.len() / 4;
    for (ci, chunk) in bytes.chunks_exact(4).enumerate() {
        let is_last = ci + 1 == total_chunks;
        let c0 = val(chunk[0]).ok_or("invalid base64 character")?;
        let c1 = val(chunk[1]).ok_or("invalid base64 character")?;
        match (chunk[2], chunk[3]) {
            (b'=', b'=') => {
                if !is_last {
                    return Err("padding before end of base64");
                }
                if (c1 & 0x0F) != 0 {
                    return Err("non-canonical base64 padding bits");
                }
                out.push((c0 << 2) | (c1 >> 4));
            }
            (b'=', _) => return Err("invalid base64 padding"),
            (b2, b'=') => {
                if !is_last {
                    return Err("padding before end of base64");
                }
                let c2 = val(b2).ok_or("invalid base64 character")?;
                if (c2 & 0x03) != 0 {
                    return Err("non-canonical base64 padding bits");
                }
                out.push((c0 << 2) | (c1 >> 4));
                out.push((c1 << 4) | (c2 >> 2));
            }
            (b2, b3) => {
                let c2 = val(b2).ok_or("invalid base64 character")?;
                let c3 = val(b3).ok_or("invalid base64 character")?;
                out.push((c0 << 2) | (c1 >> 4));
                out.push((c1 << 4) | (c2 >> 2));
                out.push((c2 << 6) | c3);
            }
        }
    }
    Ok(out)
}

fn bounded_array_preview(items: &[Value], max_items: usize, max_bytes: usize) -> Vec<Value> {
    let mut preview = Vec::new();
    let mut used_bytes = 2usize; // "[]"
    for item in items.iter().take(max_items) {
        let candidate = match item {
            Value::String(s) if s.len() > 256 => {
                let head: String = s.chars().take(200).collect();
                Value::String(format!("{head}...[truncated {} bytes]", s.len()))
            }
            other => {
                let ser = serde_json::to_string(other).unwrap_or_default();
                if ser.len() > 512 {
                    json!({ "_omnigate_preview_omitted_bytes": ser.len() })
                } else {
                    other.clone()
                }
            }
        };
        let item_bytes = serde_json::to_string(&candidate).map(|s| s.len()).unwrap_or(0) + 2;
        if !preview.is_empty() && used_bytes.saturating_add(item_bytes) > max_bytes {
            break;
        }
        used_bytes = used_bytes.saturating_add(item_bytes);
        preview.push(candidate);
        if used_bytes >= max_bytes {
            break;
        }
    }
    preview
}

fn format_bytes_human(bytes: usize) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.2}MB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.1}KB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes}B")
    }
}

#[derive(Debug, Clone)]
pub struct TruncationResult {
    pub is_truncated: bool,
    pub content: String,
    pub artifact_id: Option<String>,
    pub char_size: usize,
    pub byte_size: usize,
    pub mime_type: String,
}

#[cfg(unix)]
fn chmod_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(mode));
}

#[cfg(not(unix))]
fn chmod_mode(_path: &Path, _mode: u32) {}

fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

fn slice_utf16_lossy(s: &str, start: usize, end: usize) -> String {
    let units: Vec<u16> = s.encode_utf16().collect();
    let hi = end.min(units.len());
    let lo = start.min(hi);
    String::from_utf16_lossy(&units[lo..hi])
}

fn is_valid_uuid_v1_to_v5(id: &str) -> bool {
    let Ok(parsed) = Uuid::parse_str(id) else {
        return false;
    };
    let version_nibble = parsed.get_version_num();
    (1..=5).contains(&version_nibble)
        && parsed.get_variant() == uuid::Variant::RFC4122
        && id.len() == 36
}

fn parse_sqlite_utc(raw: &str) -> Option<DateTime<Utc>> {
    let normalized = raw.replace(' ', "T");
    if let Ok(dt) = DateTime::parse_from_rfc3339(&format!("{normalized}Z")) {
        return Some(dt.with_timezone(&Utc));
    }
    NaiveDateTime::parse_from_str(raw, "%Y-%m-%d %H:%M:%S")
        .ok()
        .map(|ndt| DateTime::from_naive_utc_and_offset(ndt, Utc))
}

pub struct OutputGovernor {
    artifacts_dir: PathBuf,
    char_limit: usize,
    image_policy: ImagePolicy,
}

impl OutputGovernor {
    pub fn new(artifacts_dir: PathBuf) -> Self {
        Self {
            artifacts_dir,
            char_limit: OUTPUT_CHAR_LIMIT,
            image_policy: ImagePolicy::default(),
        }
    }

    pub fn with_limit(artifacts_dir: PathBuf, char_limit: usize) -> Self {
        Self {
            artifacts_dir,
            char_limit: char_limit.clamp(1_000, 500_000),
            image_policy: ImagePolicy::default(),
        }
    }

    pub fn with_policy(
        artifacts_dir: PathBuf,
        char_limit: usize,
        image_policy: ImagePolicy,
    ) -> Self {
        Self {
            artifacts_dir,
            char_limit: char_limit.clamp(1_000, 500_000),
            image_policy,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn save_artifact_bytes(
        &self,
        db: Option<&Connection>,
        bytes: &[u8],
        mime_type: &str,
        is_binary: bool,
        tool_id: Option<&str>,
        char_size: usize,
        client_id: Option<&str>,
        session_id: Option<&str>,
    ) -> (Option<String>, Option<PathBuf>) {
        if !self.artifacts_dir.exists() {
            if fs::create_dir_all(&self.artifacts_dir).is_err() {
                return (None, None);
            }
            chmod_mode(&self.artifacts_dir, 0o700);
        } else {
            chmod_mode(&self.artifacts_dir, 0o700);
        }

        let id = Uuid::new_v4().to_string();
        let file_path = self.artifacts_dir.join(format!("{id}.dat"));
        if fs::write(&file_path, bytes).is_err() {
            return (None, None);
        }
        chmod_mode(&file_path, 0o600);

        if let Some(conn) = db {
            let res = conn.execute(
                "INSERT INTO artifacts (id, tool_id, session_id, client_id, content_path, byte_size, char_size, mime_type, is_binary, expires_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, datetime('now', '+24 hours'))",
                params![
                    id,
                    tool_id.unwrap_or(""),
                    session_id,
                    client_id,
                    file_path.to_string_lossy().as_ref(),
                    bytes.len() as i64,
                    char_size as i64,
                    mime_type,
                    if is_binary { 1 } else { 0 },
                ],
            );
            if let Err(err) = res {
                let _ = fs::remove_file(&file_path);
                eprintln!("[omnigate:governor] artifact metadata insert failed ({id}): {err}");
                return (None, None);
            }
        }

        (Some(id), Some(file_path))
    }

    pub fn govern(
        &self,
        db: Option<&Connection>,
        output: &str,
        mime_type_hint: &str,
        tool_id: Option<&str>,
    ) -> TruncationResult {
        self.govern_with_owner(db, output, mime_type_hint, tool_id, None, None)
    }

    pub fn govern_with_owner(
        &self,
        db: Option<&Connection>,
        output: &str,
        mime_type_hint: &str,
        tool_id: Option<&str>,
        client_id: Option<&str>,
        session_id: Option<&str>,
    ) -> TruncationResult {
        let char_size = utf16_len(output);
        let byte_size = output.len();

        if char_size <= self.char_limit {
            return TruncationResult {
                is_truncated: false,
                content: output.to_string(),
                artifact_id: None,
                char_size,
                byte_size,
                mime_type: mime_type_hint.to_string(),
            };
        }

        let trimmed = output.trim();
        let looks_like_json = (trimmed.starts_with('{') && trimmed.ends_with('}'))
            || (trimmed.starts_with('[') && trimmed.ends_with(']'));
        let parsed: Option<Value> = if mime_type_hint == "application/json" || looks_like_json {
            serde_json::from_str::<Value>(output).ok()
        } else {
            None
        };
        let is_json = parsed.is_some();
        let effective_mime = if is_json {
            "application/json"
        } else {
            mime_type_hint
        };

        let (artifact_id, file_path) = self.save_artifact_bytes(
            db,
            output.as_bytes(),
            effective_mime,
            false,
            tool_id,
            char_size,
            client_id,
            session_id,
        );

        let limit_label = self.char_limit;
        let summary_text = match parsed {
            Some(Value::Array(items)) => {
                let preview_budget = (self.char_limit / 2).clamp(512, 4_096);
                let preview = bounded_array_preview(&items, 15, preview_budget);
                let preview_len = preview.len();
                let envelope = json!({
                    "_omnigate_status": "TRUNCATED_JSON_ARRAY",
                    "char_size": char_size,
                    "byte_size": byte_size,
                    "char_limit": limit_label,
                    "array_length": items.len(),
                    "item_preview": preview,
                    "preview_items": preview_len,
                    "artifact_id": artifact_id,
                    "message": if artifact_id.is_some() {
                        format!("JSON array output exceeds {limit_label} characters limit. Use read_artifact to fetch full payload chunked.")
                    } else {
                        format!("JSON array output exceeds {limit_label} characters limit (artifact unavailable).")
                    }
                });
                serde_json::to_string_pretty(&envelope).unwrap_or_default()
            }
            Some(Value::Object(map)) => {
                let root_keys: Vec<String> = map.keys().take(15).cloned().collect();
                let envelope = json!({
                    "_omnigate_status": "TRUNCATED_JSON",
                    "char_size": char_size,
                    "byte_size": byte_size,
                    "char_limit": limit_label,
                    "root_keys": root_keys,
                    "total_keys": map.len(),
                    "artifact_id": artifact_id,
                    "message": if artifact_id.is_some() {
                        format!("JSON output exceeds {limit_label} characters limit. Use read_artifact to fetch full payload chunked.")
                    } else {
                        format!("JSON output exceeds {limit_label} characters limit (artifact unavailable).")
                    }
                });
                serde_json::to_string_pretty(&envelope).unwrap_or_default()
            }
            _ => {
                let head = slice_utf16_lossy(output, 0, 2000);
                let tail = slice_utf16_lossy(output, char_size.saturating_sub(2000), char_size);
                let note = match (&artifact_id, &file_path) {
                    (Some(id), Some(fp)) => format!(
                        "Full artifact ID: {id} saved at {}. Use read_artifact(artifact_id=\"{id}\", offset=2000, limit=12000) to read remaining chunks.",
                        fp.display()
                    ),
                    _ => "Full artifact unavailable (metadata store error).".to_string(),
                };
                format!(
                    "{head}\n\n[... OmniGate Output Governor: Truncated {} characters (limit {limit_label}). {note} ...]\n\n{tail}",
                    char_size.saturating_sub(4000)
                )
            }
        };

        TruncationResult {
            is_truncated: true,
            content: summary_text,
            artifact_id,
            char_size,
            byte_size,
            mime_type: effective_mime.to_string(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn govern_blocks(
        &self,
        db: Option<&Connection>,
        blocks: &[ContentBlock],
        structured_content: Option<&Value>,
        image_mode: ServerImageMode,
        tool_id: Option<&str>,
        client_id: Option<&str>,
        session_id: Option<&str>,
    ) -> GovernedBlocksResult {
        // Fast path: text-only and no images -> preserve exact text governor output format.
        let has_image = blocks
            .iter()
            .any(|b| matches!(b, ContentBlock::Image { .. }));

        let mut text_parts: Vec<&str> = Vec::new();
        for b in blocks {
            if let ContentBlock::Text { text } = b {
                text_parts.push(text.as_str());
            }
        }
        let combined_text = text_parts.join("\n");

        let mut out_content: Vec<ContentBlock> = Vec::new();
        let mut primary_artifact_id: Option<String> = None;
        let text_char_size;

        if !text_parts.is_empty() {
            let gov_text = self.govern_with_owner(
                db,
                &combined_text,
                "text/plain",
                tool_id,
                client_id,
                session_id,
            );
            text_char_size = gov_text.char_size;
            if gov_text.artifact_id.is_some() {
                primary_artifact_id = gov_text.artifact_id;
            }
            out_content.push(ContentBlock::Text {
                text: gov_text.content,
            });
        } else {
            text_char_size = 0;
        }

        let mut image_meta: Vec<ImageAuditMeta> = Vec::new();
        let mut image_passthrough_count = 0usize;
        let mut image_passthrough_bytes = 0usize;
        let mut image_captions: Vec<String> = Vec::new();

        if has_image {
            for b in blocks {
                let ContentBlock::Image { data, mime_type } = b else {
                    continue;
                };
                if image_mode == ServerImageMode::Placeholder {
                    out_content.push(ContentBlock::Text {
                        text: "[image]".to_string(),
                    });
                    image_meta.push(ImageAuditMeta {
                        mime_type: mime_type.clone(),
                        byte_size: 0,
                        sha256: String::new(),
                        disposition: "placeholder".to_string(),
                        artifact_id: None,
                    });
                    continue;
                }

                let Some(claimed_mime) = normalize_allowed_image_mime(mime_type) else {
                    out_content.push(ContentBlock::Text {
                        text: format!(
                            "[image rejected: E_IMAGE_UNSUPPORTED_MIME mimeType='{}'; allowed: image/png, image/jpeg, image/webp, image/gif]",
                            mime_type.chars().take(64).collect::<String>()
                        ),
                    });
                    image_meta.push(ImageAuditMeta {
                        mime_type: mime_type.chars().take(64).collect(),
                        byte_size: 0,
                        sha256: String::new(),
                        disposition: "rejected_mime".to_string(),
                        artifact_id: None,
                    });
                    continue;
                };

                let decoded = match decode_base64_strict(data) {
                    Ok(bytes) => bytes,
                    Err(reason) => {
                        out_content.push(ContentBlock::Text {
                            text: format!("[image rejected: E_IMAGE_INVALID_BASE64 ({reason})]"),
                        });
                        image_meta.push(ImageAuditMeta {
                            mime_type: claimed_mime.to_string(),
                            byte_size: 0,
                            sha256: String::new(),
                            disposition: "rejected_base64".to_string(),
                            artifact_id: None,
                        });
                        continue;
                    }
                };

                let detected = detect_allowed_image_mime(&decoded);
                if detected != Some(claimed_mime) {
                    let det_label = detected.unwrap_or("unknown");
                    out_content.push(ContentBlock::Text {
                        text: format!(
                            "[image rejected: E_IMAGE_MIME_MISMATCH claimed={claimed_mime} detected={det_label}]"
                        ),
                    });
                    image_meta.push(ImageAuditMeta {
                        mime_type: claimed_mime.to_string(),
                        byte_size: decoded.len(),
                        sha256: sha256_hex(&decoded),
                        disposition: "rejected_mismatch".to_string(),
                        artifact_id: None,
                    });
                    continue;
                }

                let byte_size = decoded.len();
                let hash = sha256_hex(&decoded);

                let offload_reason: Option<&'static str> = if image_mode == ServerImageMode::Artifact
                {
                    Some("IMAGE_ARTIFACT_MODE")
                } else if byte_size > self.image_policy.max_bytes_per_image {
                    Some("E_IMAGE_TOO_LARGE")
                } else if image_passthrough_count >= self.image_policy.max_count {
                    Some("E_IMAGE_COUNT_EXCEEDED")
                } else if image_passthrough_bytes.saturating_add(byte_size)
                    > self.image_policy.max_total_bytes
                {
                    Some("E_IMAGE_TOTAL_TOO_LARGE")
                } else {
                    None
                };

                if let Some(code) = offload_reason {
                    let (art_id, _) = self.save_artifact_bytes(
                        db,
                        &decoded,
                        claimed_mime,
                        true,
                        tool_id,
                        data.len(),
                        client_id,
                        session_id,
                    );
                    if primary_artifact_id.is_none() {
                        primary_artifact_id = art_id.clone();
                    }
                    let note_json = if let Some(ref aid) = art_id {
                        json!({
                            "_omnigate_status": "IMAGE_ARTIFACT",
                            "code": code,
                            "artifact_id": aid,
                            "mimeType": claimed_mime,
                            "byte_size": byte_size,
                            "sha256": hash,
                            "message": format!(
                                "Image ({claimed_mime}, {}) saved as binary artifact ({code}). Use read_artifact(artifact_id=\"{aid}\") to retrieve.",
                                format_bytes_human(byte_size)
                            )
                        })
                    } else {
                        json!({
                            "_omnigate_status": "IMAGE_REJECTED",
                            "code": code,
                            "mimeType": claimed_mime,
                            "byte_size": byte_size,
                            "sha256": hash,
                            "message": format!(
                                "Image ({claimed_mime}, {}) exceeds limit ({code}) and binary artifact storage was unavailable.",
                                format_bytes_human(byte_size)
                            )
                        })
                    };
                    out_content.push(ContentBlock::Text {
                        text: serde_json::to_string(&note_json).unwrap_or_default(),
                    });
                    image_meta.push(ImageAuditMeta {
                        mime_type: claimed_mime.to_string(),
                        byte_size,
                        sha256: hash,
                        disposition: if art_id.is_some() {
                            format!("artifact:{code}")
                        } else {
                            format!("rejected:{code}")
                        },
                        artifact_id: art_id,
                    });
                    continue;
                }

                // Validated and within limits: forward original base64 byte-for-byte unchanged.
                image_passthrough_count += 1;
                image_passthrough_bytes = image_passthrough_bytes.saturating_add(byte_size);
                image_captions.push(format!(
                    "{claimed_mime} {} (sha256:{})",
                    format_bytes_human(byte_size),
                    &hash[..12]
                ));
                image_meta.push(ImageAuditMeta {
                    mime_type: claimed_mime.to_string(),
                    byte_size,
                    sha256: hash,
                    disposition: "passthrough".to_string(),
                    artifact_id: None,
                });
                out_content.push(ContentBlock::Image {
                    data: data.clone(),
                    mime_type: claimed_mime.to_string(),
                });
            }

            // Ensure text-only clients always receive a concise companion text block when an image is passed through.
            let has_nonempty_text = out_content
                .iter()
                .any(|b| matches!(b, ContentBlock::Text { text } if !text.trim().is_empty()));
            if image_passthrough_count > 0 && !has_nonempty_text {
                out_content.insert(
                    0,
                    ContentBlock::Text {
                        text: format!("image: {}", image_captions.join(", ")),
                    },
                );
            }
        }

        // Preserve structuredContent separately with its own size limit.
        let governed_structured = if let Some(sc) = structured_content {
            let sc_str = serde_json::to_string(sc).unwrap_or_default();
            let sc_limit = self.char_limit.saturating_mul(4).max(48_000);
            if sc_str.len() <= sc_limit {
                Some(sc.clone())
            } else {
                let (art_id, _) = self.save_artifact_bytes(
                    db,
                    sc_str.as_bytes(),
                    "application/json",
                    false,
                    tool_id,
                    utf16_len(&sc_str),
                    client_id,
                    session_id,
                );
                if primary_artifact_id.is_none() {
                    primary_artifact_id = art_id.clone();
                }
                let envelope = json!({
                    "_omnigate_status": "TRUNCATED_STRUCTURED_CONTENT",
                    "byte_size": sc_str.len(),
                    "limit_bytes": sc_limit,
                    "artifact_id": art_id,
                    "message": "structuredContent exceeds size limit; use read_artifact to retrieve."
                });
                out_content.push(ContentBlock::Text {
                    text: serde_json::to_string(&envelope).unwrap_or_default(),
                });
                None
            }
        } else {
            None
        };

        // Keep at least an empty text block only if there is neither content nor structuredContent.
        if out_content.is_empty() && governed_structured.is_none() {
            out_content.push(ContentBlock::Text {
                text: String::new(),
            });
        }

        GovernedBlocksResult {
            content: out_content,
            structured_content: governed_structured,
            text_char_size,
            artifact_id: primary_artifact_id,
            image_meta,
            image_passthrough_count,
            image_passthrough_bytes,
        }
    }

    /// Shared UUID + path traversal + symlink validation (PRD §8.2).
    pub fn validate_artifact_path(&self, id: &str) -> Result<PathBuf, String> {
        if !is_valid_uuid_v1_to_v5(id) {
            return Err(
                "E_INVALID_ARTIFACT_ID: ID must be a valid UUID. Path traversal attempt rejected."
                    .into(),
            );
        }
        let resolved_base =
            fs::canonicalize(&self.artifacts_dir).unwrap_or_else(|_| self.artifacts_dir.clone());
        let file_path = resolved_base.join(format!("{id}.dat"));
        if !file_path.starts_with(&resolved_base) {
            return Err(
                "E_SECURITY_PATH_TRAVERSAL: Access outside artifacts directory denied.".into(),
            );
        }
        if let Ok(meta) = fs::symlink_metadata(&file_path)
            && (!meta.is_file() || meta.file_type().is_symlink())
        {
            return Err("E_SECURITY_INVALID_FILE: Artifact target is not a regular file.".into());
        }
        Ok(file_path)
    }

    pub fn read_artifact(
        &self,
        db: Option<&Connection>,
        id: &str,
        offset: f64,
        limit: f64,
    ) -> Result<ArtifactChunk, String> {
        self.read_artifact_for_caller(db, id, offset, limit, None, true)
    }

    pub fn read_artifact_for_caller(
        &self,
        db: Option<&Connection>,
        id: &str,
        offset: f64,
        limit: f64,
        caller_client_id: Option<&str>,
        is_admin: bool,
    ) -> Result<ArtifactChunk, String> {
        let file_path = self.validate_artifact_path(id)?;

        let mut is_binary = false;
        let mut mime_type = "text/plain".to_string();

        if let Some(conn) = db {
            let meta_row: Option<(String, i64, String, Option<String>)> = conn
                .query_row(
                    "SELECT expires_at, is_binary, mime_type, client_id FROM artifacts WHERE id = ?1",
                    params![id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()
                .map_err(|e| format!("artifact query failed: {e}"))?;
            if let Some((exp_raw, bin_flag, db_mime, owner_client_id)) = meta_row {
                if let Some(exp_dt) = parse_sqlite_utc(&exp_raw)
                    && Utc::now() > exp_dt
                {
                    let _ = fs::remove_file(&file_path);
                    let _ = conn.execute("DELETE FROM artifacts WHERE id = ?1", params![id]);
                    return Err(format!(
                        "E_ARTIFACT_EXPIRED: Artifact '{id}' telah melewati TTL 24 jam."
                    ));
                }
                if !is_admin
                    && let Some(owner) = owner_client_id.as_deref().filter(|s| !s.is_empty())
                    && caller_client_id != Some(owner)
                {
                    return Err(format!(
                        "E_ARTIFACT_FORBIDDEN: Artifact '{id}' dimiliki oleh client lain."
                    ));
                }
                is_binary = bin_flag != 0;
                mime_type = db_mime;
            }
        }

        if !file_path.exists() {
            return Err(format!("Artifact with ID '{id}' not found or expired."));
        }

        let meta = fs::symlink_metadata(&file_path)
            .map_err(|e| format!("failed to stat artifact: {e}"))?;
        if !meta.is_file() || meta.file_type().is_symlink() {
            return Err("E_SECURITY_INVALID_FILE: Artifact target is not a regular file.".into());
        }

        if !offset.is_finite() {
            return Err(format!(
                "E_INVALID_OFFSET: offset must be a finite number. Received: {offset}"
            ));
        }
        let effective_offset = offset.floor().max(0.0) as usize;

        if !limit.is_finite() {
            return Err(format!(
                "E_INVALID_LIMIT: limit must be a finite number. Received: {limit}"
            ));
        }
        let effective_limit = (limit.floor().max(1.0) as usize).min(OUTPUT_CHAR_LIMIT);

        if is_binary {
            let raw_bytes = fs::read(&file_path)
                .map_err(|e| format!("failed reading binary artifact '{id}': {e}"))?;
            let byte_size = raw_bytes.len();
            let b64 = encode_base64(&raw_bytes);
            let total_chars = b64.len();

            if effective_offset == 0
                && byte_size <= self.image_policy.max_bytes_per_image
                && let Some(allowed_mime) = normalize_allowed_image_mime(&mime_type)
                && detect_allowed_image_mime(&raw_bytes) == Some(allowed_mime)
            {
                return Ok(ArtifactChunk {
                    content: format!(
                        "binary image artifact ({allowed_mime}, {}) returned inline as image block",
                        format_bytes_human(byte_size)
                    ),
                    total_chars,
                    remaining_chars: 0,
                    is_binary: true,
                    mime_type: allowed_mime.to_string(),
                    byte_size,
                    encoding: "image_block".to_string(),
                    inline_image: Some(ContentBlock::Image {
                        data: b64,
                        mime_type: allowed_mime.to_string(),
                    }),
                });
            }

            let hi = effective_offset
                .saturating_add(effective_limit)
                .min(total_chars);
            let lo = effective_offset.min(hi);
            let chunk_b64 = b64[lo..hi].to_string();
            let remaining_chars = total_chars.saturating_sub(hi);
            return Ok(ArtifactChunk {
                content: chunk_b64,
                total_chars,
                remaining_chars,
                is_binary: true,
                mime_type,
                byte_size,
                encoding: "base64".to_string(),
                inline_image: None,
            });
        }

        let raw = fs::read_to_string(&file_path)
            .map_err(|e| format!("failed reading artifact '{id}': {e}"))?;
        let byte_size = raw.len();
        let total_chars = utf16_len(&raw);
        let content = slice_utf16_lossy(
            &raw,
            effective_offset,
            effective_offset.saturating_add(effective_limit),
        );
        let content_chars = utf16_len(&content);
        let remaining_chars =
            total_chars.saturating_sub(effective_offset.saturating_add(content_chars));

        Ok(ArtifactChunk {
            content,
            total_chars,
            remaining_chars,
            is_binary: false,
            mime_type,
            byte_size,
            encoding: "utf-8".to_string(),
            inline_image: None,
        })
    }

    pub fn list_artifacts(
        &self,
        conn: &Connection,
        status_filter: Option<&str>,
        limit: i64,
        offset: i64,
    ) -> Value {
        let eff_limit = limit.clamp(1, 200);
        let eff_offset = offset.max(0);
        let where_clause = match status_filter {
            Some("active") => "WHERE expires_at >= datetime('now')",
            Some("expired") => "WHERE expires_at < datetime('now')",
            _ => "",
        };

        let total: i64 = conn
            .query_row("SELECT COUNT(*) FROM artifacts", [], |r| r.get(0))
            .unwrap_or(0);
        let expired_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM artifacts WHERE expires_at < datetime('now')",
                [],
                |r| r.get(0),
            )
            .unwrap_or(0);
        let total_bytes: i64 = conn
            .query_row("SELECT COALESCE(SUM(byte_size), 0) FROM artifacts", [], |r| {
                r.get(0)
            })
            .unwrap_or(0);

        let sql = format!(
            "SELECT id, tool_id, byte_size, char_size, mime_type, is_binary, created_at, expires_at,
                    CASE WHEN expires_at < datetime('now') THEN 1 ELSE 0 END AS is_expired
             FROM artifacts
             {where_clause}
             ORDER BY created_at DESC
             LIMIT ?1 OFFSET ?2"
        );
        let mut items = Vec::new();
        if let Ok(mut stmt) = conn.prepare(&sql)
            && let Ok(rows) = stmt.query_map(params![eff_limit, eff_offset], |r| {
                Ok(json!({
                    "id": r.get::<_, String>(0)?,
                    "tool_id": r.get::<_, String>(1)?,
                    "byte_size": r.get::<_, i64>(2)?,
                    "char_size": r.get::<_, i64>(3)?,
                    "mime_type": r.get::<_, String>(4)?,
                    "is_binary": r.get::<_, i64>(5)? != 0,
                    "created_at": r.get::<_, Option<String>>(6)?,
                    "expires_at": r.get::<_, Option<String>>(7)?,
                    "expired": r.get::<_, i64>(8)? != 0,
                }))
            })
        {
            for r in rows.flatten() {
                items.push(r);
            }
        }

        json!({
            "total": total,
            "active_count": total.saturating_sub(expired_count),
            "expired_count": expired_count,
            "total_bytes": total_bytes,
            "limit": eff_limit,
            "offset": eff_offset,
            "items": items,
        })
    }

    pub fn delete_artifact(&self, conn: &Connection, id: &str) -> Result<bool, String> {
        let file_path = self.validate_artifact_path(id)?;
        let existed_file = if file_path.exists() {
            fs::remove_file(&file_path).is_ok()
        } else {
            false
        };
        let deleted_rows = conn
            .execute("DELETE FROM artifacts WHERE id = ?1", params![id])
            .map_err(|e| format!("delete artifact failed: {e}"))?;
        Ok(deleted_rows > 0 || existed_file)
    }

    /// Cleans expired DB artifacts and orphan `.dat` files older than 24h TTL (PRD §8.2).
    /// Supports `dry_run = true` to preview counts and bytes without deleting.
    pub fn cleanup_artifacts(&self, conn: &Connection, dry_run: bool) -> Value {
        let mut expired_removed = 0usize;
        let mut orphan_removed = 0usize;
        let mut freed_bytes = 0u64;

        // 1. Expired DB rows
        let expired_rows: Vec<(String, i64)> = conn
            .prepare("SELECT id, byte_size FROM artifacts WHERE expires_at < datetime('now')")
            .and_then(|mut stmt| {
                let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
                Ok(rows.flatten().collect())
            })
            .unwrap_or_default();

        for (id, db_bytes) in expired_rows {
            let mut file_bytes = db_bytes.max(0) as u64;
            if let Ok(path) = self.validate_artifact_path(&id)
                && let Ok(meta) = fs::symlink_metadata(&path)
                && meta.is_file()
                && !meta.file_type().is_symlink()
            {
                file_bytes = meta.len();
                if !dry_run {
                    let _ = fs::remove_file(&path);
                }
            }
            if !dry_run {
                let _ = conn.execute("DELETE FROM artifacts WHERE id = ?1", params![id]);
            }
            expired_removed += 1;
            freed_bytes = freed_bytes.saturating_add(file_bytes);
        }

        // 2. Orphan files on disk (valid UUID .dat, not symlink, not in DB, mtime > 24h)
        if self.artifacts_dir.exists() {
            let db_ids: HashSet<String> = conn
                .prepare("SELECT id FROM artifacts")
                .and_then(|mut stmt| {
                    let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
                    Ok(rows.flatten().collect())
                })
                .unwrap_or_default();

            let ttl = Duration::from_secs(24 * 3600);
            let now = SystemTime::now();
            if let Ok(entries) = fs::read_dir(&self.artifacts_dir) {
                for entry in entries.flatten() {
                    let file_name = entry.file_name();
                    let Some(name_str) = file_name.to_str() else {
                        continue;
                    };
                    let Some(stem) = name_str.strip_suffix(".dat") else {
                        continue;
                    };
                    if !is_valid_uuid_v1_to_v5(stem) || db_ids.contains(stem) {
                        continue;
                    }
                    let path = entry.path();
                    let Ok(meta) = fs::symlink_metadata(&path) else {
                        continue;
                    };
                    if !meta.is_file() || meta.file_type().is_symlink() {
                        continue;
                    }
                    let is_old = meta
                        .modified()
                        .ok()
                        .and_then(|mt| now.duration_since(mt).ok())
                        .is_some_and(|age| age > ttl);
                    if !is_old {
                        continue;
                    }
                    let sz = meta.len();
                    if !dry_run && fs::remove_file(&path).is_err() {
                        continue;
                    }
                    orphan_removed += 1;
                    freed_bytes = freed_bytes.saturating_add(sz);
                }
            }
        }

        json!({
            "dry_run": dry_run,
            "removed": expired_removed + orphan_removed,
            "expired_removed": expired_removed,
            "orphan_removed": orphan_removed,
            "freed_bytes": freed_bytes,
        })
    }

    pub fn clean_expired_artifacts(&self, db: Option<&Connection>) -> usize {
        if !self.artifacts_dir.exists() {
            return 0;
        }
        let mut deleted = 0usize;
        if let Some(conn) = db
            && let Ok(mut stmt) = conn.prepare(
                "SELECT id, content_path FROM artifacts WHERE expires_at < datetime('now')",
            )
            && let Ok(rows) =
                stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        {
            for (id, path_str) in rows.flatten() {
                let p = PathBuf::from(&path_str);
                if p.starts_with(&self.artifacts_dir) && fs::remove_file(&p).is_ok() {
                    deleted += 1;
                }
                let _ = conn.execute("DELETE FROM artifacts WHERE id = ?1", params![id]);
            }
        }
        deleted
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{DatabaseConfig, init_database};

    #[test]
    fn governs_small_and_large_json_and_reads_chunks() {
        let tmp = std::env::temp_dir().join(format!("omnigate-gov-test-{}", Uuid::new_v4()));
        let conn = init_database(&DatabaseConfig {
            db_path: None,
            in_memory: true,
        })
        .unwrap();
        let gov = OutputGovernor::new(tmp.clone());

        let small = gov.govern(Some(&conn), "hello", "text/plain", Some("s::t"));
        assert!(!small.is_truncated);
        assert_eq!(small.content, "hello");

        let big_payload = serde_json::to_string(&json!({
            "alpha": "x".repeat(13_000),
            "beta": 42
        }))
        .unwrap();
        let res = gov.govern(
            Some(&conn),
            &big_payload,
            "application/json",
            Some("s::big"),
        );
        assert!(res.is_truncated);
        let id = res.artifact_id.expect("artifact_id");
        let parsed: Value = serde_json::from_str(&res.content).unwrap();
        assert_eq!(parsed["_omnigate_status"], "TRUNCATED_JSON");
        assert_eq!(parsed["artifact_id"], id);

        let chunk = gov.read_artifact(Some(&conn), &id, 0.0, 100.0).unwrap();
        assert_eq!(chunk.content.len(), 100);
        assert!(chunk.remaining_chars > 12_000);

        let bad = gov.read_artifact(Some(&conn), "../etc/passwd", 0.0, 100.0);
        assert!(bad.unwrap_err().contains("E_INVALID_ARTIFACT_ID"));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn cleanup_artifacts_supports_dry_run_and_protects_symlinks_and_young_orphans() {
        let tmp = std::env::temp_dir().join(format!("omnigate-gov-clean-{}", Uuid::new_v4()));
        fs::create_dir_all(&tmp).unwrap();
        let conn = init_database(&DatabaseConfig {
            db_path: None,
            in_memory: true,
        })
        .unwrap();
        let gov = OutputGovernor::new(tmp.clone());

        // Expired DB artifact
        let exp_id = Uuid::new_v4().to_string();
        let exp_path = tmp.join(format!("{exp_id}.dat"));
        fs::write(&exp_path, b"expired-data").unwrap();
        conn.execute(
            "INSERT INTO artifacts (id, tool_id, content_path, byte_size, char_size, mime_type, is_binary, expires_at)
             VALUES (?1, 's::t', ?2, 12, 12, 'text/plain', 0, datetime('now', '-2 hours'))",
            params![exp_id, exp_path.to_string_lossy().as_ref()],
        )
        .unwrap();

        // Young orphan file (must NOT be removed because mtime < 24h)
        let young_id = Uuid::new_v4().to_string();
        let young_path = tmp.join(format!("{young_id}.dat"));
        fs::write(&young_path, b"in-flight").unwrap();

        // Symlink inside artifacts dir (must be rejected)
        #[cfg(unix)]
        let sym_id = {
            let sid = Uuid::new_v4().to_string();
            let target = tmp.join("outside.txt");
            fs::write(&target, b"secret").unwrap();
            let _ = std::os::unix::fs::symlink(&target, tmp.join(format!("{sid}.dat")));
            sid
        };
        #[cfg(unix)]
        assert!(gov.validate_artifact_path(&sym_id).is_err());

        // Dry run counts expired but does not delete
        let dry = gov.cleanup_artifacts(&conn, true);
        assert_eq!(dry["dry_run"], true);
        assert_eq!(dry["expired_removed"], 1);
        assert_eq!(dry["orphan_removed"], 0);
        assert!(exp_path.exists());
        assert!(young_path.exists());

        // Actual cleanup removes expired, keeps young orphan
        let real = gov.cleanup_artifacts(&conn, false);
        assert_eq!(real["dry_run"], false);
        assert_eq!(real["expired_removed"], 1);
        assert!(!exp_path.exists());
        assert!(young_path.exists());

        let _ = fs::remove_dir_all(&tmp);
    }

    fn make_valid_png(total_bytes: usize) -> Vec<u8> {
        let mut buf = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        while buf.len() < total_bytes {
            buf.push((buf.len() & 0xFF) as u8);
        }
        buf
    }

    fn make_valid_jpeg(total_bytes: usize) -> Vec<u8> {
        let mut buf = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10];
        while buf.len() < total_bytes {
            buf.push(((buf.len() * 7) & 0xFF) as u8);
        }
        buf
    }

    #[test]
    fn validates_image_mime_magic_base64_and_exact_byte_count_total_limits() {
        let tmp = std::env::temp_dir().join(format!("omnigate-img-val-{}", Uuid::new_v4()));
        let conn = init_database(&DatabaseConfig {
            db_path: None,
            in_memory: true,
        })
        .unwrap();
        let policy = ImagePolicy {
            max_bytes_per_image: 100,
            max_count: 2,
            max_total_bytes: 150,
        };
        let gov = OutputGovernor::with_policy(tmp.clone(), 2_000, policy);

        // 1. Strict base64 rejects bad padding, whitespace, wrong length
        assert!(decode_base64_strict("").is_err());
        assert!(decode_base64_strict("ABC").is_err());
        assert!(decode_base64_strict("AA==\n").is_err());
        assert!(decode_base64_strict("A=AA").is_err());
        assert!(decode_base64_strict("AB==").is_err()); // non-zero trailing bits

        // 2. SVG rejected
        let svg_b64 = encode_base64(b"<svg xmlns='http://www.w3.org/2000/svg'></svg>");
        let r_svg = gov.govern_blocks(
            Some(&conn),
            &[ContentBlock::Image {
                data: svg_b64,
                mime_type: "image/svg+xml".into(),
            }],
            None,
            ServerImageMode::Passthrough,
            Some("ac::shot"),
            Some("client-a"),
            Some("sess-1"),
        );
        assert_eq!(r_svg.image_passthrough_count, 0);
        assert!(matches!(&r_svg.content[0], ContentBlock::Text { text } if text.contains("E_IMAGE_UNSUPPORTED_MIME")));

        // 3. MIME mismatch magic bytes (JPEG bytes claiming image/png)
        let jpg_b64 = encode_base64(&make_valid_jpeg(32));
        let r_mis = gov.govern_blocks(
            Some(&conn),
            &[ContentBlock::Image {
                data: jpg_b64.clone(),
                mime_type: "image/png".into(),
            }],
            None,
            ServerImageMode::Passthrough,
            Some("ac::shot"),
            Some("client-a"),
            Some("sess-1"),
        );
        assert_eq!(r_mis.image_passthrough_count, 0);
        assert!(matches!(&r_mis.content[0], ContentBlock::Text { text } if text.contains("E_IMAGE_MIME_MISMATCH")));

        // 4. Invalid base64 rejected
        let r_bad64 = gov.govern_blocks(
            Some(&conn),
            &[ContentBlock::Image {
                data: "not valid base64!".into(),
                mime_type: "image/png".into(),
            }],
            None,
            ServerImageMode::Passthrough,
            Some("ac::shot"),
            Some("client-a"),
            Some("sess-1"),
        );
        assert_eq!(r_bad64.image_passthrough_count, 0);
        assert!(matches!(&r_bad64.content[0], ContentBlock::Text { text } if text.contains("E_IMAGE_INVALID_BASE64")));

        // 5. Exactly at byte limit (100B) -> passes through unchanged + companion text added
        let png_exact = encode_base64(&make_valid_png(100));
        let r_exact = gov.govern_blocks(
            Some(&conn),
            &[ContentBlock::Image {
                data: png_exact.clone(),
                mime_type: "image/png".into(),
            }],
            None,
            ServerImageMode::Passthrough,
            Some("ac::shot"),
            Some("client-a"),
            Some("sess-1"),
        );
        assert_eq!(r_exact.image_passthrough_count, 1);
        assert_eq!(r_exact.image_passthrough_bytes, 100);
        assert_eq!(r_exact.content.len(), 2);
        assert!(matches!(&r_exact.content[0], ContentBlock::Text { text } if text.contains("image/png")));
        assert_eq!(
            r_exact.content[1],
            ContentBlock::Image {
                data: png_exact.clone(),
                mime_type: "image/png".into()
            }
        );

        // 6. 1 byte over limit (101B) -> saved as binary artifact with explicit E_IMAGE_TOO_LARGE
        let png_over = make_valid_png(101);
        let png_over_b64 = encode_base64(&png_over);
        let r_over = gov.govern_blocks(
            Some(&conn),
            &[ContentBlock::Image {
                data: png_over_b64.clone(),
                mime_type: "image/png".into(),
            }],
            None,
            ServerImageMode::Passthrough,
            Some("ac::shot"),
            Some("client-a"),
            Some("sess-1"),
        );
        assert_eq!(r_over.image_passthrough_count, 0);
        let art_id = r_over.artifact_id.clone().expect("binary artifact id");
        let note_text = match &r_over.content[0] {
            ContentBlock::Text { text } => text,
            _ => panic!("expected text artifact envelope"),
        };
        assert!(note_text.contains("E_IMAGE_TOO_LARGE"));
        assert!(note_text.contains(&art_id));
        // Round-trip read binary artifact (oversized > 100B returns base64 chunk with encoding=base64)
        let chunk = gov
            .read_artifact_for_caller(Some(&conn), &art_id, 0.0, 12_000.0, Some("client-a"), false)
            .unwrap();
        assert!(chunk.is_binary);
        assert_eq!(chunk.encoding, "base64");
        assert_eq!(chunk.mime_type, "image/png");
        assert_eq!(chunk.byte_size, 101);
        assert_eq!(decode_base64_strict(&chunk.content).unwrap(), png_over);

        // Ownership enforcement: client-b rejected, admin allowed
        let denied = gov.read_artifact_for_caller(
            Some(&conn),
            &art_id,
            0.0,
            12_000.0,
            Some("client-b"),
            false,
        );
        assert!(denied.unwrap_err().contains("E_ARTIFACT_FORBIDDEN"));
        assert!(
            gov.read_artifact_for_caller(Some(&conn), &art_id, 0.0, 12_000.0, Some("admin-x"), true)
                .is_ok()
        );

        // 7. Count cap (max_count = 2) -> 3rd image offloaded with E_IMAGE_COUNT_EXCEEDED
        let p40 = encode_base64(&make_valid_png(40));
        let r_cnt = gov.govern_blocks(
            Some(&conn),
            &[
                ContentBlock::Image { data: p40.clone(), mime_type: "image/png".into() },
                ContentBlock::Image { data: p40.clone(), mime_type: "image/png".into() },
                ContentBlock::Image { data: p40.clone(), mime_type: "image/png".into() },
            ],
            None,
            ServerImageMode::Passthrough,
            Some("ac::shot"),
            Some("client-a"),
            Some("sess-1"),
        );
        assert_eq!(r_cnt.image_passthrough_count, 2);
        assert!(r_cnt.content.iter().any(|b| matches!(b, ContentBlock::Text { text } if text.contains("E_IMAGE_COUNT_EXCEEDED"))));

        // 8. Total bytes cap (max_total_bytes = 150) -> 2nd 90B image offloaded with E_IMAGE_TOTAL_TOO_LARGE
        let p90 = encode_base64(&make_valid_png(90));
        let r_tot = gov.govern_blocks(
            Some(&conn),
            &[
                ContentBlock::Image { data: p90.clone(), mime_type: "image/png".into() },
                ContentBlock::Image { data: p90.clone(), mime_type: "image/png".into() },
            ],
            None,
            ServerImageMode::Passthrough,
            Some("ac::shot"),
            Some("client-a"),
            Some("sess-1"),
        );
        assert_eq!(r_tot.image_passthrough_count, 1);
        assert_eq!(r_tot.image_passthrough_bytes, 90);
        assert!(r_tot.content.iter().any(|b| matches!(b, ContentBlock::Text { text } if text.contains("E_IMAGE_TOTAL_TOO_LARGE"))));

        // 9. Placeholder mode for non-opt-in server
        let r_ph = gov.govern_blocks(
            Some(&conn),
            &[ContentBlock::Image { data: png_exact, mime_type: "image/png".into() }],
            None,
            ServerImageMode::Placeholder,
            Some("other::shot"),
            Some("client-a"),
            Some("sess-1"),
        );
        assert_eq!(r_ph.image_passthrough_count, 0);
        assert_eq!(r_ph.content, vec![ContentBlock::Text { text: "[image]".into() }]);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn governs_large_text_with_small_image_and_bounds_array_preview() {
        let tmp = std::env::temp_dir().join(format!("omnigate-gov-mix-{}", Uuid::new_v4()));
        let conn = init_database(&DatabaseConfig {
            db_path: None,
            in_memory: true,
        })
        .unwrap();
        let gov = OutputGovernor::with_policy(tmp.clone(), 1_500, ImagePolicy::default());

        // Large text (>1500 chars) + small valid JPEG -> text truncated to artifact, image intact
        let big_text = serde_json::to_string(&json!({ "blob": "a".repeat(3_000) })).unwrap();
        let small_jpg = encode_base64(&make_valid_jpeg(64));
        let res = gov.govern_blocks(
            Some(&conn),
            &[
                ContentBlock::Text { text: big_text },
                ContentBlock::Image {
                    data: small_jpg.clone(),
                    mime_type: "image/jpeg".into(),
                },
            ],
            Some(&json!({ "ok": true })),
            ServerImageMode::Passthrough,
            Some("ac::observe"),
            Some("client-a"),
            Some("sess-1"),
        );
        assert!(res.artifact_id.is_some());
        assert_eq!(res.image_passthrough_count, 1);
        assert_eq!(res.structured_content, Some(json!({ "ok": true })));
        let txt = match &res.content[0] {
            ContentBlock::Text { text } => text,
            _ => panic!("expected text block first"),
        };
        assert!(txt.contains("TRUNCATED_JSON"));
        assert!(txt.contains("1500 characters limit"));
        assert_eq!(
            res.content[1],
            ContentBlock::Image {
                data: small_jpg,
                mime_type: "image/jpeg".into()
            }
        );

        // Huge JSON array items (15 items x 5000 chars each) must produce bounded envelope
        let big_arr: Vec<Value> = (0..15).map(|_| Value::String("Z".repeat(5_000))).collect();
        let arr_raw = serde_json::to_string(&big_arr).unwrap();
        let gov_arr = gov.govern(Some(&conn), &arr_raw, "application/json", Some("s::arr"));
        assert!(gov_arr.is_truncated);
        assert!(
            gov_arr.content.len() < 3_000,
            "array preview envelope must stay bounded, got {} bytes",
            gov_arr.content.len()
        );
        assert!(gov_arr.content.contains("1500 characters limit"));

        // Artifact mode saves valid small image and read_artifact returns inline image block
        let small_png = make_valid_png(48);
        let small_png_b64 = encode_base64(&small_png);
        let r_art = gov.govern_blocks(
            Some(&conn),
            &[ContentBlock::Image {
                data: small_png_b64.clone(),
                mime_type: "image/png".into(),
            }],
            None,
            ServerImageMode::Artifact,
            Some("ac::shot"),
            Some("client-a"),
            Some("sess-1"),
        );
        assert_eq!(r_art.image_passthrough_count, 0);
        let aid = r_art.artifact_id.expect("artifact id");
        let rd = gov
            .read_artifact_for_caller(Some(&conn), &aid, 0.0, 12_000.0, Some("client-a"), false)
            .unwrap();
        assert_eq!(rd.encoding, "image_block");
        assert_eq!(
            rd.inline_image,
            Some(ContentBlock::Image {
                data: small_png_b64,
                mime_type: "image/png".into()
            })
        );

        let _ = fs::remove_dir_all(&tmp);
    }
}
