//! Pub/Sub sessions on a dedicated RESP3 connection.
//!
//! - Messages land in a bounded ring buffer (count + bytes); overflow drops the
//!   oldest messages and is counted, never blocks Redis or the UI.
//! - On disconnect the session reconnects with backoff + jitter, restores its
//!   subscriptions and records a gap: Pub/Sub has no replay, messages published
//!   during the outage are lost and the UI must say so.
//! - Uses the normal client builder, so TLS server-name mapping and tunnels apply.

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use redis::aio::MultiplexedConnection;
use redis::{PushInfo, PushKind, Value};
use serde::Serialize;
use tokio_util::sync::CancellationToken;
use ts_rs::TS;

use crate::activity::RecordCommands;
use crate::conn::build_client;
use crate::error::{EngineError, EngineResult, ErrorKind};
use crate::manager::Engine;
use crate::profile::{ConnectionProfile, Resp, Secrets};
use crate::value::Blob;

pub const MAX_MESSAGES: usize = 10_000;
pub const MAX_BUFFER_BYTES: usize = 64 * 1024 * 1024;
const MAX_PAYLOAD_SHOWN: usize = 64 * 1024;

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct PubSubMessage {
    pub seq: f64,
    pub at_ms: f64,
    /// message, pmessage, smessage, subscribe, unsubscribe, psubscribe,
    /// punsubscribe, disconnected, reconnected.
    pub kind: String,
    pub channel: Option<Blob>,
    pub pattern: Option<Blob>,
    pub payload: Option<Blob>,
    /// Full payload size in bytes.
    pub size: f64,
    /// Human-readable note for connection events.
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct PubSubPoll {
    pub messages: Vec<PubSubMessage>,
    /// Messages dropped because the buffer was full (total since open).
    pub dropped: f64,
    pub connected: bool,
    pub channels: Vec<Blob>,
    pub patterns: Vec<Blob>,
}

#[derive(Default)]
struct Buffer {
    msgs: VecDeque<PubSubMessage>,
    bytes: usize,
    seq: u64,
    dropped: u64,
}

impl Buffer {
    fn push(&mut self, mut m: PubSubMessage) {
        self.seq += 1;
        m.seq = self.seq as f64;
        self.bytes += m.size as usize;
        self.msgs.push_back(m);
        while self.msgs.len() > MAX_MESSAGES || self.bytes > MAX_BUFFER_BYTES {
            if let Some(old) = self.msgs.pop_front() {
                self.bytes = self.bytes.saturating_sub(old.size as usize);
                if matches!(old.kind.as_str(), "message" | "pmessage" | "smessage") {
                    self.dropped += 1;
                }
            } else {
                break;
            }
        }
    }
}

fn now_ms() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as f64)
        .unwrap_or(0.0)
}

fn bytes(v: &Value) -> Option<Vec<u8>> {
    match v {
        Value::BulkString(b) => Some(b.clone()),
        Value::SimpleString(s) => Some(s.as_bytes().to_vec()),
        _ => None,
    }
}

fn event(kind: &str, note: &str) -> PubSubMessage {
    PubSubMessage {
        seq: 0.0,
        at_ms: now_ms(),
        kind: kind.into(),
        channel: None,
        pattern: None,
        payload: None,
        size: 0.0,
        note: Some(note.into()),
    }
}

fn from_push(info: &PushInfo) -> Option<PubSubMessage> {
    let blob = |v: &Value| bytes(v).map(|b| Blob::from_bytes(&b, MAX_PAYLOAD_SHOWN));
    let size = |v: &Value| bytes(v).map_or(0.0, |b| b.len() as f64);
    let d = &info.data;
    let mut m = PubSubMessage {
        seq: 0.0,
        at_ms: now_ms(),
        kind: String::new(),
        channel: None,
        pattern: None,
        payload: None,
        size: 0.0,
        note: None,
    };
    match &info.kind {
        PushKind::Message | PushKind::SMessage => {
            m.kind = if info.kind == PushKind::Message {
                "message"
            } else {
                "smessage"
            }
            .into();
            m.channel = d.first().and_then(blob);
            m.payload = d.get(1).and_then(blob);
            m.size = d.get(1).map_or(0.0, size);
        }
        PushKind::PMessage => {
            m.kind = "pmessage".into();
            m.pattern = d.first().and_then(blob);
            m.channel = d.get(1).and_then(blob);
            m.payload = d.get(2).and_then(blob);
            m.size = d.get(2).map_or(0.0, size);
        }
        PushKind::Subscribe
        | PushKind::PSubscribe
        | PushKind::SSubscribe
        | PushKind::Unsubscribe
        | PushKind::PUnsubscribe
        | PushKind::SUnsubscribe => {
            m.kind = format!("{:?}", info.kind).to_ascii_lowercase();
            m.channel = d.first().and_then(blob);
        }
        PushKind::Disconnection => return Some(event("disconnected", "connection lost — reconnecting")),
        _ => return None,
    }
    Some(m)
}

pub(crate) struct PubSubSession {
    connection_id: String,
    profile: ConnectionProfile,
    /// Direct (non-Sentinel) endpoint: standalone server or one cluster node.
    direct: ConnectionProfile,
    secrets: Secrets,
    tunnel: Option<std::net::SocketAddr>,
    db: u32,
    conn: tokio::sync::Mutex<Option<MultiplexedConnection>>,
    buf: Arc<Mutex<Buffer>>,
    connected: Arc<AtomicBool>,
    channels: Mutex<BTreeSet<Vec<u8>>>,
    patterns: Mutex<BTreeSet<Vec<u8>>>,
    closed: CancellationToken,
}

#[derive(Default)]
pub(crate) struct PubSubs {
    map: RwLock<HashMap<String, Arc<PubSubSession>>>,
}

impl PubSubSession {
    async fn connect(&self) -> EngineResult<MultiplexedConnection> {
        // Sentinel: always connect to the master as of now (follows failovers).
        let mut profile = if self.profile.topology == crate::profile::Topology::Sentinel {
            let (h, p) = crate::topology::resolve_master(&self.profile, &self.secrets).await?;
            crate::topology::with_endpoint(&self.profile, &h, p)
        } else {
            self.direct.clone()
        };
        profile.resp = Resp::Resp3; // push messages need RESP3 (Redis 6+)
        let built = build_client(&profile, &self.secrets, self.db, self.tunnel)?;
        let buf = self.buf.clone();
        let connected = self.connected.clone();
        let config = built.config.set_push_sender(move |info: PushInfo| -> Result<(), ()> {
            if let Some(m) = from_push(&info) {
                if m.kind == "disconnected" {
                    connected.store(false, Ordering::SeqCst);
                }
                buf.lock().unwrap().push(m);
            }
            Ok(())
        });
        let con = built
            .client
            .get_multiplexed_async_connection_with_config(&config)
            .await
            .map_err(|e| crate::error::from_redis(&e, false))?;
        self.connected.store(true, Ordering::SeqCst);
        Ok(con)
    }

    async fn resubscribe(&self, con: &mut MultiplexedConnection) -> EngineResult<()> {
        let chans: Vec<Vec<u8>> = self.channels.lock().unwrap().iter().cloned().collect();
        let pats: Vec<Vec<u8>> = self.patterns.lock().unwrap().iter().cloned().collect();
        if !chans.is_empty() {
            con.subscribe(&chans)
                .await
                .map_err(|e| crate::error::from_redis(&e, false))?;
        }
        if !pats.is_empty() {
            con.psubscribe(&pats)
                .await
                .map_err(|e| crate::error::from_redis(&e, false))?;
        }
        Ok(())
    }
}

impl Engine {
    pub async fn pubsub_open(&self, connection_id: &str, db: Option<u32>) -> EngineResult<String> {
        let (profile, secrets, conn_closed, tunnel) = self.connection_parts(connection_id)?;
        let direct = if profile.topology == crate::profile::Topology::Sentinel {
            profile.clone()
        } else {
            self.direct_profile(connection_id, None).await?
        };
        let db = db.unwrap_or(profile.db);
        let session = Arc::new(PubSubSession {
            connection_id: connection_id.to_string(),
            profile,
            direct,
            secrets,
            tunnel,
            db,
            conn: tokio::sync::Mutex::new(None),
            buf: Arc::new(Mutex::new(Buffer::default())),
            connected: Arc::new(AtomicBool::new(false)),
            channels: Mutex::new(BTreeSet::new()),
            patterns: Mutex::new(BTreeSet::new()),
            closed: conn_closed.child_token(),
        });
        let con = session.connect().await?;
        *session.conn.lock().await = Some(con);
        let id = uuid::Uuid::new_v4().to_string();
        self.pubsubs.map.write().unwrap().insert(id.clone(), session.clone());

        // Reconnect supervisor.
        tokio::spawn(async move {
            let mut backoff = Duration::from_millis(500);
            loop {
                tokio::select! {
                    _ = session.closed.cancelled() => return,
                    _ = tokio::time::sleep(Duration::from_millis(250)) => {}
                }
                if session.connected.load(Ordering::SeqCst) {
                    backoff = Duration::from_millis(500);
                    continue;
                }
                let jitter = Duration::from_millis(rand_jitter(backoff.as_millis() as u64 / 4));
                tokio::select! {
                    _ = session.closed.cancelled() => return,
                    _ = tokio::time::sleep(backoff + jitter) => {}
                }
                match session.connect().await {
                    Ok(mut con) => {
                        let resub = session.resubscribe(&mut con).await;
                        *session.conn.lock().await = Some(con);
                        session.buf.lock().unwrap().push(event(
                            "reconnected",
                            match resub {
                                Ok(()) => "reconnected and resubscribed — messages published while disconnected were NOT received (Pub/Sub has no replay)",
                                Err(_) => "reconnected, but restoring subscriptions failed — resubscribe manually",
                            },
                        ));
                    }
                    Err(_) => backoff = (backoff * 2).min(Duration::from_secs(30)),
                }
            }
        });
        Ok(id)
    }

    fn pubsub(&self, id: &str) -> EngineResult<Arc<PubSubSession>> {
        self.pubsubs
            .map
            .read()
            .unwrap()
            .get(id)
            .cloned()
            .ok_or_else(|| EngineError::new(ErrorKind::NotConnected, "Pub/Sub session is closed"))
    }

    pub async fn pubsub_subscribe(
        &self,
        id: &str,
        channels: Vec<Vec<u8>>,
        patterns: Vec<Vec<u8>>,
        subscribe: bool,
    ) -> EngineResult<()> {
        let s = self.pubsub(id)?;
        if s.profile.read_only {
            // Subscribing is read-only on the data; allowed.
        }
        let mut guard = s.conn.lock().await;
        let con = guard
            .as_mut()
            .ok_or_else(|| EngineError::new(ErrorKind::Network, "Pub/Sub connection is reconnecting; try again"))?;
        let r = async {
            if subscribe {
                if !channels.is_empty() {
                    con.subscribe(&channels).await?;
                }
                if !patterns.is_empty() {
                    con.psubscribe(&patterns).await?;
                }
            } else {
                if !channels.is_empty() {
                    con.unsubscribe(&channels).await?;
                }
                if !patterns.is_empty() {
                    con.punsubscribe(&patterns).await?;
                }
            }
            Ok::<_, redis::RedisError>(())
        }
        .await;
        let mut logged: Vec<Vec<Vec<u8>>> = vec![];
        if !channels.is_empty() {
            let mut c = vec![if subscribe {
                b"SUBSCRIBE".to_vec()
            } else {
                b"UNSUBSCRIBE".to_vec()
            }];
            c.extend(channels.iter().cloned());
            logged.push(c);
        }
        if !patterns.is_empty() {
            let mut c = vec![if subscribe {
                b"PSUBSCRIBE".to_vec()
            } else {
                b"PUNSUBSCRIBE".to_vec()
            }];
            c.extend(patterns.iter().cloned());
            logged.push(c);
        }
        let err = r.as_ref().err().map(|e| crate::error::from_redis(e, false));
        self.activity.record(
            &s.connection_id,
            s.db,
            &logged,
            0.0,
            err.as_ref().map(|e| (e.kind, e.message.as_str())),
        );
        if let Some(e) = err {
            return Err(e);
        }
        let (mut ch, mut pa) = (s.channels.lock().unwrap(), s.patterns.lock().unwrap());
        for c in channels {
            if subscribe {
                ch.insert(c);
            } else {
                ch.remove(&c);
            }
        }
        for p in patterns {
            if subscribe {
                pa.insert(p);
            } else {
                pa.remove(&p);
            }
        }
        Ok(())
    }

    pub fn pubsub_poll(&self, id: &str, after_seq: f64, max: usize) -> EngineResult<PubSubPoll> {
        let s = self.pubsub(id)?;
        let channels: Vec<Blob> = s
            .channels
            .lock()
            .unwrap()
            .iter()
            .map(|c| Blob::from_bytes(c, 4096))
            .collect();
        let patterns: Vec<Blob> = s
            .patterns
            .lock()
            .unwrap()
            .iter()
            .map(|c| Blob::from_bytes(c, 4096))
            .collect();
        let connected = s.connected.load(Ordering::SeqCst);
        let b = s.buf.lock().unwrap();
        let messages = b.msgs.iter().filter(|m| m.seq > after_seq).take(max).cloned().collect();
        let dropped = b.dropped as f64;
        drop(b);
        Ok(PubSubPoll {
            messages,
            dropped,
            connected,
            channels,
            patterns,
        })
    }

    pub fn pubsub_close(&self, id: &str) -> bool {
        match self.pubsubs.map.write().unwrap().remove(id) {
            Some(s) => {
                s.closed.cancel();
                true
            }
            None => false,
        }
    }

    pub(crate) fn pubsubs_close_for(&self, connection_id: &str) {
        self.pubsubs.map.write().unwrap().retain(|_, s| {
            let keep = s.connection_id != connection_id;
            if !keep {
                s.closed.cancel();
            }
            keep
        });
    }
}

/// Small jitter without pulling in a RNG crate.
fn rand_jitter(max_ms: u64) -> u64 {
    if max_ms == 0 {
        return 0;
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as u64)
        .unwrap_or(0);
    nanos % max_ms
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(size: usize) -> PubSubMessage {
        PubSubMessage {
            seq: 0.0,
            at_ms: 0.0,
            kind: "message".into(),
            channel: None,
            pattern: None,
            payload: None,
            size: size as f64,
            note: None,
        }
    }

    #[test]
    fn buffer_is_bounded_by_count_and_counts_drops() {
        let mut b = Buffer::default();
        for _ in 0..(MAX_MESSAGES + 25) {
            b.push(msg(1));
        }
        assert_eq!(b.msgs.len(), MAX_MESSAGES);
        assert_eq!(b.dropped, 25);
        assert_eq!(b.msgs.back().unwrap().seq as usize, MAX_MESSAGES + 25);
    }

    #[test]
    fn buffer_is_bounded_by_bytes() {
        let mut b = Buffer::default();
        for _ in 0..5 {
            b.push(msg(MAX_BUFFER_BYTES / 2));
        }
        assert!(b.bytes <= MAX_BUFFER_BYTES);
        assert_eq!(b.msgs.len(), 2);
    }

    #[test]
    fn push_messages_are_parsed() {
        let p = PushInfo {
            kind: PushKind::PMessage,
            data: vec![
                Value::BulkString(b"news.*".to_vec()),
                Value::BulkString(b"news.eu".to_vec()),
                Value::BulkString(vec![0, 1, 2]),
            ],
        };
        let m = from_push(&p).unwrap();
        assert_eq!(m.kind, "pmessage");
        assert_eq!(m.size, 3.0);
        assert!(m.pattern.is_some() && m.channel.is_some());
    }
}
