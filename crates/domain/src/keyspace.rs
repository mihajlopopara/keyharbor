//! Key browser model: scan pages, key metadata and bounded values.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::value::{Arg, Blob};

#[derive(Debug, Clone, Deserialize, TS)]
#[ts(export)]
pub struct ScanRequest {
    pub request_id: String,
    pub connection_id: String,
    pub db: Option<u32>,
    /// Cursor from the previous page; "0" starts a new scan.
    pub cursor: String,
    /// Glob pattern (SCAN MATCH), as bytes or text.
    pub pattern: Option<Arg>,
    /// COUNT hint; the server may return more or fewer keys.
    pub count: u32,
    /// SCAN TYPE filter (string, hash, list, set, zset, stream, or a module type).
    pub type_filter: Option<String>,
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct KeyEntry {
    pub key: Blob,
    /// `None` if the key disappeared before its type was read.
    pub key_type: Option<String>,
    /// Milliseconds; -1 = no expiry, -2 = key no longer exists.
    pub ttl_ms: f64,
    /// Cluster: node that returned the key.
    pub node: Option<String>,
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct ScanPage {
    pub cursor: String,
    /// The cursor returned to 0: every key present for the whole scan was seen
    /// at least once. Not a point-in-time snapshot.
    pub complete: bool,
    pub keys: Vec<KeyEntry>,
    pub duration_ms: f64,
    /// Cluster: primaries appeared/disappeared during the scan — results may
    /// be incomplete or contain keys that moved.
    pub topology_changed: bool,
}

#[derive(Debug, Clone, Deserialize, TS)]
#[ts(export)]
pub struct LoadRequest {
    pub request_id: String,
    pub connection_id: String,
    pub db: Option<u32>,
    pub key: Arg,
    /// Continuation: SCAN-style cursor (hash/set), offset (list/zset) or last
    /// stream id. `None` loads the first page.
    pub cursor: Option<String>,
    /// Elements per page.
    pub limit: u32,
    /// Max bytes of a string value / of each element.
    pub max_bytes: u32,
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct StreamEntry {
    pub id: String,
    /// Field/value pairs in server order; repeated field names are kept.
    pub fields: Vec<(Blob, Blob)>,
}

#[derive(Debug, Clone, Serialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[ts(export)]
pub enum KeyValue {
    /// Key does not exist (anymore).
    Missing,
    String {
        value: Blob,
    },
    Hash {
        entries: Vec<(Blob, Blob)>,
        next: Option<String>,
    },
    List {
        items: Vec<Blob>,
        offset: f64,
        next: Option<String>,
    },
    Set {
        members: Vec<Blob>,
        next: Option<String>,
    },
    /// Scores as Redis renders them (`inf`, `-inf` kept).
    Zset {
        members: Vec<(Blob, String)>,
        offset: f64,
        next: Option<String>,
    },
    Stream {
        entries: Vec<StreamEntry>,
        next: Option<String>,
    },
    /// Module or unknown type: inspect through the console.
    Other {
        type_name: String,
    },
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct KeyDetails {
    pub key: Blob,
    pub key_type: String,
    pub ttl_ms: f64,
    /// Number of elements (bytes for strings). `None` when unknown.
    pub len: Option<f64>,
    pub encoding: Option<String>,
    /// MEMORY USAGE in bytes; `None` when unavailable or forbidden.
    pub memory_bytes: Option<f64>,
    pub value: KeyValue,
    pub duration_ms: f64,
}
