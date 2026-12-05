//! Structured errors for UI and diagnostics. Every failure is classified so the
//! UI can tell "unsupported by this server" from "forbidden by ACL", network
//! failures, and our own bugs.

use serde::Serialize;
use ts_rs::TS;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum ErrorKind {
    /// Hostname resolution failed.
    Dns,
    /// TCP connect / socket failure.
    Network,
    Tls,
    Ssh,
    /// AUTH/HELLO rejected (WRONGPASS, NOAUTH...).
    Auth,
    /// ACL denies the command or key (NOPERM).
    Permission,
    /// Server does not know the command/subcommand (or RESP3 unsupported).
    Unsupported,
    WrongType,
    CrossSlot,
    Moved,
    Ask,
    /// Write sent to a read-only replica.
    ReadOnlyReplica,
    Oom,
    /// Server busy running a script/function.
    Busy,
    Loading,
    Timeout,
    Cancelled,
    /// The request may or may not have been executed by the server.
    OutcomeUnknown,
    /// Blocked locally by KeyHarbor's read-only mode.
    ReadOnlyMode,
    /// Command needs an isolated session kind this path does not provide.
    SessionRequired,
    InvalidInput,
    NotConnected,
    /// Any other error reported by the server.
    Server,
    Protocol,
    /// Bug or unexpected state in KeyHarbor itself.
    Internal,
}

#[derive(Debug, Clone, Serialize, TS, thiserror::Error)]
#[error("{kind:?}: {message}")]
#[ts(export)]
pub struct EngineError {
    pub kind: ErrorKind,
    /// Redis error code (e.g. `NOPERM`, `WRONGTYPE`) when the server produced one.
    pub code: Option<String>,
    pub message: String,
}

impl EngineError {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        EngineError {
            kind,
            code: None,
            message: message.into(),
        }
    }
}

pub type EngineResult<T> = Result<T, EngineError>;
