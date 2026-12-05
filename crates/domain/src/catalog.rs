//! Server command catalog: specs, docs and permission status per command.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::classification::Classification;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS, Default)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum CommandStatus {
    Supported,
    Unsupported,
    Forbidden,
    #[default]
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS, Default)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum SpecSource {
    /// Reported by the connected server.
    #[default]
    Server,
    /// Known to KeyHarbor's local table only.
    Local,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS, Default)]
#[ts(export)]
pub struct ArgDoc {
    pub name: String,
    /// `string`, `integer`, `double`, `key`, `pattern`, `unix-time`,
    /// `pure-token`, `oneof`, `block`.
    pub kind: String,
    pub display: Option<String>,
    pub token: Option<String>,
    pub optional: bool,
    pub multiple: bool,
    pub multiple_token: bool,
    pub since: Option<String>,
    pub deprecated_since: Option<String>,
    pub summary: Option<String>,
    pub key_spec_index: Option<i32>,
    pub arguments: Vec<ArgDoc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct HistoryEntry {
    pub version: String,
    pub change: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS, Default)]
#[ts(export)]
pub struct CommandDoc {
    pub summary: Option<String>,
    pub since: Option<String>,
    pub group: Option<String>,
    pub complexity: Option<String>,
    pub module: Option<String>,
    pub doc_flags: Vec<String>,
    pub deprecated_since: Option<String>,
    pub replaced_by: Option<String>,
    pub history: Vec<HistoryEntry>,
    pub arguments: Vec<ArgDoc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct KeySpec {
    pub flags: Vec<String>,
    /// e.g. `index 1`, `keyword STREAMS (from 1)`.
    pub begin_search: String,
    /// e.g. `range: last 0, step 1`, `keynum: count at +0, first +1, step 1`.
    pub find_keys: String,
    pub notes: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct CommandSpec {
    /// Server name, lowercase, `parent|sub` for subcommands (ACL notation).
    pub id: String,
    /// Display name: `GET`, `CONFIG SET`, `JSON.GET`.
    pub name: String,
    pub arity: i32,
    pub flags: Vec<String>,
    pub acl_categories: Vec<String>,
    pub first_key: i32,
    pub last_key: i32,
    pub key_step: i32,
    pub key_specs: Vec<KeySpec>,
    pub tips: Vec<String>,
    pub doc: Option<CommandDoc>,
    /// Rendered from the docs, e.g. `SET key value [NX | XX] [GET] …`.
    pub syntax: Option<String>,
    pub source: SpecSource,
    #[serde(default)]
    pub status: CommandStatus,
    /// KeyHarbor's own classification (read-only gate, session handling).
    pub classification: Classification,
    pub subcommands: Vec<CommandSpec>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum CatalogOrigin {
    /// Fetched from the server just now.
    Server,
    /// Server data from the local cache (same profile, server and version).
    Cache,
    /// `COMMAND` unavailable: names from KeyHarbor's local table only.
    Local,
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct CommandCatalog {
    pub origin: CatalogOrigin,
    /// When the server data was fetched (Unix ms); 0 for `local`.
    pub fetched_at_ms: f64,
    pub server_version: Option<String>,
    /// `COMMAND DOCS` answered (Redis 7+): summaries and syntax are available.
    pub docs_available: bool,
    /// User whose ACL rules were evaluated, when they could be read.
    pub acl_user: Option<String>,
    /// Why permissions are not (fully) known, when they aren't.
    pub permission_note: Option<String>,
    pub warnings: Vec<String>,
    /// Top-level commands, sorted by name; subcommands are nested.
    pub commands: Vec<CommandSpec>,
}

/// What the server reported; this part is cached per server identity.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerCommands {
    pub commands: Vec<CommandSpec>,
    pub docs_available: bool,
    pub warnings: Vec<String>,
    pub fetched_at_ms: f64,
}
