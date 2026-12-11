//! Monitoring: server counters (`INFO`), slow commands (`SLOWLOG`), clients
//! (`CLIENT LIST`), per-command statistics (`INFO commandstats`) and the live
//! command stream (`MONITOR`).
//!
//! - Counter readings are polled, so they are not written to the activity
//!   log; the other reads and the start of a stream are.
//! - On a Cluster every read goes to all primaries and the replies are summed
//!   or listed per node; the stream watches one primary.
//! - The stream has its own connection and a bounded buffer: overflow drops
//!   the oldest commands and is counted. It is refused in read-only mode
//!   (`MONITOR` is an admin command) and is not reopened when it ends.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use base64::Engine as _;
use futures_util::StreamExt;
use tokio_util::sync::CancellationToken;

use crate::activity::{redact, RecordCommands};
use crate::commands::ServerFlags;
use crate::conn::build_client;
use crate::encoding::escape;
use crate::error::{EngineError, EngineResult, ErrorKind};
use crate::manager::Engine;
use crate::profile::{Endpoint, Topology};
use crate::topology::NodeTarget;
use crate::value::RValue;

pub use kh_domain::monitor::{ClientRow, CommandEvent, CommandStat, CommandStreamPoll, ServerStats, SlowCommand};

pub const MAX_STREAM_EVENTS: usize = 20_000;
const MAX_KEY_CHARS: usize = 200;
const READ_TIMEOUT_MS: u32 = 5000;

// ------------------------------------------------------------------ replies

fn bulk_bytes(v: &RValue) -> Option<Vec<u8>> {
    match v {
        RValue::Bulk { v } => base64::engine::general_purpose::STANDARD.decode(&v.b64).ok(),
        RValue::Simple { v } => Some(v.clone().into_bytes()),
        RValue::Verbatim { text, .. } => Some(text.clone().into_bytes()),
        RValue::Int { v } | RValue::Double { v } => Some(v.clone().into_bytes()),
        _ => None,
    }
}

fn text(v: &RValue) -> Option<String> {
    bulk_bytes(v).map(|b| String::from_utf8_lossy(&b).into_owned())
}

fn number(v: &RValue) -> Option<f64> {
    text(v)?.trim().parse().ok()
}

fn items(v: &RValue) -> &[RValue] {
    match v {
        RValue::Array { items, .. } | RValue::Set { items, .. } | RValue::Push { items, .. } => items,
        _ => &[],
    }
}

/// `key:value` lines of an `INFO` reply; section headers and blanks skipped.
fn info_fields(info: &str) -> HashMap<&str, &str> {
    info.lines()
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| l.trim_end().split_once(':'))
        .collect()
}

/// `a=1,b=2` (INFO keyspace / commandstats values) or `a=1 b=2` (CLIENT LIST).
fn pairs(s: &str, sep: char) -> HashMap<&str, &str> {
    s.split(sep).filter_map(|p| p.split_once('=')).collect()
}

fn stats_from_info(info: &str) -> ServerStats {
    let f = info_fields(info);
    let num = |k: &str| f.get(k).and_then(|v| v.trim().parse::<f64>().ok());
    let (mut keys, mut with_ttl, mut any_db) = (0.0, 0.0, false);
    for (k, v) in &f {
        if k.strip_prefix("db").is_some_and(|n| n.parse::<u32>().is_ok()) {
            let p = pairs(v, ',');
            any_db = true;
            keys += p.get("keys").and_then(|x| x.parse::<f64>().ok()).unwrap_or(0.0);
            with_ttl += p.get("expires").and_then(|x| x.parse::<f64>().ok()).unwrap_or(0.0);
        }
    }
    // An empty server lists no databases at all: that is zero keys, not "unknown".
    let has_keyspace = any_db || info.contains("# Keyspace");
    ServerStats {
        at_ms: 0.0,
        nodes: 1,
        uptime_s: num("uptime_in_seconds"),
        ops_per_sec: num("instantaneous_ops_per_sec"),
        commands_total: num("total_commands_processed"),
        connections_total: num("total_connections_received"),
        rejected_connections: num("rejected_connections"),
        clients: num("connected_clients"),
        blocked_clients: num("blocked_clients"),
        memory_used: num("used_memory"),
        memory_rss: num("used_memory_rss"),
        memory_peak: num("used_memory_peak"),
        memory_limit: num("maxmemory").filter(|m| *m > 0.0),
        eviction_policy: f.get("maxmemory_policy").map(|s| s.trim().to_string()),
        keys: has_keyspace.then_some(keys),
        keys_with_ttl: has_keyspace.then_some(with_ttl),
        hits: num("keyspace_hits"),
        misses: num("keyspace_misses"),
        expired_keys: num("expired_keys"),
        evicted_keys: num("evicted_keys"),
        net_in_bytes: num("total_net_input_bytes"),
        net_out_bytes: num("total_net_output_bytes"),
        cpu_s: match (num("used_cpu_sys"), num("used_cpu_user")) {
            (None, None) => None,
            (a, b) => Some(a.unwrap_or(0.0) + b.unwrap_or(0.0)),
        },
    }
}

/// Sums the readings of several servers into one.
fn merge_stats(all: Vec<ServerStats>) -> ServerStats {
    fn add(a: &mut Option<f64>, b: Option<f64>) {
        if let Some(b) = b {
            *a = Some(a.unwrap_or(0.0) + b);
        }
    }
    let mut it = all.into_iter();
    let Some(mut t) = it.next() else {
        return ServerStats::default();
    };
    for s in it {
        t.nodes += s.nodes;
        t.uptime_s = match (t.uptime_s, s.uptime_s) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        // One server without a limit means the whole has none.
        t.memory_limit = t.memory_limit.zip(s.memory_limit).map(|(a, b)| a + b);
        add(&mut t.ops_per_sec, s.ops_per_sec);
        add(&mut t.commands_total, s.commands_total);
        add(&mut t.connections_total, s.connections_total);
        add(&mut t.rejected_connections, s.rejected_connections);
        add(&mut t.clients, s.clients);
        add(&mut t.blocked_clients, s.blocked_clients);
        add(&mut t.memory_used, s.memory_used);
        add(&mut t.memory_rss, s.memory_rss);
        add(&mut t.memory_peak, s.memory_peak);
        add(&mut t.keys, s.keys);
        add(&mut t.keys_with_ttl, s.keys_with_ttl);
        add(&mut t.hits, s.hits);
        add(&mut t.misses, s.misses);
        add(&mut t.expired_keys, s.expired_keys);
        add(&mut t.evicted_keys, s.evicted_keys);
        add(&mut t.net_in_bytes, s.net_in_bytes);
        add(&mut t.net_out_bytes, s.net_out_bytes);
        add(&mut t.cpu_s, s.cpu_s);
    }
    t
}

/// One `SLOWLOG GET` entry: id, unix time, microseconds, arguments and (Redis
/// 4+) client address and name.
fn slow_entry(v: &RValue, node: Option<&str>) -> Option<SlowCommand> {
    let f = items(v);
    let args: Vec<Vec<u8>> = items(f.get(3)?).iter().filter_map(bulk_bytes).collect();
    let nonempty = |v: &RValue| text(v).filter(|s| !s.is_empty());
    Some(SlowCommand {
        id: number(f.first()?)?,
        at_ms: number(f.get(1)?)? * 1000.0,
        duration_us: number(f.get(2)?)?,
        command: redact(&args),
        client: f.get(4).and_then(nonempty),
        client_name: f.get(5).and_then(nonempty),
        node: node.map(str::to_owned),
    })
}

fn client_rows(list: &str, node: Option<&str>) -> Vec<ClientRow> {
    list.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            let p = pairs(l.trim(), ' ');
            let s = |k: &str| p.get(k).map(|v| v.to_string()).unwrap_or_default();
            let n = |k: &str| p.get(k).and_then(|v| v.parse::<f64>().ok());
            ClientRow {
                id: s("id"),
                addr: s("addr"),
                name: s("name"),
                user: s("user"),
                db: p.get("db").and_then(|v| v.parse().ok()),
                age_s: n("age").unwrap_or(0.0),
                idle_s: n("idle").unwrap_or(0.0),
                flags: s("flags"),
                command: s("cmd").replace('|', " "),
                memory: n("tot-mem"),
                node: node.map(str::to_owned),
            }
        })
        .collect()
}

/// `cmdstat_<name>:calls=…,usec=…` lines, added to `into` by command name.
fn add_command_stats(info: &str, into: &mut HashMap<String, CommandStat>) {
    for (k, v) in info_fields(info) {
        let Some(name) = k.strip_prefix("cmdstat_") else {
            continue;
        };
        let p = pairs(v, ',');
        let n = |k: &str| p.get(k).and_then(|x| x.trim().parse::<f64>().ok()).unwrap_or(0.0);
        let name = name.replace('|', " ").to_ascii_uppercase();
        let e = into.entry(name.clone()).or_insert_with(|| CommandStat {
            name,
            ..Default::default()
        });
        e.calls += n("calls");
        e.total_us += n("usec");
        e.rejected += n("rejected_calls");
        e.failed += n("failed_calls");
    }
}

// ------------------------------------------------------------------ stream

/// Server time (ms), database, client, arguments.
type Line = (f64, Option<u32>, String, Vec<Vec<u8>>);

/// One `MONITOR` line: `1700000000.123456 [0 127.0.0.1:5000] "set" "k" "v"`.
/// Returns server time (ms), database, client and the unescaped arguments.
fn parse_line(line: &str) -> Option<Line> {
    let (ts, rest) = line.split_once(' ')?;
    let at_ms = ts.parse::<f64>().ok()? * 1000.0;
    let rest = rest.strip_prefix('[')?;
    let (origin, rest) = rest.split_once(']')?;
    let (db, client) = origin.split_once(' ').unwrap_or((origin, ""));
    let mut args = Vec::new();
    let b = rest.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'"' {
            i += 1;
            continue;
        }
        i += 1;
        let mut arg = Vec::new();
        while i < b.len() && b[i] != b'"' {
            if b[i] == b'\\' && i + 1 < b.len() {
                i += 1;
                match b[i] {
                    b'n' => arg.push(b'\n'),
                    b'r' => arg.push(b'\r'),
                    b't' => arg.push(b'\t'),
                    b'a' => arg.push(7),
                    b'b' => arg.push(8),
                    b'x' if i + 2 < b.len() => {
                        let hex = std::str::from_utf8(&b[i + 1..i + 3]).ok()?;
                        arg.push(u8::from_str_radix(hex, 16).ok()?);
                        i += 2;
                    }
                    other => arg.push(other),
                }
            } else {
                arg.push(b[i]);
            }
            i += 1;
        }
        i += 1; // closing quote
        args.push(arg);
    }
    (!args.is_empty()).then(|| (at_ms, db.parse().ok(), client.to_string(), args))
}

/// The first key a command touches, as far as the server's command table
/// tells. `None` for commands without keys or while the table isn't loaded.
fn key_of<'a>(index: Option<&HashMap<String, ServerFlags>>, args: &'a [Vec<u8>]) -> Option<&'a [u8]> {
    let index = index?;
    let upper = |i: usize| args.get(i).map(|a| String::from_utf8_lossy(a).to_ascii_uppercase());
    let name = upper(0)?;
    let at = |i: usize| args.get(i).map(Vec::as_slice);
    let has_keys = |i: usize| at(i).is_some_and(|n| n != b"0");
    match name.as_str() {
        "MIGRATE" => return None,
        "EVAL" | "EVALSHA" | "EVAL_RO" | "EVALSHA_RO" | "FCALL" | "FCALL_RO" => {
            return has_keys(2).then(|| at(3)).flatten()
        }
        "LMPOP" | "ZMPOP" | "SINTERCARD" | "ZINTERCARD" | "ZUNION" | "ZINTER" | "ZDIFF" => {
            return has_keys(1).then(|| at(2)).flatten()
        }
        "BLMPOP" | "BZMPOP" => return has_keys(2).then(|| at(3)).flatten(),
        "BITOP" => return at(2),
        "XREAD" | "XREADGROUP" => {
            let streams = args.iter().position(|a| a.eq_ignore_ascii_case(b"STREAMS"))?;
            return at(streams + 1);
        }
        _ => {}
    }
    if let Some(sub) = upper(1) {
        if let Some(f) = index.get(&format!("{name} {sub}")) {
            return f.has_keys.then(|| at(2)).flatten();
        }
    }
    index.get(&name).filter(|f| f.has_keys).and_then(|_| at(1))
}

fn event(line: &str, index: Option<&HashMap<String, ServerFlags>>) -> Option<CommandEvent> {
    let (at_ms, db, client, args) = parse_line(line)?;
    let key = key_of(index, &args).map(|k| {
        let s = escape(k);
        if s.chars().count() > MAX_KEY_CHARS {
            s.chars().take(MAX_KEY_CHARS).collect::<String>() + "…"
        } else {
            s
        }
    });
    Some(CommandEvent {
        seq: 0.0,
        at_ms,
        db,
        client,
        name: String::from_utf8_lossy(&args[0]).to_ascii_uppercase(),
        text: redact(&args),
        key,
    })
}

#[derive(Default)]
struct StreamBuf {
    events: VecDeque<CommandEvent>,
    seq: u64,
    dropped: u64,
    note: Option<String>,
}

impl StreamBuf {
    fn push(&mut self, mut e: CommandEvent) {
        self.seq += 1;
        e.seq = self.seq as f64;
        self.events.push_back(e);
        while self.events.len() > MAX_STREAM_EVENTS {
            self.events.pop_front();
            self.dropped += 1;
        }
    }

    fn after(&self, after_seq: f64, max: usize) -> Vec<CommandEvent> {
        let first = self.events.front().map_or(0.0, |e| e.seq);
        let skip = (after_seq - first + 1.0).max(0.0) as usize;
        self.events.iter().skip(skip).take(max).cloned().collect()
    }
}

pub(crate) struct CommandStream {
    connection_id: String,
    source: String,
    buf: Arc<Mutex<StreamBuf>>,
    connected: Arc<AtomicBool>,
    closed: CancellationToken,
}

#[derive(Default)]
pub(crate) struct CommandStreams {
    map: RwLock<HashMap<String, Arc<CommandStream>>>,
}

// ------------------------------------------------------------------ engine

impl Engine {
    /// Runs one read on the server, or on every primary of a Cluster.
    /// Returns (node, reply) pairs; the node is `None` outside a Cluster.
    async fn monitor_read(
        &self,
        connection_id: &str,
        words: &[&str],
        logged: bool,
    ) -> EngineResult<Vec<(Option<String>, RValue)>> {
        let session = self.session(connection_id)?;
        let cluster = session.profile.topology == Topology::Cluster;
        let target = if cluster {
            NodeTarget::AllPrimaries
        } else {
            NodeTarget::Auto
        };
        let args: Vec<Vec<u8>> = words.iter().map(|w| w.as_bytes().to_vec()).collect();
        let id = uuid::Uuid::new_v4().to_string();
        let timeout = Some(READ_TIMEOUT_MS);
        let r = if logged {
            self.exec_bytes(&id, connection_id, None, args, timeout, None, &target)
                .await?
        } else {
            self.exec_bytes_inner(&id, connection_id, None, args, timeout, None, &target)
                .await?
        };
        Ok(match r.value {
            RValue::Map { entries, .. } if cluster => entries.into_iter().map(|(k, v)| (text(&k), v)).collect(),
            v => vec![(None, v)],
        })
    }

    pub async fn monitor_stats(&self, connection_id: &str) -> EngineResult<ServerStats> {
        let replies = self.monitor_read(connection_id, &["INFO"], false).await?;
        let mut stats = merge_stats(
            replies
                .iter()
                .filter_map(|(_, v)| text(v))
                .map(|t| stats_from_info(&t))
                .collect(),
        );
        if replies.is_empty() || stats.nodes == 0 {
            return Err(EngineError::new(
                ErrorKind::Unsupported,
                "the server did not answer INFO with text",
            ));
        }
        stats.at_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as f64)
            .unwrap_or(0.0);
        Ok(stats)
    }

    pub async fn monitor_slow_log(&self, connection_id: &str, max: u32) -> EngineResult<Vec<SlowCommand>> {
        let max = max.clamp(1, 1000).to_string();
        let replies = self
            .monitor_read(connection_id, &["SLOWLOG", "GET", &max], true)
            .await?;
        let mut out: Vec<SlowCommand> = replies
            .iter()
            .flat_map(|(node, v)| items(v).iter().filter_map(|e| slow_entry(e, node.as_deref())))
            .collect();
        out.sort_by(|a, b| b.at_ms.total_cmp(&a.at_ms).then(b.id.total_cmp(&a.id)));
        Ok(out)
    }

    pub async fn monitor_clients(&self, connection_id: &str) -> EngineResult<Vec<ClientRow>> {
        let replies = self.monitor_read(connection_id, &["CLIENT", "LIST"], true).await?;
        Ok(replies
            .iter()
            .flat_map(|(node, v)| client_rows(&text(v).unwrap_or_default(), node.as_deref()))
            .collect())
    }

    pub async fn monitor_command_stats(&self, connection_id: &str) -> EngineResult<Vec<CommandStat>> {
        let replies = self
            .monitor_read(connection_id, &["INFO", "commandstats"], true)
            .await?;
        let mut by_name = HashMap::new();
        for (_, v) in &replies {
            add_command_stats(&text(v).unwrap_or_default(), &mut by_name);
        }
        let mut out: Vec<CommandStat> = by_name.into_values().collect();
        for s in &mut out {
            s.avg_us = if s.calls > 0.0 { s.total_us / s.calls } else { 0.0 };
        }
        out.sort_by(|a, b| b.total_us.total_cmp(&a.total_us).then_with(|| a.name.cmp(&b.name)));
        Ok(out)
    }

    /// Opens a `MONITOR` connection to the server (Sentinel: the current
    /// master; Cluster: one primary) and buffers what it reports.
    pub async fn command_stream_open(&self, connection_id: &str) -> EngineResult<String> {
        let session = self.session(connection_id)?;
        if session.profile.read_only {
            return Err(EngineError::new(
                ErrorKind::ReadOnlyMode,
                "MONITOR is not a read-only command; blocked by this connection's read-only mode",
            ));
        }
        let (_, secrets, conn_closed, tunnel) = self.connection_parts(connection_id)?;
        let mut direct = self.direct_profile(connection_id, None).await?;
        let source = match &direct.endpoint {
            Endpoint::Tcp { host, port } => format!("{host}:{port}"),
            Endpoint::Unix { path } => path.clone(),
        };
        // This connection resolves names itself, so it can't be pointed at a
        // tunnel or another host while TLS checks the original name.
        if let Endpoint::Tcp { host, .. } = &direct.endpoint {
            let renamed = direct
                .tls
                .server_name
                .as_deref()
                .is_some_and(|n| !n.trim().is_empty() && n != host);
            if direct.tls.enabled && (tunnel.is_some() || renamed) {
                return Err(EngineError::new(
                    ErrorKind::Unsupported,
                    "the live command stream is not available over TLS through an SSH tunnel or with a custom TLS server name",
                ));
            }
        }
        if let Some(t) = tunnel {
            direct.endpoint = Endpoint::Tcp {
                host: t.ip().to_string(),
                port: t.port(),
            };
        }
        let built = build_client(&direct, &secrets, 0, None)?;
        let started = std::time::Instant::now();
        let opened = tokio::time::timeout(
            Duration::from_millis(direct.timeouts.connect_ms.max(1) as u64),
            built.client.get_async_monitor(),
        )
        .await
        .map_err(|_| EngineError::new(ErrorKind::Timeout, "timed out opening the command stream"))
        .and_then(|r| r.map_err(|e| crate::error::from_redis(&e, false)));
        self.activity.record(
            connection_id,
            0,
            &[vec![b"MONITOR".to_vec()]],
            started.elapsed().as_secs_f64() * 1000.0,
            opened.as_ref().err().map(|e| (e.kind, e.message.as_str())),
        );
        let monitor = opened?;

        let stream = Arc::new(CommandStream {
            connection_id: connection_id.to_string(),
            source,
            buf: Arc::new(Mutex::new(StreamBuf::default())),
            connected: Arc::new(AtomicBool::new(true)),
            closed: conn_closed.child_token(),
        });
        let id = uuid::Uuid::new_v4().to_string();
        self.streams.map.write().unwrap().insert(id.clone(), stream.clone());

        tokio::spawn(async move {
            let mut lines = monitor.into_on_message::<String>();
            loop {
                let line = tokio::select! {
                    _ = stream.closed.cancelled() => return,
                    l = lines.next() => l,
                };
                let Some(line) = line else {
                    stream.connected.store(false, Ordering::SeqCst);
                    stream.buf.lock().unwrap().note = Some("The server closed the stream.".into());
                    return;
                };
                let flags = session.server_flags.read().unwrap().clone();
                if let Some(e) = event(&line, flags.as_deref()) {
                    stream.buf.lock().unwrap().push(e);
                }
            }
        });
        Ok(id)
    }

    pub fn command_stream_poll(&self, id: &str, after_seq: f64, max: usize) -> EngineResult<CommandStreamPoll> {
        let s = self
            .streams
            .map
            .read()
            .unwrap()
            .get(id)
            .cloned()
            .ok_or_else(|| EngineError::new(ErrorKind::NotConnected, "command stream is closed"))?;
        let b = s.buf.lock().unwrap();
        Ok(CommandStreamPoll {
            events: b.after(after_seq, max),
            dropped: b.dropped as f64,
            connected: s.connected.load(Ordering::SeqCst),
            source: s.source.clone(),
            note: b.note.clone(),
        })
    }

    pub fn command_stream_close(&self, id: &str) -> bool {
        match self.streams.map.write().unwrap().remove(id) {
            Some(s) => {
                s.closed.cancel();
                true
            }
            None => false,
        }
    }

    pub(crate) fn command_streams_close_for(&self, connection_id: &str) {
        self.streams.map.write().unwrap().retain(|_, s| {
            let keep = s.connection_id != connection_id;
            if !keep {
                s.closed.cancel();
            }
            keep
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const INFO: &str = "# Server\r\nredis_version:7.2.4\r\nuptime_in_seconds:120\r\n\r\n# Clients\r\nconnected_clients:3\r\nblocked_clients:1\r\n\r\n# Memory\r\nused_memory:1000\r\nused_memory_rss:2000\r\nused_memory_peak:3000\r\nmaxmemory:0\r\nmaxmemory_policy:noeviction\r\n\r\n# Stats\r\ntotal_connections_received:9\r\ntotal_commands_processed:50\r\ninstantaneous_ops_per_sec:7\r\ntotal_net_input_bytes:100\r\ntotal_net_output_bytes:200\r\nrejected_connections:0\r\nexpired_keys:4\r\nevicted_keys:0\r\nkeyspace_hits:30\r\nkeyspace_misses:10\r\n\r\n# CPU\r\nused_cpu_sys:1.5\r\nused_cpu_user:0.5\r\n\r\n# Keyspace\r\ndb0:keys=10,expires=2,avg_ttl=0\r\ndb3:keys=5,expires=1,avg_ttl=9\r\n";

    #[test]
    fn info_becomes_stats() {
        let s = stats_from_info(INFO);
        assert_eq!(s.uptime_s, Some(120.0));
        assert_eq!((s.clients, s.blocked_clients), (Some(3.0), Some(1.0)));
        assert_eq!(
            (s.memory_used, s.memory_rss, s.memory_peak),
            (Some(1000.0), Some(2000.0), Some(3000.0))
        );
        assert_eq!(s.memory_limit, None, "maxmemory 0 means no limit");
        assert_eq!(s.eviction_policy.as_deref(), Some("noeviction"));
        assert_eq!((s.keys, s.keys_with_ttl), (Some(15.0), Some(3.0)));
        assert_eq!((s.hits, s.misses), (Some(30.0), Some(10.0)));
        assert_eq!(s.cpu_s, Some(2.0));
        assert_eq!(s.ops_per_sec, Some(7.0));
    }

    #[test]
    fn missing_fields_stay_unknown_and_an_empty_keyspace_is_zero() {
        let s = stats_from_info("# Stats\r\ntotal_commands_processed:1\r\n");
        assert_eq!((s.keys, s.memory_used, s.cpu_s), (None, None, None));
        let s = stats_from_info("# Keyspace\r\n");
        assert_eq!(s.keys, Some(0.0));
    }

    #[test]
    fn cluster_readings_are_summed() {
        let mut limited = stats_from_info(INFO);
        limited.memory_limit = Some(500.0);
        let t = merge_stats(vec![limited.clone(), limited, stats_from_info(INFO)]);
        assert_eq!(t.nodes, 3);
        assert_eq!(t.commands_total, Some(150.0));
        assert_eq!(t.keys, Some(45.0));
        assert_eq!(t.uptime_s, Some(120.0));
        assert_eq!(t.memory_limit, None, "one node without a limit");
    }

    #[test]
    fn slow_log_entries_are_parsed_and_redacted() {
        let b = |s: &str| RValue::Bulk {
            v: crate::value::Blob::from_bytes(s.as_bytes(), 1024),
        };
        let int = |n: i64| RValue::Int { v: n.to_string() };
        let arr = |items: Vec<RValue>| RValue::Array { items, omitted: 0 };
        let e = arr(vec![
            int(7),
            int(1_700_000_000),
            int(15_000),
            arr(vec![b("AUTH"), b("hunter2")]),
            b("10.0.0.1:5000"),
            b(""),
        ]);
        let s = slow_entry(&e, Some("n1")).unwrap();
        assert_eq!((s.id, s.at_ms, s.duration_us), (7.0, 1_700_000_000_000.0, 15_000.0));
        assert_eq!(s.command, "AUTH <redacted>");
        assert_eq!((s.client.as_deref(), s.client_name), (Some("10.0.0.1:5000"), None));
        assert_eq!(s.node.as_deref(), Some("n1"));
        // Redis before 4.0: no client fields.
        let old = arr(vec![int(1), int(2), int(3), arr(vec![b("PING")])]);
        assert_eq!(slow_entry(&old, None).unwrap().client, None);
    }

    #[test]
    fn client_list_is_parsed() {
        let rows = client_rows(
            "id=5 addr=10.0.0.1:5000 laddr=10.0.0.2:6379 fd=8 name=worker age=90 idle=3 flags=N db=2 cmd=client|list user=default tot-mem=22298\nid=6 addr=10.0.0.9:1 name= age=1 idle=0 flags=P db=0 cmd=subscribe\n",
            None,
        );
        assert_eq!(rows.len(), 2);
        assert_eq!(
            (rows[0].id.as_str(), rows[0].name.as_str(), rows[0].db),
            ("5", "worker", Some(2))
        );
        assert_eq!(
            (rows[0].age_s, rows[0].idle_s, rows[0].memory),
            (90.0, 3.0, Some(22298.0))
        );
        assert_eq!(rows[0].command, "client list");
        assert_eq!(
            (rows[1].name.as_str(), rows[1].user.as_str(), rows[1].memory),
            ("", "", None)
        );
    }

    #[test]
    fn command_stats_merge_by_name() {
        let mut m = HashMap::new();
        let info = "# Commandstats\r\ncmdstat_get:calls=10,usec=100,usec_per_call=10.00,rejected_calls=1,failed_calls=0\r\ncmdstat_client|list:calls=2,usec=50,usec_per_call=25.00\r\n";
        add_command_stats(info, &mut m);
        add_command_stats(info, &mut m);
        assert_eq!(
            (m["GET"].calls, m["GET"].total_us, m["GET"].rejected),
            (20.0, 200.0, 2.0)
        );
        assert_eq!(m["CLIENT LIST"].calls, 4.0);
    }

    #[test]
    fn monitor_lines_are_parsed() {
        let (at, db, client, args) =
            parse_line(r#"1700000000.500000 [3 10.0.0.1:5000] "set" "a b" "q\"\\\n\x00\xff""#).unwrap();
        assert_eq!(
            (at, db, client.as_str()),
            (1_700_000_000_500.0, Some(3), "10.0.0.1:5000")
        );
        assert_eq!(
            args,
            vec![
                b"set".to_vec(),
                b"a b".to_vec(),
                vec![b'q', b'"', b'\\', b'\n', 0, 0xff]
            ]
        );
        let (_, db, client, _) = parse_line(r#"1.0 [0 lua] "get" "k""#).unwrap();
        assert_eq!((db, client.as_str()), (Some(0), "lua"));
        assert!(parse_line("OK").is_none());
        assert!(parse_line("1.0 [0 x]").is_none());
    }

    #[test]
    fn first_key_follows_the_command_table() {
        let f = |has_keys| ServerFlags {
            flags: vec![],
            categories: vec![],
            has_keys,
            internal: false,
        };
        let index: HashMap<String, ServerFlags> = [
            ("GET", true),
            ("PING", false),
            ("OBJECT ENCODING", true),
            ("EVAL", true),
            ("XREAD", true),
            ("ZUNION", true),
        ]
        .into_iter()
        .map(|(n, k)| (n.to_string(), f(k)))
        .collect();
        let a = |s: &str| s.split(' ').map(|p| p.as_bytes().to_vec()).collect::<Vec<_>>();
        let key = |s: &str| key_of(Some(&index), &a(s)).map(|k| String::from_utf8_lossy(k).into_owned());
        assert_eq!(key("get user:1").as_deref(), Some("user:1"));
        assert_eq!(key("ping hello"), None);
        assert_eq!(key("object encoding user:1").as_deref(), Some("user:1"));
        assert_eq!(key("eval script 1 k1 arg").as_deref(), Some("k1"));
        assert_eq!(key("eval script 0 arg"), None);
        assert_eq!(key("xread count 1 streams s1 0").as_deref(), Some("s1"));
        assert_eq!(key("zunion 2 z1 z2").as_deref(), Some("z1"));
        assert_eq!(key("unknowncmd x"), None);
        assert_eq!(key_of(None, &a("get user:1")), None);
    }

    #[test]
    fn stream_buffer_is_bounded_and_pages_by_sequence() {
        let mut b = StreamBuf::default();
        for _ in 0..(MAX_STREAM_EVENTS + 10) {
            b.push(event(r#"1.0 [0 c] "ping""#, None).unwrap());
        }
        assert_eq!((b.events.len(), b.dropped), (MAX_STREAM_EVENTS, 10));
        let last = (MAX_STREAM_EVENTS + 10) as f64;
        assert_eq!(
            b.after(last - 3.0, 100).iter().map(|e| e.seq).collect::<Vec<_>>(),
            vec![last - 2.0, last - 1.0, last]
        );
        assert_eq!(b.after(0.0, 2).first().unwrap().seq, 11.0, "dropped events are skipped");
        assert!(b.after(last, 100).is_empty());
    }
}
