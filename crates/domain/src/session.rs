//! Connection sessions: state, server facts and connection diagnostics.

use serde::Serialize;
use ts_rs::TS;

use crate::capabilities::Capabilities;
use crate::error::EngineError;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum ConnState {
    Connecting,
    Connected,
    Reconnecting,
    Degraded,
    Disconnected,
}

#[derive(Debug, Clone, Serialize, TS, Default)]
#[ts(export)]
pub struct ServerSummary {
    /// `redis` or `valkey` etc., from INFO `server_name` when present.
    pub server_name: Option<String>,
    pub version: Option<String>,
    /// `standalone`, `cluster` or `sentinel` from INFO.
    pub mode: Option<String>,
    pub role: Option<String>,
    pub databases: Option<u32>,
    pub resp3: bool,
    /// Loaded modules as `name@version`, from INFO modules (empty when none or unknown).
    pub modules: Vec<String>,
    /// Introspection steps that were refused (e.g. INFO forbidden by ACL).
    pub warnings: Vec<String>,
    /// Whether single hash fields can expire, when the server could be asked
    /// (adapter-side only; the UI reads `Capabilities::field_ttl`).
    #[serde(skip)]
    #[ts(skip)]
    pub field_ttl: Option<bool>,
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct SessionInfo {
    pub connection_id: String,
    pub profile_id: String,
    pub state: ConnState,
    pub read_only: bool,
    pub server: ServerSummary,
    /// What this session can do; features without a capability are hidden.
    pub capabilities: Capabilities,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum DiagStep {
    /// Sentinel lookup or Cluster topology discovery.
    Topology,
    /// SSH connect, host key, authentication and tunnel.
    Ssh,
    Dns,
    Tcp,
    /// TLS handshake + AUTH/HELLO + PING (redis-rs performs these together).
    Handshake,
    Ping,
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct DiagResult {
    pub step: DiagStep,
    pub ok: bool,
    pub ms: f64,
    pub detail: String,
    pub error: Option<EngineError>,
}
