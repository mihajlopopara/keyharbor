//! What an open session can do. The store adapter fills it in (from the kind
//! of store and what the server reported); the UI shows only the features
//! that are there.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS, Default)]
#[ts(export)]
pub struct Capabilities {
    /// Value types the store holds and the key editor can show
    /// (`string`, `hash`, `list`, `set`, `zset`, `stream`).
    pub data_types: Vec<String>,
    /// Keys can expire.
    pub key_ttl: bool,
    /// Single hash fields can expire.
    pub field_ttl: bool,
    /// Numbered databases the user can switch between.
    pub databases: bool,
    /// The server filters keys by a glob pattern while listing.
    pub scan_pattern: bool,
    /// Listing keys sees every key (some stores only sample them).
    pub scan_complete: bool,
    /// Commands in the store's own syntax (exec, pipeline).
    pub raw_commands: bool,
    /// Isolated interactive consoles.
    pub console: bool,
    /// Server-side scripts.
    pub scripting: bool,
    pub pubsub: bool,
    /// Cluster or replication topology to show.
    pub topology: bool,
    /// The server describes its commands (specs, docs, permissions).
    pub command_catalog: bool,
    /// Bulk delete / expire by pattern.
    pub bulk: bool,
    /// Capture, compare and restore snapshots.
    pub snapshots: bool,
    /// The server reports memory used per key.
    pub memory_usage: bool,
    /// Server counters, slow commands, clients and the live command stream.
    pub monitoring: bool,
}
