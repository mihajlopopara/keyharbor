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

use crate::catalog::{Classification, Risk, SessionKind};
use crate::conn::build_client;
use crate::error::{EngineError, EngineResult, ErrorKind};
use crate::profile::{ConnectionProfile, Resp, Secrets, Topology};
use crate::topology::{Backend, NodeTarget, PipelineRoute};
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
    /// Loaded modules as `name@version`, from INFO modules (empty when none or unknown).
    pub modules: Vec<String>,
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
    /// Cluster only: where to run it. Defaults to routing by key.
    #[serde(default)]
    #[ts(optional)]
    pub target: Option<NodeTarget>,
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

#[derive(Debug, Clone, Deserialize, TS)]
#[ts(export)]
pub struct PipelineRequest {
    pub request_id: String,
    pub connection_id: String,
    pub db: Option<u32>,
    pub commands: Vec<Vec<Arg>>,
    pub timeout_ms: Option<u32>,
}

#[derive(Debug, Clone, Serialize, TS)]
#[serde(tag = "status", rename_all = "snake_case")]
#[ts(export)]
pub enum PipelineItem {
    Ok { value: RValue },
    Err { error: EngineError },
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct PipelineResponse {
    pub items: Vec<PipelineItem>,
    pub duration_ms: f64,
}

/// A connection with the master it goes to (Sentinel; `None` elsewhere).
pub(crate) type AddressedConn = (MultiplexedConnection, Option<(String, u16)>);

/// A write refused before sending (`NotConnected`: reported as not attempted).
pub(crate) fn sentinel_refusal(code: &str, message: String) -> EngineError {
    EngineError {
        kind: ErrorKind::NotConnected,
        code: Some(code.into()),
        message,
    }
}

pub(crate) fn master_moved() -> EngineError {
    sentinel_refusal(
        "SENTINEL_MOVED",
        "Sentinel moved to another master. Nothing more was sent; run it again on the new master.".into(),
    )
}

pub(crate) struct Session {
    id: String,
    pub(crate) profile: ConnectionProfile,
    secrets: Secrets,
    /// SSH tunnel; all Redis connections of this session go through it.
    tunnel: Option<crate::ssh::SshTunnel>,
    backend: Backend,
    /// Per database, with the master it is connected to (Sentinel).
    shared: Mutex<HashMap<u32, AddressedConn>>,
    sentinels: crate::topology::SentinelPool,
    permits: Arc<Semaphore>,
    state: Mutex<ConnState>,
    pub(crate) server: Mutex<ServerSummary>,
    closed: CancellationToken,
    /// Server flags per command from the catalog, once loaded.
    pub(crate) server_flags: RwLock<Option<Arc<HashMap<String, crate::commands::ServerFlags>>>>,
    /// Last built command catalog.
    pub(crate) catalog: Mutex<Option<crate::commands::CommandCatalog>>,
    /// Commands the server refused with NOPERM during this session (`config|set`).
    pub(crate) refused: Mutex<std::collections::HashSet<String>>,
}

impl Session {
    fn tunnel_addr(&self) -> Option<std::net::SocketAddr> {
        self.tunnel.as_ref().map(|t| t.local_addr)
    }

    pub(crate) fn target(&self) -> String {
        match &self.profile.endpoint {
            crate::profile::Endpoint::Tcp { host, port } => format!("{host}:{port}"),
            crate::profile::Endpoint::Unix { path } => path.clone(),
        }
    }

    /// Sentinel: the master currently in use (`None` elsewhere).
    pub(crate) fn sentinel_master(&self) -> Option<(String, u16)> {
        match &self.backend {
            Backend::Sentinel { master } => master.lock().unwrap().clone(),
            _ => None,
        }
    }

    /// Sentinel: the master the Sentinels report right now, not the cached one.
    /// After a failover the old master keeps answering as a master for some
    /// seconds, so the cached address alone doesn't show the switch.
    /// `None` elsewhere, or when no Sentinel answers.
    pub(crate) async fn reported_master(&self) -> Option<crate::topology::MasterView> {
        match &self.backend {
            Backend::Sentinel { .. } => self.sentinels.view(&self.profile, &self.secrets).await,
            _ => None,
        }
    }

    /// Sentinel, before a write: the master it may go to (`None` elsewhere).
    /// Refused, with nothing sent, while a failover runs (the old master would
    /// accept the write and lose it) or when no Sentinel can confirm the
    /// master. After a switch the session moves to the new master.
    pub(crate) async fn confirm_master(&self) -> EngineResult<Option<(String, u16)>> {
        let Backend::Sentinel { master } = &self.backend else {
            return Ok(None);
        };
        let Some(view) = self.reported_master().await else {
            return Err(sentinel_refusal(
                "SENTINEL_UNREACHABLE",
                "No Sentinel answered, so the current master can't be confirmed. Nothing was sent; try again.".into(),
            ));
        };
        if view.failover {
            return Err(sentinel_refusal(
                "SENTINEL_FAILOVER",
                "A Sentinel failover is in progress: a write now could be lost. Nothing was sent; try again in a few seconds.".into(),
            ));
        }
        let mut m = master.lock().unwrap();
        if m.as_ref() != Some(&view.addr) {
            *m = Some(view.addr.clone());
            self.shared.lock().unwrap().clear();
        }
        Ok(Some(view.addr))
    }

    fn set_state(&self, s: ConnState) {
        *self.state.lock().unwrap() = s;
    }

    /// Profile for direct data connections: for Sentinel, the current master.
    async fn data_profile(&self) -> EngineResult<ConnectionProfile> {
        match &self.backend {
            Backend::Sentinel { master } => {
                let cached = master.lock().unwrap().clone();
                let (h, p) = match cached {
                    Some(m) => m,
                    None => {
                        let m = crate::topology::resolve_master(&self.profile, &self.secrets).await?;
                        *master.lock().unwrap() = Some(m.clone());
                        m
                    }
                };
                Ok(crate::topology::with_endpoint(&self.profile, &h, p))
            }
            _ => Ok(self.profile.clone()),
        }
    }

    fn forget_master(&self) {
        if let Backend::Sentinel { master } = &self.backend {
            let mut m = master.lock().unwrap();
            *m = None;
            self.shared.lock().unwrap().clear();
        }
    }

    /// A new connection, with the master it goes to (Sentinel).
    async fn open(&self, db: u32) -> EngineResult<AddressedConn> {
        // Sentinel: verify the resolved node really is the master; re-resolve once if not.
        for attempt in 0..2 {
            let (mut con, addr) = self.open_once(db).await?;
            if !matches!(self.backend, Backend::Sentinel { .. }) {
                return Ok((con, None));
            }
            let role: redis::RedisResult<redis::Value> = redis::cmd("ROLE").query_async(&mut con).await;
            let is_master = matches!(&role, Ok(redis::Value::Array(xs)) if xs.first().and_then(crate::topology::value_string).as_deref() == Some("master"));
            if is_master || role.is_err() {
                return Ok((con, addr));
            }
            self.forget_master();
            if attempt == 1 {
                return Err(EngineError::new(
                    ErrorKind::ReadOnlyReplica,
                    "Sentinel reported a master that is currently a replica (failover in progress?); try again",
                ));
            }
        }
        unreachable!()
    }

    async fn open_once(&self, db: u32) -> EngineResult<AddressedConn> {
        let profile = self.data_profile().await?;
        let addr = match &profile.endpoint {
            crate::profile::Endpoint::Tcp { host, port } => Some((host.clone(), *port)),
            crate::profile::Endpoint::Unix { .. } => None,
        };
        let built = build_client(&profile, &self.secrets, db, self.tunnel_addr())?;
        let fut = built.client.get_multiplexed_async_connection_with_config(&built.config);
        tokio::select! {
            r = fut => r.map(|c| (c, addr)).map_err(|e| {
                let mut err = crate::error::from_redis(&e, false);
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
        Ok(self.shared_conn_addr(db).await?.0)
    }

    async fn shared_conn_addr(&self, db: u32) -> EngineResult<AddressedConn> {
        if let Some(c) = self.shared.lock().unwrap().get(&db) {
            return Ok(c.clone());
        }
        let c = self.open(db).await?;
        // A connection opened while the master changed is used once, not kept.
        if let Backend::Sentinel { master } = &self.backend {
            let m = master.lock().unwrap();
            if m.as_ref() != c.1.as_ref() {
                return Ok(c);
            }
            let mut map = self.shared.lock().unwrap();
            return Ok(map.entry(db).or_insert(c).clone());
        }
        let mut map = self.shared.lock().unwrap();
        Ok(map.entry(db).or_insert(c).clone())
    }

    /// Connection for a command; a write only gets one to the `confirmed` master.
    async fn conn_for(
        &self,
        db: u32,
        dedicated: bool,
        confirmed: Option<&(String, u16)>,
    ) -> EngineResult<MultiplexedConnection> {
        let (con, addr) = if dedicated {
            self.open(db).await?
        } else {
            self.shared_conn_addr(db).await?
        };
        if confirmed.is_some() && addr.as_ref() != confirmed {
            return Err(master_moved());
        }
        Ok(con)
    }

    fn drop_shared(&self, db: u32) {
        self.shared.lock().unwrap().remove(&db);
    }

    /// Local classification, refined by the server catalog when loaded.
    pub(crate) fn classify(&self, args: &[Vec<u8>]) -> Classification {
        let flags = self.server_flags.read().unwrap().clone();
        crate::commands::classify_with_server(args, flags.as_deref().and_then(|f| crate::commands::lookup(f, args)))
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
    pub activity: crate::activity::ActivityLog,
    pub(crate) consoles: crate::console::Consoles,
    pub(crate) pubsubs: crate::pubsub::PubSubs,
    pub(crate) bulk: crate::bulk::BulkState,
    pub(crate) snapshots: crate::snapshot::SnapshotJobs,
    known_hosts: RwLock<Option<crate::ssh::KnownHosts>>,
}

impl Default for Engine {
    fn default() -> Self {
        Self::new()
    }
}

/// Removes the op from the registry however the request ends.
pub(crate) struct OpGuard<'a> {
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
            activity: Default::default(),
            consoles: Default::default(),
            pubsubs: Default::default(),
            bulk: Default::default(),
            snapshots: Default::default(),
            known_hosts: RwLock::new(None),
        }
    }

    /// Where confirmed SSH host keys are stored (the app data dir in the desktop app).
    pub fn set_known_hosts_file(&self, path: std::path::PathBuf) {
        *self.known_hosts.write().unwrap() = Some(crate::ssh::KnownHosts::with_app_file(path));
    }

    pub fn known_hosts(&self) -> crate::ssh::KnownHosts {
        self.known_hosts.read().unwrap().clone().unwrap_or_else(|| {
            crate::ssh::KnownHosts::with_app_file(std::env::temp_dir().join("keyharbor_known_hosts"))
        })
    }

    pub(crate) fn session(&self, id: &str) -> EngineResult<Arc<Session>> {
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
        if profile.topology != Topology::Standalone && profile.ssh.enabled {
            return Err(EngineError::new(
                ErrorKind::Unsupported,
                format!(
                    "{:?} through an SSH tunnel is not supported yet: discovered nodes would need their own tunnels",
                    profile.topology
                ),
            ));
        }
        let mut profile = profile;
        let backend = match profile.topology {
            Topology::Standalone => Backend::Standalone,
            Topology::Cluster => {
                profile.db = 0; // Cluster has database 0 only
                Backend::Cluster(crate::topology::build_cluster(&profile, &secrets).await?)
            }
            Topology::Sentinel => {
                let m = crate::topology::resolve_master(&profile, &secrets).await?;
                Backend::Sentinel {
                    master: Mutex::new(Some(m)),
                }
            }
        };
        let tunnel = if profile.ssh.enabled {
            let (host, port) = match &profile.endpoint {
                crate::profile::Endpoint::Tcp { host, port } => (host.clone(), *port),
                crate::profile::Endpoint::Unix { .. } => {
                    return Err(EngineError::new(
                        ErrorKind::Unsupported,
                        "Unix sockets cannot be reached through SSH",
                    ))
                }
            };
            Some(
                crate::ssh::open_tunnel(
                    &profile.ssh,
                    secrets.ssh_secret.as_deref(),
                    &host,
                    port,
                    &self.known_hosts(),
                    secrets.ssh_accept_host_key.as_deref(),
                    Duration::from_millis(profile.timeouts.connect_ms.max(1) as u64),
                )
                .await?,
            )
        } else {
            None
        };
        let session = Arc::new(Session {
            id: uuid::Uuid::new_v4().to_string(),
            tunnel,
            backend,
            secrets,
            shared: Mutex::new(HashMap::new()),
            sentinels: Default::default(),
            permits: Arc::new(Semaphore::new(MAX_CONCURRENT_OPS_PER_CONNECTION)),
            state: Mutex::new(ConnState::Connecting),
            server: Mutex::new(ServerSummary::default()),
            closed: CancellationToken::new(),
            server_flags: RwLock::new(None),
            catalog: Mutex::new(None),
            refused: Mutex::new(Default::default()),
            profile,
        });
        let summary = match &session.backend {
            Backend::Cluster(c) => Engine::cluster_introspect(c, session.profile.resp == Resp::Resp3).await,
            _ => {
                let mut con = session.shared_conn(session.profile.db).await?;
                let mut s = introspect(&mut con, session.profile.resp == Resp::Resp3).await;
                if let Backend::Sentinel { master } = &session.backend {
                    if let Some((h, p)) = master.lock().unwrap().clone() {
                        s.mode = Some(format!("sentinel · master {h}:{p}"));
                    }
                }
                s
            }
        };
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

    pub(crate) fn cluster_conn(
        &self,
        connection_id: &str,
    ) -> EngineResult<Option<redis::cluster_async::ClusterConnection>> {
        let s = self.session(connection_id)?;
        Ok(match &s.backend {
            Backend::Cluster(c) => Some(c.clone()),
            _ => None,
        })
    }

    pub(crate) fn forget_master(&self, connection_id: &str) {
        if let Ok(s) = self.session(connection_id) {
            s.forget_master();
        }
    }

    /// Profile for a dedicated direct connection (console, Pub/Sub):
    /// standalone as-is, Sentinel → current master, Cluster → `node` (or the
    /// first primary).
    pub(crate) async fn direct_profile(
        &self,
        connection_id: &str,
        node: Option<&str>,
    ) -> EngineResult<ConnectionProfile> {
        let s = self.session(connection_id)?;
        match &s.backend {
            Backend::Standalone => Ok(s.profile.clone()),
            Backend::Sentinel { .. } => s.data_profile().await,
            Backend::Cluster(c) => {
                let addr = match node {
                    Some(n) => n.to_string(),
                    None => Engine::cluster_node_ids(c, false)
                        .await?
                        .into_iter()
                        .next()
                        .map(|(a, _)| a)
                        .ok_or_else(|| EngineError::new(ErrorKind::Network, "no reachable cluster primary"))?,
                };
                // Apply the profile's address map (announced → reachable).
                let mapped = s
                    .profile
                    .cluster
                    .address_map
                    .iter()
                    .find(|m| m.from.trim() == addr)
                    .map(|m| m.to.trim().to_string())
                    .unwrap_or(addr);
                let (h, p) = crate::profile::parse_host_port(&mapped)
                    .map_err(|e| EngineError::new(ErrorKind::InvalidInput, e))?;
                let mut d = crate::topology::with_endpoint(&s.profile, &h, p);
                d.db = 0;
                Ok(d)
            }
        }
    }

    /// Profile, secrets and close-token of an open connection, for components
    /// that need their own dedicated connections (console, Pub/Sub).
    #[allow(clippy::type_complexity)]
    pub(crate) fn connection_parts(
        &self,
        connection_id: &str,
    ) -> EngineResult<(
        ConnectionProfile,
        Secrets,
        CancellationToken,
        Option<std::net::SocketAddr>,
    )> {
        let s = self.session(connection_id)?;
        Ok((s.profile.clone(), s.secrets.clone(), s.closed.clone(), s.tunnel_addr()))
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
        if let Some(t) = &s.tunnel {
            t.close();
        }
        s.set_state(ConnState::Disconnected);
        self.consoles_close_for(connection_id);
        self.pubsubs_close_for(connection_id);
        self.bulk_close_for(connection_id);
        self.snapshots_close_for(connection_id);
        for op in self.ops.lock().unwrap().values() {
            if op.connection_id == connection_id {
                op.token.cancel();
            }
        }
        true
    }

    /// Request cancellation of `request_id` and of its per-line operations
    /// (`request_id#0`, `#1`, …). Cancelling does NOT prove the server didn't
    /// execute it.
    pub fn cancel(&self, request_id: &str) -> bool {
        let prefix = format!("{request_id}#");
        let mut hit = false;
        for (id, op) in self.ops.lock().unwrap().iter() {
            if id == request_id || id.starts_with(&prefix) {
                op.token.cancel();
                hit = true;
            }
        }
        hit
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
        let target = req.target.unwrap_or_default();
        self.exec_bytes(
            &req.request_id,
            &req.connection_id,
            req.db,
            args,
            req.timeout_ms,
            None,
            &target,
        )
        .await
    }

    pub(crate) fn register_op(
        &self,
        request_id: &str,
        connection_id: &str,
        token: CancellationToken,
    ) -> EngineResult<OpGuard<'_>> {
        self.register(request_id, connection_id, token)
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

    /// Executes one command and records it in the activity log.
    #[allow(clippy::too_many_arguments)]
    pub async fn exec_bytes(
        &self,
        request_id: &str,
        connection_id: &str,
        db: Option<u32>,
        args: Vec<Vec<u8>>,
        timeout_ms: Option<u32>,
        parent: Option<&CancellationToken>,
        target: &NodeTarget,
    ) -> EngineResult<ExecResponse> {
        let started = Instant::now();
        let log_db = self.log_db(connection_id, db);
        let logged = [args.clone()];
        let r = self
            .exec_bytes_inner(request_id, connection_id, db, args, timeout_ms, parent, target)
            .await;
        self.log(connection_id, log_db, &logged, started, r.as_ref().err());
        r
    }

    fn log_db(&self, connection_id: &str, db: Option<u32>) -> u32 {
        db.or_else(|| self.sessions.read().unwrap().get(connection_id).map(|s| s.profile.db))
            .unwrap_or(0)
    }

    fn log(&self, connection_id: &str, db: u32, cmds: &[Vec<Vec<u8>>], started: Instant, err: Option<&EngineError>) {
        self.note_error(connection_id, err);
        self.activity.record(
            connection_id,
            db,
            cmds,
            started.elapsed().as_secs_f64() * 1000.0,
            err.map(|e| (e.kind, e.message.as_str())),
        );
    }

    #[allow(clippy::too_many_arguments)]
    async fn exec_bytes_inner(
        &self,
        request_id: &str,
        connection_id: &str,
        db: Option<u32>,
        args: Vec<Vec<u8>>,
        timeout_ms: Option<u32>,
        parent: Option<&CancellationToken>,
        target: &NodeTarget,
    ) -> EngineResult<ExecResponse> {
        let session = self.session(connection_id)?;
        if args.is_empty() || args[0].is_empty() {
            return Err(EngineError::new(ErrorKind::InvalidInput, "empty command"));
        }
        let class = session.classify(&args);
        let name = String::from_utf8_lossy(&args[0]).to_ascii_uppercase();

        if session.profile.read_only && class.risk != Risk::Read {
            return Err(EngineError::new(
                ErrorKind::ReadOnlyMode,
                format!("{name} is not a verified read-only command; blocked by this connection's read-only mode"),
            ));
        }
        if let Backend::Cluster(cluster) = &session.backend {
            if db.is_some_and(|d| d != 0) {
                return Err(EngineError::new(
                    ErrorKind::InvalidInput,
                    "Redis Cluster has database 0 only",
                ));
            }
            let token = parent.map_or_else(CancellationToken::new, CancellationToken::child_token);
            let _guard = self.register(request_id, connection_id, token.clone())?;
            let _permit = tokio::select! {
                p = session.permits.clone().acquire_owned() => p.map_err(|_| EngineError::new(ErrorKind::NotConnected, "connection closed"))?,
                _ = token.cancelled() => return Err(EngineError::new(ErrorKind::Cancelled, "cancelled before sending")),
            };
            let timeout = match timeout_ms {
                Some(0) => None,
                Some(ms) => Some(Duration::from_millis(ms as u64)),
                None => Some(Duration::from_millis(session.profile.timeouts.command_ms.max(1) as u64)),
            };
            return self
                .cluster_exec(
                    cluster,
                    session.profile.cluster.read_from_replicas,
                    &name,
                    &args,
                    class,
                    target,
                    timeout,
                    &token,
                    &session.closed,
                )
                .await;
        }
        if *target != NodeTarget::Auto {
            return Err(EngineError::new(
                ErrorKind::InvalidInput,
                "node targets apply to Redis Cluster connections only",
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
        let connect = async {
            let confirmed = if mutating {
                session.confirm_master().await?
            } else {
                None
            };
            session.conn_for(db, blocking, confirmed.as_ref()).await
        };
        let mut con = tokio::select! {
            c = connect => c?,
            _ = token.cancelled() => return Err(EngineError::new(ErrorKind::Cancelled, "cancelled before sending")),
            _ = session.closed.cancelled() => return Err(EngineError::new(ErrorKind::NotConnected, "connection closed")),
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
                let err = crate::error::from_redis(&e, mutating);
                if matches!(
                    err.kind,
                    ErrorKind::Network | ErrorKind::OutcomeUnknown | ErrorKind::Timeout
                ) && !blocking
                {
                    session.drop_shared(db);
                    session.set_state(ConnState::Reconnecting);
                    session.forget_master();
                }
                if err.kind == ErrorKind::ReadOnlyReplica {
                    // Sentinel: the master we knew was demoted; look it up again next time.
                    session.forget_master();
                }
                Err(err)
            }
        }
    }

    /// Non-atomic pipeline on the shared connection: commands are sent together,
    /// results come back in order, and one failing command does not hide the
    /// others (per-item `Err`). Every command gets the same read-only and
    /// session checks as `exec`. Blocking and stateful commands are refused.
    pub async fn pipeline_raw(
        &self,
        request_id: &str,
        connection_id: &str,
        db: Option<u32>,
        cmds: &[Vec<Vec<u8>>],
        timeout_ms: Option<u32>,
    ) -> EngineResult<(Vec<Result<redis::Value, EngineError>>, f64)> {
        self.pipeline_raw_routed(request_id, connection_id, db, cmds, timeout_ms, PipelineRoute::Auto)
            .await
    }

    /// Like `pipeline_raw`, with a routing hint for Cluster sessions
    /// (ignored elsewhere).
    pub(crate) async fn pipeline_raw_routed(
        &self,
        request_id: &str,
        connection_id: &str,
        db: Option<u32>,
        cmds: &[Vec<Vec<u8>>],
        timeout_ms: Option<u32>,
        route: PipelineRoute,
    ) -> EngineResult<(Vec<Result<redis::Value, EngineError>>, f64)> {
        self.pipeline_raw_pinned(request_id, connection_id, db, cmds, timeout_ms, route, None)
            .await
    }

    /// `pin` (Sentinel): the master a multi-step write started on; its writes
    /// are refused once the master moved, so a half-built key is never
    /// continued on another server.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn pipeline_raw_pinned(
        &self,
        request_id: &str,
        connection_id: &str,
        db: Option<u32>,
        cmds: &[Vec<Vec<u8>>],
        timeout_ms: Option<u32>,
        route: PipelineRoute,
        pin: Option<&(String, u16)>,
    ) -> EngineResult<(Vec<Result<redis::Value, EngineError>>, f64)> {
        let started = Instant::now();
        let log_db = self.log_db(connection_id, db);
        let r = self
            .pipeline_raw_inner(request_id, connection_id, db, cmds, timeout_ms, route, pin)
            .await;
        // A pipeline that succeeded as a whole may still carry per-command errors.
        let first_item_err = r
            .as_ref()
            .ok()
            .and_then(|(items, _)| items.iter().find_map(|i| i.as_ref().err()));
        self.log(
            connection_id,
            log_db,
            cmds,
            started,
            r.as_ref().err().or(first_item_err),
        );
        r
    }

    #[allow(clippy::too_many_arguments)]
    async fn pipeline_raw_inner(
        &self,
        request_id: &str,
        connection_id: &str,
        db: Option<u32>,
        cmds: &[Vec<Vec<u8>>],
        timeout_ms: Option<u32>,
        route: PipelineRoute,
        pin: Option<&(String, u16)>,
    ) -> EngineResult<(Vec<Result<redis::Value, EngineError>>, f64)> {
        const MAX_PIPELINE: usize = 5000;
        let session = self.session(connection_id)?;
        if cmds.is_empty() {
            return Ok((vec![], 0.0));
        }
        if cmds.len() > MAX_PIPELINE {
            return Err(EngineError::new(
                ErrorKind::InvalidInput,
                format!(
                    "pipeline of {} commands exceeds the limit of {MAX_PIPELINE}",
                    cmds.len()
                ),
            ));
        }
        let mut mutating = false;
        for args in cmds {
            if args.is_empty() || args[0].is_empty() {
                return Err(EngineError::new(ErrorKind::InvalidInput, "empty command in pipeline"));
            }
            let name = String::from_utf8_lossy(&args[0]).to_ascii_uppercase();
            let class = session.classify(args);
            if session.profile.read_only && class.risk != Risk::Read {
                return Err(EngineError::new(
                    ErrorKind::ReadOnlyMode,
                    format!("{name} is not a verified read-only command; blocked by this connection's read-only mode"),
                ));
            }
            if class.session != SessionKind::Shared {
                return Err(EngineError::new(
                    ErrorKind::SessionRequired,
                    format!("{name} cannot run inside a pipeline on a shared connection"),
                ));
            }
            mutating |= class.risk != Risk::Read;
        }

        let db = db.unwrap_or(session.profile.db);
        let token = CancellationToken::new();
        let _guard = self.register(request_id, connection_id, token.clone())?;
        let _permit = tokio::select! {
            p = session.permits.clone().acquire_owned() => p.map_err(|_| EngineError::new(ErrorKind::NotConnected, "connection closed"))?,
            _ = token.cancelled() => return Err(EngineError::new(ErrorKind::Cancelled, "cancelled before sending")),
        };
        if let Backend::Cluster(cluster) = &session.backend {
            if db != 0 {
                return Err(EngineError::new(
                    ErrorKind::InvalidInput,
                    "Redis Cluster has database 0 only",
                ));
            }
            let started = Instant::now();
            let items = tokio::select! {
                r = self.cluster_pipeline(cluster, session.profile.cluster.read_from_replicas, cmds, route, mutating) => r?,
                _ = token.cancelled() => return Err(after_send_abort(mutating, "cancelled")),
                _ = session.closed.cancelled() => return Err(after_send_abort(mutating, "connection closed")),
            };
            return Ok((items, started.elapsed().as_secs_f64() * 1000.0));
        }
        let connect = async {
            let confirmed = if mutating {
                session.confirm_master().await?
            } else {
                None
            };
            if mutating && pin.is_some() && confirmed.as_ref() != pin {
                return Err(master_moved());
            }
            session.conn_for(db, false, confirmed.as_ref()).await
        };
        let mut con = tokio::select! {
            c = connect => c?,
            _ = token.cancelled() => return Err(EngineError::new(ErrorKind::Cancelled, "cancelled before sending")),
            _ = session.closed.cancelled() => return Err(EngineError::new(ErrorKind::NotConnected, "connection closed")),
        };
        let timeout = match timeout_ms {
            Some(0) => None,
            Some(ms) => Some(Duration::from_millis(ms as u64)),
            None => Some(Duration::from_millis(session.profile.timeouts.command_ms.max(1) as u64)),
        };

        let mut pipe = redis::pipe();
        pipe.ignore_errors();
        for args in cmds {
            let mut cmd = redis::Cmd::new();
            for a in args {
                cmd.arg(a.as_slice());
            }
            pipe.add_command(cmd);
        }
        let started = Instant::now();
        let fut = pipe.query_async::<Vec<redis::Value>>(&mut con);
        let sleep = async {
            match timeout {
                Some(t) => tokio::time::sleep(t).await,
                None => std::future::pending().await,
            }
        };
        let result = tokio::select! {
            r = fut => r,
            _ = token.cancelled() => return Err(after_send_abort(mutating, "cancelled")),
            _ = session.closed.cancelled() => return Err(after_send_abort(mutating, "connection closed")),
            _ = sleep => {
                session.drop_shared(db);
                return Err(after_send_abort(mutating, "timed out"));
            }
        };
        let duration_ms = started.elapsed().as_secs_f64() * 1000.0;
        match result {
            Ok(values) => {
                session.set_state(ConnState::Connected);
                let items: Vec<_> = values
                    .into_iter()
                    .map(|v| match v {
                        redis::Value::ServerError(e) => {
                            Err(crate::error::from_server(e.code(), e.details().unwrap_or_default()))
                        }
                        other => Ok(other),
                    })
                    .collect();
                if items
                    .iter()
                    .any(|i| matches!(i, Err(e) if e.kind == ErrorKind::ReadOnlyReplica))
                {
                    session.forget_master();
                }
                Ok((items, duration_ms))
            }
            Err(e) => {
                let err = crate::error::from_redis(&e, mutating);
                if matches!(
                    err.kind,
                    ErrorKind::Network | ErrorKind::OutcomeUnknown | ErrorKind::Timeout
                ) {
                    session.drop_shared(db);
                    session.set_state(ConnState::Reconnecting);
                    session.forget_master();
                }
                Err(err)
            }
        }
    }

    /// Pipeline for the UI: typed, size-limited results in command order.
    pub async fn pipeline(&self, req: PipelineRequest) -> EngineResult<PipelineResponse> {
        let cmds = req
            .commands
            .into_iter()
            .map(|c| {
                c.into_iter()
                    .map(|a| {
                        a.into_bytes().map_err(|e| {
                            EngineError::new(ErrorKind::InvalidInput, format!("invalid base64 argument: {e}"))
                        })
                    })
                    .collect::<EngineResult<Vec<_>>>()
            })
            .collect::<EngineResult<Vec<_>>>()?;
        let (items, duration_ms) = self
            .pipeline_raw(&req.request_id, &req.connection_id, req.db, &cmds, req.timeout_ms)
            .await?;
        Ok(PipelineResponse {
            items: items
                .into_iter()
                .map(|r| match r {
                    Ok(v) => PipelineItem::Ok {
                        value: convert(&v, &self.limits),
                    },
                    Err(error) => PipelineItem::Err { error },
                })
                .collect(),
            duration_ms,
        })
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
                .exec_bytes(&rid, connection_id, db, args, None, Some(&parent), &NodeTarget::Auto)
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

/// rustls needs one process-wide crypto provider; we pin `ring`.
pub fn install_crypto_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

pub(crate) fn after_send_abort(mutating: bool, what: &str) -> EngineError {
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
            crate::error::from_redis(&e, false).message
        )),
    }
    match redis::cmd("INFO").arg("modules").query_async::<redis::Value>(con).await {
        Ok(redis::Value::BulkString(b)) => s.modules = parse_modules(&String::from_utf8_lossy(&b)),
        Ok(redis::Value::VerbatimString { text, .. }) => s.modules = parse_modules(&text),
        _ => {} // INFO server already reported a refusal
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
            crate::error::from_redis(&e, false).message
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
            crate::error::from_redis(&e, false).message
        )),
    }
    s
}

/// `module:name=search,ver=80205,…` lines → `search@80205`, sorted.
pub(crate) fn parse_modules(info: &str) -> Vec<String> {
    let mut out: Vec<String> = info
        .lines()
        .filter_map(|l| l.trim().strip_prefix("module:"))
        .filter_map(|l| {
            let field = |k: &str| l.split(',').find_map(|kv| kv.strip_prefix(k)?.strip_prefix('='));
            Some(format!("{}@{}", field("name")?, field("ver").unwrap_or("?")))
        })
        .collect();
    out.sort();
    out
}

fn val_str(v: &redis::Value) -> Option<String> {
    match v {
        redis::Value::BulkString(b) => Some(String::from_utf8_lossy(b).into_owned()),
        redis::Value::SimpleString(s) => Some(s.clone()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn modules_from_info() {
        let info = "# Modules\r\nmodule:name=vectorset,ver=1,api=1,filters=0,usedby=[],using=[],options=[]\r\nmodule:name=search,ver=80205,api=1,filters=0\r\n";
        assert_eq!(super::parse_modules(info), ["search@80205", "vectorset@1"]);
        assert!(super::parse_modules("# Modules\r\n").is_empty());
    }
}
