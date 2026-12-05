//! Isolated console sessions: one dedicated connection per console, so
//! stateful commands (MULTI/EXEC, WATCH, SELECT, CLIENT TRACKING) and blocking
//! commands never touch the shared connections used by the rest of the app.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use redis::aio::MultiplexedConnection;
use serde::Serialize;
use tokio_util::sync::CancellationToken;
use ts_rs::TS;

use crate::catalog::{self, Risk, SessionKind};
use crate::conn::build_client;
use crate::error::{EngineError, EngineResult, ErrorKind};
use crate::manager::{Engine, ExecResponse};
use crate::value::{approx_size, convert};

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct ConsoleInfo {
    pub console_id: String,
    /// Cluster: the node this console is pinned to (`None` = route by key).
    pub node: Option<String>,
    /// Database this console session currently uses (changes with SELECT).
    pub db: u32,
    /// Inside MULTI: commands are queued until EXEC/DISCARD.
    pub in_multi: bool,
    /// The session was re-created; MULTI/WATCH/SELECT state was lost.
    pub reset: bool,
}

pub(crate) struct ConsoleSession {
    connection_id: String,
    node: Option<String>,
    /// With the master it is connected to (Sentinel).
    conn: tokio::sync::Mutex<Option<(MultiplexedConnection, Option<(String, u16)>)>>,
    db: AtomicU32,
    in_multi: AtomicBool,
}

#[derive(Default)]
pub(crate) struct Consoles {
    map: RwLock<HashMap<String, Arc<ConsoleSession>>>,
}

/// Commands that cannot run on a console session, with the reason.
fn refused(name: &str) -> Option<&'static str> {
    match name {
        "SUBSCRIBE" | "PSUBSCRIBE" | "SSUBSCRIBE" | "UNSUBSCRIBE" | "PUNSUBSCRIBE" | "SUNSUBSCRIBE" => {
            Some("use the Pub/Sub tab for subscriptions")
        }
        "MONITOR" => Some("MONITOR streams every command on the server; it needs its own panel"),
        "HELLO" => Some("switching protocol mid-session is not supported; set RESP2/RESP3 in the connection settings"),
        "QUIT" => Some("close the console tab instead"),
        _ => None,
    }
}

impl Engine {
    /// `node`: Cluster only — pin the console to one node (its own connection,
    /// so MULTI/WATCH and blocking commands work). `None` routes by key.
    pub async fn console_open(
        &self,
        connection_id: &str,
        db: Option<u32>,
        node: Option<String>,
    ) -> EngineResult<ConsoleInfo> {
        let (profile, _, _, _) = self.connection_parts(connection_id)?;
        let is_cluster = profile.topology == crate::profile::Topology::Cluster;
        if node.is_some() && !is_cluster {
            return Err(EngineError::new(
                ErrorKind::InvalidInput,
                "node targets apply to Redis Cluster connections only",
            ));
        }
        let db = if is_cluster { 0 } else { db.unwrap_or(profile.db) };
        let session = Arc::new(ConsoleSession {
            connection_id: connection_id.to_string(),
            node: node.clone(),
            conn: tokio::sync::Mutex::new(None),
            db: AtomicU32::new(db),
            in_multi: AtomicBool::new(false),
        });
        let id = uuid::Uuid::new_v4().to_string();
        self.consoles.map.write().unwrap().insert(id.clone(), session);
        Ok(ConsoleInfo {
            console_id: id,
            node,
            db,
            in_multi: false,
            reset: false,
        })
    }

    pub fn console_close(&self, console_id: &str) -> bool {
        self.consoles.map.write().unwrap().remove(console_id).is_some()
    }

    /// Closes every console of a connection (called on disconnect).
    pub(crate) fn consoles_close_for(&self, connection_id: &str) {
        self.consoles
            .map
            .write()
            .unwrap()
            .retain(|_, s| s.connection_id != connection_id);
    }

    fn console(&self, id: &str) -> EngineResult<Arc<ConsoleSession>> {
        self.consoles
            .map
            .read()
            .unwrap()
            .get(id)
            .cloned()
            .ok_or_else(|| EngineError::new(ErrorKind::NotConnected, "console session is closed"))
    }

    pub fn console_info(&self, console_id: &str) -> EngineResult<ConsoleInfo> {
        let c = self.console(console_id)?;
        Ok(ConsoleInfo {
            console_id: console_id.into(),
            node: c.node.clone(),
            db: c.db.load(Ordering::SeqCst),
            in_multi: c.in_multi.load(Ordering::SeqCst),
            reset: false,
        })
    }

    /// Runs one command on the console's own connection. Returns whether the
    /// session had to be re-created (state lost) alongside the result.
    pub async fn console_exec(
        &self,
        console_id: &str,
        request_id: &str,
        args: Vec<Vec<u8>>,
        timeout_ms: Option<u32>,
    ) -> (EngineResult<ExecResponse>, bool) {
        let started = Instant::now();
        let console = match self.console(console_id) {
            Ok(c) => c,
            Err(e) => return (Err(e), false),
        };
        let db_before = console.db.load(Ordering::SeqCst);
        let logged = [args.clone()];
        let (r, reset) = self.console_exec_inner(&console, request_id, args, timeout_ms).await;
        self.note_error(&console.connection_id, r.as_ref().err());
        self.activity.record(
            &console.connection_id,
            db_before,
            &logged,
            started.elapsed().as_secs_f64() * 1000.0,
            r.as_ref().err().map(|e| (e.kind, e.message.as_str())),
        );
        (r, reset)
    }

    async fn console_exec_inner(
        &self,
        console: &ConsoleSession,
        request_id: &str,
        args: Vec<Vec<u8>>,
        timeout_ms: Option<u32>,
    ) -> (EngineResult<ExecResponse>, bool) {
        if console.node.is_none() && self.cluster_conn(&console.connection_id).ok().flatten().is_some() {
            // Cluster console without a pinned node: route by key on the shared cluster connection.
            let r = self
                .exec_bytes(
                    request_id,
                    &console.connection_id,
                    Some(0),
                    args,
                    timeout_ms,
                    None,
                    &crate::topology::NodeTarget::Auto,
                )
                .await;
            return (r, false);
        }
        let (profile, secrets, closed, tunnel) = match self.connection_parts(&console.connection_id) {
            Ok(p) => p,
            Err(e) => return (Err(e), false),
        };
        if args.is_empty() || args[0].is_empty() {
            return (Err(EngineError::new(ErrorKind::InvalidInput, "empty command")), false);
        }
        let name = String::from_utf8_lossy(&args[0]).to_ascii_uppercase();
        if let Some(why) = refused(&name) {
            return (
                Err(EngineError::new(ErrorKind::SessionRequired, format!("{name}: {why}"))),
                false,
            );
        }
        let in_multi = console.in_multi.load(Ordering::SeqCst);
        let class = self
            .session(&console.connection_id)
            .map(|s| s.classify(&args))
            .unwrap_or_else(|_| catalog::classify(&args));
        if profile.read_only && class.risk != Risk::Read {
            return (
                Err(EngineError::new(
                    ErrorKind::ReadOnlyMode,
                    format!("{name} is not a verified read-only command; blocked by this connection's read-only mode"),
                )),
                false,
            );
        }
        let mutating = class.risk != Risk::Read;
        let blocking = class.session == SessionKind::Blocking && !in_multi;

        // Hold this console's lock for the whole command: one command at a time.
        let mut guard = console.conn.lock().await;
        let mut reset = false;
        // Sentinel: a write (or the EXEC of queued ones) only goes to the
        // confirmed master; on another one the session can't continue.
        let mut confirmed = None;
        if mutating || name == "EXEC" {
            let check = async { self.session(&console.connection_id)?.confirm_master().await };
            confirmed = match check.await {
                Ok(m) => m,
                Err(e) => return (Err(e), false),
            };
            if confirmed.is_some() && guard.as_ref().is_some_and(|(_, m)| *m != confirmed) {
                *guard = None;
                console.in_multi.store(false, Ordering::SeqCst);
                return (
                    Err(crate::manager::sentinel_refusal(
                        "SENTINEL_MOVED",
                        "Sentinel moved to another master. The command was not sent and the console session was reset (MULTI/WATCH state is gone); run it again.".into(),
                    )),
                    true,
                );
            }
        }
        if guard.is_none() {
            let db = console.db.load(Ordering::SeqCst);
            let direct = match self
                .direct_profile(&console.connection_id, console.node.as_deref())
                .await
            {
                Ok(p) => p,
                Err(e) => return (Err(e), false),
            };
            let built = match build_client(&direct, &secrets, db, tunnel) {
                Ok(b) => b,
                Err(e) => return (Err(e), false),
            };
            match built
                .client
                .get_multiplexed_async_connection_with_config(&built.config)
                .await
            {
                Ok(c) => {
                    let master = match (&direct.endpoint, profile.topology) {
                        (crate::profile::Endpoint::Tcp { host, port }, crate::profile::Topology::Sentinel) => {
                            Some((host.clone(), *port))
                        }
                        _ => None,
                    };
                    if confirmed.is_some() && master != confirmed {
                        return (Err(crate::manager::master_moved()), false);
                    }
                    *guard = Some((c, master));
                }
                Err(e) => return (Err(EngineError::from_redis(&e, false)), false),
            }
            // A fresh connection loses MULTI/WATCH state from a previous one.
            if console.in_multi.swap(false, Ordering::SeqCst) {
                reset = true;
            }
        }
        let con = &mut guard.as_mut().expect("connection set above").0;

        let timeout = match timeout_ms {
            Some(0) => None,
            Some(ms) => Some(Duration::from_millis(ms as u64)),
            None if blocking => None,
            None => Some(Duration::from_millis(profile.timeouts.command_ms.max(1) as u64)),
        };
        let token = CancellationToken::new();
        let _op = match self.register_op(request_id, &console.connection_id, token.clone()) {
            Ok(g) => g,
            Err(e) => return (Err(e), reset),
        };
        let mut cmd = redis::Cmd::new();
        for a in &args {
            cmd.arg(a.as_slice());
        }
        let started = Instant::now();
        let sleep = async {
            match timeout {
                Some(t) => tokio::time::sleep(t).await,
                None => std::future::pending().await,
            }
        };
        let lost = |what: &str| {
            if mutating || in_multi {
                EngineError::new(
                    ErrorKind::OutcomeUnknown,
                    format!("request {what} after it was sent; the server may have executed it. The console session was reset (MULTI/WATCH state is gone)."),
                )
            } else {
                EngineError::new(
                    if what == "timed out" {
                        ErrorKind::Timeout
                    } else {
                        ErrorKind::Cancelled
                    },
                    format!("request {what}; the console session was reset"),
                )
            }
        };
        let result = tokio::select! {
            r = cmd.query_async::<redis::Value>(con) => r,
            _ = token.cancelled() => { *guard = None; console.in_multi.store(false, Ordering::SeqCst); return (Err(lost("cancelled")), true); }
            _ = closed.cancelled() => { *guard = None; return (Err(lost("connection closed")), true); }
            _ = sleep => { *guard = None; console.in_multi.store(false, Ordering::SeqCst); return (Err(lost("timed out")), true); }
        };
        let duration_ms = started.elapsed().as_secs_f64() * 1000.0;
        match result {
            Ok(v) => {
                // Track session state from successful replies.
                match name.as_str() {
                    "MULTI" => console.in_multi.store(true, Ordering::SeqCst),
                    "EXEC" | "DISCARD" | "RESET" => console.in_multi.store(false, Ordering::SeqCst),
                    "SELECT" if !in_multi => {
                        if let Some(n) = args.get(1).and_then(|a| std::str::from_utf8(a).ok()?.parse().ok()) {
                            console.db.store(n, Ordering::SeqCst);
                        }
                    }
                    _ => {}
                }
                if name == "RESET" {
                    console.db.store(0, Ordering::SeqCst);
                }
                (
                    Ok(ExecResponse {
                        response_bytes: approx_size(&v),
                        value: convert(&v, &self.limits),
                        duration_ms,
                        db: console.db.load(Ordering::SeqCst),
                        target: match &profile.endpoint {
                            crate::profile::Endpoint::Tcp { host, port } => format!("{host}:{port}"),
                            crate::profile::Endpoint::Unix { path } => path.clone(),
                        },
                        classification: class,
                    }),
                    reset,
                )
            }
            Err(e) => {
                let err = EngineError::from_redis(&e, mutating || in_multi);
                if name == "EXEC" {
                    console.in_multi.store(false, Ordering::SeqCst); // EXECABORT also ends MULTI
                }
                if matches!(
                    err.kind,
                    ErrorKind::Network | ErrorKind::OutcomeUnknown | ErrorKind::Timeout
                ) {
                    *guard = None;
                    console.in_multi.store(false, Ordering::SeqCst);
                    return (Err(err), true);
                }
                (Err(err), reset)
            }
        }
    }
}
