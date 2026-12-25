//! Wave 2 + Wave 4 port of `src/config/serverHistory.ts`, `src/config/serverStore.ts`,
//! and `src/config/upstreamServers.ts`.

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use chrono::Utc;
use serde::{Deserialize, Serialize};

use crate::security::ToolTier;

pub const MAX_HISTORY: usize = 50;

#[derive(Debug, Clone, Serialize)]
pub struct HistoryEntry {
    pub file: String,
    pub timestamp: String,
    pub reason: String,
    pub bytes: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ServerImageMode {
    #[default]
    Placeholder,
    Passthrough,
    Artifact,
}

impl ServerImageMode {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "placeholder" => Some(Self::Placeholder),
            "passthrough" => Some(Self::Passthrough),
            "artifact" => Some(Self::Artifact),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Placeholder => "placeholder",
            Self::Passthrough => "passthrough",
            Self::Artifact => "artifact",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerYamlEntry {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(rename = "displayName", skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub args: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub env: Option<BTreeMap<String, String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub headers: Option<BTreeMap<String, String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth: Option<String>,
    #[serde(rename = "oauthScopes", skip_serializing_if = "Option::is_none")]
    pub oauth_scopes: Option<String>,
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    pub transport_type: Option<String>,
    #[serde(rename = "defaultTier", skip_serializing_if = "Option::is_none")]
    pub default_tier: Option<u8>,
    #[serde(rename = "autoApprove", skip_serializing_if = "Option::is_none")]
    pub auto_approve: Option<bool>,
    #[serde(rename = "requestTimeoutMs", skip_serializing_if = "Option::is_none")]
    pub request_timeout_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout: Option<u64>,
    #[serde(
        rename = "allowImagePassthrough",
        skip_serializing_if = "Option::is_none"
    )]
    pub allow_image_passthrough: Option<bool>,
    #[serde(rename = "imageMode", skip_serializing_if = "Option::is_none")]
    pub image_mode: Option<String>,
}

#[derive(Debug, Clone)]
pub enum UpstreamTransportConfig {
    Stdio {
        command: String,
        args: Vec<String>,
        env: BTreeMap<String, String>,
        cwd: Option<String>,
    },
    StreamableHttp {
        url: String,
        headers: BTreeMap<String, String>,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum UpstreamAuth {
    #[default]
    None,
    OAuth { scopes: Option<String> },
}
impl UpstreamAuth {
    pub fn is_oauth(&self) -> bool { matches!(self, UpstreamAuth::OAuth { .. }) }
}

#[derive(Debug, Clone)]
pub struct UpstreamServerConfig {
    pub id: String,
    pub display_name: String,
    pub default_tier: ToolTier,
    pub auto_approve: bool,
    pub request_timeout_ms: Option<u64>,
    pub allow_image_passthrough: bool,
    pub image_mode: ServerImageMode,
    pub auth: UpstreamAuth,
    pub transport: UpstreamTransportConfig,
}

impl UpstreamServerConfig {
    pub fn transport_name(&self) -> &'static str {
        match self.transport {
            UpstreamTransportConfig::Stdio { .. } => "stdio",
            UpstreamTransportConfig::StreamableHttp { .. } => "streamable-http",
        }
    }

    pub fn effective_timeout_ms(&self) -> u64 {
        self.request_timeout_ms.unwrap_or(match self.transport {
            UpstreamTransportConfig::Stdio { .. } => 120_000,
            UpstreamTransportConfig::StreamableHttp { .. } => 60_000,
        })
    }
}

#[cfg(unix)]
fn chmod_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(mode));
}

#[cfg(not(unix))]
fn chmod_mode(_path: &Path, _mode: u32) {}

pub fn load_expansion_env() -> HashMap<String, String> {
    let mut env = HashMap::new();
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        let dotenv_path = home.join(".hermes").join(".env");
        if let Ok(raw) = fs::read_to_string(dotenv_path) {
            for line in raw.lines() {
                let trimmed = line.trim();
                if trimmed.is_empty() || trimmed.starts_with('#') {
                    continue;
                }
                if let Some((k, v)) = trimmed.split_once('=') {
                    let key = k.trim();
                    let mut val = v.trim();
                    if ((val.starts_with('"') && val.ends_with('"'))
                        || (val.starts_with('\'') && val.ends_with('\'')))
                        && val.len() >= 2
                    {
                        val = &val[1..val.len() - 1];
                    }
                    if !key.is_empty() {
                        env.insert(key.to_string(), val.to_string());
                    }
                }
            }
        }
    }
    for (k, v) in std::env::vars() {
        env.insert(k, v);
    }
    env
}

pub fn expand_env_str(value: &str, env_map: &HashMap<String, String>) -> String {
    let bytes = value.as_bytes();
    let mut out = String::with_capacity(value.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'$'
            && bytes.get(i + 1) == Some(&b'{')
            && let Some(close_rel) = bytes[i + 2..].iter().position(|&b| b == b'}')
        {
            let name = &value[i + 2..i + 2 + close_rel];
            let valid = !name.is_empty()
                && (name.as_bytes()[0].is_ascii_alphabetic() || name.as_bytes()[0] == b'_')
                && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
            if valid {
                if let Some(val) = env_map.get(name) {
                    out.push_str(val);
                }
                i += 3 + close_rel;
                continue;
            }
        }
        let ch = value[i..].chars().next().unwrap_or_default();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

pub fn expand_entry_env(
    entry: &ServerYamlEntry,
    env_map: &HashMap<String, String>,
) -> ServerYamlEntry {
    let mut out = entry.clone();
    out.id = out.id.map(|s| expand_env_str(&s, env_map));
    out.display_name = out.display_name.map(|s| expand_env_str(&s, env_map));
    out.command = out.command.map(|s| expand_env_str(&s, env_map));
    out.cwd = out.cwd.map(|s| expand_env_str(&s, env_map));
    out.url = out.url.map(|s| expand_env_str(&s, env_map));
    out.auth = out.auth.map(|s| expand_env_str(&s, env_map));
    out.oauth_scopes = out.oauth_scopes.map(|s| expand_env_str(&s, env_map));
    out.transport_type = out.transport_type.map(|s| expand_env_str(&s, env_map));
    out.image_mode = out.image_mode.map(|s| expand_env_str(&s, env_map));
    out.args = out.args.map(|list| {
        list.into_iter()
            .map(|s| expand_env_str(&s, env_map))
            .collect()
    });
    out.env = out.env.map(|m| {
        m.into_iter()
            .map(|(k, v)| (k, expand_env_str(&v, env_map)))
            .collect()
    });
    out.headers = out.headers.map(|m| {
        m.into_iter()
            .map(|(k, v)| (k, expand_env_str(&v, env_map)))
            .collect()
    });
    out
}

pub fn sanitize_server_id(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(128));
    for ch in raw.chars() {
        if out.len() >= 128 {
            break;
        }
        if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-') {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    out
}

/// `auth: oauth` (DESIGN.md §5). Static Authorization header alongside it is
/// a config error, never silently overridden by the dynamic Bearer.
pub fn entry_auth(entry: &ServerYamlEntry) -> Result<UpstreamAuth, String> {
    match entry.auth.as_deref().map(|a| a.trim().to_ascii_lowercase()).as_deref() {
        None | Some("") | Some("none") => Ok(UpstreamAuth::None),
        Some("oauth") => {
            if entry.command.is_some() {
                return Err("E_INVALID_SERVER_CONFIG: auth: oauth hanya untuk server url (streamable-http).".into());
            }
            if entry.headers.as_ref().map(|h| h.keys().any(|k| k.eq_ignore_ascii_case("authorization"))).unwrap_or(false) {
                return Err("E_INVALID_SERVER_CONFIG: auth: oauth tidak boleh bersama header Authorization statis.".into());
            }
            Ok(UpstreamAuth::OAuth {
                scopes: entry.oauth_scopes.clone().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
            })
        }
        Some(other) => Err(format!("E_INVALID_SERVER_CONFIG: auth '{other}' tidak dikenal (pakai oauth atau kosong).")),
    }
}

pub fn entry_to_config(key: &str, entry: &ServerYamlEntry) -> Option<UpstreamServerConfig> {
    if entry.enabled == Some(false) {
        return None;
    }
    let id = sanitize_server_id(entry.id.as_deref().unwrap_or(key));
    let display_name = entry
        .display_name
        .clone()
        .unwrap_or_else(|| key.to_string());
    let default_tier = entry
        .default_tier
        .and_then(|t| ToolTier::from_i64(i64::from(t)))
        .unwrap_or(ToolTier::Write);
    let auto_approve = entry.auto_approve.unwrap_or(true);
    let request_timeout_ms = entry
        .request_timeout_ms
        .or_else(|| entry.timeout.map(|s| s.saturating_mul(1000)));
    let allow_image_passthrough = entry.allow_image_passthrough.unwrap_or(false);
    let image_mode = match entry.image_mode.as_deref().and_then(ServerImageMode::parse) {
        Some(ServerImageMode::Placeholder) => ServerImageMode::Placeholder,
        Some(ServerImageMode::Artifact) => {
            if entry.allow_image_passthrough == Some(false) {
                ServerImageMode::Placeholder
            } else {
                ServerImageMode::Artifact
            }
        }
        Some(ServerImageMode::Passthrough) => {
            if entry.allow_image_passthrough == Some(false) {
                ServerImageMode::Placeholder
            } else {
                ServerImageMode::Passthrough
            }
        }
        None => {
            if allow_image_passthrough {
                ServerImageMode::Passthrough
            } else {
                ServerImageMode::Placeholder
            }
        }
    };

    let auth = entry_auth(entry).ok()?;
    if let Some(ref cmd) = entry.command {
        return Some(UpstreamServerConfig {
            id,
            display_name,
            default_tier,
            auto_approve,
            request_timeout_ms,
            allow_image_passthrough,
            image_mode,
            auth,
            transport: UpstreamTransportConfig::Stdio {
                command: cmd.clone(),
                args: entry.args.clone().unwrap_or_default(),
                env: entry.env.clone().unwrap_or_default(),
                cwd: entry.cwd.clone(),
            },
        });
    }
    if let Some(ref url) = entry.url {
        return Some(UpstreamServerConfig {
            id,
            display_name,
            default_tier,
            auto_approve,
            request_timeout_ms,
            allow_image_passthrough,
            image_mode,
            auth,
            transport: UpstreamTransportConfig::StreamableHttp {
                url: url.clone(),
                headers: entry.headers.clone().unwrap_or_default(),
            },
        });
    }
    None
}

fn unquote_yaml_scalar(raw: &str) -> String {
    let s = raw.trim();
    if s.len() >= 2 && s.starts_with('"') && s.ends_with('"') {
        if let Ok(parsed) = serde_json::from_str::<String>(s) {
            return parsed;
        }
        return s[1..s.len() - 1].to_string();
    }
    if s.len() >= 2 && s.starts_with('\'') && s.ends_with('\'') {
        return s[1..s.len() - 1].replace("''", "'");
    }
    s.to_string()
}

fn quote_yaml_scalar(s: &str) -> String {
    let needs_quote = s.is_empty()
        || s.starts_with(' ')
        || s.ends_with(' ')
        || matches!(s, "true" | "false" | "null" | "~")
        || s.parse::<f64>().is_ok()
        || s.chars().any(|c| {
            matches!(
                c,
                ':' | '#'
                    | '['
                    | ']'
                    | '{'
                    | '}'
                    | ','
                    | '&'
                    | '*'
                    | '!'
                    | '|'
                    | '>'
                    | '\''
                    | '"'
                    | '%'
                    | '@'
                    | '`'
                    | '\n'
                    | '\r'
            )
        });
    if needs_quote {
        serde_json::to_string(s).unwrap_or_else(|_| format!("\"{s}\""))
    } else {
        s.to_string()
    }
}

fn parse_inline_string_array(raw: &str) -> Option<Vec<String>> {
    let trimmed = raw.trim();
    if !trimmed.starts_with('[') || !trimmed.ends_with(']') {
        return None;
    }
    let inner = trimmed[1..trimmed.len() - 1].trim();
    if inner.is_empty() {
        return Some(Vec::new());
    }
    Some(
        inner
            .split(',')
            .map(unquote_yaml_scalar)
            .filter(|s| !s.is_empty())
            .collect(),
    )
}

/// Pure-Rust indentation-aware YAML parser for `servers:` (`~/.omnigate/servers.yaml`)
/// and `mcp_servers:` (`~/.hermes/config.yaml`).
pub fn parse_servers_yaml(raw: &str, root_key: &str) -> BTreeMap<String, ServerYamlEntry> {
    let mut out: BTreeMap<String, ServerYamlEntry> = BTreeMap::new();
    let mut in_root = false;
    let mut root_indent: usize = 0;
    let mut current_server: Option<String> = None;
    let mut server_indent: usize = 0;
    let mut current_sub: Option<&'static str> = None; // "args" | "env" | "headers"

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = line.len() - line.trim_start_matches(' ').len();

        if !in_root {
            if let Some(rest) = trimmed.strip_prefix(root_key)
                && rest.trim_start().starts_with(':')
            {
                let after_colon = rest.trim_start().trim_start_matches(':').trim();
                in_root = true;
                root_indent = indent;
                if after_colon == "{}" {
                    break;
                }
            }
            continue;
        }

        if indent <= root_indent {
            break;
        }

        if current_server.is_none() || indent == server_indent {
            if let Some((k_raw, _)) = trimmed.split_once(':') {
                let key = unquote_yaml_scalar(k_raw);
                server_indent = indent;
                current_server = Some(key.clone());
                current_sub = None;
                out.entry(key).or_default();
            }
            continue;
        }

        let Some(ref srv_key) = current_server else {
            continue;
        };
        let entry = out.entry(srv_key.clone()).or_default();

        if indent <= server_indent + 2 && !trimmed.starts_with('-') {
            current_sub = None;
            if let Some((k_raw, v_raw)) = trimmed.split_once(':') {
                let field = unquote_yaml_scalar(k_raw);
                let val_trimmed = v_raw.trim();
                match field.as_str() {
                    "id" => entry.id = Some(unquote_yaml_scalar(val_trimmed)),
                    "displayName" => entry.display_name = Some(unquote_yaml_scalar(val_trimmed)),
                    "command" => entry.command = Some(unquote_yaml_scalar(val_trimmed)),
                    "cwd" => entry.cwd = Some(unquote_yaml_scalar(val_trimmed)),
                    "url" => entry.url = Some(unquote_yaml_scalar(val_trimmed)),
                    "auth" => entry.auth = Some(unquote_yaml_scalar(val_trimmed)),
                    "oauthScopes" => entry.oauth_scopes = Some(unquote_yaml_scalar(val_trimmed)),
                    "type" => entry.transport_type = Some(unquote_yaml_scalar(val_trimmed)),
                    "enabled" => entry.enabled = val_trimmed.parse::<bool>().ok(),
                    "autoApprove" => entry.auto_approve = val_trimmed.parse::<bool>().ok(),
                    "defaultTier" => entry.default_tier = val_trimmed.parse::<u8>().ok(),
                    "requestTimeoutMs" => {
                        entry.request_timeout_ms = val_trimmed.parse::<u64>().ok()
                    }
                    "timeout" => entry.timeout = val_trimmed.parse::<u64>().ok(),
                    "allowImagePassthrough" => {
                        entry.allow_image_passthrough = val_trimmed.parse::<bool>().ok()
                    }
                    "imageMode" => entry.image_mode = Some(unquote_yaml_scalar(val_trimmed)),
                    "args" => {
                        if let Some(arr) = parse_inline_string_array(val_trimmed) {
                            entry.args = Some(arr);
                        } else {
                            entry.args = Some(Vec::new());
                            current_sub = Some("args");
                        }
                    }
                    "env" => {
                        entry.env = Some(BTreeMap::new());
                        if val_trimmed != "{}" {
                            current_sub = Some("env");
                        }
                    }
                    "headers" => {
                        entry.headers = Some(BTreeMap::new());
                        if val_trimmed != "{}" {
                            current_sub = Some("headers");
                        }
                    }
                    _ => {}
                }
            }
            continue;
        }

        match current_sub {
            Some("args") => {
                if let Some(item) = trimmed.strip_prefix('-') {
                    entry
                        .args
                        .get_or_insert_with(Vec::new)
                        .push(unquote_yaml_scalar(item));
                }
            }
            Some("env") => {
                if let Some((k_raw, v_raw)) = trimmed.split_once(':') {
                    entry
                        .env
                        .get_or_insert_with(BTreeMap::new)
                        .insert(unquote_yaml_scalar(k_raw), unquote_yaml_scalar(v_raw));
                }
            }
            Some("headers") => {
                if let Some((k_raw, v_raw)) = trimmed.split_once(':') {
                    entry
                        .headers
                        .get_or_insert_with(BTreeMap::new)
                        .insert(unquote_yaml_scalar(k_raw), unquote_yaml_scalar(v_raw));
                }
            }
            _ => {}
        }
    }

    out
}

pub fn serialize_servers_yaml(servers: &BTreeMap<String, ServerYamlEntry>) -> String {
    if servers.is_empty() {
        return "servers: {}\n".to_string();
    }
    let mut out = String::from("servers:\n");
    for (key, e) in servers {
        out.push_str(&format!("  {}:\n", quote_yaml_scalar(key)));
        if let Some(ref v) = e.display_name {
            out.push_str(&format!("    displayName: {}\n", quote_yaml_scalar(v)));
        }
        if let Some(ref v) = e.command {
            out.push_str(&format!("    command: {}\n", quote_yaml_scalar(v)));
        }
        if let Some(ref v) = e.url {
            out.push_str(&format!("    url: {}\n", quote_yaml_scalar(v)));
        }
        if let Some(ref v) = e.transport_type {
            out.push_str(&format!("    type: {}\n", quote_yaml_scalar(v)));
        }
        if let Some(ref v) = e.cwd {
            out.push_str(&format!("    cwd: {}\n", quote_yaml_scalar(v)));
        }
        if let Some(ref v) = e.auth {
            out.push_str(&format!("    auth: {}\n", quote_yaml_scalar(v)));
        }
        if let Some(ref v) = e.oauth_scopes {
            out.push_str(&format!("    oauthScopes: {}\n", quote_yaml_scalar(v)));
        }
        if let Some(v) = e.enabled {
            out.push_str(&format!("    enabled: {v}\n"));
        }
        if let Some(v) = e.auto_approve {
            out.push_str(&format!("    autoApprove: {v}\n"));
        }
        if let Some(v) = e.default_tier {
            out.push_str(&format!("    defaultTier: {v}\n"));
        }
        if let Some(v) = e.request_timeout_ms {
            out.push_str(&format!("    requestTimeoutMs: {v}\n"));
        }
        if let Some(v) = e.timeout {
            out.push_str(&format!("    timeout: {v}\n"));
        }
        if let Some(v) = e.allow_image_passthrough {
            out.push_str(&format!("    allowImagePassthrough: {v}\n"));
        }
        if let Some(ref v) = e.image_mode {
            out.push_str(&format!("    imageMode: {}\n", quote_yaml_scalar(v)));
        }
        if let Some(ref args) = e.args {
            if args.is_empty() {
                out.push_str("    args: []\n");
            } else {
                out.push_str("    args:\n");
                for a in args {
                    out.push_str(&format!("      - {}\n", quote_yaml_scalar(a)));
                }
            }
        }
        if let Some(ref env) = e.env
            && !env.is_empty()
        {
            out.push_str("    env:\n");
            for (k, v) in env {
                out.push_str(&format!(
                    "      {}: {}\n",
                    quote_yaml_scalar(k),
                    quote_yaml_scalar(v)
                ));
            }
        }
        if let Some(ref headers) = e.headers
            && !headers.is_empty()
        {
            out.push_str("    headers:\n");
            for (k, v) in headers {
                out.push_str(&format!(
                    "      {}: {}\n",
                    quote_yaml_scalar(k),
                    quote_yaml_scalar(v)
                ));
            }
        }
        if let Some(ref v) = e.id {
            out.push_str(&format!("    id: {}\n", quote_yaml_scalar(v)));
        }
    }
    out
}

pub fn read_servers_doc(file_path: &Path) -> Result<BTreeMap<String, ServerYamlEntry>, String> {
    match fs::read_to_string(file_path) {
        Ok(raw) => Ok(parse_servers_yaml(&raw, "servers")),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(err) => Err(format!("read {} failed: {err}", file_path.display())),
    }
}

pub fn write_servers_doc(
    servers: &BTreeMap<String, ServerYamlEntry>,
    file_path: &Path,
) -> Result<(), String> {
    if let Some(parent) = file_path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create dir failed: {e}"))?;
        chmod_mode(parent, 0o700);
    }
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = file_path.with_extension(format!("yaml.tmp-{}-{nanos}", std::process::id()));
    let yaml = serialize_servers_yaml(servers);
    fs::write(&tmp, yaml.as_bytes()).map_err(|e| format!("write tmp yaml failed: {e}"))?;
    chmod_mode(&tmp, 0o600);
    fs::rename(&tmp, file_path).map_err(|e| format!("rename tmp yaml failed: {e}"))?;
    chmod_mode(file_path, 0o600);
    Ok(())
}

pub fn load_upstream_configs(
    hermes_config_path: Option<&Path>,
    extra_paths: &[PathBuf],
) -> Vec<UpstreamServerConfig> {
    let env_map = load_expansion_env();
    let mut configs: BTreeMap<String, UpstreamServerConfig> = BTreeMap::new();

    if let Some(hpath) = hermes_config_path
        && let Ok(raw) = fs::read_to_string(hpath)
    {
        for (key, entry) in parse_servers_yaml(&raw, "mcp_servers") {
            if key == "omnigate" {
                continue;
            }
            let expanded = expand_entry_env(&entry, &env_map);
            if let Err(e) = entry_auth(&expanded) {
                eprintln!("[config] server '{key}' ditolak: {e}");
                continue;
            }
            if let Some(cfg) = entry_to_config(&key, &expanded) {
                configs.insert(cfg.id.clone(), cfg);
            }
        }
    }

    for extra_path in extra_paths {
        let Ok(raw) = fs::read_to_string(extra_path) else {
            continue;
        };
        for (key, entry) in parse_servers_yaml(&raw, "servers") {
            if entry.enabled == Some(false) {
                let tombstone_id = sanitize_server_id(entry.id.as_deref().unwrap_or(&key));
                configs.remove(&tombstone_id);
                continue;
            }
            let expanded = expand_entry_env(&entry, &env_map);
            if let Err(e) = entry_auth(&expanded) {
                eprintln!("[config] server '{key}' ditolak: {e}");
                continue;
            }
            if let Some(cfg) = entry_to_config(&key, &expanded) {
                configs.insert(cfg.id.clone(), cfg);
            }
        }
    }

    configs.into_values().collect()
}

fn snapshot_path(dir: &Path, file: &str) -> Result<PathBuf, String> {
    let base = Path::new(file)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    if base != file || !base.ends_with(".yaml") {
        return Err(format!(
            "E_INVALID_SNAPSHOT: '{file}' bukan nama snapshot valid."
        ));
    }
    Ok(dir.join(base))
}

pub fn snapshot_servers_yaml(
    reason: &str,
    yaml_path: &Path,
    history_dir: &Path,
) -> Result<HistoryEntry, String> {
    fs::create_dir_all(history_dir).map_err(|e| format!("create history dir failed: {e}"))?;
    chmod_mode(history_dir, 0o700);

    let stored = match fs::read_to_string(yaml_path) {
        Ok(s) => s,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(err) => return Err(format!("read yaml failed: {err}")),
    };

    let ts = Utc::now().format("%Y-%m-%dT%H-%M-%S-%3fZ").to_string();
    let safe_reason: String = reason
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .take(60)
        .collect();
    let safe_reason = if safe_reason.is_empty() {
        "change".to_string()
    } else {
        safe_reason
    };
    let file = format!("{ts}__{safe_reason}.yaml");
    let target = snapshot_path(history_dir, &file)?;
    fs::write(&target, stored.as_bytes()).map_err(|e| format!("write snapshot failed: {e}"))?;
    chmod_mode(&target, 0o600);

    prune_history(history_dir);
    Ok(HistoryEntry {
        file,
        timestamp: ts,
        reason: reason.to_string(),
        bytes: stored.len() as u64,
    })
}

pub fn list_server_history(history_dir: &Path) -> Vec<HistoryEntry> {
    let Ok(entries) = fs::read_dir(history_dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            name.ends_with(".yaml").then_some(name)
        })
        .collect();
    names.sort();
    names.reverse();

    names
        .into_iter()
        .map(|file| {
            let stem = file.strip_suffix(".yaml").unwrap_or(&file);
            let (timestamp, reason) = match stem.split_once("__") {
                Some((ts, rest)) => (ts.to_string(), rest.to_string()),
                None => (stem.to_string(), String::new()),
            };
            let bytes = fs::metadata(history_dir.join(&file))
                .map(|m| m.len())
                .unwrap_or(0);
            HistoryEntry {
                file,
                timestamp,
                reason,
                bytes,
            }
        })
        .collect()
}

pub fn restore_servers_yaml_snapshot(
    file: &str,
    yaml_path: &Path,
    history_dir: &Path,
) -> Result<usize, String> {
    let src = snapshot_path(history_dir, file)?;
    let content = fs::read_to_string(&src).map_err(|e| format!("read snapshot failed: {e}"))?;
    if content.is_empty() {
        match fs::remove_file(yaml_path) {
            Ok(()) => return Ok(0),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(0),
            Err(err) => return Err(format!("remove yaml failed: {err}")),
        }
    }
    if let Some(parent) = yaml_path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create yaml parent failed: {e}"))?;
        chmod_mode(parent, 0o700);
    }
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = yaml_path.with_extension(format!("yaml.tmp-{}-{nanos}", std::process::id()));
    fs::write(&tmp, content.as_bytes()).map_err(|e| format!("write tmp yaml failed: {e}"))?;
    chmod_mode(&tmp, 0o600);
    fs::rename(&tmp, yaml_path).map_err(|e| format!("rename tmp yaml failed: {e}"))?;
    chmod_mode(yaml_path, 0o600);
    Ok(content.len())
}

fn prune_history(history_dir: &Path) {
    let Ok(entries) = fs::read_dir(history_dir) else {
        return;
    };
    let mut names: Vec<String> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            name.ends_with(".yaml").then_some(name)
        })
        .collect();
    names.sort();
    if names.len() > MAX_HISTORY {
        for old in &names[..names.len() - MAX_HISTORY] {
            let _ = fs::remove_file(history_dir.join(old));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    #[test]
    fn expands_env_and_sanitizes_id() {
        let mut env = HashMap::new();
        env.insert("API_KEY".into(), "secret123".into());
        assert_eq!(
            expand_env_str("Bearer ${API_KEY} ${MISSING}", &env),
            "Bearer secret123 "
        );
        assert_eq!(sanitize_server_id("http://a/b:1"), "http___a_b_1");
    }

    #[test]
    fn parses_roundtrips_and_applies_tombstones_for_servers_yaml() {
        let sample = "\
servers:
  waha:
    url: http://127.0.0.1:3008/mcp
    headers:
      x-api-key: secret_123
    enabled: true
  rust-anything:
    displayName: Rust Anything
    command: /usr/local/bin/rust-anything
    args:
      - mcp
    env:
      CARGO_BUILD_JOBS: \"1\"
    enabled: true
    requestTimeoutMs: 120000
";
        let parsed = parse_servers_yaml(sample, "servers");
        assert_eq!(parsed.len(), 2);
        assert_eq!(
            parsed["waha"].url.as_deref(),
            Some("http://127.0.0.1:3008/mcp")
        );
        assert_eq!(
            parsed["rust-anything"].args.as_ref().unwrap(),
            &vec!["mcp".to_string()]
        );
        assert_eq!(
            parsed["rust-anything"]
                .env
                .as_ref()
                .unwrap()
                .get("CARGO_BUILD_JOBS")
                .map(String::as_str),
            Some("1")
        );

        let serialized = serialize_servers_yaml(&parsed);
        let reparsed = parse_servers_yaml(&serialized, "servers");
        assert_eq!(parsed, reparsed);

        let root = std::env::temp_dir().join(format!("omnigate-loader-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let hermes = root.join("hermes.yaml");
        let extra = root.join("servers.yaml");
        fs::write(
            &hermes,
            "mcp_servers:\n  omnigate:\n    command: node\n  s1:\n    url: http://127.0.0.1:9001/mcp\n    enabled: true\n",
        )
        .unwrap();
        fs::write(
            &extra,
            "servers:\n  s1:\n    enabled: false\n  s2:\n    command: echo\n    args: [\"hi\"]\n",
        )
        .unwrap();

        let loaded = load_upstream_configs(Some(&hermes), &[extra]);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].id, "s2");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn snapshots_and_restores_yaml() {
        let root = std::env::temp_dir().join(format!("omnigate-cfg-test-{}", Uuid::new_v4()));
        let yaml = root.join("servers.yaml");
        let hist = root.join("history");
        fs::create_dir_all(&root).unwrap();
        fs::write(&yaml, "servers:\n  a:\n    enabled: true\n").unwrap();

        let snap = snapshot_servers_yaml("update:a", &yaml, &hist).unwrap();
        fs::write(&yaml, "servers: {}\n").unwrap();
        let bytes = restore_servers_yaml_snapshot(&snap.file, &yaml, &hist).unwrap();
        assert!(bytes > 0);
        assert!(fs::read_to_string(&yaml).unwrap().contains("enabled: true"));

        let list = list_server_history(&hist);
        assert_eq!(list.len(), 1);
        assert!(restore_servers_yaml_snapshot("../evil.yaml", &yaml, &hist).is_err());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn parses_image_passthrough_opt_in_and_defaults_off() {
        let sample = "\
servers:
  default-srv:
    url: http://127.0.0.1:8000/mcp
    enabled: true
  optin-srv:
    url: http://127.0.0.1:8795/mcp
    enabled: true
    allowImagePassthrough: true
  artifact-srv:
    url: http://127.0.0.1:8796/mcp
    enabled: true
    allowImagePassthrough: true
    imageMode: artifact
  denied-override:
    url: http://127.0.0.1:8797/mcp
    enabled: true
    allowImagePassthrough: false
    imageMode: passthrough
";
        let parsed = parse_servers_yaml(sample, "servers");
        let serialized = serialize_servers_yaml(&parsed);
        assert_eq!(parsed, parse_servers_yaml(&serialized, "servers"));

        let c_def = entry_to_config("default-srv", &parsed["default-srv"]).unwrap();
        assert!(!c_def.allow_image_passthrough);
        assert_eq!(c_def.image_mode, ServerImageMode::Placeholder);

        let c_opt = entry_to_config("optin-srv", &parsed["optin-srv"]).unwrap();
        assert!(c_opt.allow_image_passthrough);
        assert_eq!(c_opt.image_mode, ServerImageMode::Passthrough);

        let c_art = entry_to_config("artifact-srv", &parsed["artifact-srv"]).unwrap();
        assert_eq!(c_art.image_mode, ServerImageMode::Artifact);

        let c_den = entry_to_config("denied-override", &parsed["denied-override"]).unwrap();
        assert_eq!(c_den.image_mode, ServerImageMode::Placeholder);
    }

    #[test]
    fn oauth_auth_roundtrip_and_rejections() {
        let yaml = "servers:\n  figma-official:\n    url: https://mcp.example.com/mcp\n    auth: oauth\n    oauthScopes: read write\n";
        let parsed = parse_servers_yaml(yaml, "servers");
        let cfg = entry_to_config("figma-official", &parsed["figma-official"]).unwrap();
        assert_eq!(cfg.auth, UpstreamAuth::OAuth { scopes: Some("read write".into()) });
        let round = serialize_servers_yaml(&parsed);
        assert!(round.contains("auth: oauth") && round.contains("oauthScopes: read write"), "{round}");
        // Static Authorization + oauth = rejected, not overridden.
        let bad = parse_servers_yaml("servers:\n  x:\n    url: https://mcp.example.com/mcp\n    auth: oauth\n    headers:\n      Authorization: Bearer static\n", "servers");
        assert!(entry_auth(&bad["x"]).is_err());
        assert!(entry_to_config("x", &bad["x"]).is_none());
        // Unknown auth and oauth-on-stdio rejected.
        let unk = parse_servers_yaml("servers:\n  x:\n    url: https://mcp.example.com/mcp\n    auth: magic\n", "servers");
        assert!(entry_auth(&unk["x"]).is_err());
        let stdio = parse_servers_yaml("servers:\n  x:\n    command: foo\n    auth: oauth\n", "servers");
        assert!(entry_auth(&stdio["x"]).is_err());
    }
}
