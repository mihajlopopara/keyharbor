//! Adapter for Memcached over its meta protocol (1.6+). Memcached holds
//! string values with an expiry and nothing else: no types, databases,
//! scripts or Pub/Sub. Keys are listed with the LRU crawler's metadump,
//! which sees what is in memory at that moment (so listings are marked as
//! possibly incomplete); patterns are matched here, Redis glob style.
//!
//! Edits are compare-and-set with Memcached's CAS tokens, so a value changed
//! by someone else since it was loaded is reported, not overwritten. Renames
//! are copy + delete (Memcached has no rename) and are not atomic.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use kh_app::activity::ActivityLog;
use kh_app::ops::OpRegistry;
use kh_app::ports::{
    BulkPort, CatalogPort, ConsolePort, KeyCommandPort, KeyspacePort, MonitorPort, PubSubPort, RawCommandPort,
    SnapshotPort, StoreDriver, StoreKind, StoreSession, TopologyPort,
};
use kh_domain::capabilities::Capabilities;
use kh_domain::command::{CommandOutcome, Element, KeyCommand, KeyCommandResult};
use kh_domain::error::{EngineError, EngineResult, ErrorKind};
use kh_domain::keyspace::{KeyDetails, KeyEntry, KeyValue, LoadRequest, ScanPage, ScanRequest};
use kh_domain::profile::{ConnectionProfile, Endpoint, Secrets, Topology};
use kh_domain::session::{ConnState, DiagResult, DiagStep, ServerSummary, SessionInfo};
use kh_domain::value::{Arg, Blob};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufStream};
use tokio::net::TcpStream;
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

const MAX_KEY_BYTES: usize = 250;
const MAX_PAGE: usize = 5000;

fn invalid(message: impl Into<String>) -> EngineError {
    EngineError::new(ErrorKind::InvalidInput, message)
}

fn unsupported(message: impl Into<String>) -> EngineError {
    EngineError::new(ErrorKind::Unsupported, message)
}

fn io_err(e: std::io::Error) -> EngineError {
    let kind = match e.kind() {
        std::io::ErrorKind::TimedOut => ErrorKind::Timeout,
        std::io::ErrorKind::UnexpectedEof | std::io::ErrorKind::ConnectionReset => ErrorKind::Network,
        _ => ErrorKind::Network,
    };
    EngineError::new(kind, e.to_string())
}

fn protocol(line: &[u8]) -> EngineError {
    EngineError::new(
        ErrorKind::Protocol,
        format!("unexpected reply: {}", String::from_utf8_lossy(line).trim_end()),
    )
}

/// Memcached keys are printable ASCII without spaces, at most 250 bytes.
fn check_key(k: &[u8]) -> EngineResult<()> {
    if k.is_empty() || k.len() > MAX_KEY_BYTES || k.iter().any(|&b| b <= b' ' || b == 0x7f) {
        return Err(invalid("Memcached keys are 1–250 printable characters without spaces"));
    }
    Ok(())
}

fn bytes(a: &Arg) -> EngineResult<Vec<u8>> {
    a.clone()
        .into_bytes()
        .map_err(|e| invalid(format!("invalid base64 argument: {e}")))
}

/// Redis-style glob match: `*`, `?`, `[abc]`, `[^a]`, `[a-z]`, `\x`.
pub fn glob_match(p: &[u8], s: &[u8]) -> bool {
    let (mut pi, mut si) = (0, 0);
    let (mut star, mut mark) = (None::<usize>, 0);
    while si < s.len() {
        if pi < p.len() {
            match p[pi] {
                b'*' => {
                    star = Some(pi);
                    mark = si;
                    pi += 1;
                    continue;
                }
                b'?' => {
                    pi += 1;
                    si += 1;
                    continue;
                }
                b'[' => {
                    if let Some((matched, next)) = class(p, pi, s[si]) {
                        if matched {
                            pi = next;
                            si += 1;
                            continue;
                        }
                    }
                }
                b'\\' if pi + 1 < p.len() && p[pi + 1] == s[si] => {
                    pi += 2;
                    si += 1;
                    continue;
                }
                // An escaped character that doesn't match.
                b'\\' if pi + 1 < p.len() => {}
                c if c == s[si] => {
                    pi += 1;
                    si += 1;
                    continue;
                }
                _ => {}
            }
        }
        match star {
            Some(st) => {
                pi = st + 1;
                mark += 1;
                si = mark;
            }
            None => return false,
        }
    }
    p[pi..].iter().all(|&c| c == b'*')
}

/// `[...]` at `p[i]`: whether `c` matches, and the index after the class.
fn class(p: &[u8], i: usize, c: u8) -> Option<(bool, usize)> {
    let mut j = i + 1;
    let negate = p.get(j) == Some(&b'^');
    if negate {
        j += 1;
    }
    let mut hit = false;
    while j < p.len() && p[j] != b']' {
        let mut lo = p[j];
        if lo == b'\\' && j + 1 < p.len() {
            j += 1;
            lo = p[j];
        }
        if j + 2 < p.len() && p[j + 1] == b'-' && p[j + 2] != b']' {
            let hi = p[j + 2];
            hit |= lo <= c && c <= hi;
            j += 3;
        } else {
            hit |= lo == c;
            j += 1;
        }
    }
    (j < p.len()).then_some((hit != negate, j + 1))
}

fn url_decode(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let hex = |c: u8| (c as char).to_digit(16).map(|d| d as u8);
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) {
                out.push(h << 4 | l);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    out
}

fn now_s() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// One open text-protocol connection.
struct Conn {
    io: BufStream<TcpStream>,
}

impl Conn {
    async fn open(addr: &str, timeout: Duration) -> EngineResult<Conn> {
        let s = tokio::time::timeout(timeout, TcpStream::connect(addr))
            .await
            .map_err(|_| EngineError::new(ErrorKind::Timeout, format!("connecting to {addr} timed out")))?
            .map_err(io_err)?;
        let _ = s.set_nodelay(true);
        Ok(Conn { io: BufStream::new(s) })
    }

    async fn send(&mut self, line: &[u8], data: Option<&[u8]>) -> EngineResult<()> {
        self.io.write_all(line).await.map_err(io_err)?;
        self.io.write_all(b"\r\n").await.map_err(io_err)?;
        if let Some(d) = data {
            self.io.write_all(d).await.map_err(io_err)?;
            self.io.write_all(b"\r\n").await.map_err(io_err)?;
        }
        self.io.flush().await.map_err(io_err)
    }

    async fn line(&mut self) -> EngineResult<Vec<u8>> {
        let mut buf = Vec::new();
        let n = self.io.read_until(b'\n', &mut buf).await.map_err(io_err)?;
        if n == 0 {
            return Err(EngineError::new(ErrorKind::Network, "the server closed the connection"));
        }
        while matches!(buf.last(), Some(b'\n' | b'\r')) {
            buf.pop();
        }
        if buf.starts_with(b"SERVER_ERROR") || buf.starts_with(b"CLIENT_ERROR") || buf == b"ERROR" {
            return Err(EngineError::new(
                ErrorKind::Server,
                String::from_utf8_lossy(&buf).into_owned(),
            ));
        }
        Ok(buf)
    }

    async fn data(&mut self, len: usize) -> EngineResult<Vec<u8>> {
        let mut buf = vec![0u8; len + 2];
        self.io.read_exact(&mut buf).await.map_err(io_err)?;
        buf.truncate(len);
        Ok(buf)
    }
}

/// What a meta get returned: value (when asked), remaining TTL (-1 = none),
/// CAS token and client flags.
struct Item {
    value: Option<Vec<u8>>,
    ttl_s: i64,
    cas: u64,
    flags: u32,
    size: usize,
}

fn tokens(line: &[u8]) -> Vec<&str> {
    std::str::from_utf8(line)
        .unwrap_or("")
        .split_ascii_whitespace()
        .collect()
}

fn flag<T: std::str::FromStr>(tok: &[&str], f: char) -> Option<T> {
    tok.iter().find_map(|t| t.strip_prefix(f)?.parse().ok())
}

/// Meta commands on one connection.
impl Conn {
    async fn get(&mut self, key: &[u8], with_value: bool) -> EngineResult<Option<Item>> {
        let mut line = b"mg ".to_vec();
        line.extend_from_slice(key);
        line.extend_from_slice(if with_value { b" v t c f s" } else { b" t c f s" });
        self.send(&line, None).await?;
        let reply = self.line().await?;
        let tok = tokens(&reply);
        match tok.first().copied() {
            Some("EN") => Ok(None),
            Some("VA") => {
                let len: usize = tok
                    .get(1)
                    .and_then(|n| n.parse().ok())
                    .ok_or_else(|| protocol(&reply))?;
                let value = self.data(len).await?;
                Ok(Some(Item {
                    value: Some(value),
                    ttl_s: flag(&tok, 't').unwrap_or(-1),
                    cas: flag(&tok, 'c').unwrap_or(0),
                    flags: flag(&tok, 'f').unwrap_or(0),
                    size: len,
                }))
            }
            Some("HD") => Ok(Some(Item {
                value: None,
                ttl_s: flag(&tok, 't').unwrap_or(-1),
                cas: flag(&tok, 'c').unwrap_or(0),
                flags: flag(&tok, 'f').unwrap_or(0),
                size: flag(&tok, 's').unwrap_or(0),
            })),
            _ => Err(protocol(&reply)),
        }
    }

    /// `mode`: `E` add (only when missing), `S` set, `R` replace. `cas`:
    /// only if the item still has this token. TTL 0 = no expiry.
    async fn set(
        &mut self,
        key: &[u8],
        value: &[u8],
        ttl_s: i64,
        flags: u32,
        mode: char,
        cas: Option<u64>,
    ) -> EngineResult<&'static str> {
        let mut line = b"ms ".to_vec();
        line.extend_from_slice(key);
        line.extend_from_slice(format!(" {} T{} F{flags} M{mode}", value.len(), ttl_s.max(0)).as_bytes());
        if let Some(c) = cas {
            line.extend_from_slice(format!(" C{c}").as_bytes());
        }
        self.send(&line, Some(value)).await?;
        let reply = self.line().await?;
        Ok(match tokens(&reply).first().copied() {
            Some("HD") => "stored",
            Some("NS") => "not_stored",
            Some("EX") => "exists",
            Some("NF") => "not_found",
            _ => return Err(protocol(&reply)),
        })
    }

    async fn delete(&mut self, key: &[u8], cas: Option<u64>) -> EngineResult<bool> {
        let mut line = b"md ".to_vec();
        line.extend_from_slice(key);
        if let Some(c) = cas {
            line.extend_from_slice(format!(" C{c}").as_bytes());
        }
        self.send(&line, None).await?;
        let reply = self.line().await?;
        match tokens(&reply).first().copied() {
            Some("HD") => Ok(true),
            Some("NF" | "EX") => Ok(false),
            _ => Err(protocol(&reply)),
        }
    }

    /// New TTL (0 = never expires); false when the key is gone.
    async fn touch(&mut self, key: &[u8], ttl_s: i64) -> EngineResult<bool> {
        let mut line = b"touch ".to_vec();
        line.extend_from_slice(key);
        line.extend_from_slice(format!(" {}", ttl_s.max(0)).as_bytes());
        self.send(&line, None).await?;
        let reply = self.line().await?;
        match reply.as_slice() {
            b"TOUCHED" => Ok(true),
            b"NOT_FOUND" => Ok(false),
            _ => Err(protocol(&reply)),
        }
    }

    async fn version(&mut self) -> EngineResult<String> {
        self.send(b"version", None).await?;
        let reply = self.line().await?;
        Ok(String::from_utf8_lossy(reply.strip_prefix(b"VERSION ").unwrap_or(&reply)).into_owned())
    }

    /// Every key in memory with its absolute expiry (unix seconds, -1 =
    /// none). Needs a connection of its own: nothing may be pipelined.
    async fn metadump(&mut self) -> EngineResult<Vec<(Vec<u8>, i64)>> {
        self.send(b"lru_crawler metadump all", None).await?;
        let mut out = vec![];
        loop {
            let l = self.line().await?;
            if l == b"END" {
                return Ok(out);
            }
            if l.starts_with(b"BUSY") {
                return Err(EngineError::new(
                    ErrorKind::Busy,
                    "the LRU crawler is busy; try again in a moment",
                ));
            }
            let Ok(text) = std::str::from_utf8(&l) else { continue };
            let mut key = None;
            let mut exp = -1i64;
            for part in text.split_ascii_whitespace() {
                if let Some(k) = part.strip_prefix("key=") {
                    key = Some(url_decode(k));
                } else if let Some(e) = part.strip_prefix("exp=") {
                    exp = e.parse().unwrap_or(-1);
                }
            }
            if let Some(k) = key {
                out.push((k, exp));
            }
        }
    }
}

fn address(profile: &ConnectionProfile) -> EngineResult<String> {
    match &profile.endpoint {
        Endpoint::Tcp { host, port } => Ok(if host.contains(':') {
            format!("[{host}]:{port}")
        } else {
            format!("{host}:{port}")
        }),
        Endpoint::Unix { .. } => Err(unsupported("Memcached connections need a host and port")),
    }
}

fn check_profile(profile: &ConnectionProfile) -> EngineResult<()> {
    if profile.ssh.enabled || profile.topology != Topology::Standalone || profile.tls.enabled {
        return Err(unsupported(
            "Memcached connections go straight to one server: no SSH tunnel, TLS, Cluster or Sentinel",
        ));
    }
    address(profile).map(|_| ())
}

pub struct MemcachedDriver {
    activity: Arc<ActivityLog>,
    ops: Arc<OpRegistry>,
}

impl MemcachedDriver {
    pub fn new(activity: Arc<ActivityLog>) -> Self {
        MemcachedDriver {
            activity,
            ops: Default::default(),
        }
    }
}

#[async_trait]
impl StoreDriver for MemcachedDriver {
    fn kind(&self) -> StoreKind {
        StoreKind::Memcached
    }

    async fn diagnose(&self, profile: ConnectionProfile, _secrets: Secrets) -> Vec<DiagResult> {
        let step = |step, ok, ms, detail: String, error| DiagResult {
            step,
            ok,
            ms,
            detail,
            error,
        };
        let started = Instant::now();
        let timeout = Duration::from_millis(profile.timeouts.connect_ms.max(1000) as u64);
        let conn = async {
            check_profile(&profile)?;
            Conn::open(&address(&profile)?, timeout).await
        }
        .await;
        let ms = started.elapsed().as_secs_f64() * 1000.0;
        let mut conn = match conn {
            Ok(c) => c,
            Err(e) => return vec![step(DiagStep::Tcp, false, ms, e.message.clone(), Some(e))],
        };
        let mut out = vec![step(DiagStep::Tcp, true, ms, "connected".into(), None)];
        let started = Instant::now();
        let r = conn.version().await;
        let ms = started.elapsed().as_secs_f64() * 1000.0;
        out.push(match r {
            Ok(v) => step(DiagStep::Ping, true, ms, format!("Memcached {v}"), None),
            Err(e) => step(DiagStep::Ping, false, ms, e.message.clone(), Some(e)),
        });
        out
    }

    async fn connect(&self, profile: ConnectionProfile, _secrets: Secrets) -> EngineResult<Arc<dyn StoreSession>> {
        check_profile(&profile)?;
        let addr = address(&profile)?;
        let timeout = Duration::from_millis(profile.timeouts.connect_ms.max(1000) as u64);
        let mut conn = Conn::open(&addr, timeout).await?;
        let version = conn.version().await?;
        Ok(Arc::new(MemcachedSession {
            id: uuid::Uuid::new_v4().to_string(),
            server: ServerSummary {
                server_name: Some("memcached".into()),
                version: Some(version),
                databases: Some(1),
                ..Default::default()
            },
            command_timeout: Duration::from_millis(profile.timeouts.command_ms.max(1000) as u64),
            connect_timeout: timeout,
            profile,
            addr,
            conn: Mutex::new(Some(conn)),
            activity: self.activity.clone(),
            ops: self.ops.clone(),
            closed: AtomicBool::new(false),
            cancel_all: CancellationToken::new(),
        }))
    }

    fn cancel(&self, request_id: &str) -> bool {
        self.ops.cancel(request_id)
    }
}

pub struct MemcachedSession {
    id: String,
    profile: ConnectionProfile,
    server: ServerSummary,
    addr: String,
    connect_timeout: Duration,
    command_timeout: Duration,
    /// One connection, used by one request at a time; dropped after an error
    /// and opened again by the next request.
    conn: Mutex<Option<Conn>>,
    activity: Arc<ActivityLog>,
    ops: Arc<OpRegistry>,
    closed: AtomicBool,
    cancel_all: CancellationToken,
}

impl MemcachedSession {
    fn capabilities() -> Capabilities {
        Capabilities {
            data_types: vec!["string".into()],
            key_ttl: true,
            field_ttl: false,
            databases: false,
            // Matched here, after listing every key.
            scan_pattern: true,
            // The crawler lists what is in memory at that moment.
            scan_complete: false,
            raw_commands: false,
            console: false,
            scripting: false,
            pubsub: false,
            topology: false,
            command_catalog: false,
            bulk: false,
            snapshots: false,
            memory_usage: false,
            monitoring: false,
        }
    }

    /// Runs `f` on the session's connection with the command timeout,
    /// cancellation by request id and an activity log entry.
    async fn run<T, F>(&self, request_id: &str, what: String, write: bool, f: F) -> EngineResult<T>
    where
        F: for<'c> FnOnce(
                &'c mut Conn,
            )
                -> std::pin::Pin<Box<dyn std::future::Future<Output = EngineResult<T>> + Send + 'c>>
            + Send,
        T: Send,
    {
        if self.closed.load(Ordering::SeqCst) {
            return Err(EngineError::new(ErrorKind::NotConnected, "the connection is closed"));
        }
        if write && self.profile.read_only {
            return Err(EngineError::new(
                ErrorKind::ReadOnlyMode,
                "read-only connection: changes are not sent",
            ));
        }
        let token = self.cancel_all.child_token();
        let _op = self.ops.register(request_id, &self.id, token.clone())?;
        let started = Instant::now();
        let mut guard = self.conn.lock().await;
        let r = async {
            if guard.is_none() {
                *guard = Some(Conn::open(&self.addr, self.connect_timeout).await?);
            }
            let conn = guard.as_mut().expect("opened above");
            tokio::select! {
                r = tokio::time::timeout(self.command_timeout, f(conn)) => r.unwrap_or_else(|_| Err(EngineError::new(
                    if write { ErrorKind::OutcomeUnknown } else { ErrorKind::Timeout },
                    "the server did not answer in time",
                ))),
                _ = token.cancelled() => Err(EngineError::new(
                    if write { ErrorKind::OutcomeUnknown } else { ErrorKind::Cancelled },
                    "cancelled",
                )),
            }
        }
        .await;
        // A connection left mid-reply can't be reused.
        if r.is_err() {
            *guard = None;
        }
        drop(guard);
        let ms = started.elapsed().as_secs_f64() * 1000.0;
        let err = r.as_ref().err().map(|e| (e.kind, e.message.clone()));
        self.activity
            .record_text(&self.id, 0, what, 1, ms, err.as_ref().map(|(k, m)| (*k, m.as_str())));
        r
    }
}

impl StoreSession for MemcachedSession {
    fn id(&self) -> &str {
        &self.id
    }

    fn info(&self) -> Option<SessionInfo> {
        (!self.closed.load(Ordering::SeqCst)).then(|| SessionInfo {
            connection_id: self.id.clone(),
            profile_id: self.profile.id.clone(),
            state: ConnState::Connected,
            read_only: self.profile.read_only,
            server: self.server.clone(),
            capabilities: Self::capabilities(),
        })
    }

    fn close(&self) -> bool {
        let was_open = !self.closed.swap(true, Ordering::SeqCst);
        self.cancel_all.cancel();
        was_open
    }

    fn keyspace(&self) -> &dyn KeyspacePort {
        self
    }
    fn key_commands(&self) -> &dyn KeyCommandPort {
        self
    }
    fn raw(&self) -> Option<&dyn RawCommandPort> {
        None
    }
    fn console(&self) -> Option<&dyn ConsolePort> {
        None
    }
    fn pubsub(&self) -> Option<&dyn PubSubPort> {
        None
    }
    fn topology(&self) -> Option<&dyn TopologyPort> {
        None
    }
    fn catalog(&self) -> Option<&dyn CatalogPort> {
        None
    }
    fn bulk(&self) -> Option<&dyn BulkPort> {
        None
    }
    fn snapshots(&self) -> Option<&dyn SnapshotPort> {
        None
    }

    fn monitor(&self) -> Option<&dyn MonitorPort> {
        None
    }
}

fn check_db(db: Option<u32>) -> EngineResult<()> {
    if db.is_some_and(|d| d != 0) {
        return Err(invalid("Memcached has no numbered databases (db 0 only)"));
    }
    Ok(())
}

#[async_trait]
impl KeyspacePort for MemcachedSession {
    /// The cursor is an offset into the crawler's listing, which is taken
    /// again for every page (keys can come and go in between).
    async fn scan(&self, req: ScanRequest) -> EngineResult<ScanPage> {
        check_db(req.db)?;
        let started = Instant::now();
        let pattern = match req.pattern {
            Some(p) => Some(bytes(&p)?).filter(|p| !p.is_empty()),
            None => None,
        };
        if req
            .type_filter
            .as_deref()
            .is_some_and(|t| !t.is_empty() && t != "string")
        {
            return Ok(ScanPage {
                cursor: "0".into(),
                complete: true,
                keys: vec![],
                duration_ms: 0.0,
                topology_changed: false,
            });
        }
        let offset: usize = req.cursor.parse().unwrap_or(0);
        let count = (req.count as usize).clamp(1, MAX_PAGE);
        let (addr, timeout) = (self.addr.clone(), self.connect_timeout);
        let mut all = self
            .run(&req.request_id, "lru_crawler metadump all".into(), false, move |_| {
                Box::pin(async move {
                    // The crawler needs a connection of its own.
                    let mut c = Conn::open(&addr, timeout).await?;
                    c.metadump().await
                })
            })
            .await?;
        if let Some(p) = &pattern {
            all.retain(|(k, _)| glob_match(p, k));
        }
        all.sort();
        let now = now_s();
        let end = (offset + count).min(all.len());
        let keys = all
            .get(offset..end)
            .unwrap_or_default()
            .iter()
            .map(|(k, exp)| KeyEntry {
                key: Blob::from_bytes(k, MAX_KEY_BYTES),
                key_type: Some("string".into()),
                ttl_ms: if *exp < 0 {
                    -1.0
                } else {
                    ((exp - now).max(0) * 1000) as f64
                },
                node: None,
            })
            .collect();
        let complete = end >= all.len();
        Ok(ScanPage {
            cursor: if complete { "0".into() } else { end.to_string() },
            complete,
            keys,
            duration_ms: started.elapsed().as_secs_f64() * 1000.0,
            topology_changed: false,
        })
    }

    async fn load(&self, req: LoadRequest) -> EngineResult<KeyDetails> {
        check_db(req.db)?;
        let key = bytes(&req.key)?;
        check_key(&key)?;
        let started = Instant::now();
        let k = key.clone();
        let what = format!("mg {}", String::from_utf8_lossy(&key));
        let item = self
            .run(&req.request_id, what, false, move |c| {
                Box::pin(async move { c.get(&k, true).await })
            })
            .await?;
        let max = (req.max_bytes.max(16)) as usize;
        let duration_ms = started.elapsed().as_secs_f64() * 1000.0;
        let key_blob = Blob::from_bytes(&key, MAX_KEY_BYTES);
        Ok(match item {
            None => KeyDetails {
                key: key_blob,
                key_type: "none".into(),
                ttl_ms: -2.0,
                len: None,
                encoding: None,
                memory_bytes: None,
                value: KeyValue::Missing,
                duration_ms,
            },
            Some(it) => {
                let v = it.value.unwrap_or_default();
                KeyDetails {
                    key: key_blob,
                    key_type: "string".into(),
                    ttl_ms: if it.ttl_s < 0 { -1.0 } else { (it.ttl_s * 1000) as f64 },
                    len: Some(it.size as f64),
                    encoding: None,
                    memory_bytes: None,
                    value: KeyValue::String {
                        value: Blob::from_bytes(&v, max),
                    },
                    duration_ms,
                }
            }
        })
    }
}

#[async_trait]
impl KeyCommandPort for MemcachedSession {
    async fn apply(&self, request_id: &str, db: Option<u32>, command: KeyCommand) -> EngineResult<KeyCommandResult> {
        command.validate()?;
        check_db(db)?;
        let started = Instant::now();
        let key = bytes(command.key())?;
        check_key(&key)?;
        let name = String::from_utf8_lossy(&key).into_owned();
        let outcome = match command {
            KeyCommand::Create { first, ttl_s, .. } => {
                let Element::String { value } = first else {
                    return Err(unsupported("Memcached only holds string values"));
                };
                let value = bytes(&value)?;
                let ttl = ttl_s.unwrap_or(0.0) as i64;
                let r = self
                    .run(request_id, format!("ms {name} (add)"), true, move |c| {
                        Box::pin(async move { c.set(&key, &value, ttl, 0, 'E', None).await })
                    })
                    .await?;
                if r == "stored" {
                    CommandOutcome::Applied
                } else {
                    CommandOutcome::KeyExists
                }
            }
            KeyCommand::Delete { .. } => {
                let gone = self
                    .run(request_id, format!("md {name}"), true, move |c| {
                        Box::pin(async move { c.delete(&key, None).await })
                    })
                    .await?;
                if gone {
                    CommandOutcome::Applied
                } else {
                    CommandOutcome::Changed
                }
            }
            KeyCommand::Expire { ttl_s, .. } => {
                let ttl = ttl_s as i64;
                let found = self
                    .run(request_id, format!("touch {name} {ttl}"), true, move |c| {
                        Box::pin(async move { c.touch(&key, ttl).await })
                    })
                    .await?;
                if found {
                    CommandOutcome::Applied
                } else {
                    CommandOutcome::Changed
                }
            }
            KeyCommand::Persist { .. } => {
                self.run(request_id, format!("touch {name} 0"), true, move |c| {
                    Box::pin(async move { c.touch(&key, 0).await })
                })
                .await?;
                CommandOutcome::Applied
            }
            KeyCommand::ReplaceString { expected, value, .. } => {
                let (expected, value) = (bytes(&expected)?, bytes(&value)?);
                self.run(request_id, format!("mg+ms {name} (compare-and-set)"), true, move |c| {
                    Box::pin(async move {
                        let Some(it) = c.get(&key, true).await? else {
                            return Ok(CommandOutcome::Changed);
                        };
                        if it.value.as_deref() != Some(expected.as_slice()) {
                            return Ok(CommandOutcome::Changed);
                        }
                        // Keeps the remaining TTL and the client flags.
                        let ttl = if it.ttl_s < 0 { 0 } else { it.ttl_s.max(1) };
                        Ok(match c.set(&key, &value, ttl, it.flags, 'S', Some(it.cas)).await? {
                            "stored" => CommandOutcome::Applied,
                            _ => CommandOutcome::Changed,
                        })
                    })
                })
                .await?
            }
            KeyCommand::Rename { to, overwrite, .. } => {
                let to = bytes(&to)?;
                check_key(&to)?;
                let what = format!("rename {name} → {}", String::from_utf8_lossy(&to));
                self.run(request_id, what, true, move |c| {
                    Box::pin(async move {
                        let Some(it) = c.get(&key, true).await? else {
                            return Ok(CommandOutcome::Changed);
                        };
                        let ttl = if it.ttl_s < 0 { 0 } else { it.ttl_s.max(1) };
                        let mode = if overwrite { 'S' } else { 'E' };
                        let value = it.value.unwrap_or_default();
                        if c.set(&to, &value, ttl, it.flags, mode, None).await? != "stored" {
                            return Ok(CommandOutcome::NameTaken);
                        }
                        // Only the item that was copied: a newer one stays.
                        c.delete(&key, Some(it.cas)).await?;
                        Ok(CommandOutcome::Applied)
                    })
                })
                .await?
            }
            KeyCommand::AddElement { .. } | KeyCommand::ReplaceElement { .. } | KeyCommand::RemoveElement { .. } => {
                return Err(unsupported("Memcached values have no elements"))
            }
        };
        Ok(KeyCommandResult {
            outcome,
            duration_ms: started.elapsed().as_secs_f64() * 1000.0,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glob_follows_redis_rules() {
        for (p, s, want) in [
            ("user:*", "user:1", true),
            ("user:*", "users", false),
            ("h?llo", "hello", true),
            ("h[ae]llo", "hallo", true),
            ("h[^e]llo", "hello", false),
            ("h[a-c]llo", "hbllo", true),
            ("a\\*b", "a*b", true),
            ("a\\*b", "axb", false),
            ("*", "", true),
            ("*:*:x", "a:b:c:x", true),
        ] {
            assert_eq!(glob_match(p.as_bytes(), s.as_bytes()), want, "{p} ~ {s}");
        }
    }

    #[test]
    fn keys_from_the_crawler_are_url_decoded() {
        assert_eq!(url_decode("kh%3Aa%20b"), b"kh:a b");
        assert_eq!(url_decode("plain"), b"plain");
        assert_eq!(url_decode("bad%zz"), b"bad%zz");
    }

    #[test]
    fn keys_must_be_printable_and_short() {
        assert!(check_key(b"user:1").is_ok());
        assert!(check_key(b"has space").is_err());
        assert!(check_key(&[b'k'; 251]).is_err());
        assert!(check_key(b"").is_err());
    }
}
