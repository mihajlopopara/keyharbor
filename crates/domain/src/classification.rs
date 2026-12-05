//! Command classification used by safety checks: risk and how a command uses its connection.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum Risk {
    /// Verified read-only data access.
    Read,
    /// Mutates data.
    Write,
    /// Server administration / configuration / topology.
    Admin,
    /// Not in the verified table; must not pass read-only mode.
    Unknown,
}

/// How a command interacts with connection state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum SessionKind {
    /// Safe on a shared multiplexed connection.
    Shared,
    /// Blocks the connection; needs a dedicated connection that is dropped on cancel.
    Blocking,
    /// Changes connection state (SELECT, MULTI, WATCH, HELLO, CLIENT TRACKING...).
    Stateful,
    /// Switches the connection into a push mode (SUBSCRIBE, MONITOR).
    Subscription,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct Classification {
    pub risk: Risk,
    pub session: SessionKind,
}
