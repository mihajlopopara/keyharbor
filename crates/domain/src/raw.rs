//! Raw commands typed or built by the user: requests, replies and console sessions.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::classification::Classification;
use crate::error::EngineError;
use crate::topology::NodeTarget;
use crate::value::{Arg, RValue};

#[derive(Debug, Clone, Deserialize, TS)]
#[ts(export)]
pub struct ExecRequest {
    pub request_id: String,
    pub connection_id: String,
    /// Database for this request. Defaults to the profile database.
    pub db: Option<u32>,
    pub args: Vec<Arg>,
    /// Overrides the profile command timeout. `0` = no timeout (blocking commands).
    pub timeout_ms: Option<u32>,
    /// Cluster only: where to run it. Defaults to routing by key.
    #[serde(default)]
    #[ts(optional)]
    pub target: Option<NodeTarget>,
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct ExecResponse {
    pub value: RValue,
    pub duration_ms: f64,
    pub response_bytes: usize,
    pub db: u32,
    pub target: String,
    pub classification: Classification,
}

#[derive(Debug, Clone, Deserialize, TS)]
#[ts(export)]
pub struct PipelineRequest {
    pub request_id: String,
    pub connection_id: String,
    pub db: Option<u32>,
    pub commands: Vec<Vec<Arg>>,
    pub timeout_ms: Option<u32>,
}

#[derive(Debug, Clone, Serialize, TS)]
#[serde(tag = "status", rename_all = "snake_case")]
#[ts(export)]
pub enum PipelineItem {
    Ok { value: RValue },
    Err { error: EngineError },
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct PipelineResponse {
    pub items: Vec<PipelineItem>,
    pub duration_ms: f64,
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct ConsoleInfo {
    pub console_id: String,
    /// Cluster: the node this console is pinned to (`None` = route by key).
    pub node: Option<String>,
    /// Database this console session currently uses (changes with SELECT).
    pub db: u32,
    /// Inside MULTI: commands are queued until EXEC/DISCARD.
    pub in_multi: bool,
    /// The session was re-created; MULTI/WATCH/SELECT state was lost.
    pub reset: bool,
}
