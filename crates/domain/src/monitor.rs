//! Server monitoring: counters read over time, slow commands, connected
//! clients, per-command statistics and the live command stream.
//!
//! Numbers travel as `f64` (JSON numbers). A field the store doesn't report
//! is `None`, never a made-up zero.

use serde::Serialize;
use ts_rs::TS;

/// One reading of the server's counters. Totals count since the server
/// started; the UI turns two readings into a rate.
#[derive(Debug, Clone, Default, PartialEq, Serialize, TS)]
#[ts(export)]
pub struct ServerStats {
    pub at_ms: f64,
    /// Servers this reading covers (a cluster sums its primaries).
    pub nodes: u32,
    pub uptime_s: Option<f64>,
    /// Commands per second as the server measures it.
    pub ops_per_sec: Option<f64>,
    pub commands_total: Option<f64>,
    pub connections_total: Option<f64>,
    pub rejected_connections: Option<f64>,
    pub clients: Option<f64>,
    pub blocked_clients: Option<f64>,
    pub memory_used: Option<f64>,
    /// Memory the operating system gave the server.
    pub memory_rss: Option<f64>,
    pub memory_peak: Option<f64>,
    /// Configured memory limit; `None` when there is none.
    pub memory_limit: Option<f64>,
    pub eviction_policy: Option<String>,
    pub keys: Option<f64>,
    pub keys_with_ttl: Option<f64>,
    pub hits: Option<f64>,
    pub misses: Option<f64>,
    pub expired_keys: Option<f64>,
    pub evicted_keys: Option<f64>,
    pub net_in_bytes: Option<f64>,
    pub net_out_bytes: Option<f64>,
    /// CPU seconds used by the server process (system + user).
    pub cpu_s: Option<f64>,
}

/// A command the server logged as slow.
#[derive(Debug, Clone, PartialEq, Serialize, TS)]
#[ts(export)]
pub struct SlowCommand {
    pub id: f64,
    pub at_ms: f64,
    pub duration_us: f64,
    /// Command as text, shortened, with secrets hidden.
    pub command: String,
    pub client: Option<String>,
    pub client_name: Option<String>,
    /// Cluster: the node that logged it.
    pub node: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, TS)]
#[ts(export)]
pub struct ClientRow {
    pub id: String,
    pub addr: String,
    pub name: String,
    pub user: String,
    pub db: Option<u32>,
    pub age_s: f64,
    pub idle_s: f64,
    pub flags: String,
    /// Last command it ran.
    pub command: String,
    /// Memory the server holds for this client, in bytes.
    pub memory: Option<f64>,
    /// Cluster: the node it is connected to.
    pub node: Option<String>,
}

/// How often one command ran and how much server time it took.
#[derive(Debug, Clone, Default, PartialEq, Serialize, TS)]
#[ts(export)]
pub struct CommandStat {
    pub name: String,
    pub calls: f64,
    pub total_us: f64,
    pub avg_us: f64,
    pub rejected: f64,
    pub failed: f64,
}

/// One command seen on the live stream.
#[derive(Debug, Clone, PartialEq, Serialize, TS)]
#[ts(export)]
pub struct CommandEvent {
    pub seq: f64,
    /// Server clock.
    pub at_ms: f64,
    pub db: Option<u32>,
    /// Address of the client that sent it (`lua` for script calls).
    pub client: String,
    pub name: String,
    /// Command as text, shortened, with secrets hidden.
    pub text: String,
    /// First key it touches, when the command has one.
    pub key: Option<String>,
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct CommandStreamPoll {
    pub events: Vec<CommandEvent>,
    /// Commands dropped because the buffer was full (total since open).
    pub dropped: f64,
    /// False once the stream's connection is gone; it is not reopened.
    pub connected: bool,
    /// Server being watched.
    pub source: String,
    /// Why the stream ended, when it did.
    pub note: Option<String>,
}
