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
    /// Any other error reported by the Redis server.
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

    pub fn from_server(code: &str, detail: &str) -> Self {
        EngineError {
            kind: classify_code(code, detail),
            code: Some(code.to_string()),
            message: detail.to_string(),
        }
    }

    /// Map a redis-rs error. `mutating` tells whether a lost reply leaves the
    /// outcome unknown (true for anything not verified as read-only).
    pub fn from_redis(e: &redis::RedisError, mutating: bool) -> Self {
        if let Some(code) = e.code() {
            return EngineError::from_server(code, e.detail().unwrap_or_default());
        }
        let msg = e.to_string();
        let lower = msg.to_ascii_lowercase();
        let tls_like = ["certificate", "tls", "handshake", "peer sent", "alert", "unknownissuer"]
            .iter()
            .any(|w| lower.contains(w));
        let kind = match e.kind() {
            redis::ErrorKind::AuthenticationFailed => ErrorKind::Auth,
            redis::ErrorKind::RESP3NotSupported => ErrorKind::Unsupported,
            redis::ErrorKind::InvalidClientConfig => ErrorKind::InvalidInput,
            redis::ErrorKind::Parse | redis::ErrorKind::UnexpectedReturnType => ErrorKind::Protocol,
            _ if tls_like => ErrorKind::Tls,
            _ if e.is_timeout() => {
                if mutating {
                    ErrorKind::OutcomeUnknown
                } else {
                    ErrorKind::Timeout
                }
            }
            _ if e.is_connection_refusal() => ErrorKind::Network,
            _ if e.is_connection_dropped() || e.is_io_error() => {
                if mutating {
                    ErrorKind::OutcomeUnknown
                } else {
                    ErrorKind::Network
                }
            }
            _ => ErrorKind::Server,
        };
        EngineError {
            kind,
            code: None,
            message: msg,
        }
    }
}

pub fn classify_code(code: &str, detail: &str) -> ErrorKind {
    let d = detail.to_ascii_lowercase();
    match code {
        "NOPERM" => ErrorKind::Permission,
        "WRONGPASS" | "NOAUTH" => ErrorKind::Auth,
        "WRONGTYPE" => ErrorKind::WrongType,
        "CROSSSLOT" => ErrorKind::CrossSlot,
        "MOVED" => ErrorKind::Moved,
        "ASK" => ErrorKind::Ask,
        "READONLY" => ErrorKind::ReadOnlyReplica,
        "OOM" => ErrorKind::Oom,
        "BUSY" => ErrorKind::Busy,
        "LOADING" => ErrorKind::Loading,
        "NOSCRIPT" => ErrorKind::Server,
        "ERR" if d.starts_with("unknown command") || d.starts_with("unknown subcommand") => ErrorKind::Unsupported,
        "ERR" if d.contains("unknown subcommand") => ErrorKind::Unsupported,
        _ => ErrorKind::Server,
    }
}

pub type EngineResult<T> = Result<T, EngineError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_server_codes() {
        assert_eq!(
            classify_code("NOPERM", "User x has no permissions"),
            ErrorKind::Permission
        );
        assert_eq!(
            classify_code("ERR", "unknown command 'FOO', with args beginning with:"),
            ErrorKind::Unsupported
        );
        assert_eq!(
            classify_code("ERR", "unknown subcommand 'X'. Try CONFIG HELP."),
            ErrorKind::Unsupported
        );
        assert_eq!(classify_code("ERR", "syntax error"), ErrorKind::Server);
        assert_eq!(
            classify_code("WRONGTYPE", "Operation against a key"),
            ErrorKind::WrongType
        );
        assert_eq!(
            classify_code("READONLY", "You can't write against a read only replica."),
            ErrorKind::ReadOnlyReplica
        );
        assert_eq!(
            classify_code("BUSYGROUP", "Consumer Group name already exists"),
            ErrorKind::Server
        );
        assert_eq!(classify_code("BUSY", "Redis is busy running a script"), ErrorKind::Busy);
    }
}
