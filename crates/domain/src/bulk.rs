//! Bulk actions on a pattern: plan, confirmation rule, report and progress.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::error::{EngineError, EngineResult, ErrorKind};
use crate::keyspace::KeyEntry;
use crate::value::{Arg, Blob};

/// Default and hard limit of keys in one plan.
pub const DEFAULT_MAX_KEYS: u32 = 100_000;
pub const HARD_MAX_KEYS: u32 = 1_000_000;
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
pub fn require_confirmed(typed: Option<f64>, n: usize, what: &str) -> EngineResult<()> {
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
