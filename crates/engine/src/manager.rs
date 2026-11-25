//! Connection manager and command execution.
//!
//! Rules enforced here (not in the UI):
//! - Shared multiplexed connections are per (session, db); a command can never
//!   change another tab's database or connection state.
//! - Stateful / subscription commands are refused on shared connections.
//! - Blocking commands get a dedicated connection that is dropped on cancel,
//!   which closes the socket and releases the server-side block.
//! - Read-only mode is checked before anything is sent.
//! - No locks are held across network awaits; nothing is retried automatically.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use redis::aio::MultiplexedConnection;
use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;
use ts_rs::TS;

use crate::catalog::{self, Classification, Risk, SessionKind};
use crate::conn::build_client;
use crate::error::{EngineError, EngineResult, ErrorKind};
use crate::profile::{ConnectionProfile, Resp, Secrets, Topology};
use crate::value::{approx_size, convert, Arg, Limits, RValue};

pub const MAX_CONCURRENT_OPS_PER_CONNECTION: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum ConnState {
    Connecting,
    Connected,
    Reconnecting,
    Degraded,
    Disconnected,
}

#[derive(Debug, Clone, Serialize, TS, Default)]
#[ts(export)]
pub struct ServerSummary {
    /// `redis` or `valkey` etc., from INFO `server_name` when present.
    pub server_name: Option<String>,
    pub version: Option<String>,
    /// `standalone`, `cluster` or `sentinel` from INFO.
    pub mode: Option<String>,
    pub role: Option<String>,
    pub databases: Option<u32>,
    pub resp3: bool,
    /// Introspection steps that were refused (e.g. INFO forbidden by ACL).
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct SessionInfo {
    pub connection_id: String,
    pub profile_id: String,
    pub state: ConnState,
    pub read_only: bool,
    pub server: ServerSummary,
}

#[derive(Debug, Clone, Deserialize, TS)]
#[ts(export)]
pub struct ExecRequest {
    pub request_id: String,
    pub connection_id: String,
    /// Database for this request. Defaults to the profile database.
    pub db: Option<u32>,
    pub args: Vec<Arg>,
    /// Overrides the profile command timeout. `0` = no timeout (blocking commands).
    pub timeout_ms: Option<u32>,
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct ExecResponse {
    pub value: RValue,
    pub duration_ms: f64,
    pub response_bytes: usize,
    pub db: u32,
    pub target: String,
    pub classification: Classification,
}

struct Session {
    id: String,
    profile: ConnectionProfile,
    secrets: Secrets,
    shared: Mutex<HashMap<u32, MultiplexedConnection>>,
    permits: Arc<Semaphore>,
    state: Mutex<ConnState>,
    server: Mutex<ServerSummary>,
    closed: CancellationToken,
}

impl Session {
    fn target(&self) -> String {
        match &self.profile.endpoint {
            crate::profile::Endpoint::Tcp { host, port } => format!("{host}:{port}"),
            crate::profile::Endpoint::Unix { path } => path.clone(),
        }
    }

    fn set_state(&self, s: ConnState) {
        *self.state.lock().unwrap() = s;
    }

    async fn open(&self, db: u32) -> EngineResult<MultiplexedConnection> {
        let built = build_client(&self.profile, &self.secrets, db)?;
        let fut = built.client.get_multiplexed_async_connection_with_config(&built.config);
        tokio::select! {
            r = fut => r.map_err(|e| {
                let mut err = EngineError::from_redis(&e, false);
                if self.profile.tls.enabled && matches!(err.kind, ErrorKind::Server | ErrorKind::Protocol) {
                    err.kind = ErrorKind::Tls;
                }
                err
            }),
            _ = self.closed.cancelled() => Err(EngineError::new(ErrorKind::Cancelled, "connection closed")),
        }
    }

    /// Shared connection for `db`. The map lock is released before connecting.
    async fn shared_conn(&self, db: u32) -> EngineResult<MultiplexedConnection> {
        if let Some(c) = self.shared.lock().unwrap().get(&db) {
            return Ok(c.clone());
        }
        let c = self.open(db).await?;
        let mut map = self.shared.lock().unwrap();
        Ok(map.entry(db).or_insert(c).clone())
    }

    fn drop_shared(&self, db: u32) {
        self.shared.lock().unwrap().remove(&db);
    }
}

struct OpHandle {
    connection_id: String,
    token: CancellationToken,
}

pub struct Engine {
    sessions: RwLock<HashMap<String, Arc<Session>>>,
    ops: Mutex<HashMap<String, OpHandle>>,
    pub limits: Limits,
}

impl Default for Engine {
    fn default() -> Self {
        Self::new()
    }
}

/// Removes the op from the registry however the request ends.
struct OpGuard<'a> {
    engine: &'a Engine,
    id: String,
}

impl Drop for OpGuard<'_> {
    fn drop(&mut self) {
        self.engine.ops.lock().unwrap().remove(&self.id);
    }
}

impl Engine {
    pub fn new() -> Self {
        install_crypto_provider();
        Engine {
            sessions: RwLock::new(HashMap::new()),
            ops: Mutex::new(HashMap::new()),
            limits: Limits::default(),
        }
    }

    fn session(&self, id: &str) -> EngineResult<Arc<Session>> {
        self.sessions
            .read()
            .unwrap()
            .get(id)
            .cloned()
            .ok_or_else(|| EngineError::new(ErrorKind::NotConnected, format!("no open connection '{id}'")))
    }

    /// Open a session: connects, then gathers server facts. Introspection that is
    /// refused (ACL, managed services) becomes a warning, not a failure.
    pub async fn connect(&self, profile: ConnectionProfile, secrets: Secrets) -> EngineResult<SessionInfo> {
        if profile.topology != Topology::Standalone {
            return Err(EngineError::new(
                ErrorKind::Unsupported,
                format!(
                    "{:?} topology is not implemented yet (planned for Phase 4)",
                    profile.topology
                ),
            ));
        }
        let session = Arc::new(Session {
            id: uuid::Uuid::new_v4().to_string(),
            secrets,
            shared: Mutex::new(HashMap::new()),
            permits: Arc::new(Semaphore::new(MAX_CONCURRENT_OPS_PER_CONNECTION)),
            state: Mutex::new(ConnState::Connecting),
            server: Mutex::new(ServerSummary::default()),
            closed: CancellationToken::new(),
            profile,
        });
        let mut con = session.shared_conn(session.profile.db).await?;
        let summary = introspect(&mut con, session.profile.resp == Resp::Resp3).await;
        *session.server.lock().unwrap() = summary;
        session.set_state(ConnState::Connected);
        let info = self.info_of(&session);
        self.sessions.write().unwrap().insert(session.id.clone(), session);
        Ok(info)
    }

    fn info_of(&self, s: &Session) -> SessionInfo {
        SessionInfo {
            connection_id: s.id.clone(),
            profile_id: s.profile.id.clone(),
            state: *s.state.lock().unwrap(),
            read_only: s.profile.read_only,
            server: s.server.lock().unwrap().clone(),
        }
    }

    pub fn sessions(&self) -> Vec<SessionInfo> {
        self.sessions
            .read()
            .unwrap()
            .values()
            .map(|s| self.info_of(s))
            .collect()
    }

    /// Close a session and cancel everything that belongs to it.
    pub fn disconnect(&self, connection_id: &str) -> bool {
        let Some(s) = self.sessions.write().unwrap().remove(connection_id) else {
            return false;
        };
        s.closed.cancel();
        s.set_state(ConnState::Disconnected);
        for op in self.ops.lock().unwrap().values() {
            if op.connection_id == connection_id {
                op.token.cancel();
            }
        }
        true
    }

    /// Request cancellation. Cancelling does NOT prove the server didn't execute it.
    pub fn cancel(&self, request_id: &str) -> bool {
        match self.ops.lock().unwrap().get(request_id) {
            Some(op) => {
                op.token.cancel();
                true
            }
            None => false,
        }
    }

    pub async fn exec(&self, req: ExecRequest) -> EngineResult<ExecResponse> {
        let args = req
            .args
            .into_iter()
            .map(|a| {
                a.into_bytes()
                    .map_err(|e| EngineError::new(ErrorKind::InvalidInput, format!("invalid base64 argument: {e}")))
            })
            .collect::<EngineResult<Vec<_>>>()?;
        self.exec_bytes(&req.request_id, &req.connection_id, req.db, args, req.timeout_ms, None)
            .await
    }

    fn register(&self, request_id: &str, connection_id: &str, token: CancellationToken) -> EngineResult<OpGuard<'_>> {
        let mut ops = self.ops.lock().unwrap();
        if ops.contains_key(request_id) {
            return Err(EngineError::new(
                ErrorKind::InvalidInput,
                format!("duplicate request id '{request_id}'"),
            ));
        }
        ops.insert(
            request_id.to_string(),
            OpHandle {
                connection_id: connection_id.to_string(),
                token,
            },
        );
        Ok(OpGuard {
            engine: self,
            id: request_id.to_string(),
        })
    }

    pub async fn exec_bytes(
        &self,
        request_id: &str,
        connection_id: &str,
        db: Option<u32>,
        args: Vec<Vec<u8>>,
        timeout_ms: Option<u32>,
        parent: Option<&CancellationToken>,
    ) -> EngineResult<ExecResponse> {
        let session = self.session(connection_id)?;
        if args.is_empty() || args[0].is_empty() {
            return Err(EngineError::new(ErrorKind::InvalidInput, "empty command"));
        }
        let class = catalog::classify(&args);
        let name = String::from_utf8_lossy(&args[0]).to_ascii_uppercase();

        if session.profile.read_only && !catalog::allowed_in_read_only(&args) {
            return Err(EngineError::new(
                ErrorKind::ReadOnlyMode,
                format!("{name} is not a verified read-only command; blocked by this connection's read-only mode"),
            ));
        }
        match class.session {
            SessionKind::Stateful => {
                let hint = if name == "SELECT" {
                    " Use the database selector instead."
                } else {
                    ""
                };
                return Err(EngineError::new(
                    ErrorKind::SessionRequired,
                    format!("{name} changes connection state and needs an isolated session (workbench sessions arrive in Phase 3).{hint}"),
                ));
            }
            SessionKind::Subscription => {
                return Err(EngineError::new(
                    ErrorKind::SessionRequired,
                    format!("{name} needs a dedicated Pub/Sub or MONITOR session (Phase 6)."),
                ));
            }
            _ => {}
        }

        let db = db.unwrap_or(session.profile.db);
        let mutating = class.risk != Risk::Read;
        let token = parent.map_or_else(CancellationToken::new, CancellationToken::child_token);
        let _guard = self.register(request_id, connection_id, token.clone())?;

        let _permit = tokio::select! {
            p = session.permits.clone().acquire_owned() => p.map_err(|_| EngineError::new(ErrorKind::NotConnected, "connection closed"))?,
            _ = token.cancelled() => return Err(EngineError::new(ErrorKind::Cancelled, "cancelled before sending")),
        };

        let blocking = class.session == SessionKind::Blocking;
        let mut con = if blocking {
            session.open(db).await?
        } else {
            session.shared_conn(db).await?
        };

        let timeout = match timeout_ms {
            Some(0) => None,
            Some(ms) => Some(Duration::from_millis(ms as u64)),
            None if blocking => None,
            None => Some(Duration::from_millis(session.profile.timeouts.command_ms.max(1) as u64)),
        };

        let mut cmd = redis::Cmd::new();
        for a in &args {
            cmd.arg(a.as_slice());
        }
        let started = Instant::now();
        let fut = cmd.query_async::<redis::Value>(&mut con);
        let sleep = async {
            match timeout {
                Some(t) => tokio::time::sleep(t).await,
                None => std::future::pending().await,
            }
        };

        // Once the future is polled the command may already be on the wire.
        let result = tokio::select! {
            r = fut => r,
            _ = token.cancelled() => {
                // Dropping a dedicated blocking connection closes its socket.
                return Err(after_send_abort(mutating, "cancelled"));
            }
            _ = session.closed.cancelled() => return Err(after_send_abort(mutating, "connection closed")),
            _ = sleep => {
                if !blocking {
                    // A late reply on a multiplexed connection is discarded by redis-rs;
                    // still drop it to avoid reusing a possibly wedged connection.
                    session.drop_shared(db);
                }
                return Err(after_send_abort(mutating, "timed out"));
            }
        };
        let duration_ms = started.elapsed().as_secs_f64() * 1000.0;

        match result {
            Ok(v) => {
                session.set_state(ConnState::Connected);
                Ok(ExecResponse {
                    response_bytes: approx_size(&v),
                    value: convert(&v, &self.limits),
                    duration_ms,
                    db,
                    target: session.target(),
                    classification: class,
                })
            }
            Err(e) => {
                let err = EngineError::from_redis(&e, mutating);
                if matches!(
                    err.kind,
                    ErrorKind::Network | ErrorKind::OutcomeUnknown | ErrorKind::Timeout
                ) && !blocking
                {
                    session.drop_shared(db);
                    session.set_state(ConnState::Reconnecting);
                }
                Err(err)
            }
        }
    }

    /// Execute workbench text: parse, then run each command in order.
    /// Stops after a result whose outcome is unknown or the link failed.
    pub async fn exec_script(
        &self,
        request_id: &str,
        connection_id: &str,
        db: Option<u32>,
        text: &str,
    ) -> EngineResult<Vec<EngineResult<ExecResponse>>> {
        let cmds = crate::parser::parse(text).map_err(|e| EngineError::new(ErrorKind::InvalidInput, e.to_string()))?;
        let parent = CancellationToken::new();
        let _guard = self.register(request_id, connection_id, parent.clone())?;
        let mut out = Vec::with_capacity(cmds.len());
        for (i, args) in cmds.into_iter().enumerate() {
            if parent.is_cancelled() {
                break;
            }
            let rid = format!("{request_id}#{i}");
            let r = self
                .exec_bytes(&rid, connection_id, db, args, None, Some(&parent))
                .await;
            let stop = matches!(&r, Err(e) if matches!(e.kind, ErrorKind::OutcomeUnknown | ErrorKind::Network | ErrorKind::NotConnected | ErrorKind::Cancelled));
            out.push(r);
            if stop {
                break;
            }
        }
        Ok(out)
    }
}

/// rustls needs one process-wide crypto provider; we pin `ring` (see DECISIONS.md).
pub fn install_crypto_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

fn after_send_abort(mutating: bool, what: &str) -> EngineError {
    if mutating {
        EngineError::new(
            ErrorKind::OutcomeUnknown,
            format!(
                "request {what} after it was sent; the server may or may not have executed it. It will not be retried."
            ),
        )
    } else if what == "timed out" {
        EngineError::new(ErrorKind::Timeout, format!("read request {what}"))
    } else {
        EngineError::new(ErrorKind::Cancelled, format!("read request {what}"))
    }
}

fn info_field<'a>(info: &'a str, key: &str) -> Option<&'a str> {
    info.lines()
        .find_map(|l| l.strip_prefix(key)?.strip_prefix(':'))
        .map(str::trim)
}

async fn introspect(con: &mut MultiplexedConnection, resp3: bool) -> ServerSummary {
    let mut s = ServerSummary {
        resp3,
        ..Default::default()
    };
    match redis::cmd("INFO").arg("server").query_async::<redis::Value>(con).await {
        Ok(v) => {
            let text = match &v {
                redis::Value::BulkString(b) => String::from_utf8_lossy(b).into_owned(),
                redis::Value::VerbatimString { text, .. } => text.clone(),
                _ => String::new(),
            };
            s.server_name = info_field(&text, "server_name").map(str::to_owned);
            s.version = info_field(&text, "redis_version").map(str::to_owned);
            if let Some(vv) = info_field(&text, "valkey_version") {
                s.version = Some(vv.to_owned());
            }
            s.mode = info_field(&text, "redis_mode")
                .or(info_field(&text, "server_mode"))
                .map(str::to_owned);
        }
        Err(e) => s.warnings.push(format!(
            "INFO server unavailable: {}",
            EngineError::from_redis(&e, false).message
        )),
    }
    match redis::cmd("INFO")
        .arg("replication")
        .query_async::<redis::Value>(con)
        .await
    {
        Ok(redis::Value::BulkString(b)) => {
            s.role = info_field(&String::from_utf8_lossy(&b), "role").map(str::to_owned);
        }
        Ok(redis::Value::VerbatimString { text, .. }) => s.role = info_field(&text, "role").map(str::to_owned),
        Ok(_) => {}
        Err(e) => s.warnings.push(format!(
            "INFO replication unavailable: {}",
            EngineError::from_redis(&e, false).message
        )),
    }
    match redis::cmd("CONFIG")
        .arg("GET")
        .arg("databases")
        .query_async::<redis::Value>(con)
        .await
    {
        Ok(v) => {
            let n = match v {
                redis::Value::Array(xs) => xs.get(1).and_then(val_str),
                redis::Value::Map(kv) => kv.first().and_then(|(_, v)| val_str(v)),
                _ => None,
            };
            s.databases = n.and_then(|n| n.parse().ok());
        }
        Err(e) => s.warnings.push(format!(
            "database count unknown (CONFIG GET refused: {})",
            EngineError::from_redis(&e, false).message
        )),
    }
    s
}

fn val_str(v: &redis::Value) -> Option<String> {
    match v {
        redis::Value::BulkString(b) => Some(String::from_utf8_lossy(b).into_owned()),
        redis::Value::SimpleString(s) => Some(s.clone()),
        _ => None,
    }
}
