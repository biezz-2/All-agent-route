//! Wave 4 built-in executors: `server-ops` (host management) and `local-skills`
//! (`SKILL.md` registry), ported from `src/ops/serverOps.ts` & `src/skills/registry.ts`.

#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

use rusqlite::Connection;
use serde_json::{Map, Value, json};
use tokio::process::Command;

use crate::config::ServerImageMode;
use crate::gateway::{self, RegisterToolOptions};
use crate::security::{ToolDefinition, ToolTier};
use crate::upstream::{ContentBlock, UpstreamCallOutcome, UpstreamCallResult};

pub const OPS_SERVER_ID: &str = "server-ops";
pub const SKILLS_SERVER_ID: &str = "local-skills";

const OPS_MUTATING_TOOLS: &[&str] = &[
    "exec_command",
    "file_write",
    "file_delete",
    "pm2_restart",
    "pm2_stop",
    "pm2_start",
    "docker_restart",
];

fn ops_require_admin() -> bool {
    let raw = std::env::var("OMNIGATE_OPS_REQUIRE_ADMIN")
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    !matches!(raw.as_str(), "false" | "0" | "no")
}

fn env_roots() -> Vec<PathBuf> {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
    let raw = std::env::var("OMNIGATE_OPS_ROOTS").unwrap_or_else(|_| format!("{home},/tmp"));
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for part in raw.split(',') {
        let t = part.trim();
        if t.is_empty() {
            continue;
        }
        let p = normalize_path(Path::new(t));
        if seen.insert(p.clone()) {
            out.push(p);
        }
    }
    if out.is_empty() {
        out.push(PathBuf::from("/tmp"));
    }
    out
}

fn normalize_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(s) => out.push(s),
        }
    }
    out
}

fn is_inside_roots(target: &Path, roots: &[PathBuf]) -> bool {
    roots
        .iter()
        .any(|root| target == root || target.starts_with(root))
}

pub fn resolve_in_roots(input: &str, roots: &[PathBuf]) -> Result<PathBuf, String> {
    let raw_path = Path::new(input);
    let abs = if raw_path.is_absolute() {
        normalize_path(raw_path)
    } else {
        let base = roots
            .first()
            .map_or_else(|| PathBuf::from("/tmp"), Clone::clone);
        normalize_path(&base.join(raw_path))
    };

    if !is_inside_roots(&abs, roots) {
        let joined = roots
            .iter()
            .map(|r| r.display().to_string())
            .collect::<Vec<_>>()
            .join(", ");
        return Err(format!(
            "E_PATH_OUTSIDE_ROOTS: '{input}' di luar allowed roots: {joined}"
        ));
    }

    // Realpath deepest existing component to defeat symlink escape.
    let mut probe = abs.clone();
    let mut missing = Vec::new();
    while !probe.exists() {
        if let Some(name) = probe.file_name() {
            missing.push(name.to_os_string());
        }
        match probe.parent() {
            Some(p) if p != probe => probe = p.to_path_buf(),
            _ => break,
        }
    }

    if let Ok(real_base) = fs::canonicalize(&probe) {
        let mut resolved = real_base;
        for part in missing.into_iter().rev() {
            resolved.push(part);
        }
        let real_roots: Vec<PathBuf> = roots
            .iter()
            .map(|r| fs::canonicalize(r).unwrap_or_else(|_| r.clone()))
            .collect();
        if !is_inside_roots(&resolved, &real_roots) {
            return Err(format!(
                "E_PATH_SYMLINK_ESCAPE: '{input}' resolve ke luar allowed roots via symlink."
            ));
        }
        return Ok(resolved);
    }

    Ok(abs)
}

pub fn command_blocked(command: &str) -> Option<&'static str> {
    let lower = command.to_ascii_lowercase();
    if lower.contains("mkfs") {
        return Some("mkfs");
    }
    if lower.contains("dd ") && lower.contains("of=/dev/") {
        return Some("dd of=/dev/");
    }
    for kw in ["shutdown", "reboot", "poweroff", "halt", "kexec"] {
        if lower
            .split(|c: char| !c.is_alphanumeric() && c != '_')
            .any(|tok| tok == kw)
        {
            return Some("power_control");
        }
    }
    if lower.contains(":(){") {
        return Some("fork_bomb");
    }
    if lower.contains("rm ")
        && (lower.contains(" -rf /")
            || lower.contains(" -fr /")
            || lower.contains(" -rf ~")
            || lower.contains(" -rf $home"))
    {
        return Some("rm_root");
    }
    None
}

async fn run_cli(
    cmd: &str,
    args: &[&str],
    cwd: Option<&Path>,
    timeout_ms: u64,
) -> Result<(i32, String, String), String> {
    let mut c = Command::new(cmd);
    c.args(args);
    if let Some(dir) = cwd {
        c.current_dir(dir);
    }
    let fut = c.output();
    let out = tokio::time::timeout(Duration::from_millis(timeout_ms), fut)
        .await
        .map_err(|_| format!("command '{cmd}' timed out after {timeout_ms}ms"))?
        .map_err(|e| format!("failed to spawn '{cmd}': {e}"))?;
    let code = out.status.code().unwrap_or(1);
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    Ok((code, stdout, stderr))
}

fn base64_encode(input: &[u8]) -> String {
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

fn detect_mime(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        "image/png"
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        "image/jpeg"
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        "image/gif"
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        "image/webp"
    } else if bytes.starts_with(b"%PDF-") {
        "application/pdf"
    } else if bytes.starts_with(&[0x50, 0x4B, 0x03, 0x04]) {
        "application/zip"
    } else if bytes.starts_with(b"ID3") || bytes.starts_with(&[0xFF, 0xFB]) {
        "audio/mpeg"
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WAVE" {
        "audio/wav"
    } else if std::str::from_utf8(bytes).is_ok() {
        let trimmed = bytes
            .iter()
            .copied()
            .skip_while(|b| b.is_ascii_whitespace())
            .next();
        if matches!(trimmed, Some(b'{') | Some(b'[')) {
            "application/json"
        } else {
            "text/plain"
        }
    } else {
        "application/octet-stream"
    }
}

pub fn collect_system_info() -> Value {
    let hostname = fs::read_to_string("/etc/hostname")
        .map(|s| s.trim().to_string())
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| std::env::var("HOSTNAME").ok())
        .unwrap_or_else(|| "localhost".to_string());

    let uptime_seconds = fs::read_to_string("/proc/uptime")
        .ok()
        .and_then(|s| {
            s.split_whitespace()
                .next()
                .and_then(|v| v.parse::<f64>().ok())
        })
        .map(|v| v.round() as u64)
        .unwrap_or(0);

    let loadavg: Vec<f64> = fs::read_to_string("/proc/loadavg")
        .ok()
        .map(|s| {
            s.split_whitespace()
                .take(3)
                .filter_map(|v| v.parse::<f64>().ok())
                .collect()
        })
        .unwrap_or_else(|| vec![0.0, 0.0, 0.0]);

    let mut mem_total = 0u64;
    let mut mem_avail = 0u64;
    if let Ok(raw) = fs::read_to_string("/proc/meminfo") {
        for line in raw.lines() {
            if let Some(rest) = line.strip_prefix("MemTotal:") {
                mem_total = rest
                    .split_whitespace()
                    .next()
                    .and_then(|v| v.parse::<u64>().ok())
                    .unwrap_or(0)
                    * 1024;
            } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
                mem_avail = rest
                    .split_whitespace()
                    .next()
                    .and_then(|v| v.parse::<u64>().ok())
                    .unwrap_or(0)
                    * 1024;
            }
        }
    }

    let cpu_count = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);

    json!({
        "hostname": hostname,
        "platform": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "runtime": format!("rust-omnigate/{}", env!("CARGO_PKG_VERSION")),
        "uptime_seconds": uptime_seconds,
        "loadavg": loadavg,
        "cpu_count": cpu_count,
        "memory": {
            "total": mem_total,
            "free": mem_avail,
            "used": mem_total.saturating_sub(mem_avail),
        }
    })
}

fn parse_skill_frontmatter(content: &str) -> (Option<String>, Option<String>) {
    let trimmed = content.trim_start();
    let Some(rest) = trimmed.strip_prefix("---") else {
        return (None, None);
    };
    let Some(end_idx) = rest.find("\n---") else {
        return (None, None);
    };
    let fm = &rest[..end_idx];
    let mut name = None;
    let mut desc = None;
    for line in fm.lines() {
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim();
            let val = v.trim().trim_matches('"').trim_matches('\'').to_string();
            if key == "name" && !val.is_empty() {
                name = Some(val);
            } else if key == "description" && !val.is_empty() {
                desc = Some(val);
            }
        }
    }
    (name, desc)
}

fn sanitize_skill_tool_name(raw: &str) -> String {
    let mut cleaned = String::new();
    let mut prev_dash = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-') {
            if ch == '-' {
                if !prev_dash && !cleaned.is_empty() {
                    cleaned.push('-');
                    prev_dash = true;
                }
            } else {
                cleaned.push(ch);
                prev_dash = false;
            }
        } else if !prev_dash && !cleaned.is_empty() {
            cleaned.push('-');
            prev_dash = true;
        }
    }
    let mut cleaned = cleaned.trim_matches('-').to_string();
    if let Some(first) = cleaned.chars().next()
        && !first.is_ascii_alphanumeric()
    {
        cleaned = format!("s-{cleaned}");
    }
    if cleaned.is_empty() {
        "skill".to_string()
    } else {
        cleaned.chars().take(100).collect()
    }
}

#[derive(Debug, Clone)]
pub struct SkillMeta {
    pub name: String,
    pub source: String,
    pub description: String,
    pub rel_path: String,
    pub full_path: PathBuf,
    pub size_bytes: u64,
    pub mtime_ms: u64,
}

#[derive(Clone, Default)]
pub struct BuiltinExecutor {
    skill_paths: Arc<Mutex<HashMap<String, PathBuf>>>,
    skill_meta: Arc<Mutex<HashMap<String, SkillMeta>>>,
}

impl BuiltinExecutor {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_builtin_server(server_id: &str) -> bool {
        server_id == OPS_SERVER_ID || server_id == SKILLS_SERVER_ID
    }

    pub fn bootstrap(&self, db: &Arc<Mutex<Connection>>) {
        let Ok(conn) = db.lock() else {
            return;
        };

        let ops_tools: &[(&str, &str, ToolTier, Value)] = &[
            (
                "system_info",
                "Info host OmniGate: hostname, OS, uptime, load CPU, RAM.",
                ToolTier::Read,
                json!({"type": "object", "properties": {}}),
            ),
            (
                "file_list",
                "Daftar isi direktori dalam allowed roots.",
                ToolTier::Read,
                json!({"type": "object", "properties": {"dir": {"type": "string"}}, "required": ["dir"]}),
            ),
            (
                "file_read",
                "Baca file teks dalam allowed roots.",
                ToolTier::Read,
                json!({"type": "object", "properties": {"path": {"type": "string"}, "max_chars": {"type": "number"}}, "required": ["path"]}),
            ),
            (
                "file_write",
                "Tulis file teks dalam allowed roots (ADMIN).",
                ToolTier::Write,
                json!({"type": "object", "properties": {"path": {"type": "string"}, "content": {"type": "string"}}, "required": ["path", "content"]}),
            ),
            (
                "file_delete",
                "Hapus file atau direktori dalam allowed roots (ADMIN, Tier 2 destructive — wajib approval manusia).",
                ToolTier::Destructive,
                json!({"type": "object", "properties": {"path": {"type": "string"}}, "required": ["path"]}),
            ),
            (
                "exec_command",
                "Jalankan shell command (bash -lc) di host OmniGate (ADMIN).",
                ToolTier::Write,
                json!({"type": "object", "properties": {"command": {"type": "string"}, "cwd": {"type": "string"}, "timeout_ms": {"type": "number"}}, "required": ["command"]}),
            ),
            (
                "pm2_list",
                "Daftar proses PM2 (pm2 jlist).",
                ToolTier::Read,
                json!({"type": "object", "properties": {}}),
            ),
            (
                "pm2_logs",
                "Tail log PM2 (--nostream).",
                ToolTier::Read,
                json!({"type": "object", "properties": {"name": {"type": "string"}, "lines": {"type": "number"}}, "required": ["name"]}),
            ),
            (
                "pm2_restart",
                "Restart proses PM2 (ADMIN).",
                ToolTier::Write,
                json!({"type": "object", "properties": {"name": {"type": "string"}}, "required": ["name"]}),
            ),
            (
                "docker_ps",
                "Daftar container Docker.",
                ToolTier::Read,
                json!({"type": "object", "properties": {}}),
            ),
            (
                "file_read_file",
                "Baca file APAPUN dalam allowed roots (maks 5MB) dengan deteksi MIME magic bytes.",
                ToolTier::Read,
                json!({"type": "object", "properties": {"path": {"type": "string"}}, "required": ["path"]}),
            ),
            (
                "file_read_image",
                "Baca file gambar (png/jpg/jpeg/webp/gif, maks 5MB) dalam allowed roots sebagai base64.",
                ToolTier::Read,
                json!({"type": "object", "properties": {"path": {"type": "string"}}, "required": ["path"]}),
            ),
            (
                "pm2_start",
                "Start app/script via PM2 (pm2 start) (ADMIN).",
                ToolTier::Write,
                json!({"type": "object", "properties": {"target": {"type": "string"}, "name": {"type": "string"}}}),
            ),
            (
                "pm2_stop",
                "Stop app PM2 (pm2 stop) (ADMIN).",
                ToolTier::Write,
                json!({"type": "object", "properties": {"name": {"type": "string"}}, "required": ["name"]}),
            ),
            (
                "docker_logs",
                "Log container Docker (docker logs --tail).",
                ToolTier::Read,
                json!({"type": "object", "properties": {"container": {"type": "string"}, "name": {"type": "string"}, "lines": {"type": "number"}}}),
            ),
            (
                "docker_restart",
                "Restart container Docker (docker restart) (ADMIN).",
                ToolTier::Write,
                json!({"type": "object", "properties": {"container": {"type": "string"}, "name": {"type": "string"}}}),
            ),
            (
                "service_status",
                "Status service systemd (system/user) dan/atau PM2 berdasarkan nama.",
                ToolTier::Read,
                json!({"type": "object", "properties": {"name": {"type": "string"}}, "required": ["name"]}),
            ),
        ];

        for (name, desc, tier, schema) in ops_tools {
            let _ = gateway::register_tool(
                &conn,
                OPS_SERVER_ID,
                &ToolDefinition {
                    name: (*name).to_string(),
                    description: Some((*desc).to_string()),
                    input_schema: Some(schema.clone()),
                    annotations: Some(json!({
                        "readOnlyHint": *tier == ToolTier::Read,
                        "destructiveHint": *tier == ToolTier::Destructive
                    })),
                },
                &RegisterToolOptions {
                    tier: *tier,
                    auto_approve: true,
                    revive_disabled: true,
                    ..Default::default()
                },
            );
        }

        let _ = conn.execute(
            "UPDATE tools
             SET status = 'ACTIVE',
                 is_enabled = 1,
                 approved_hash = COALESCE(pending_hash, approved_hash),
                 schema_json = COALESCE(pending_schema_json, schema_json),
                 description_full = COALESCE(pending_description_full, description_full),
                 description_compact = COALESCE(pending_description_compact, description_compact),
                 annotations_json = COALESCE(pending_annotations_json, annotations_json),
                 pending_hash = NULL,
                 pending_schema_json = NULL,
                 pending_description_full = NULL,
                 pending_description_compact = NULL,
                 pending_annotations_json = NULL,
                 schema_diff_json = NULL
             WHERE server_id = ?1",
            rusqlite::params![OPS_SERVER_ID],
        );

        // Enforce K9: upgrade existing server-ops::file_delete row to Tier 2 destructive.
        let _ = conn.execute(
            "UPDATE tools SET tier = 2, annotations_json = '{\"destructiveHint\":true,\"readOnlyHint\":false}', updated_at = CURRENT_TIMESTAMP
             WHERE id = 'server-ops::file_delete'",
            [],
        );

        drop(conn);
        let _ = self.rescan_skills(db);
    }

    fn skill_roots() -> Vec<(String, PathBuf)> {
        let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
            return Vec::new();
        };
        [
            ("hermes", home.join(".hermes").join("skills")),
            ("claude", home.join(".claude").join("skills")),
            ("agents", home.join(".agents").join("skills")),
        ]
        .into_iter()
        .map(|(src, p)| (src.to_string(), p))
        .collect()
    }

    pub fn rescan_skills(&self, db: &Arc<Mutex<Connection>>) -> Value {
        let started = std::time::Instant::now();
        let mut found_paths = HashMap::new();
        let mut found_meta = HashMap::new();
        let mut added = 0usize;
        let mut updated = 0usize;
        let mut removed = 0usize;

        let Ok(conn) = db.lock() else {
            return json!({ "error": "Database lock error." });
        };

        let before_active: HashSet<String> = conn
            .prepare("SELECT name FROM tools WHERE server_id = ?1 AND is_enabled = 1")
            .and_then(|mut s| {
                let rows = s.query_map(rusqlite::params![SKILLS_SERVER_ID], |r| {
                    r.get::<_, String>(0)
                })?;
                Ok(rows.flatten().collect())
            })
            .unwrap_or_default();

        for (source, dir) in Self::skill_roots() {
            if dir.is_dir() {
                Self::scan_skill_dir(
                    &dir,
                    &dir,
                    &source,
                    &mut found_paths,
                    &mut found_meta,
                    &conn,
                    &before_active,
                    &mut added,
                    &mut updated,
                );
            }
        }

        // Disable vanished skills whose SKILL.md no longer exists on disk (PRD §8.3).
        for old_name in &before_active {
            if !found_paths.contains_key(old_name) {
                let changed = conn
                    .execute(
                        "UPDATE tools SET is_enabled = 0, status = 'DISABLED', updated_at = CURRENT_TIMESTAMP
                         WHERE server_id = ?1 AND name = ?2",
                        rusqlite::params![SKILLS_SERVER_ID, old_name],
                    )
                    .unwrap_or(0);
                if changed > 0 {
                    removed += 1;
                }
            }
        }

        let total = found_paths.len();
        if let Ok(mut map) = self.skill_paths.lock() {
            *map = found_paths;
        }
        if let Ok(mut meta_map) = self.skill_meta.lock() {
            *meta_map = found_meta;
        }

        json!({
            "added": added,
            "updated": updated,
            "removed": removed,
            "total": total,
            "duration_ms": started.elapsed().as_millis() as u64,
        })
    }

    pub fn list_skills(&self, conn: &Connection) -> Vec<Value> {
        let mut status_map: HashMap<String, (String, bool)> = HashMap::new();
        if let Ok(mut stmt) = conn.prepare(
            "SELECT name, status, is_enabled FROM tools WHERE server_id = ?1",
        ) && let Ok(rows) = stmt.query_map(rusqlite::params![SKILLS_SERVER_ID], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)? != 0,
            ))
        }) {
            for (name, st, en) in rows.flatten() {
                status_map.insert(name, (st, en));
            }
        }
        let metas: Vec<SkillMeta> = self
            .skill_meta
            .lock()
            .map(|m| m.values().cloned().collect())
            .unwrap_or_default();
        let mut out: Vec<Value> = metas
            .into_iter()
            .map(|m| {
                let (st, en) = status_map
                    .get(&m.name)
                    .cloned()
                    .unwrap_or_else(|| ("ACTIVE".to_string(), true));
                json!({
                    "name": m.name,
                    "source": m.source,
                    "description": m.description,
                    "rel_path": m.rel_path,
                    "size_bytes": m.size_bytes,
                    "mtime_ms": m.mtime_ms,
                    "status": st,
                    "is_enabled": en,
                })
            })
            .collect();
        out.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
        out
    }

    pub fn read_skill_content(
        &self,
        name: &str,
        offset: usize,
        limit: usize,
    ) -> Result<Value, String> {
        let path = self
            .skill_paths
            .lock()
            .ok()
            .and_then(|m| m.get(name).cloned())
            .ok_or_else(|| format!("E_SKILL_NOT_FOUND: Skill '{name}' tidak ditemukan."))?;
        let real_target = fs::canonicalize(&path)
            .map_err(|e| format!("failed resolving skill path: {e}"))?;
        let allowed_roots: Vec<PathBuf> = Self::skill_roots()
            .into_iter()
            .filter_map(|(_, p)| fs::canonicalize(p).ok())
            .collect();
        if !allowed_roots.iter().any(|r| real_target.starts_with(r)) {
            return Err("E_SECURITY_SYMLINK_ESCAPE: Skill path escapes allowed skill roots.".into());
        }
        let raw = fs::read_to_string(&real_target)
            .map_err(|e| format!("failed reading skill '{name}': {e}"))?;
        let units: Vec<u16> = raw.encode_utf16().collect();
        let total_chars = units.len();
        let eff_limit = limit.clamp(1, 12_000);
        let lo = offset.min(total_chars);
        let hi = lo.saturating_add(eff_limit).min(total_chars);
        let content = String::from_utf16_lossy(&units[lo..hi]);
        Ok(json!({
            "name": name,
            "content": content,
            "offset": lo,
            "total_chars": total_chars,
            "remaining_chars": total_chars.saturating_sub(hi),
        }))
    }

    #[allow(clippy::too_many_arguments)]
    fn scan_skill_dir(
        root_dir: &Path,
        dir: &Path,
        source: &str,
        found: &mut HashMap<String, PathBuf>,
        found_meta: &mut HashMap<String, SkillMeta>,
        conn: &Connection,
        before_active: &HashSet<String>,
        added: &mut usize,
        updated: &mut usize,
    ) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        paths.sort();
        for p in paths {
            if p.is_dir() {
                Self::scan_skill_dir(
                    root_dir,
                    &p,
                    source,
                    found,
                    found_meta,
                    conn,
                    before_active,
                    added,
                    updated,
                );
            } else if p.file_name().and_then(|s| s.to_str()) == Some("SKILL.md")
                && let Ok(content) = fs::read_to_string(&p)
            {
                let (fm_name, fm_desc) = parse_skill_frontmatter(&content);
                let fallback_name = p
                    .parent()
                    .and_then(|d| d.file_name())
                    .and_then(|s| s.to_str())
                    .unwrap_or("skill")
                    .to_string();
                let raw_name = fm_name.unwrap_or(fallback_name);
                let mut tool_name = sanitize_skill_tool_name(&raw_name);
                if found.contains_key(&tool_name) {
                    tool_name = sanitize_skill_tool_name(&format!("{source}-{tool_name}"));
                }
                let desc = fm_desc.unwrap_or_else(|| format!("Skill: {raw_name}"));
                let meta = fs::metadata(&p).ok();
                let size_bytes = meta.as_ref().map(|m| m.len()).unwrap_or(0);
                let mtime_ms = meta
                    .as_ref()
                    .and_then(|m| m.modified().ok())
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_millis() as u64)
                    .unwrap_or(0);
                let rel_path = p
                    .strip_prefix(root_dir)
                    .map(|r| r.display().to_string())
                    .unwrap_or_else(|_| p.display().to_string());

                if gateway::register_tool(
                    conn,
                    SKILLS_SERVER_ID,
                    &ToolDefinition {
                        name: tool_name.clone(),
                        description: Some(format!("{desc} [skill: {source}:{raw_name}]")),
                        input_schema: Some(json!({"type": "object", "properties": {}})),
                        annotations: Some(json!({"readOnlyHint": true})),
                    },
                    &RegisterToolOptions {
                        tier: ToolTier::Read,
                        auto_approve: true,
                        revive_disabled: true,
                        ..Default::default()
                    },
                )
                .is_ok()
                {
                    if before_active.contains(&tool_name) {
                        *updated += 1;
                    } else {
                        *added += 1;
                    }
                    found.insert(tool_name.clone(), p.clone());
                    found_meta.insert(
                        tool_name.clone(),
                        SkillMeta {
                            name: tool_name,
                            source: source.to_string(),
                            description: desc,
                            rel_path,
                            full_path: p,
                            size_bytes,
                            mtime_ms,
                        },
                    );
                }
            }
        }
    }

    pub async fn execute_outcome(
        &self,
        server_id: &str,
        tool_name: &str,
        args: &Map<String, Value>,
        is_admin: bool,
    ) -> Result<UpstreamCallOutcome, String> {
        if server_id == OPS_SERVER_ID && tool_name == "file_read_image" {
            let roots = env_roots();
            let path_arg = args
                .get("path")
                .and_then(Value::as_str)
                .ok_or_else(|| "path is required".to_string())?;
            let resolved = resolve_in_roots(path_arg, &roots)?;
            let meta = fs::metadata(&resolved)
                .map_err(|e| format!("stat '{}' failed: {e}", resolved.display()))?;
            if meta.len() > 5 * 1024 * 1024 {
                return Err(format!(
                    "E_FILE_TOO_LARGE: '{}' melebihi batas 5MB.",
                    resolved.display()
                ));
            }
            let bytes = fs::read(&resolved)
                .map_err(|e| format!("read '{}' failed: {e}", resolved.display()))?;
            let mime = detect_mime(&bytes);
            if !mime.starts_with("image/") {
                return Err(format!(
                    "E_NOT_AN_IMAGE: '{}' terdeteksi sebagai {mime}.",
                    resolved.display()
                ));
            }
            let summary = serde_json::to_string_pretty(&json!({
                "path": resolved.display().to_string(),
                "mimeType": mime,
                "size": bytes.len(),
            }))
            .unwrap_or_else(|_| "{}".into());
            return Ok(UpstreamCallOutcome {
                result: UpstreamCallResult {
                    content: vec![
                        ContentBlock::Text { text: summary },
                        ContentBlock::Image {
                            data: base64_encode(&bytes),
                            mime_type: mime.to_string(),
                        },
                    ],
                    structured_content: None,
                    is_error: false,
                },
                image_mode: ServerImageMode::Passthrough,
            });
        }
        let text = self.execute(server_id, tool_name, args, is_admin).await?;
        Ok(UpstreamCallOutcome {
            result: UpstreamCallResult::text(text),
            image_mode: ServerImageMode::Placeholder,
        })
    }

    pub async fn execute(
        &self,
        server_id: &str,
        tool_name: &str,
        args: &Map<String, Value>,
        is_admin: bool,
    ) -> Result<String, String> {
        if server_id == SKILLS_SERVER_ID {
            let path_opt = self
                .skill_paths
                .lock()
                .ok()
                .and_then(|m| m.get(tool_name).cloned());
            let Some(skill_path) = path_opt else {
                return Err(format!(
                    "E_SKILL_NOT_FOUND: Skill '{tool_name}' tidak ditemukan."
                ));
            };
            return fs::read_to_string(&skill_path)
                .map_err(|e| format!("failed reading skill '{}': {e}", skill_path.display()));
        }

        if server_id != OPS_SERVER_ID {
            return Err(format!("Unknown builtin server '{server_id}'"));
        }

        if OPS_MUTATING_TOOLS.contains(&tool_name) && ops_require_admin() && !is_admin {
            return Err(format!(
                "E_PERMISSION_DENIED: server-ops::{tool_name} requires ADMIN permission."
            ));
        }

        let roots = env_roots();
        match tool_name {
            "system_info" => Ok(serde_json::to_string_pretty(&collect_system_info())
                .unwrap_or_else(|_| "{}".into())),
            "file_list" => {
                let dir_arg = args
                    .get("dir")
                    .or_else(|| args.get("path"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| "dir is required".to_string())?;
                let resolved = resolve_in_roots(dir_arg, &roots)?;
                let mut entries = Vec::new();
                let rd = fs::read_dir(&resolved)
                    .map_err(|e| format!("read_dir '{}' failed: {e}", resolved.display()))?;
                for e in rd.flatten() {
                    let meta = e.metadata().ok();
                    let kind = meta.as_ref().map_or("other", |m| {
                        if m.is_dir() {
                            "dir"
                        } else if m.is_file() {
                            "file"
                        } else {
                            "other"
                        }
                    });
                    let mtime_ms = meta
                        .as_ref()
                        .and_then(|m| m.modified().ok())
                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                        .map(|d| d.as_millis() as u64)
                        .unwrap_or(0);
                    entries.push(json!({
                        "name": e.file_name().to_string_lossy(),
                        "type": kind,
                        "size": meta.map(|m| m.len()).unwrap_or(0),
                        "mtime_ms": mtime_ms,
                    }));
                }
                entries.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
                Ok(serde_json::to_string_pretty(&json!({
                    "dir": resolved.display().to_string(),
                    "entries": entries,
                }))
                .unwrap_or_else(|_| "{}".into()))
            }
            "file_read" => {
                let path_arg = args
                    .get("path")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "path is required".to_string())?;
                let max_chars = args
                    .get("max_chars")
                    .and_then(Value::as_u64)
                    .map(|n| n as usize)
                    .unwrap_or(20_000);
                let resolved = resolve_in_roots(path_arg, &roots)?;
                let raw = fs::read_to_string(&resolved)
                    .map_err(|e| format!("read '{}' failed: {e}", resolved.display()))?;
                let total_bytes = raw.len();
                let truncated = raw.chars().count() > max_chars;
                let content: String = if truncated {
                    raw.chars().take(max_chars).collect()
                } else {
                    raw
                };
                Ok(serde_json::to_string_pretty(&json!({
                    "path": resolved.display().to_string(),
                    "size": total_bytes,
                    "truncated": truncated,
                    "content": content,
                }))
                .unwrap_or_else(|_| "{}".into()))
            }
            "file_write" => {
                let path_arg = args
                    .get("path")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "path is required".to_string())?;
                let content = args
                    .get("content")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "content is required".to_string())?;
                let resolved = resolve_in_roots(path_arg, &roots)?;
                if let Some(parent) = resolved.parent() {
                    fs::create_dir_all(parent)
                        .map_err(|e| format!("create parent dir failed: {e}"))?;
                }
                fs::write(&resolved, content.as_bytes())
                    .map_err(|e| format!("write '{}' failed: {e}", resolved.display()))?;
                Ok(serde_json::to_string_pretty(&json!({
                    "ok": true,
                    "path": resolved.display().to_string(),
                    "bytes": content.len(),
                }))
                .unwrap_or_else(|_| "{}".into()))
            }
            "file_delete" => {
                let path_arg = args
                    .get("path")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "path is required".to_string())?;
                let resolved = resolve_in_roots(path_arg, &roots)?;
                if resolved.is_dir() {
                    fs::remove_dir_all(&resolved)
                } else {
                    fs::remove_file(&resolved)
                }
                .map_err(|e| format!("delete '{}' failed: {e}", resolved.display()))?;
                Ok(serde_json::to_string_pretty(&json!({
                    "ok": true,
                    "deleted": resolved.display().to_string(),
                }))
                .unwrap_or_else(|_| "{}".into()))
            }
            "exec_command" => {
                let cmd = args
                    .get("command")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "command is required".to_string())?;
                if let Some(rule) = command_blocked(cmd) {
                    return Err(format!(
                        "E_COMMAND_BLOCKED: command ditolak oleh blocklist ({rule})."
                    ));
                }
                let cwd = match args.get("cwd").and_then(Value::as_str) {
                    Some(c) if !c.trim().is_empty() => resolve_in_roots(c, &roots)?,
                    _ => roots
                        .first()
                        .cloned()
                        .unwrap_or_else(|| PathBuf::from("/tmp")),
                };
                let timeout_ms = args
                    .get("timeout_ms")
                    .and_then(Value::as_u64)
                    .unwrap_or(30_000)
                    .clamp(1_000, 120_000);
                let (code, stdout, stderr) =
                    run_cli("bash", &["-lc", cmd], Some(&cwd), timeout_ms).await?;
                Ok(serde_json::to_string_pretty(&json!({
                    "exit_code": code,
                    "stdout": stdout,
                    "stderr": stderr,
                }))
                .unwrap_or_else(|_| "{}".into()))
            }
            "pm2_list" => {
                let (code, stdout, stderr) = run_cli("pm2", &["jlist"], None, 15_000).await?;
                if code != 0 {
                    return Err(format!("pm2 jlist failed ({code}): {stderr}"));
                }
                Ok(stdout)
            }
            "pm2_logs" => {
                let name = args
                    .get("name")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "name is required".to_string())?;
                let lines = args
                    .get("lines")
                    .and_then(Value::as_u64)
                    .unwrap_or(100)
                    .clamp(1, 1000)
                    .to_string();
                let (code, stdout, stderr) = run_cli(
                    "pm2",
                    &["logs", name, "--lines", &lines, "--nostream"],
                    None,
                    15_000,
                )
                .await?;
                if code != 0 {
                    return Err(format!("pm2 logs failed ({code}): {stderr}"));
                }
                Ok(format!("{stdout}\n{stderr}"))
            }
            "pm2_restart" => {
                let name = args
                    .get("name")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "name is required".to_string())?;
                let (code, stdout, stderr) =
                    run_cli("pm2", &["restart", name], None, 30_000).await?;
                if code != 0 {
                    return Err(format!("pm2 restart failed ({code}): {stderr}"));
                }
                Ok(stdout)
            }
            "docker_ps" => {
                let (code, stdout, stderr) = run_cli(
                    "docker",
                    &["ps", "-a", "--format", "{{json .}}"],
                    None,
                    15_000,
                )
                .await?;
                if code != 0 {
                    return Err(format!("docker ps failed ({code}): {stderr}"));
                }
                Ok(stdout)
            }
            "service_status" => {
                let name = args
                    .get("name")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "name is required".to_string())?;
                let (_, stdout, stderr) =
                    run_cli("systemctl", &["status", "--no-pager", name], None, 10_000).await?;
                Ok(format!("{stdout}\n{stderr}"))
            }
            "file_read_file" | "file_read_image" => {
                let path_arg = args
                    .get("path")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "path is required".to_string())?;
                let resolved = resolve_in_roots(path_arg, &roots)?;
                let meta = fs::metadata(&resolved)
                    .map_err(|e| format!("stat '{}' failed: {e}", resolved.display()))?;
                if meta.len() > 5 * 1024 * 1024 {
                    return Err(format!(
                        "E_FILE_TOO_LARGE: '{}' melebihi batas 5MB.",
                        resolved.display()
                    ));
                }
                let bytes = fs::read(&resolved)
                    .map_err(|e| format!("read '{}' failed: {e}", resolved.display()))?;
                let mime = detect_mime(&bytes);
                if tool_name == "file_read_image" && !mime.starts_with("image/") {
                    return Err(format!(
                        "E_NOT_AN_IMAGE: '{}' terdeteksi sebagai {mime}.",
                        resolved.display()
                    ));
                }
                if tool_name == "file_read_file"
                    && bytes.len() < 65_536
                    && (mime.starts_with("text/") || mime == "application/json")
                {
                    let text = String::from_utf8_lossy(&bytes).to_string();
                    Ok(serde_json::to_string_pretty(&json!({
                        "path": resolved.display().to_string(),
                        "mimeType": mime,
                        "size": bytes.len(),
                        "encoding": "utf-8",
                        "text": text,
                    }))
                    .unwrap_or_else(|_| "{}".into()))
                } else {
                    Ok(serde_json::to_string_pretty(&json!({
                        "path": resolved.display().to_string(),
                        "mimeType": mime,
                        "size": bytes.len(),
                        "encoding": "base64",
                        "data": base64_encode(&bytes),
                    }))
                    .unwrap_or_else(|_| "{}".into()))
                }
            }
            "pm2_start" => {
                let target = args
                    .get("target")
                    .or_else(|| args.get("script"))
                    .or_else(|| args.get("name"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| "target/name is required".to_string())?;
                let mut cli_args = vec!["start", target];
                let name_opt = args
                    .get("name")
                    .and_then(Value::as_str)
                    .filter(|n| *n != target);
                if let Some(n) = name_opt {
                    cli_args.push("--name");
                    cli_args.push(n);
                }
                let (code, stdout, stderr) = run_cli("pm2", &cli_args, None, 30_000).await?;
                if code != 0 {
                    return Err(format!("pm2 start failed ({code}): {stderr}"));
                }
                Ok(stdout)
            }
            "pm2_stop" => {
                let name = args
                    .get("name")
                    .or_else(|| args.get("target"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| "name is required".to_string())?;
                let (code, stdout, stderr) = run_cli("pm2", &["stop", name], None, 30_000).await?;
                if code != 0 {
                    return Err(format!("pm2 stop failed ({code}): {stderr}"));
                }
                Ok(stdout)
            }
            "docker_logs" => {
                let container = args
                    .get("container")
                    .or_else(|| args.get("name"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| "container is required".to_string())?;
                let lines = args
                    .get("lines")
                    .or_else(|| args.get("tail"))
                    .and_then(Value::as_u64)
                    .unwrap_or(100)
                    .clamp(1, 2000)
                    .to_string();
                let (code, stdout, stderr) = run_cli(
                    "docker",
                    &["logs", "--tail", &lines, container],
                    None,
                    15_000,
                )
                .await?;
                if code != 0 {
                    return Err(format!("docker logs failed ({code}): {stderr}"));
                }
                Ok(format!(
                    "{stdout}
{stderr}"
                ))
            }
            "docker_restart" => {
                let container = args
                    .get("container")
                    .or_else(|| args.get("name"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| "container is required".to_string())?;
                let (code, stdout, stderr) =
                    run_cli("docker", &["restart", container], None, 30_000).await?;
                if code != 0 {
                    return Err(format!("docker restart failed ({code}): {stderr}"));
                }
                Ok(stdout)
            }
            other => Err(format!(
                "E_UNKNOWN_OPS_TOOL: Unknown server-ops tool '{other}'"
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guards_roots_and_command_blocklist() {
        let roots = vec![PathBuf::from("/tmp")];
        assert!(resolve_in_roots("/tmp/demo.txt", &roots).is_ok());
        assert!(resolve_in_roots("/var/outside-root-demo", &roots).is_err());
        assert!(resolve_in_roots("/tmp/../var/outside-root-demo", &roots).is_err());

        assert!(command_blocked("rm -rf /").is_some());
        assert!(command_blocked("mkfs.ext4 /dev/sda").is_some());
        assert!(command_blocked("reboot").is_some());
        assert!(command_blocked("ls -la /tmp").is_none());
    }
}
