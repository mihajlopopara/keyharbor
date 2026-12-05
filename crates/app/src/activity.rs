//! Activity log: what KeyHarbor sent, when, how long it took, and the result.
//! Bounded ring buffer. Callers render and redact the command text first:
//! only the store adapter knows which arguments carry secrets.

use std::collections::VecDeque;
use std::sync::Mutex;

use kh_domain::error::ErrorKind;
use serde::Serialize;
use ts_rs::TS;

pub const CAPACITY: usize = 5000;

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
    /// Records one entry for `count` commands, shown as `command`.
    pub fn record_text(
        &self,
        connection_id: &str,
        db: u32,
        command: String,
        count: u32,
        duration_ms: f64,
        error: Option<(ErrorKind, &str)>,
    ) {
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
            count,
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

/// Joins rendered command lines for one entry: the first three, then a count.
pub fn summarize(lines: Vec<String>) -> String {
    let more = lines.len().saturating_sub(3);
    let shown: Vec<String> = lines.into_iter().take(3).collect();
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_buffer_is_bounded_and_incremental() {
        let log = ActivityLog::default();
        for i in 0..(CAPACITY + 10) {
            log.record_text("c", 0, format!("GET k{i}"), 1, 1.0, None);
        }
        let all = log.since(0.0, None, usize::MAX);
        assert_eq!(all.len(), CAPACITY);
        assert_eq!(all[0].seq, 11.0, "oldest entries dropped");
        let newer = log.since(all[CAPACITY - 2].seq, Some("c"), 10);
        assert_eq!(newer.len(), 1);
        assert!(log.since(0.0, Some("other"), 10).is_empty());
    }

    #[test]
    fn summary_shows_three_lines_and_a_count() {
        let lines = (0..5).map(|i| format!("GET k{i}")).collect();
        assert_eq!(summarize(lines), "GET k0 ; GET k1 ; GET k2 ; … +2");
        assert_eq!(summarize(vec!["PING".into()]), "PING");
    }
}
