//! Redis-specific error mapping onto the store-neutral `EngineError`.

pub use kh_domain::error::*;

/// An error reply from the server, classified by its code.
pub fn from_server(code: &str, detail: &str) -> EngineError {
    EngineError {
        kind: classify_code(code, detail),
        code: Some(code.to_string()),
        message: detail.to_string(),
    }
}

/// Map a redis-rs error. `mutating` tells whether a lost reply leaves the
/// outcome unknown (true for anything not verified as read-only).
pub fn from_redis(e: &redis::RedisError, mutating: bool) -> EngineError {
    if let Some(code) = e.code() {
        return from_server(code, e.detail().unwrap_or_default());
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
