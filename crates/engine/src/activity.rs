//! Activity log entries for Redis commands: secret-bearing arguments are
//! redacted before anything is stored.

pub use kh_app::activity::*;

use crate::encoding::escape;
use crate::error::ErrorKind;

const MAX_ARG_CHARS: usize = 80;
const MAX_ARGS_SHOWN: usize = 8;

/// Records Redis commands (one entry per call; pipelines log one entry).
pub trait RecordCommands {
    fn record(
        &self,
        connection_id: &str,
        db: u32,
        commands: &[Vec<Vec<u8>>],
        duration_ms: f64,
        error: Option<(ErrorKind, &str)>,
    );
}

impl RecordCommands for ActivityLog {
    fn record(
        &self,
        connection_id: &str,
        db: u32,
        commands: &[Vec<Vec<u8>>],
        duration_ms: f64,
        error: Option<(ErrorKind, &str)>,
    ) {
        let command = summarize(commands.iter().map(|c| redact(c)).collect());
        self.record_text(connection_id, db, command, commands.len() as u32, duration_ms, error);
    }
}

/// Command name + arguments as text, with secret-bearing arguments hidden.
pub fn redact(args: &[Vec<u8>]) -> String {
    let upper = |i: usize| {
        args.get(i)
            .map(|a| String::from_utf8_lossy(a).to_ascii_uppercase())
            .unwrap_or_default()
    };
    let name = upper(0);
    let sub = upper(1);
    // Index from which every argument is hidden.
    let hide_from: Option<usize> = match name.as_str() {
        "AUTH" => Some(1),
        "HELLO" => args.iter().position(|a| a.eq_ignore_ascii_case(b"AUTH")).map(|i| i + 1),
        "MIGRATE" => args
            .iter()
            .position(|a| a.eq_ignore_ascii_case(b"AUTH") || a.eq_ignore_ascii_case(b"AUTH2"))
            .map(|i| i + 1),
        "ACL" if sub == "SETUSER" => Some(3),
        "CONFIG" if sub == "SET" => {
            let param = upper(2);
            (param.contains("PASS") || param.contains("AUTH") || param.contains("SECRET")).then_some(3)
        }
        _ => None,
    };
    let mut parts = Vec::new();
    for (i, a) in args.iter().enumerate() {
        if i >= MAX_ARGS_SHOWN {
            parts.push(format!("… (+{} args)", args.len() - i));
            break;
        }
        if hide_from.is_some_and(|h| i >= h) {
            parts.push("<redacted>".into());
            continue;
        }
        let mut s = escape(a);
        if s.chars().count() > MAX_ARG_CHARS {
            s = s.chars().take(MAX_ARG_CHARS).collect::<String>() + "…";
        }
        if i > 0 && (s.is_empty() || s.contains(' ')) {
            s = format!("\"{s}\"");
        }
        parts.push(if i == 0 { s.to_ascii_uppercase() } else { s });
    }
    parts.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(s: &str) -> Vec<Vec<u8>> {
        s.split(' ').map(|p| p.as_bytes().to_vec()).collect()
    }

    #[test]
    fn secrets_are_redacted() {
        for (cmd, secret) in [
            ("AUTH hunter2", "hunter2"),
            ("AUTH alice hunter2", "hunter2"),
            ("HELLO 3 AUTH alice hunter2", "hunter2"),
            ("CONFIG SET requirepass hunter2", "hunter2"),
            ("CONFIG SET masterauth hunter2", "hunter2"),
            ("ACL SETUSER bob on >hunter2 ~*", "hunter2"),
            ("MIGRATE h 6379 k 0 5000 AUTH hunter2", "hunter2"),
        ] {
            let r = redact(&a(cmd));
            assert!(!r.contains(secret), "{cmd} -> {r}");
            assert!(r.contains("<redacted>"), "{cmd} -> {r}");
        }
        assert_eq!(redact(&a("CONFIG SET maxmemory 1gb")), "CONFIG SET maxmemory 1gb");
    }

    #[test]
    fn long_and_binary_args_are_shortened_and_escaped() {
        let long = vec![b"SET".to_vec(), b"k".to_vec(), vec![b'x'; 500]];
        let r = redact(&long);
        assert!(r.len() < 120, "{r}");
        assert!(redact(&[b"GET".to_vec(), vec![0, 0xff]]).contains("\\x00\\xff"));
        let many: Vec<Vec<u8>> = (0..20).map(|i| i.to_string().into_bytes()).collect();
        assert!(redact(&many).contains("+12 args"));
    }
}
