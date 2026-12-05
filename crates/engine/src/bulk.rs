//! Bulk key operations with a preview and a report.
//!
//! Two steps, so that what the user confirmed is exactly what changes:
//! 1. `bulk_plan` scans the whole keyspace (every primary on Cluster) for a
//!    SCAN MATCH pattern (and optional type) and stores the exact key list.
//!    The preview shows its count, types, nodes and samples.
//! 2. `bulk_run` applies one action to *that list only* — never to a fresh
//!    scan — in batches of single-key commands, so keys created after the
//!    preview are untouched and a key that vanished is reported, not guessed.
//!    A plan runs once. Cancelling stops *between* batches (the batch in
//!    flight completes, so its outcome stays known); the report says how many
//!    keys were left untouched.
//!
//! Every batch goes through the normal pipeline path: read-only mode, the
//! activity log and Cluster routing apply as for any other command.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Instant;

use redis::Value;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;
use ts_rs::TS;

use crate::error::{EngineError, EngineResult, ErrorKind};
use crate::keyspace::{KeyEntry, ScanRequest};
use crate::manager::Engine;
use crate::profile::Environment;
use crate::topology::PipelineRoute;
use crate::value::{Arg, Blob};

/// Default and hard limit of keys in one plan.
pub const DEFAULT_MAX_KEYS: u32 = 100_000;
pub const HARD_MAX_KEYS: u32 = 1_000_000;
const SAMPLES: usize = 50;
const MAX_FAILURES: usize = 50;
const MAX_PLANS: usize = 16;

#[derive(Debug, Clone, Deserialize, TS)]
#[ts(export)]
pub struct BulkPlanRequest {
    pub request_id: String,
    pub connection_id: String,
    pub db: Option<u32>,
    /// SCAN MATCH glob. Must not be empty.
    pub pattern: Arg,
    pub type_filter: Option<String>,
    /// Stop collecting after this many keys (default 100,000).
    pub max_keys: Option<u32>,
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct BulkPlan {
    pub plan_id: String,
    pub db: u32,
    pub pattern: Blob,
    pub type_filter: Option<String>,
    /// Keys in the plan (what a run would touch).
    pub total: f64,
    /// The scan reached the end. `false` with `truncated` = more keys match.
    pub complete: bool,
    /// Stopped at `max_keys`: more keys match than the plan holds.
    pub truncated: bool,
    /// `[type, count]`, largest first.
    pub by_type: Vec<(String, f64)>,
    /// Cluster: `[node, count]`.
    pub by_node: Vec<(String, f64)>,
    /// Keys with a TTL.
    pub with_ttl: f64,
    /// First keys in name order, for the preview.
    pub samples: Vec<KeyEntry>,
    pub duration_ms: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize, Serialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[ts(export)]
pub enum BulkAction {
    /// UNLINK.
    Delete,
    /// PEXPIRE (milliseconds, > 0).
    Expire { ttl_ms: f64 },
    /// PERSIST.
    Persist,
}

/// The typed count of a destructive run must equal what it would do (the
/// dialogs ask for it; this is the same rule where the writes happen).
pub(crate) fn require_confirmed(typed: Option<f64>, n: usize, what: &str) -> EngineResult<()> {
    if typed == Some(n as f64) {
        return Ok(());
    }
    Err(EngineError {
        kind: ErrorKind::InvalidInput,
        code: Some("CONFIRM_REQUIRED".into()),
        message: format!("Type {n} to confirm: this changes or deletes {n} {what}. Nothing was changed."),
    })
}

#[derive(Debug, Clone, Deserialize, TS)]
#[ts(export)]
pub struct BulkRunRequest {
    pub request_id: String,
    pub connection_id: String,
    pub plan_id: String,
    pub action: BulkAction,
    /// Production connection: the typed number of keys in the plan.
    #[serde(default)]
    pub confirmed_keys: Option<f64>,
    /// Commands per pipeline (default 500).
    pub batch_size: Option<u32>,
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct BulkFailure {
    pub key: Blob,
    pub error: EngineError,
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct BulkReport {
    pub action: BulkAction,
    pub planned: f64,
    /// The command took effect (deleted, TTL set, TTL removed).
    pub done: f64,
    /// No effect: the key was already gone (or, for Remove TTL, had none).
    pub unchanged: f64,
    pub failed: f64,
    /// A batch failed as a whole after it was sent (connection, timeout): the
    /// server may or may not have applied it to these keys.
    pub outcome_unknown: f64,
    /// Not attempted because the run was stopped or ended early.
    pub not_attempted: f64,
    /// First failures with the server's error.
    pub failures: Vec<BulkFailure>,
    /// Cancelled by the user (remaining keys untouched).
    pub stopped: bool,
    /// A whole batch failed (connection, timeout, read-only…): the run ended there.
    pub aborted: Option<EngineError>,
    pub duration_ms: f64,
}

#[derive(Debug, Clone, Default, Serialize, TS)]
#[ts(export)]
pub struct BulkProgress {
    /// `scanning` or `running`.
    pub phase: String,
    /// Scanning: matching keys found so far. Running: keys processed.
    pub count: f64,
    /// Running: keys in the plan.
    pub total: f64,
}

/// Exact key bytes, each with the Cluster node that returned it (when known).
pub(crate) type KeyNodes = Vec<(Vec<u8>, Option<String>)>;

struct StoredPlan {
    connection_id: String,
    db: u32,
    /// Exact key bytes and the node that returned them (Cluster).
    keys: Vec<(Vec<u8>, Option<String>)>,
}

#[derive(Default)]
pub(crate) struct BulkState {
    plans: Mutex<Vec<(String, StoredPlan)>>,
    progress: Mutex<HashMap<String, BulkProgress>>,
}

impl BulkState {
    fn set_progress(&self, rid: &str, phase: &str, count: usize, total: usize) {
        self.progress.lock().unwrap().insert(
            rid.to_string(),
            BulkProgress {
                phase: phase.into(),
                count: count as f64,
                total: total as f64,
            },
        );
    }
}

struct ProgressGuard<'a>(&'a BulkState, String);
impl Drop for ProgressGuard<'_> {
    fn drop(&mut self) {
        self.0.progress.lock().unwrap().remove(&self.1);
    }
}

fn reply_int(v: &Value) -> Option<i64> {
    match v {
        Value::Int(i) => Some(*i),
        Value::Boolean(b) => Some(*b as i64),
        _ => None,
    }
}

fn command(action: BulkAction, key: &[u8]) -> Vec<Vec<u8>> {
    match action {
        BulkAction::Delete => vec![b"UNLINK".to_vec(), key.to_vec()],
        BulkAction::Expire { ttl_ms } => vec![
            b"PEXPIRE".to_vec(),
            key.to_vec(),
            (ttl_ms.round() as i64).to_string().into_bytes(),
        ],
        BulkAction::Persist => vec![b"PERSIST".to_vec(), key.to_vec()],
    }
}

impl Engine {
    /// Live progress of a running plan or run, by its request id.
    pub fn bulk_progress(&self, request_id: &str) -> Option<BulkProgress> {
        self.bulk.progress.lock().unwrap().get(request_id).cloned()
    }

    /// Drops a plan without running it.
    pub fn bulk_discard(&self, plan_id: &str) -> bool {
        let mut plans = self.bulk.plans.lock().unwrap();
        let before = plans.len();
        plans.retain(|(id, _)| id != plan_id);
        plans.len() != before
    }

    /// The exact key list of a plan (for its undo copy), without taking it.
    pub(crate) fn bulk_plan_keys(&self, plan_id: &str, connection_id: &str) -> EngineResult<(u32, KeyNodes)> {
        let plans = self.bulk.plans.lock().unwrap();
        let (_, p) = plans
            .iter()
            .find(|(id, p)| id == plan_id && p.connection_id == connection_id)
            .ok_or_else(|| {
                EngineError::new(
                    ErrorKind::InvalidInput,
                    "this preview is no longer available (already run, discarded or the connection was closed); preview again",
                )
            })?;
        Ok((p.db, p.keys.clone()))
    }

    pub(crate) fn bulk_close_for(&self, connection_id: &str) {
        self.bulk
            .plans
            .lock()
            .unwrap()
            .retain(|(_, p)| p.connection_id != connection_id);
    }

    /// Scans for every key matching the pattern and stores them as a plan.
    pub async fn bulk_plan(&self, req: BulkPlanRequest) -> EngineResult<BulkPlan> {
        let started = Instant::now();
        let pattern = req
            .pattern
            .clone()
            .into_bytes()
            .map_err(|e| EngineError::new(ErrorKind::InvalidInput, format!("invalid pattern: {e}")))?;
        if pattern.is_empty() {
            return Err(EngineError::new(ErrorKind::InvalidInput, "a pattern is required"));
        }
        let max = req.max_keys.unwrap_or(DEFAULT_MAX_KEYS).clamp(1, HARD_MAX_KEYS) as usize;
        let cluster = self.cluster_conn(&req.connection_id)?.is_some();
        let db = if cluster {
            0
        } else {
            req.db.unwrap_or(self.session(&req.connection_id)?.profile.db)
        };
        let token = CancellationToken::new();
        let _op = self.register_op(&req.request_id, &req.connection_id, token.clone())?;
        let _progress = ProgressGuard(&self.bulk, req.request_id.clone());

        let mut cursor = "0".to_string();
        let mut seen = std::collections::HashSet::new();
        let mut entries: Vec<KeyEntry> = vec![];
        let mut keys: Vec<(Vec<u8>, Option<String>)> = vec![];
        let mut complete = false;
        // A matching key was left out because the plan was full.
        let mut dropped = false;
        let mut page = 0u32;
        while keys.len() < max {
            if token.is_cancelled() {
                return Err(EngineError::new(
                    ErrorKind::Cancelled,
                    "preview cancelled; nothing was changed",
                ));
            }
            let p = self
                .scan_page(ScanRequest {
                    request_id: format!("{}#p{page}", req.request_id),
                    connection_id: req.connection_id.clone(),
                    db: Some(db),
                    cursor: cursor.clone(),
                    pattern: Some(Arg::Bytes {
                        b64: Blob::from_bytes(&pattern, usize::MAX).b64,
                    }),
                    count: 1000,
                    type_filter: req.type_filter.clone(),
                })
                .await?;
            page += 1;
            for e in p.keys {
                // Gone before its type was read: nothing to act on.
                if e.key_type.is_none() || e.key.truncated {
                    continue;
                }
                let Ok(bytes) = (Arg::Bytes { b64: e.key.b64.clone() }).into_bytes() else {
                    continue;
                };
                if seen.contains(&bytes) {
                    continue;
                }
                if keys.len() >= max {
                    dropped = true;
                    continue;
                }
                seen.insert(bytes.clone());
                keys.push((bytes, e.node.clone()));
                entries.push(e);
            }
            self.bulk.set_progress(&req.request_id, "scanning", keys.len(), 0);
            cursor = p.cursor;
            if p.complete {
                complete = true;
                break;
            }
        }
        // Stopped before the end, or the last page held more matches than fit.
        let truncated = dropped || !complete;

        let mut by_type: HashMap<String, usize> = HashMap::new();
        let mut by_node: HashMap<String, usize> = HashMap::new();
        let mut with_ttl = 0;
        for e in &entries {
            *by_type.entry(e.key_type.clone().unwrap_or_default()).or_default() += 1;
            if let Some(n) = &e.node {
                *by_node.entry(n.clone()).or_default() += 1;
            }
            if e.ttl_ms >= 0.0 {
                with_ttl += 1;
            }
        }
        let sorted = |m: HashMap<String, usize>| {
            let mut v: Vec<(String, f64)> = m.into_iter().map(|(k, n)| (k, n as f64)).collect();
            v.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
            v
        };
        let mut idx: Vec<usize> = (0..entries.len()).collect();
        idx.sort_by(|&a, &b| keys[a].0.cmp(&keys[b].0));
        let samples: Vec<KeyEntry> = idx.into_iter().take(SAMPLES).map(|i| entries[i].clone()).collect();

        let plan_id = uuid::Uuid::new_v4().to_string();
        let total = keys.len();
        {
            let mut plans = self.bulk.plans.lock().unwrap();
            plans.push((
                plan_id.clone(),
                StoredPlan {
                    connection_id: req.connection_id.clone(),
                    db,
                    keys,
                },
            ));
            let excess = plans.len().saturating_sub(MAX_PLANS);
            plans.drain(..excess);
        }
        Ok(BulkPlan {
            plan_id,
            db,
            pattern: Blob::from_bytes(&pattern, usize::MAX),
            type_filter: req.type_filter,
            total: total as f64,
            complete,
            truncated,
            by_type: sorted(by_type),
            by_node: sorted(by_node),
            with_ttl: with_ttl as f64,
            samples,
            duration_ms: started.elapsed().as_secs_f64() * 1000.0,
        })
    }

    /// Applies one action to the keys of a plan (once), in batches.
    pub async fn bulk_run(&self, req: BulkRunRequest) -> EngineResult<BulkReport> {
        let started = Instant::now();
        if let BulkAction::Expire { ttl_ms } = req.action {
            if !(ttl_ms.is_finite() && ttl_ms >= 1.0) {
                return Err(EngineError::new(ErrorKind::InvalidInput, "TTL must be at least 1 ms"));
            }
        }
        let session = self.session(&req.connection_id)?;
        let production = session.profile.environment == Environment::Production;
        // Sentinel: refused before the preview is used up while a failover runs.
        if !session.profile.read_only {
            session.confirm_master().await?;
        }
        // Take the plan out: a plan can only run once.
        let plan = {
            let mut plans = self.bulk.plans.lock().unwrap();
            let i = plans
                .iter()
                .position(|(id, p)| id == &req.plan_id && p.connection_id == req.connection_id)
                .ok_or_else(|| {
                    EngineError::new(
                        ErrorKind::InvalidInput,
                        "this preview is no longer available (already run, discarded or the connection was closed); preview again",
                    )
                })?;
            // A refused run keeps the preview.
            let keys = plans[i].1.keys.len();
            if production && keys > 0 {
                require_confirmed(req.confirmed_keys, keys, "keys on production")?;
            }
            plans.remove(i).1
        };
        let token = CancellationToken::new();
        let _op = self.register_op(&req.request_id, &req.connection_id, token.clone())?;
        let _progress = ProgressGuard(&self.bulk, req.request_id.clone());
        let batch = req.batch_size.unwrap_or(500).clamp(1, 5000) as usize;
        let planned = plan.keys.len();

        // Batches stay within one node (Cluster) so each is one pipeline.
        let mut groups: Vec<(Option<String>, Vec<&Vec<u8>>)> = vec![];
        for (k, node) in &plan.keys {
            match groups.iter_mut().find(|(n, _)| n == node) {
                Some((_, ks)) => ks.push(k),
                None => groups.push((node.clone(), vec![k])),
            }
        }

        let mut report = BulkReport {
            action: req.action,
            planned: planned as f64,
            done: 0.0,
            unchanged: 0.0,
            failed: 0.0,
            outcome_unknown: 0.0,
            not_attempted: 0.0,
            failures: vec![],
            stopped: false,
            aborted: None,
            duration_ms: 0.0,
        };
        let mut processed = 0usize;
        let mut n = 0u32;
        'outer: for (node, keys) in &groups {
            for chunk in keys.chunks(batch) {
                if token.is_cancelled() {
                    report.stopped = true;
                    break 'outer;
                }
                let cmds: Vec<Vec<Vec<u8>>> = chunk.iter().map(|k| command(req.action, k)).collect();
                let route = match node {
                    Some(addr) => PipelineRoute::Address(addr.clone()),
                    None => PipelineRoute::Auto,
                };
                // Not "<id>#…": cancelling the run must not cut a batch off mid-send.
                let r = self
                    .pipeline_raw_routed(
                        &format!("{}~b{n}", req.request_id),
                        &req.connection_id,
                        Some(plan.db),
                        &cmds,
                        None,
                        route,
                    )
                    .await;
                n += 1;
                match r {
                    Ok((items, _)) => {
                        for (k, item) in chunk.iter().zip(items) {
                            match item {
                                Ok(v) if reply_int(&v).is_some_and(|i| i > 0) => report.done += 1.0,
                                Ok(_) => report.unchanged += 1.0,
                                Err(error) => {
                                    report.failed += 1.0;
                                    if report.failures.len() < MAX_FAILURES {
                                        report.failures.push(BulkFailure {
                                            key: Blob::from_bytes(k, 1024),
                                            error,
                                        });
                                    }
                                }
                            }
                        }
                    }
                    Err(e) => {
                        // Refused before sending (read-only, not connected…) vs lost after.
                        let sent = matches!(
                            e.kind,
                            ErrorKind::OutcomeUnknown | ErrorKind::Timeout | ErrorKind::Network
                        );
                        if sent {
                            report.outcome_unknown = chunk.len() as f64;
                            processed += chunk.len();
                        }
                        report.aborted = Some(e);
                        break 'outer;
                    }
                }
                processed += chunk.len();
                self.bulk.set_progress(&req.request_id, "running", processed, planned);
            }
        }
        report.not_attempted = (planned - processed) as f64;
        report.duration_ms = started.elapsed().as_secs_f64() * 1000.0;
        Ok(report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_per_action() {
        assert_eq!(
            command(BulkAction::Delete, b"k"),
            vec![b"UNLINK".to_vec(), b"k".to_vec()]
        );
        assert_eq!(
            command(BulkAction::Expire { ttl_ms: 1500.4 }, b"k"),
            vec![b"PEXPIRE".to_vec(), b"k".to_vec(), b"1500".to_vec()]
        );
        assert_eq!(command(BulkAction::Persist, b"k")[0], b"PERSIST".to_vec());
    }

    #[test]
    fn replies_count_as_done_only_when_positive() {
        assert_eq!(reply_int(&Value::Int(1)), Some(1));
        assert_eq!(reply_int(&Value::Int(0)), Some(0));
        assert_eq!(reply_int(&Value::Boolean(true)), Some(1));
        assert_eq!(reply_int(&Value::Nil), None);
    }
}
