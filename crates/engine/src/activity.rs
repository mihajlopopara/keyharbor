//! Activity log: what KeyHarbor sent, when, how long it took, and the result.
//! Bounded ring buffer; secrets are redacted before anything is stored.

use std::collections::VecDeque;
use std::sync::Mutex;

use serde::Serialize;
use ts_rs::TS;

use crate::encoding::escape;
use crate::error::ErrorKind;

pub const CAPACITY: usize = 5000;
const MAX_ARG_CHARS: usize = 80;
const MAX_ARGS_SHOWN: usize = 8;

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct ActivityEntry {
    /// Monotonic sequence number (for incremental polling).
    pub seq: f64,
    /// Unix time in milliseconds.
    pub at_ms: f64,
    pub connection_id: String,
    pub db: u32,
    /// Redacted, shortened command line(s).
    pub command: String,
    /// Number of commands (pipelines log one entry).
    pub count: u32,
    pub duration_ms: f64,
    pub ok: bool,
    pub error_kind: Option<ErrorKind>,
    pub error: Option<String>,
}

#[derive(Default)]
pub struct ActivityLog {
    inner: Mutex<(VecDeque<ActivityEntry>, u64)>,
}

impl ActivityLog {
    #[allow(clippy::too_many_arguments)]
    pub fn record(
        &self,
        connection_id: &str,
        db: u32,
        commands: &[Vec<Vec<u8>>],
        duration_ms: f64,
        error: Option<(ErrorKind, &str)>,
    ) {
        let command = match commands {
            [one] => redact(one),
            many => {
                let shown: Vec<String> = many.iter().take(3).map(|c| redact(c)).collect();
                let more = many.len().saturating_sub(3);
                format!(
                    "{}{}",
                    shown.join(" ; "),
                    if more > 0 {
                        format!(" ; … +{more}")
                    } else {
                        String::new()
                    }
                )
            }
        };
        let mut g = self.inner.lock().unwrap();
        g.1 += 1;
        let entry = ActivityEntry {
            seq: g.1 as f64,
            at_ms: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as f64)
                .unwrap_or(0.0),
            connection_id: connection_id.to_string(),
            db,
            command,
            count: commands.len() as u32,
            duration_ms,
            ok: error.is_none(),
            error_kind: error.map(|e| e.0),
            error: error.map(|e| e.1.to_string()),
        };
        if g.0.len() == CAPACITY {
            g.0.pop_front();
        }
        g.0.push_back(entry);
    }

    /// Entries with `seq > after`, optionally for one connection, oldest first.
    pub fn since(&self, after: f64, connection_id: Option<&str>, max: usize) -> Vec<ActivityEntry> {
        let g = self.inner.lock().unwrap();
        g.0.iter()
            .filter(|e| e.seq > after && connection_id.is_none_or(|c| e.connection_id == c))
            .take(max)
            .cloned()
            .collect()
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

    #[test]
    fn ring_buffer_is_bounded_and_incremental() {
        let log = ActivityLog::default();
        for i in 0..(CAPACITY + 10) {
            log.record("c", 0, &[a(&format!("GET k{i}"))], 1.0, None);
        }
        let all = log.since(0.0, None, usize::MAX);
        assert_eq!(all.len(), CAPACITY);
        assert_eq!(all[0].seq, 11.0, "oldest entries dropped");
        let newer = log.since(all[CAPACITY - 2].seq, Some("c"), 10);
        assert_eq!(newer.len(), 1);
        assert!(log.since(0.0, Some("other"), 10).is_empty());
    }
}
