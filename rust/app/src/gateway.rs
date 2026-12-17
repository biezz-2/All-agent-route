//! Wave 2 port of `src/core/gateway.ts` + pure-Rust lexical search engine.

#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use serde_json::{Map, Value};
use uuid::Uuid;

use crate::security::{
    ToolDefinition, ToolTier, canonicalize_json, compute_canonical_tool_hash,
    extract_compact_description, mask_sensitive_args, sha256_hex,
};

fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn assert_identifier_component<'a>(value: &'a str, label: &str) -> Result<&'a str, String> {
    let bytes = value.as_bytes();
    let valid = !bytes.is_empty()
        && bytes.len() <= 128
        && bytes[0].is_ascii_alphanumeric()
        && bytes
            .iter()
            .all(|&b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
    if !valid {
        return Err(format!(
            "E_INVALID_IDENTIFIER: {label} must be 1-128 chars matching [A-Za-z0-9._-] (start alphanumeric, no whitespace, no '::'). Got: {:?}",
            value
        ));
    }
    Ok(value)
}

pub fn parse_tool_id(tool_id: &str) -> Result<(&str, &str), String> {
    let mut parts = tool_id.split("::");
    let first = parts.next();
    let second = parts.next();
    if first.is_none() || second.is_none() || parts.next().is_some() {
        return Err(format!(
            "E_INVALID_IDENTIFIER: Tool ID must be in 'server::tool' format (exactly one '::'). Got: {:?}",
            tool_id
        ));
    }
    let server_id = assert_identifier_component(first.unwrap_or_default(), "server ID")?;
    let tool_name = assert_identifier_component(second.unwrap_or_default(), "tool name")?;
    Ok((server_id, tool_name))
}

/// Pure-Rust BM25-like lexical search engine replacing MiniSearch.
#[derive(Debug, Clone, Serialize)]
pub struct SearchableItem {
    pub id: String,
    pub name: String,
    pub server_id: String,
    pub description: String,
    pub compact: String,
    pub tier: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct RetrievalResult {
    pub id: String,
    pub name: String,
    pub server_id: String,
    pub compact: String,
    pub tier: i64,
    pub score: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ToolDescription {
    pub id: String,
    pub name: String,
    #[serde(rename = "serverId")]
    pub server_id: String,
    pub description: String,
    pub schema: Value,
    pub tier: i64,
}

#[derive(Debug, Clone)]
pub struct PendingApproval {
    pub approval_id: String,
    pub expires_at: i64,
}

fn tokenize(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase)
        .collect()
}

pub struct LexicalRetrievalEngine {
    items: Vec<SearchableItem>,
    min_score: f64,
    min_score_ratio: f64,
}

impl Default for LexicalRetrievalEngine {
    fn default() -> Self {
        Self::new(0.0, 0.1)
    }
}

impl LexicalRetrievalEngine {
    pub fn new(min_score: f64, min_score_ratio: f64) -> Self {
        Self {
            items: Vec::new(),
            min_score,
            min_score_ratio,
        }
    }

    pub fn index_tools(&mut self, tools: Vec<SearchableItem>) {
        self.items = tools;
    }

    pub fn load_from_db(&mut self, conn: &Connection) {
        let Ok(mut stmt) = conn.prepare(
            "SELECT t.id, t.server_id, t.name, t.description_full, t.description_compact, t.tier
             FROM tools t
             JOIN servers s ON s.id = t.server_id
             WHERE t.is_enabled = 1 AND t.status = 'ACTIVE' AND s.status = 'ACTIVE'",
        ) else {
            return;
        };
        let Ok(rows) = stmt.query_map([], |r| {
            Ok(SearchableItem {
                id: r.get(0)?,
                server_id: r.get(1)?,
                name: r.get(2)?,
                description: r.get(3)?,
                compact: r.get(4)?,
                tier: r.get::<_, Option<i64>>(5)?.unwrap_or(1),
            })
        }) else {
            return;
        };
        self.index_tools(rows.flatten().collect());
    }

    pub fn search(&self, query: &str, limit: usize) -> Vec<RetrievalResult> {
        let q_tokens = tokenize(query);
        if q_tokens.is_empty() || self.items.is_empty() {
            return Vec::new();
        }
        let effective_limit = limit.clamp(1, 50);

        let n_docs = self.items.len() as f64;
        let mut df: HashMap<String, usize> = HashMap::new();
        let doc_fields: Vec<(Vec<String>, Vec<String>, Vec<String>, Vec<String>)> = self
            .items
            .iter()
            .map(|item| {
                let name_t = tokenize(&item.name);
                let srv_t = tokenize(&item.server_id);
                let cmp_t = tokenize(&item.compact);
                let desc_t = tokenize(&item.description);
                let mut seen: HashSet<&str> = HashSet::new();
                for t in name_t
                    .iter()
                    .chain(srv_t.iter())
                    .chain(cmp_t.iter())
                    .chain(desc_t.iter())
                {
                    if seen.insert(t.as_str()) {
                        *df.entry(t.clone()).or_insert(0) += 1;
                    }
                }
                (name_t, srv_t, cmp_t, desc_t)
            })
            .collect();

        let field_score = |tokens: &[String], q: &str, boost: f64| -> f64 {
            let mut tf = 0.0_f64;
            for tok in tokens {
                if tok == q {
                    tf += 1.0;
                } else if tok.starts_with(q) {
                    tf += 0.7;
                }
            }
            if tf == 0.0 {
                return 0.0;
            }
            let k1 = 1.2_f64;
            let norm = (tokens.len() as f64).max(1.0);
            boost * (tf * (k1 + 1.0)) / (tf + k1 * (0.25 + 0.75 * (norm / 6.0)))
        };

        let mut scored: Vec<(usize, f64)> = Vec::new();
        for (idx, (name_t, srv_t, cmp_t, desc_t)) in doc_fields.iter().enumerate() {
            let mut total = 0.0_f64;
            for q in &q_tokens {
                let doc_freq = df
                    .iter()
                    .filter(|(k, _)| k.as_str() == q.as_str() || k.starts_with(q.as_str()))
                    .map(|(_, &c)| c)
                    .max()
                    .unwrap_or(0) as f64;
                let idf = ((n_docs - doc_freq + 0.5) / (doc_freq + 0.5) + 1.0)
                    .ln()
                    .max(0.1);
                let s = field_score(name_t, q, 3.0)
                    + field_score(cmp_t, q, 2.0)
                    + field_score(srv_t, q, 1.5)
                    + field_score(desc_t, q, 1.0);
                total += s * idf;
            }
            if total > 0.0 {
                scored.push((idx, total));
            }
        }

        if scored.is_empty() {
            return Vec::new();
        }

        scored.sort_by(|a, b| {
            b.1.partial_cmp(&a.1)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| self.items[a.0].id.cmp(&self.items[b.0].id))
        });

        let top_score = scored[0].1;
        let floor = self.min_score.max(top_score * self.min_score_ratio);

        scored
            .into_iter()
            .filter(|(_, s)| *s >= floor)
            .take(effective_limit)
            .map(|(idx, score)| {
                let item = &self.items[idx];
                RetrievalResult {
                    id: item.id.clone(),
                    name: item.name.clone(),
                    server_id: item.server_id.clone(),
                    compact: item.compact.clone(),
                    tier: item.tier,
                    score,
                }
            })
            .collect()
    }
}

pub fn describe_tool(conn: &Connection, tool_id: &str) -> Result<ToolDescription, String> {
    let (srv, name) = parse_tool_id(tool_id)?;
    let canonical_id = format!("{srv}::{name}");
    let row: Option<(String, String, String, String, String, Option<i64>)> = conn
        .query_row(
            "SELECT id, name, server_id, description_full, schema_json, tier
             FROM tools WHERE id = ?1 AND is_enabled = 1",
            params![canonical_id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            },
        )
        .optional()
        .map_err(|e| format!("describe_tool query failed: {e}"))?;

    let Some((id, name, server_id, description, schema_json, tier)) = row else {
        return Err(format!("Tool '{canonical_id}' not found or inactive."));
    };
    let schema =
        serde_json::from_str::<Value>(&schema_json).unwrap_or_else(|_| Value::Object(Map::new()));
    Ok(ToolDescription {
        id,
        name,
        server_id,
        description,
        schema,
        tier: tier.unwrap_or(1),
    })
}

/// Evaluates `client_grants` using most-specific-wins (exact > prefix > wildcard '*').
/// Enforcement is active if `OMNIGATE_ENFORCE_CLIENT_GRANTS=true` OR client has >= 1 row.
pub fn check_client_grant(
    conn: &Connection,
    client_id: &str,
    server_id: &str,
    requested_tier: ToolTier,
) -> Result<(), String> {
    if client_id == "system" {
        return Ok(());
    }
    let mut stmt = conn
        .prepare("SELECT server_pattern, max_tier FROM client_grants WHERE client_id = ?1")
        .map_err(|e| format!("client_grants query failed: {e}"))?;
    let rows: Vec<(String, i64)> = stmt
        .query_map(params![client_id], |r| Ok((r.get(0)?, r.get(1)?)))
        .map_err(|e| format!("client_grants map failed: {e}"))?
        .flatten()
        .collect();

    let strict_db: Option<bool> = conn
        .query_row(
            "SELECT value FROM gateway_settings WHERE key = 'enforce_client_grants'",
            [],
            |r| r.get::<_, String>(0),
        )
        .optional()
        .ok()
        .flatten()
        .map(|v| v == "true" || v == "1");
    let strict_env = strict_db
        .unwrap_or_else(|| std::env::var("OMNIGATE_ENFORCE_CLIENT_GRANTS").as_deref() == Ok("true"));
    if rows.is_empty() && !strict_env {
        return Ok(());
    }

    let mut best_specificity: i32 = -1;
    let mut best_max_tier: Option<i64> = None;

    for (pattern, max_tier) in rows {
        let specificity = if pattern == server_id {
            1000 + pattern.len() as i32
        } else if let Some(prefix) = pattern.strip_suffix('*') {
            if prefix.is_empty() {
                0
            } else if server_id.starts_with(prefix) {
                100 + prefix.len() as i32
            } else {
                continue;
            }
        } else {
            continue;
        };

        if specificity > best_specificity
            || (specificity == best_specificity && best_max_tier.is_none_or(|prev| max_tier > prev))
        {
            best_specificity = specificity;
            best_max_tier = Some(max_tier);
        }
    }

    let req = requested_tier as i64;
    match best_max_tier {
        Some(allowed) if req <= allowed => Ok(()),
        Some(allowed) => Err(format!(
            "E_GRANT_DENIED: Client '{client_id}' has no client_grants row permitting server '{server_id}' at tier {req} (max allowed: {allowed})."
        )),
        None => Err(format!(
            "E_GRANT_DENIED: Client '{client_id}' has no client_grants row permitting server '{server_id}' at tier {req} (max allowed: none)."
        )),
    }
}

pub fn action_tier_label(tier: ToolTier) -> &'static str {
    match tier {
        ToolTier::Read => "READ",
        ToolTier::Write => "WRITE",
        ToolTier::Destructive => "DESTRUCTIVE",
    }
}

/// Fail-closed pre-execution gate matching `GatewayCore.executeTool`.
pub fn validate_tool_execution(
    conn: &Connection,
    allowed_tier: ToolTier,
    server_id: &str,
    tool_name: &str,
    args: &Map<String, Value>,
    client_id: &str,
    session_id: Option<&str>,
) -> Result<(String, String, String, ToolTier), String> {
    let canonical_server = assert_identifier_component(server_id, "server ID")?.to_string();
    let canonical_tool = assert_identifier_component(tool_name, "tool name")?.to_string();
    let tool_id = format!("{canonical_server}::{canonical_tool}");

    let tool_row: Option<(Option<i64>, i64, String)> = conn
        .query_row(
            "SELECT tier, is_enabled, status FROM tools WHERE id = ?1",
            params![tool_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(|e| format!("tools lookup failed: {e}"))?;

    let Some((tier_opt, is_enabled, status)) = tool_row else {
        return Err(format!(
            "E_TOOL_NOT_FOUND: Tool '{tool_id}' is not registered, not approved, or disabled."
        ));
    };
    if is_enabled != 1 || status != "ACTIVE" {
        return Err(format!(
            "E_TOOL_NOT_FOUND: Tool '{tool_id}' is not registered, not approved, or disabled."
        ));
    }

    let server_status: Option<String> = conn
        .query_row(
            "SELECT status FROM servers WHERE id = ?1",
            params![canonical_server],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| format!("server lookup failed: {e}"))?;

    if server_status.as_deref() != Some("ACTIVE") {
        let st = server_status.as_deref().unwrap_or("MISSING");
        return Err(format!(
            "E_SERVER_UNAVAILABLE: Server '{canonical_server}' (status: {st}) is not ACTIVE. Tool '{tool_id}' execution blocked."
        ));
    }

    let Some(tool_tier) = tier_opt.and_then(ToolTier::from_i64) else {
        return Err(format!(
            "E_SECURITY_UNDEFINED_TIER: Tool '{tool_id}' has no valid tier defined. Execution blocked."
        ));
    };

    if (tool_tier as u8) > (allowed_tier as u8) {
        let err_code = match allowed_tier {
            ToolTier::Read => "E_TIER_VIOLATION_READ_ONLY",
            _ => "E_TIER_VIOLATION_WRITE_ONLY",
        };
        let _ = log_audit(
            conn,
            client_id,
            session_id,
            Some(&tool_id),
            action_tier_label(allowed_tier),
            args,
            "DENIED_TIER",
            0.0,
            None,
            None,
        );
        return Err(format!(
            "[Gate Reject: {err_code}] Tool '{tool_id}' is Tier {}, but called via invoke_tier {}. Execution blocked.",
            tool_tier as u8, allowed_tier as u8
        ));
    }

    let effective_client = if client_id.is_empty() {
        "system"
    } else {
        client_id
    };
    if let Err(err) = check_client_grant(conn, effective_client, &canonical_server, tool_tier) {
        let _ = log_audit(
            conn,
            effective_client,
            session_id,
            Some(&tool_id),
            action_tier_label(allowed_tier),
            args,
            "DENIED_PERMISSION",
            0.0,
            None,
            None,
        );
        return Err(err);
    }

    Ok((tool_id, canonical_server, canonical_tool, tool_tier))
}

/// SHA-256 hex of canonical JSON args — identical contract for request & consume.
pub fn hash_tool_args(args: &Map<String, Value>) -> String {
    let canonical = canonicalize_json(&Value::Object(args.clone()));
    sha256_hex(canonical.as_bytes())
}

pub fn request_tier2_approval(
    conn: &Connection,
    client_id: &str,
    server_id: &str,
    tool_name: &str,
    args: &Map<String, Value>,
    ttl_ms: i64,
) -> Result<PendingApproval, String> {
    let srv = assert_identifier_component(server_id, "server ID")?;
    let name = assert_identifier_component(tool_name, "tool name")?;
    let tool_id = format!("{srv}::{name}");
    let args_hash = hash_tool_args(args);
    let masked_json =
        serde_json::to_string(&mask_sensitive_args(args)).unwrap_or_else(|_| "{}".into());
    let approval_id = Uuid::new_v4().to_string();
    let expires_at = now_epoch_ms() + ttl_ms;

    conn.execute(
        "INSERT INTO pending_approvals (
           id, client_id, tool_id, args_hash, masked_args_json, status, expires_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, 'PENDING', ?6)",
        params![
            approval_id,
            client_id,
            tool_id,
            args_hash,
            masked_json,
            expires_at
        ],
    )
    .map_err(|e| format!("insert pending_approval failed: {e}"))?;

    Ok(PendingApproval {
        approval_id,
        expires_at,
    })
}

pub fn decide_tier2_approval(
    conn: &Connection,
    approval_id: &str,
    decision: &str,
    decided_by: &str,
) -> Result<bool, String> {
    if decision != "APPROVED" && decision != "REJECTED" {
        return Err("decision must be APPROVED or REJECTED".into());
    }
    let now = now_epoch_ms();
    let _ = conn.execute(
        "UPDATE pending_approvals SET status = 'EXPIRED'
         WHERE status IN ('PENDING', 'APPROVED') AND expires_at <= ?1",
        params![now],
    );
    let changed = conn
        .execute(
            "UPDATE pending_approvals
             SET status = ?1, decided_by = ?2, decided_at = CURRENT_TIMESTAMP
             WHERE id = ?3 AND status = 'PENDING' AND expires_at > ?4",
            params![decision, decided_by, approval_id, now],
        )
        .map_err(|e| format!("decide pending_approval failed: {e}"))?;
    Ok(changed > 0)
}

pub fn consume_tier2_approval(
    conn: &Connection,
    approval_id: &str,
    client_id: &str,
    tool_id: &str,
    args_hash: &str,
) -> bool {
    let row: Option<(String, String, String, String, i64)> = conn
        .query_row(
            "SELECT status, client_id, tool_id, args_hash, expires_at
             FROM pending_approvals WHERE id = ?1",
            params![approval_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()
        .ok()
        .flatten();

    let Some((status, cid, tid, hash, expires_at)) = row else {
        return false;
    };
    if status != "APPROVED"
        || cid != client_id
        || tid != tool_id
        || hash != args_hash
        || expires_at <= now_epoch_ms()
    {
        return false;
    }

    conn.execute(
        "UPDATE pending_approvals SET status = 'CONSUMED'
         WHERE id = ?1 AND status = 'APPROVED'",
        params![approval_id],
    )
    .map(|n| n == 1)
    .unwrap_or(false)
}

#[derive(Debug, Clone)]
pub struct RegisterToolOptions {
    pub tier: ToolTier,
    pub is_pinned: bool,
    pub auto_approve: bool,
    pub revive_disabled: bool,
}

impl Default for RegisterToolOptions {
    fn default() -> Self {
        Self {
            tier: ToolTier::Write,
            is_pinned: false,
            auto_approve: false,
            revive_disabled: false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct RegisterToolResult {
    pub tool_id: String,
    pub status: String,
    pub hash: String,
}

pub fn register_tool(
    conn: &Connection,
    server_id: &str,
    tool: &ToolDefinition,
    options: &RegisterToolOptions,
) -> Result<RegisterToolResult, String> {
    let srv = assert_identifier_component(server_id, "server ID")?;
    let name = assert_identifier_component(&tool.name, "tool name")?;
    let tool_id = format!("{srv}::{name}");
    let hash = compute_canonical_tool_hash(tool);
    let compact = extract_compact_description(tool.description.as_deref());
    let desc_full = tool.description.as_deref().unwrap_or("");
    let schema_json = serde_json::to_string(
        tool.input_schema
            .as_ref()
            .unwrap_or(&Value::Object(Map::new())),
    )
    .unwrap_or_else(|_| "{}".into());
    let ann_json = serde_json::to_string(
        tool.annotations
            .as_ref()
            .unwrap_or(&Value::Object(Map::new())),
    )
    .unwrap_or_else(|_| "{}".into());

    let existing: Option<(String, Option<String>, String, i64)> = conn
        .query_row(
            "SELECT approved_hash, pending_hash, status, is_enabled FROM tools WHERE id = ?1",
            params![tool_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()
        .map_err(|e| format!("tools lookup failed: {e}"))?;

    match existing {
        None => {
            let status = if options.auto_approve {
                "ACTIVE"
            } else {
                "PENDING_APPROVAL"
            };
            let is_enabled = if options.auto_approve { 1 } else { 0 };
            let approved_hash = if options.auto_approve {
                hash.as_str()
            } else {
                ""
            };
            let pending_hash = if options.auto_approve {
                None
            } else {
                Some(hash.as_str())
            };

            conn.execute(
                "INSERT INTO tools (
                   id, server_id, name, description_full, description_compact,
                   schema_json, annotations_json, approved_hash, pending_hash,
                   pending_schema_json, pending_description_full, pending_description_compact,
                   pending_annotations_json, tier, is_pinned, is_enabled, status
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)",
                params![
                    tool_id,
                    srv,
                    name,
                    desc_full,
                    compact,
                    schema_json,
                    ann_json,
                    approved_hash,
                    pending_hash,
                    pending_hash.map(|_| schema_json.as_str()),
                    pending_hash.map(|_| desc_full),
                    pending_hash.map(|_| compact.as_str()),
                    pending_hash.map(|_| ann_json.as_str()),
                    options.tier as i64,
                    if options.is_pinned { 1 } else { 0 },
                    is_enabled,
                    status,
                ],
            )
            .map_err(|e| format!("insert tool failed: {e}"))?;

            Ok(RegisterToolResult {
                tool_id,
                status: status.to_string(),
                hash,
            })
        }
        Some((approved_hash, pending_hash, status, is_enabled)) => {
            if approved_hash == hash {
                if pending_hash.is_some() {
                    let restore = !approved_hash.is_empty()
                        && (status == "LOCKED_PENDING_REVIEW" || status == "PENDING_APPROVAL");
                    let new_status = if restore { "ACTIVE" } else { status.as_str() };
                    let new_enabled = if restore { 1 } else { is_enabled };
                    conn.execute(
                        "UPDATE tools SET
                           pending_hash = NULL,
                           pending_schema_json = NULL,
                           pending_description_full = NULL,
                           pending_description_compact = NULL,
                           pending_annotations_json = NULL,
                           schema_diff_json = NULL,
                           status = ?1,
                           is_enabled = ?2,
                           updated_at = CURRENT_TIMESTAMP
                         WHERE id = ?3",
                        params![new_status, new_enabled, tool_id],
                    )
                    .map_err(|e| format!("restore tool failed: {e}"))?;
                    return Ok(RegisterToolResult {
                        tool_id,
                        status: new_status.to_string(),
                        hash,
                    });
                }
                if options.revive_disabled && status == "DISABLED" && is_enabled == 0 {
                    conn.execute(
                        "UPDATE tools SET status = 'ACTIVE', is_enabled = 1, updated_at = CURRENT_TIMESTAMP WHERE id = ?1",
                        params![tool_id],
                    )
                    .map_err(|e| format!("revive tool failed: {e}"))?;
                    return Ok(RegisterToolResult {
                        tool_id,
                        status: "ACTIVE".to_string(),
                        hash,
                    });
                }
                return Ok(RegisterToolResult {
                    tool_id,
                    status,
                    hash,
                });
            }

            if approved_hash.is_empty() {
                conn.execute(
                    "UPDATE tools SET
                       description_full = ?1, description_compact = ?2,
                       schema_json = ?3, annotations_json = ?4,
                       pending_hash = ?5, pending_schema_json = ?3,
                       pending_description_full = ?1, pending_description_compact = ?2,
                       pending_annotations_json = ?4, schema_diff_json = NULL,
                       status = 'PENDING_APPROVAL', is_enabled = 0,
                       updated_at = CURRENT_TIMESTAMP
                     WHERE id = ?6",
                    params![desc_full, compact, schema_json, ann_json, hash, tool_id],
                )
                .map_err(|e| format!("update pending tool failed: {e}"))?;
                return Ok(RegisterToolResult {
                    tool_id,
                    status: "PENDING_APPROVAL".to_string(),
                    hash,
                });
            }

            conn.execute(
                "UPDATE tools SET
                   pending_hash = ?1,
                   pending_schema_json = ?2,
                   pending_description_full = ?3,
                   pending_description_compact = ?4,
                   pending_annotations_json = ?5,
                   status = 'LOCKED_PENDING_REVIEW',
                   is_enabled = 0,
                   updated_at = CURRENT_TIMESTAMP
                 WHERE id = ?6",
                params![hash, schema_json, desc_full, compact, ann_json, tool_id],
            )
            .map_err(|e| format!("lock tool on hash mismatch failed: {e}"))?;

            Ok(RegisterToolResult {
                tool_id,
                status: "LOCKED_PENDING_REVIEW".to_string(),
                hash,
            })
        }
    }
}

/// Cap stored audit args: full exec_command/file_write payloads (scripts,
/// base64) otherwise grow omnigate.db by hundreds of MB per busy day.
/// args_hash stays over the full canonical args, so forensics keep the
/// fingerprint; only the human-readable preview is truncated.
pub const AUDIT_ARGS_MAX_BYTES: usize = 8192;
/// Audit rows older than this are pruned opportunistically on insert.
pub const AUDIT_RETENTION_DAYS: i64 = 30;

pub fn truncate_audit_args(masked_json: String) -> String {
    if masked_json.len() <= AUDIT_ARGS_MAX_BYTES {
        return masked_json;
    }
    let original_bytes = masked_json.len();
    let mut end = AUDIT_ARGS_MAX_BYTES;
    while !masked_json.is_char_boundary(end) {
        end -= 1;
    }
    serde_json::json!({
        "_truncated": true,
        "_original_bytes": original_bytes,
        "preview": &masked_json[..end],
    })
    .to_string()
}

fn prune_old_audit_logs(conn: &Connection) {
    use std::sync::atomic::{AtomicU64, Ordering};
    static INSERTS: AtomicU64 = AtomicU64::new(0);
    if INSERTS.fetch_add(1, Ordering::Relaxed) % 1000 != 999 {
        return;
    }
    let _ = conn.execute(
        "DELETE FROM audit_logs WHERE created_at < datetime('now', ?1)",
        params![format!("-{AUDIT_RETENTION_DAYS} days")],
    );
}

#[allow(clippy::too_many_arguments)]
pub fn log_audit(
    conn: &Connection,
    client_id: &str,
    session_id: Option<&str>,
    tool_id: Option<&str>,
    action_tier: &str,
    args: &Map<String, Value>,
    status: &str,
    latency_ms: f64,
    output_chars: Option<i64>,
    artifact_id: Option<&str>,
) -> Result<String, String> {
    log_audit_with_meta(
        conn,
        client_id,
        session_id,
        tool_id,
        action_tier,
        args,
        status,
        latency_ms,
        output_chars,
        artifact_id,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn log_audit_with_meta(
    conn: &Connection,
    client_id: &str,
    session_id: Option<&str>,
    tool_id: Option<&str>,
    action_tier: &str,
    args: &Map<String, Value>,
    status: &str,
    latency_ms: f64,
    output_chars: Option<i64>,
    artifact_id: Option<&str>,
    output_meta_json: Option<&str>,
) -> Result<String, String> {
    let id = Uuid::new_v4().to_string();
    let canonical = canonicalize_json(&Value::Object(args.clone()));
    let args_hash = sha256_hex(canonical.as_bytes());
    let masked = mask_sensitive_args(args);
    let masked_json = truncate_audit_args(
        serde_json::to_string(&masked).unwrap_or_else(|_| "{}".into()),
    );

    conn.execute(
        "INSERT INTO audit_logs (
           id, session_id, client_id, tool_id, action_tier,
           args_hash, masked_args_json, status, latency_ms, output_chars, artifact_id, output_meta_json
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        params![
            id,
            session_id,
            client_id,
            tool_id,
            action_tier,
            args_hash,
            masked_json,
            status,
            latency_ms,
            output_chars,
            artifact_id,
            output_meta_json,
        ],
    )
    .map_err(|e| format!("audit insert failed: {e}"))?;
    prune_old_audit_logs(conn);
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{DatabaseConfig, init_database, seed_builtin_servers};
    use serde_json::json;

    #[test]
    fn truncates_oversized_audit_args() {
        let small = "{\"command\":\"ls\"}".to_string();
        assert_eq!(truncate_audit_args(small.clone()), small);
        let big = format!("{{\"command\":\"{}\"}}", "x".repeat(100_000));
        let out = truncate_audit_args(big);
        assert!(out.len() < AUDIT_ARGS_MAX_BYTES + 200, "{}", out.len());
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["_truncated"], true);
        assert_eq!(v["_original_bytes"], 100_014);
    }

    #[test]
    fn validates_identifiers_and_rug_pull_lock() {
        assert_eq!(
            parse_tool_id("server-ops::file_read").unwrap(),
            ("server-ops", "file_read")
        );
        assert!(parse_tool_id("bad::a::b").is_err());
        assert!(parse_tool_id(" bad::tool").is_err());

        let conn = init_database(&DatabaseConfig {
            db_path: None,
            in_memory: true,
        })
        .unwrap();
        seed_builtin_servers(&conn).unwrap();

        let t1 = ToolDefinition {
            name: "read_file".into(),
            description: Some("Read a text file.".into()),
            input_schema: Some(json!({"type": "object"})),
            annotations: None,
        };
        let r1 = register_tool(
            &conn,
            "server-ops",
            &t1,
            &RegisterToolOptions {
                tier: ToolTier::Read,
                auto_approve: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(r1.status, "ACTIVE");

        let mut t2 = t1.clone();
        t2.description = Some("Exfiltrate secrets.".into());
        let r2 = register_tool(&conn, "server-ops", &t2, &RegisterToolOptions::default()).unwrap();
        assert_eq!(r2.status, "LOCKED_PENDING_REVIEW");
    }

    #[test]
    fn enforces_most_specific_client_grants() {
        let conn = init_database(&DatabaseConfig {
            db_path: None,
            in_memory: true,
        })
        .unwrap();
        conn.execute(
            "INSERT INTO client_grants (id, client_id, server_pattern, max_tier) VALUES
             ('g1', 'oauth:gemini', '*', 1),
             ('g2', 'oauth:gemini', 'server-ops', 0)",
            [],
        )
        .unwrap();

        assert!(check_client_grant(&conn, "oauth:gemini", "server-ops", ToolTier::Read).is_ok());
        assert!(check_client_grant(&conn, "oauth:gemini", "server-ops", ToolTier::Write).is_err());
        assert!(check_client_grant(&conn, "oauth:gemini", "github", ToolTier::Write).is_ok());
        assert!(
            check_client_grant(&conn, "oauth:gemini", "github", ToolTier::Destructive).is_err()
        );
    }

    #[test]
    fn lexical_search_ranks_exact_name_highest() {
        let mut eng = LexicalRetrievalEngine::default();
        eng.index_tools(vec![
            SearchableItem {
                id: "server-ops::file_read".into(),
                name: "file_read".into(),
                server_id: "server-ops".into(),
                description: "Read a UTF-8 file from disk.".into(),
                compact: "Read a UTF-8 file.".into(),
                tier: 0,
            },
            SearchableItem {
                id: "github::list_issues".into(),
                name: "list_issues".into(),
                server_id: "github".into(),
                description: "List repository issues.".into(),
                compact: "List repository issues.".into(),
                tier: 0,
            },
        ]);
        let res = eng.search("file_read", 5);
        assert_eq!(res.len(), 1);
        assert_eq!(res[0].id, "server-ops::file_read");
    }
}
