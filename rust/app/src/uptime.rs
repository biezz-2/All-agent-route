//! Realtime EventHub (SSE broadcast) and persistent Uptime / Downtime Incident Engine (Schema v10).
//! Heartbeats are served purely from memory (zero DB writes per 2s tick).
//! Probe samples are persisted in a single SQLite transaction per probe cycle.

#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::task::{Context, Poll};
use std::time::{SystemTime, UNIX_EPOCH};

use axum::response::sse::Event;
use futures_core::Stream;
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use serde_json::{Value, json};
use tokio::sync::broadcast;

use crate::security::sanitize_error_string;

pub const GATEWAY_TARGET_ID: &str = "__gateway__";
pub const GATEWAY_TARGET_NAME: &str = "OmniGate Gateway";
pub const MAX_SSE_CLIENTS: usize = 20;
const SAMPLE_MIN_PERSIST_INTERVAL_MS: i64 = 60_000;

pub fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[derive(Debug, Clone)]
pub struct RealtimeEvent {
    pub kind: &'static str,
    pub data: String,
}

#[derive(Clone)]
pub struct EventHub {
    tx: broadcast::Sender<RealtimeEvent>,
    active_sse: Arc<AtomicUsize>,
    in_flight_calls: Arc<AtomicUsize>,
}

impl Default for EventHub {
    fn default() -> Self {
        let (tx, _) = broadcast::channel(256);
        Self {
            tx,
            active_sse: Arc::new(AtomicUsize::new(0)),
            in_flight_calls: Arc::new(AtomicUsize::new(0)),
        }
    }
}

impl EventHub {
    pub fn emit(&self, kind: &'static str, payload: &Value) {
        if self.tx.receiver_count() == 0 {
            return;
        }
        let data = serde_json::to_string(payload).unwrap_or_else(|_| "{}".to_string());
        let _ = self.tx.send(RealtimeEvent { kind, data });
    }

    pub fn try_subscribe(&self) -> Option<SseEventStream> {
        let prev = self.active_sse.fetch_add(1, Ordering::AcqRel);
        if prev >= MAX_SSE_CLIENTS {
            self.active_sse.fetch_sub(1, Ordering::AcqRel);
            return None;
        }
        let rx = self.tx.subscribe();
        Some(SseEventStream {
            state: Some(Box::pin(recv_next(rx))),
            counter: self.active_sse.clone(),
        })
    }

    pub fn active_subscribers(&self) -> usize {
        self.active_sse.load(Ordering::Acquire)
    }

    pub fn enter_call(&self) -> InFlightGuard {
        self.in_flight_calls.fetch_add(1, Ordering::AcqRel);
        InFlightGuard {
            counter: self.in_flight_calls.clone(),
        }
    }

    pub fn in_flight_count(&self) -> usize {
        self.in_flight_calls.load(Ordering::Acquire)
    }
}

pub struct InFlightGuard {
    counter: Arc<AtomicUsize>,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::AcqRel);
    }
}

type RecvFut = Pin<
    Box<
        dyn std::future::Future<
                Output = (
                    broadcast::Receiver<RealtimeEvent>,
                    Result<RealtimeEvent, broadcast::error::RecvError>,
                ),
            > + Send,
    >,
>;

async fn recv_next(
    mut rx: broadcast::Receiver<RealtimeEvent>,
) -> (
    broadcast::Receiver<RealtimeEvent>,
    Result<RealtimeEvent, broadcast::error::RecvError>,
) {
    let res = rx.recv().await;
    (rx, res)
}

/// Zero-extra-crate, true async-wakeup SSE Stream backed by `tokio::sync::broadcast`.
/// Releases the subscriber slot cleanly on Drop.
pub struct SseEventStream {
    state: Option<RecvFut>,
    counter: Arc<AtomicUsize>,
}

impl Drop for SseEventStream {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::AcqRel);
    }
}

impl Stream for SseEventStream {
    type Item = Result<Event, std::convert::Infallible>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let Some(mut fut) = self.state.take() else {
            return Poll::Ready(None);
        };
        match fut.as_mut().poll(cx) {
            Poll::Pending => {
                self.state = Some(fut);
                Poll::Pending
            }
            Poll::Ready((rx, res)) => match res {
                Ok(ev) => {
                    self.state = Some(Box::pin(recv_next(rx)));
                    Poll::Ready(Some(Ok(Event::default().event(ev.kind).data(ev.data))))
                }
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    self.state = Some(Box::pin(recv_next(rx)));
                    Poll::Ready(Some(Ok(Event::default()
                        .event("resync")
                        .data(r#"{"reason":"lagged"}"#))))
                }
                Err(broadcast::error::RecvError::Closed) => Poll::Ready(None),
            },
        }
    }
}

#[derive(Debug, Clone)]
pub struct ProbeSample {
    pub target_id: String,
    pub target_name: String,
    pub status: &'static str, // "UP" | "DEGRADED" | "DOWN" | "IDLE"
    pub latency_ms: Option<i64>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default)]
struct TargetTrack {
    last_status: String,
    last_persisted_ms: i64,
    consecutive_fails: u32,
    first_fail_ms: Option<i64>,
}

/// Tracks anti-flapping state (2 consecutive fails before opening an incident)
/// and throttles unchanged sample persistence to >= 60s per target.
#[derive(Clone, Default)]
pub struct UptimeTracker {
    tracks: Arc<StdMutex<HashMap<String, TargetTrack>>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct StatusTransition {
    pub target_id: String,
    pub target_name: String,
    pub old_status: String,
    pub new_status: String,
    pub latency_ms: Option<i64>,
    pub error: Option<String>,
}

impl UptimeTracker {
    pub fn record_batch(
        &self,
        conn: &Connection,
        samples: &[ProbeSample],
        now_ms: i64,
    ) -> Result<Vec<StatusTransition>, String> {
        let mut transitions = Vec::new();
        let mut tracks = self
            .tracks
            .lock()
            .map_err(|_| "uptime tracker lock poisoned".to_string())?;

        conn.execute_batch("SAVEPOINT sp_uptime_batch;")
            .map_err(|e| format!("uptime savepoint failed: {e}"))?;

        let mut run = || -> Result<(), String> {
            for s in samples {
                let err_clean = s
                    .error
                    .as_deref()
                    .map(|e| sanitize_error_string(e, 500));
                let entry = tracks.entry(s.target_id.clone()).or_default();
                let old_status = entry.last_status.clone();
                let status_changed = !old_status.is_empty() && old_status != s.status;

                if status_changed {
                    transitions.push(StatusTransition {
                        target_id: s.target_id.clone(),
                        target_name: s.target_name.clone(),
                        old_status: old_status.clone(),
                        new_status: s.status.to_string(),
                        latency_ms: s.latency_ms,
                        error: err_clean.clone(),
                    });
                }

                let should_persist = entry.last_persisted_ms == 0
                    || status_changed
                    || (now_ms - entry.last_persisted_ms) >= SAMPLE_MIN_PERSIST_INTERVAL_MS;

                if should_persist {
                    conn.execute(
                        "INSERT INTO uptime_samples (target_id, status, latency_ms, error, checked_at)
                         VALUES (?1, ?2, ?3, ?4, ?5)",
                        params![s.target_id, s.status, s.latency_ms, err_clean, now_ms],
                    )
                    .map_err(|e| format!("insert uptime_sample failed: {e}"))?;
                    entry.last_persisted_ms = now_ms;
                }

                // Incident state machine (anti-flapping: 2 consecutive fails to open).
                match s.status {
                    "UP" => {
                        entry.consecutive_fails = 0;
                        entry.first_fail_ms = None;
                        close_open_incident(conn, &s.target_id, now_ms)?;
                    }
                    "DEGRADED" | "DOWN" => {
                        entry.consecutive_fails = entry.consecutive_fails.saturating_add(1);
                        if entry.first_fail_ms.is_none() {
                            entry.first_fail_ms = Some(now_ms);
                        }
                        if entry.consecutive_fails >= 2 {
                            let started = entry.first_fail_ms.unwrap_or(now_ms);
                            let sev = if s.status == "DOWN" || entry.consecutive_fails >= 4 {
                                "DOWN"
                            } else {
                                "DEGRADED"
                            };
                            open_or_escalate_incident(
                                conn,
                                &s.target_id,
                                &s.target_name,
                                sev,
                                started,
                                err_clean.as_deref(),
                            )?;
                        }
                    }
                    _ => {
                        // IDLE does not trigger or resolve incidents.
                    }
                }
                entry.last_status = s.status.to_string();
            }
            Ok(())
        };

        if let Err(err) = run() {
            let _ = conn.execute_batch(
                "ROLLBACK TO SAVEPOINT sp_uptime_batch; RELEASE SAVEPOINT sp_uptime_batch;",
            );
            return Err(err);
        }
        conn.execute_batch("RELEASE SAVEPOINT sp_uptime_batch;")
            .map_err(|e| format!("release uptime savepoint failed: {e}"))?;
        Ok(transitions)
    }
}

fn open_or_escalate_incident(
    conn: &Connection,
    target_id: &str,
    target_name: &str,
    severity: &str,
    started_at: i64,
    last_error: Option<&str>,
) -> Result<(), String> {
    let existing: Option<(i64, String)> = conn
        .query_row(
            "SELECT id, severity FROM uptime_incidents WHERE target_id = ?1 AND resolved_at IS NULL",
            params![target_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(|e| format!("lookup open incident failed: {e}"))?;

    match existing {
        Some((id, cur_sev)) => {
            let next_sev = if cur_sev == "DOWN" || severity == "DOWN" {
                "DOWN"
            } else {
                "DEGRADED"
            };
            conn.execute(
                "UPDATE uptime_incidents SET severity = ?1, last_error = COALESCE(?2, last_error) WHERE id = ?3",
                params![next_sev, last_error, id],
            )
            .map_err(|e| format!("update incident failed: {e}"))?;
        }
        None => {
            conn.execute(
                "INSERT INTO uptime_incidents (target_id, target_name, severity, started_at, last_error)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![target_id, target_name, severity, started_at, last_error],
            )
            .map_err(|e| format!("insert incident failed: {e}"))?;
        }
    }
    Ok(())
}

fn close_open_incident(conn: &Connection, target_id: &str, resolved_at: i64) -> Result<(), String> {
    let open: Option<(i64, i64)> = conn
        .query_row(
            "SELECT id, started_at FROM uptime_incidents WHERE target_id = ?1 AND resolved_at IS NULL",
            params![target_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(|e| format!("lookup open incident failed: {e}"))?;

    if let Some((id, started_at)) = open {
        let dur_sec = ((resolved_at - started_at).max(0)) / 1000;
        conn.execute(
            "UPDATE uptime_incidents SET resolved_at = ?1, duration_seconds = ?2 WHERE id = ?3",
            params![resolved_at, dur_sec, id],
        )
        .map_err(|e| format!("close incident failed: {e}"))?;
    }
    Ok(())
}

/// Detects downtime gap since last `__gateway__` heartbeat before this startup.
/// If gap > max(3 * probe_interval_sec, 90s), records a resolved DOWN incident.
pub fn detect_gateway_startup_gap(
    conn: &Connection,
    now_ms: i64,
    probe_interval_sec: u64,
) -> Result<Option<i64>, String> {
    let last: Option<(i64, Option<String>)> = conn
        .query_row(
            "SELECT checked_at, error FROM uptime_samples
             WHERE target_id = ?1 ORDER BY checked_at DESC LIMIT 1",
            params![GATEWAY_TARGET_ID],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(|e| format!("query last gateway sample failed: {e}"))?;

    let threshold_ms = ((probe_interval_sec.saturating_mul(3)).max(90) as i64) * 1000;
    let mut recorded_gap_sec = None;

    if let Some((last_ms, last_err)) = last {
        let gap_ms = now_ms.saturating_sub(last_ms);
        if gap_ms > threshold_ms {
            let dur_sec = gap_ms / 1000;
            let reason = if last_err.as_deref() == Some("graceful shutdown") {
                "gateway stopped gracefully (planned restart/deploy)"
            } else {
                "gateway process not running (restart or crash)"
            };
            // Ensure any previous open gateway incident is closed first
            close_open_incident(conn, GATEWAY_TARGET_ID, now_ms)?;
            conn.execute(
                "INSERT INTO uptime_incidents (target_id, target_name, severity, started_at, resolved_at, duration_seconds, last_error)
                 VALUES (?1, ?2, 'DOWN', ?3, ?4, ?5, ?6)",
                params![
                    GATEWAY_TARGET_ID,
                    GATEWAY_TARGET_NAME,
                    last_ms,
                    now_ms,
                    dur_sec,
                    reason
                ],
            )
            .map_err(|e| format!("insert startup gap incident failed: {e}"))?;
            recorded_gap_sec = Some(dur_sec);
        }
    }

    // Record initial UP sample on boot
    conn.execute(
        "INSERT INTO uptime_samples (target_id, status, latency_ms, error, checked_at)
         VALUES (?1, 'UP', 0, NULL, ?2)",
        params![GATEWAY_TARGET_ID, now_ms],
    )
    .map_err(|e| format!("insert boot sample failed: {e}"))?;
    Ok(recorded_gap_sec)
}

/// Writes final graceful shutdown marker so planned restarts are distinguished from crashes.
pub fn record_gateway_shutdown(conn: &Connection, now_ms: i64) {
    let _ = conn.execute(
        "INSERT INTO uptime_samples (target_id, status, latency_ms, error, checked_at)
         VALUES (?1, 'UP', 0, 'graceful shutdown', ?2)",
        params![GATEWAY_TARGET_ID, now_ms],
    );
}

/// Prunes uptime samples older than `retention_days` in small batches to avoid holding DB lock.
pub fn prune_old_samples(conn: &Connection, retention_days: u64, now_ms: i64) -> usize {
    let cutoff = now_ms.saturating_sub((retention_days.clamp(1, 90) as i64) * 86_400_000);
    let mut total_deleted = 0usize;
    for _ in 0..10 {
        let deleted = conn
            .execute(
                "DELETE FROM uptime_samples WHERE id IN (
                   SELECT id FROM uptime_samples WHERE checked_at < ?1 LIMIT 2000
                 )",
                params![cutoff],
            )
            .unwrap_or(0);
        total_deleted += deleted;
        if deleted < 2000 {
            break;
        }
    }
    total_deleted
}

fn window_ms(window: &str) -> (i64, usize) {
    match window {
        "7d" => (7 * 86_400_000, 84), // 84 x 2-hour buckets
        _ => (86_400_000, 96),        // 96 x 15-minute buckets
    }
}

pub fn query_uptime_summary(conn: &Connection, window: &str, now_ms: i64) -> Value {
    let (span_ms, _) = window_ms(window);
    let since = now_ms.saturating_sub(span_ms);

    let mut targets: HashMap<String, String> = HashMap::new();
    targets.insert(GATEWAY_TARGET_ID.to_string(), GATEWAY_TARGET_NAME.to_string());
    if let Ok(mut stmt) = conn.prepare("SELECT id, display_name FROM servers")
        && let Ok(rows) =
            stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
    {
        for (id, name) in rows.flatten() {
            targets.insert(id, name);
        }
    }

    let mut open_incidents: HashMap<String, Value> = HashMap::new();
    if let Ok(mut stmt) = conn.prepare(
        "SELECT id, target_id, severity, started_at, last_error
         FROM uptime_incidents WHERE resolved_at IS NULL",
    ) && let Ok(rows) = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(1)?,
            json!({
                "id": r.get::<_, i64>(0)?,
                "severity": r.get::<_, String>(2)?,
                "started_at": r.get::<_, i64>(3)?,
                "duration_seconds": (now_ms - r.get::<_, i64>(3)?).max(0) / 1000,
                "last_error": r.get::<_, Option<String>>(4)?,
            }),
        ))
    }) {
        for (tid, val) in rows.flatten() {
            open_incidents.insert(tid, val);
        }
    }

    let mut stats: HashMap<String, (i64, i64, f64, i64, String, Option<i64>, Option<String>)> =
        HashMap::new();
    if let Ok(mut stmt) = conn.prepare(
        "SELECT target_id, status, latency_ms, error
         FROM uptime_samples
         WHERE checked_at >= ?1
         ORDER BY checked_at ASC",
    ) && let Ok(rows) = stmt.query_map(params![since], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, Option<i64>>(2)?,
            r.get::<_, Option<String>>(3)?,
        ))
    }) {
        for (tid, st, lat, err) in rows.flatten() {
            let e = stats
                .entry(tid)
                .or_insert((0, 0, 0.0, 0, "IDLE".to_string(), None, None));
            if st != "IDLE" {
                e.1 += 1;
                if st == "UP" {
                    e.0 += 1;
                }
            }
            if let Some(ms) = lat {
                e.2 += ms as f64;
                e.3 += 1;
                e.5 = Some(ms);
            }
            e.4 = st;
            if err.is_some() {
                e.6 = err;
            }
        }
    }

    let mut items = Vec::new();
    let mut keys: Vec<String> = targets.keys().cloned().collect();
    keys.sort_by(|a, b| {
        if a == GATEWAY_TARGET_ID {
            std::cmp::Ordering::Less
        } else if b == GATEWAY_TARGET_ID {
            std::cmp::Ordering::Greater
        } else {
            a.cmp(b)
        }
    });

    for tid in keys {
        let name = targets.get(&tid).cloned().unwrap_or_else(|| tid.clone());
        let (up_cnt, denom, lat_sum, lat_cnt, cur_st, last_lat, last_err) = stats
            .get(&tid)
            .cloned()
            .unwrap_or((0, 0, 0.0, 0, "IDLE".to_string(), None, None));
        let uptime_pct = if denom > 0 {
            Some(((up_cnt as f64) * 100.0 / (denom as f64) * 100.0).round() / 100.0)
        } else {
            None
        };
        let avg_latency_ms = if lat_cnt > 0 {
            Some((lat_sum / lat_cnt as f64).round() as i64)
        } else {
            None
        };
        items.push(json!({
            "target_id": tid,
            "target_name": name,
            "status": cur_st,
            "uptime_pct": uptime_pct,
            "samples": denom,
            "avg_latency_ms": avg_latency_ms,
            "last_latency_ms": last_lat,
            "last_error": last_err,
            "open_incident": open_incidents.get(&tid).cloned().unwrap_or(Value::Null),
        }));
    }

    json!({
        "window": if window == "7d" { "7d" } else { "24h" },
        "now_ms": now_ms,
        "ongoing_incidents": open_incidents.len(),
        "targets": items,
    })
}

pub fn query_uptime_timeline(
    conn: &Connection,
    target_id: &str,
    window: &str,
    now_ms: i64,
) -> Value {
    let (span_ms, bucket_count) = window_ms(window);
    let since = now_ms.saturating_sub(span_ms);
    let bucket_ms = (span_ms / bucket_count as i64).max(1);

    // Per bucket: (up, degraded, down, idle, lat_sum, lat_cnt)
    let mut buckets: Vec<(u32, u32, u32, u32, f64, u32)> =
        vec![(0, 0, 0, 0, 0.0, 0); bucket_count];

    if let Ok(mut stmt) = conn.prepare(
        "SELECT status, latency_ms, checked_at
         FROM uptime_samples
         WHERE target_id = ?1 AND checked_at >= ?2
         ORDER BY checked_at ASC",
    ) && let Ok(rows) = stmt.query_map(params![target_id, since], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, Option<i64>>(1)?,
            r.get::<_, i64>(2)?,
        ))
    }) {
        for (st, lat, ts) in rows.flatten() {
            let idx = (((ts - since).max(0)) / bucket_ms) as usize;
            let b_idx = idx.min(bucket_count - 1);
            let b = &mut buckets[b_idx];
            match st.as_str() {
                "UP" => b.0 += 1,
                "DEGRADED" => b.1 += 1,
                "DOWN" => b.2 += 1,
                _ => b.3 += 1,
            }
            if let Some(ms) = lat {
                b.4 += ms as f64;
                b.5 += 1;
            }
        }
    }

    let slots: Vec<Value> = buckets
        .into_iter()
        .enumerate()
        .map(|(i, (up, deg, down, idle, lat_sum, lat_cnt))| {
            let start_ms = since + (i as i64) * bucket_ms;
            let denom = up + deg + down;
            let status = if down > 0 {
                "DOWN"
            } else if deg > 0 {
                "DEGRADED"
            } else if up > 0 {
                "UP"
            } else if idle > 0 {
                "IDLE"
            } else {
                "NO_DATA"
            };
            let uptime_pct = if denom > 0 {
                Some(((up as f64) * 100.0 / (denom as f64) * 100.0).round() / 100.0)
            } else {
                None
            };
            let avg_lat = if lat_cnt > 0 {
                Some((lat_sum / lat_cnt as f64).round() as i64)
            } else {
                None
            };
            json!({
                "start_ms": start_ms,
                "end_ms": start_ms + bucket_ms,
                "status": status,
                "uptime_pct": uptime_pct,
                "avg_latency_ms": avg_lat,
                "samples": denom + idle,
            })
        })
        .collect();

    json!({
        "target_id": target_id,
        "window": if window == "7d" { "7d" } else { "24h" },
        "bucket_ms": bucket_ms,
        "slots": slots,
    })
}

pub fn query_uptime_incidents(
    conn: &Connection,
    target_id: Option<&str>,
    ongoing_only: bool,
    limit: i64,
    before_id: Option<i64>,
    now_ms: i64,
) -> Value {
    let eff_limit = limit.clamp(1, 200);
    let mut clauses: Vec<String> = Vec::new();
    let mut vals: Vec<rusqlite::types::Value> = Vec::new();

    if let Some(tid) = target_id.map(str::trim).filter(|s| !s.is_empty()) {
        clauses.push("target_id = ?".into());
        vals.push(rusqlite::types::Value::Text(tid.to_string()));
    }
    if ongoing_only {
        clauses.push("resolved_at IS NULL".into());
    }
    if let Some(bid) = before_id.filter(|&x| x > 0) {
        clauses.push("id < ?".into());
        vals.push(rusqlite::types::Value::Integer(bid));
    }
    let where_sql = if clauses.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", clauses.join(" AND "))
    };
    let sql = format!(
        "SELECT id, target_id, target_name, severity, started_at, resolved_at, duration_seconds, last_error
         FROM uptime_incidents
         {where_sql}
         ORDER BY id DESC LIMIT ?"
    );
    vals.push(rusqlite::types::Value::Integer(eff_limit));

    let mut out = Vec::new();
    if let Ok(mut stmt) = conn.prepare(&sql)
        && let Ok(rows) = stmt.query_map(rusqlite::params_from_iter(vals.iter()), |r| {
            let started: i64 = r.get(4)?;
            let resolved: Option<i64> = r.get(5)?;
            let dur: i64 = r
                .get::<_, Option<i64>>(6)?
                .unwrap_or_else(|| (now_ms - started).max(0) / 1000);
            Ok(json!({
                "id": r.get::<_, i64>(0)?,
                "target_id": r.get::<_, String>(1)?,
                "target_name": r.get::<_, String>(2)?,
                "severity": r.get::<_, String>(3)?,
                "status": if resolved.is_some() { "RESOLVED" } else { "ONGOING" },
                "started_at": started,
                "resolved_at": resolved,
                "duration_seconds": dur,
                "last_error": r.get::<_, Option<String>>(7)?,
            }))
        })
    {
        for row in rows.flatten() {
            out.push(row);
        }
    }
    json!({ "incidents": out })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{DatabaseConfig, init_database};

    #[test]
    fn incident_state_machine_handles_flapping_escalation_recovery_and_startup_gap() {
        let conn = init_database(&DatabaseConfig {
            db_path: None,
            in_memory: true,
        })
        .unwrap();
        let tracker = UptimeTracker::default();
        let base = 1_700_000_000_000_i64;

        // 1. Single failure then UP -> flapping suppressed (0 incidents)
        tracker
            .record_batch(
                &conn,
                &[ProbeSample {
                    target_id: "srv-a".into(),
                    target_name: "Server A".into(),
                    status: "DEGRADED",
                    latency_ms: Some(150),
                    error: Some("transient".into()),
                }],
                base,
            )
            .unwrap();
        tracker
            .record_batch(
                &conn,
                &[ProbeSample {
                    target_id: "srv-a".into(),
                    target_name: "Server A".into(),
                    status: "UP",
                    latency_ms: Some(20),
                    error: None,
                }],
                base + 30_000,
            )
            .unwrap();
        let inc = query_uptime_incidents(&conn, Some("srv-a"), false, 50, None, base + 30_000);
        assert_eq!(inc["incidents"].as_array().unwrap().len(), 0);

        // 2. Two consecutive failures -> opens incident with started_at = first fail
        tracker
            .record_batch(
                &conn,
                &[ProbeSample {
                    target_id: "srv-a".into(),
                    target_name: "Server A".into(),
                    status: "DEGRADED",
                    latency_ms: None,
                    error: Some("conn refused".into()),
                }],
                base + 60_000,
            )
            .unwrap();
        tracker
            .record_batch(
                &conn,
                &[ProbeSample {
                    target_id: "srv-a".into(),
                    target_name: "Server A".into(),
                    status: "DEGRADED",
                    latency_ms: None,
                    error: Some("conn refused again".into()),
                }],
                base + 90_000,
            )
            .unwrap();
        // Escalates DEGRADED -> DOWN in place (still 1 open incident)
        tracker
            .record_batch(
                &conn,
                &[ProbeSample {
                    target_id: "srv-a".into(),
                    target_name: "Server A".into(),
                    status: "DOWN",
                    latency_ms: None,
                    error: Some("still down".into()),
                }],
                base + 120_000,
            )
            .unwrap();
        let open_inc = query_uptime_incidents(&conn, Some("srv-a"), true, 50, None, base + 120_000);
        assert_eq!(open_inc["incidents"].as_array().unwrap().len(), 1);
        assert_eq!(open_inc["incidents"][0]["severity"], "DOWN");
        assert_eq!(open_inc["incidents"][0]["started_at"], base + 60_000);

        // 3. Recovery -> closes incident with exact duration (120s)
        tracker
            .record_batch(
                &conn,
                &[ProbeSample {
                    target_id: "srv-a".into(),
                    target_name: "Server A".into(),
                    status: "UP",
                    latency_ms: Some(15),
                    error: None,
                }],
                base + 180_000,
            )
            .unwrap();
        let closed = query_uptime_incidents(&conn, Some("srv-a"), false, 50, None, base + 180_000);
        assert_eq!(closed["incidents"][0]["status"], "RESOLVED");
        assert_eq!(closed["incidents"][0]["duration_seconds"], 120);

        // 4. Gateway startup gap detection (graceful shutdown vs crash)
        record_gateway_shutdown(&conn, base + 200_000);
        let gap = detect_gateway_startup_gap(&conn, base + 340_000, 30).unwrap();
        assert_eq!(gap, Some(140));
        let gw_inc = query_uptime_incidents(
            &conn,
            Some(GATEWAY_TARGET_ID),
            false,
            10,
            None,
            base + 340_000,
        );
        assert_eq!(gw_inc["incidents"].as_array().unwrap().len(), 1);
        assert!(
            gw_inc["incidents"][0]["last_error"]
                .as_str()
                .unwrap()
                .contains("graceful")
        );

        // 5. Retention pruning removes old samples
        let pruned = prune_old_samples(&conn, 1, base + 3 * 86_400_000);
        assert!(pruned >= 4);
    }
}
