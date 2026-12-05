//! Pub/Sub messages delivered to the UI.

use serde::Serialize;
use ts_rs::TS;

use crate::value::Blob;

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct PubSubMessage {
    pub seq: f64,
    pub at_ms: f64,
    /// message, pmessage, smessage, subscribe, unsubscribe, psubscribe,
    /// punsubscribe, disconnected, reconnected.
    pub kind: String,
    pub channel: Option<Blob>,
    pub pattern: Option<Blob>,
    pub payload: Option<Blob>,
    /// Full payload size in bytes.
    pub size: f64,
    /// Human-readable note for connection events.
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct PubSubPoll {
    pub messages: Vec<PubSubMessage>,
    /// Messages dropped because the buffer was full (total since open).
    pub dropped: f64,
    pub connected: bool,
    pub channels: Vec<Blob>,
    pub patterns: Vec<Blob>,
}
