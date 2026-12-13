//! Wave 1 port of `src/governor/output.ts` — Output Governor & Artifact Store.

#![forbid(unsafe_code)]

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use chrono::{DateTime, NaiveDateTime, Utc};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use uuid::Uuid;

pub const OUTPUT_CHAR_LIMIT: usize = 12_000;

#[derive(Debug, Clone)]
pub struct TruncationResult {
    pub is_truncated: bool,
    pub content: String,
    pub artifact_id: Option<String>,
    pub char_size: usize,
    pub byte_size: usize,
    pub mime_type: String,
}

#[derive(Debug, Clone)]
pub struct ArtifactChunk {
    pub content: String,
    pub total_chars: usize,
    pub remaining_chars: usize,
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
}

impl OutputGovernor {
    pub fn new(artifacts_dir: PathBuf) -> Self {
        Self {
            artifacts_dir,
            char_limit: OUTPUT_CHAR_LIMIT,
        }
    }

    pub fn with_limit(artifacts_dir: PathBuf, char_limit: usize) -> Self {
        Self {
            artifacts_dir,
            char_limit: char_limit.clamp(1_000, 500_000),
        }
    }

    fn save_artifact(
        &self,
        db: Option<&Connection>,
        content: &str,
        mime_type: &str,
        is_binary: bool,
        tool_id: Option<&str>,
        char_size: usize,
        byte_size: usize,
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
        if fs::write(&file_path, content.as_bytes()).is_err() {
            return (None, None);
        }
        chmod_mode(&file_path, 0o600);

        if let Some(conn) = db {
            let res = conn.execute(
                "INSERT INTO artifacts (id, tool_id, content_path, byte_size, char_size, mime_type, is_binary, expires_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, datetime('now', '+24 hours'))",
                params![
                    id,
                    tool_id.unwrap_or(""),
                    file_path.to_string_lossy().as_ref(),
                    byte_size as i64,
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

        let (artifact_id, file_path) = self.save_artifact(
            db,
            output,
            effective_mime,
            false,
            tool_id,
            char_size,
            byte_size,
        );

        let summary_text = match parsed {
            Some(Value::Array(items)) => {
                let preview: Vec<Value> = items.iter().take(15).cloned().collect();
                let preview_len = preview.len().min(15);
                let envelope = json!({
                    "_omnigate_status": "TRUNCATED_JSON_ARRAY",
                    "char_size": char_size,
                    "byte_size": byte_size,
                    "array_length": items.len(),
                    "item_preview": preview,
                    "preview_items": preview_len,
                    "artifact_id": artifact_id,
                    "message": if artifact_id.is_some() {
                        "JSON array output exceeds 12,000 characters limit. Use read_artifact to fetch full payload chunked."
                    } else {
                        "JSON array output exceeds 12,000 characters limit (artifact unavailable)."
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
                    "root_keys": root_keys,
                    "total_keys": map.len(),
                    "artifact_id": artifact_id,
                    "message": if artifact_id.is_some() {
                        "JSON output exceeds 12,000 characters limit. Use read_artifact to fetch full payload chunked."
                    } else {
                        "JSON output exceeds 12,000 characters limit (artifact unavailable)."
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
                    "{head}\n\n[... OmniGate Output Governor: Truncated {} characters. {note} ...]\n\n{tail}",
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
        let file_path = self.validate_artifact_path(id)?;

        if let Some(conn) = db {
            let expires_at: Option<String> = conn
                .query_row(
                    "SELECT expires_at FROM artifacts WHERE id = ?1",
                    params![id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|e| format!("artifact query failed: {e}"))?;
            if let Some(exp_raw) = expires_at
                && let Some(exp_dt) = parse_sqlite_utc(&exp_raw)
                && Utc::now() > exp_dt
            {
                let _ = fs::remove_file(&file_path);
                let _ = conn.execute("DELETE FROM artifacts WHERE id = ?1", params![id]);
                return Err(format!(
                    "E_ARTIFACT_EXPIRED: Artifact '{id}' telah melewati TTL 24 jam."
                ));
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

        let raw = fs::read_to_string(&file_path)
            .map_err(|e| format!("failed reading artifact '{id}': {e}"))?;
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
}
