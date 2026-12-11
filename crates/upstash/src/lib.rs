//! Adapter for Upstash's REST API (and compatible servers such as
//! serverless-redis-http). Commands are RESP commands sent as JSON over
//! HTTP(S); replies come back with every string base64-encoded, so values
//! stay byte-exact. The key browser and key commands reuse kh-resp's logic
//! through `RespPipe`; there is no persistent connection, so consoles,
//! Pub/Sub, topology, bulk actions and snapshots are not offered.
//!
//! Arguments must be UTF-8 text: the REST API takes JSON strings.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use base64::Engine as _;
use kh_app::activity::ActivityLog;
use kh_app::ops::OpRegistry;
use kh_app::ports::{
    BulkPort, CatalogPort, ConsolePort, KeyCommandPort, KeyspacePort, MonitorPort, PubSubPort, RawCommandPort,
    SnapshotPort, StoreDriver, StoreKind, StoreSession, TopologyPort,
};
use kh_domain::capabilities::Capabilities;
use kh_domain::classification::Risk;
use kh_domain::command::{KeyCommand, KeyCommandResult};
use kh_domain::error::{EngineError, EngineResult, ErrorKind};
use kh_domain::keyspace::{KeyDetails, LoadRequest, ScanPage, ScanRequest};
use kh_domain::profile::{ConnectionProfile, Endpoint, Secrets, Topology};
use kh_domain::raw::{ExecRequest, ExecResponse, PipelineItem, PipelineRequest, PipelineResponse};
use kh_domain::session::{ConnState, DiagResult, DiagStep, ServerSummary, SessionInfo};
use kh_domain::topology::NodeTarget;
use kh_domain::value::{Arg, Limits};
use kh_resp::activity::RecordCommands;
use kh_resp::pipe::{RespPipe, RespValue as Value};
use tokio_util::sync::CancellationToken;

/// The REST client: one base URL and token.
struct Client {
    http: reqwest::Client,
    base: String,
    token: Option<String>,
}

fn invalid(message: impl Into<String>) -> EngineError {
    EngineError::new(ErrorKind::InvalidInput, message)
}

/// Every string of a base64-mode reply is base64; anything else is kept.
fn to_value(j: serde_json::Value) -> Value {
    match j {
        serde_json::Value::Null => Value::Nil,
        serde_json::Value::Bool(b) => Value::Int(b as i64),
        serde_json::Value::Number(n) => match n.as_i64() {
            Some(i) => Value::Int(i),
            None => Value::Double(n.as_f64().unwrap_or(f64::NAN)),
        },
        serde_json::Value::String(s) => match base64::engine::general_purpose::STANDARD.decode(&s) {
            Ok(b) => Value::BulkString(b),
            Err(_) => Value::BulkString(s.into_bytes()),
        },
        serde_json::Value::Array(xs) => Value::Array(xs.into_iter().map(to_value).collect()),
        serde_json::Value::Object(_) => Value::Nil,
    }
}

/// `{"error": "WRONGTYPE Operation against …"}` → a classified server error.
fn server_error(text: &str) -> EngineError {
    let (code, detail) = text.split_once(' ').unwrap_or((text, ""));
    if code.chars().all(|c| c.is_ascii_uppercase()) && !code.is_empty() {
        kh_resp::error::from_server(code, detail)
    } else {
        EngineError::new(ErrorKind::Server, text)
    }
}

impl Client {
    fn new(profile: &ConnectionProfile, secrets: &Secrets) -> EngineResult<Client> {
        let Endpoint::Tcp { host, port } = &profile.endpoint else {
            return Err(invalid("an Upstash REST connection needs a host, not a socket"));
        };
        let scheme = if profile.tls.enabled { "https" } else { "http" };
        let timeout = Duration::from_millis(profile.timeouts.command_ms.max(1000) as u64);
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_millis(profile.timeouts.connect_ms.max(1000) as u64))
            .timeout(timeout)
            .danger_accept_invalid_certs(profile.tls.enabled && !profile.tls.verify)
            .build()
            .map_err(|e| EngineError::new(ErrorKind::Internal, e.to_string()))?;
        Ok(Client {
            http,
            base: format!("{scheme}://{host}:{port}"),
            token: secrets.password.clone().filter(|t| !t.is_empty()),
        })
    }

    /// Runs commands as one REST pipeline. `Err` when the request failed as
    /// a whole (network, token, malformed reply).
    async fn pipeline(&self, cmds: &[Vec<Vec<u8>>]) -> EngineResult<Vec<Result<Value, EngineError>>> {
        let body: Vec<Vec<String>> = cmds
            .iter()
            .map(|c| {
                c.iter()
                    .map(|a| {
                        String::from_utf8(a.clone())
                            .map_err(|_| invalid("Upstash's REST API only takes text arguments; this one is binary"))
                    })
                    .collect()
            })
            .collect::<EngineResult<_>>()?;
        let mut req = self
            .http
            .post(format!("{}/pipeline", self.base))
            .header("Upstash-Encoding", "base64")
            .json(&body);
        if let Some(t) = &self.token {
            req = req.bearer_auth(t);
        }
        let resp = req.send().await.map_err(|e| {
            let kind = if e.is_timeout() {
                ErrorKind::Timeout
            } else if e.is_connect() {
                ErrorKind::Network
            } else {
                ErrorKind::Protocol
            };
            EngineError::new(kind, e.to_string())
        })?;
        let status = resp.status();
        let json: serde_json::Value = resp
            .json()
            .await
            .map_err(|e| EngineError::new(ErrorKind::Protocol, format!("unexpected reply: {e}")))?;
        if status.as_u16() == 401 || status.as_u16() == 403 {
            return Err(EngineError::new(ErrorKind::Auth, "the REST token was refused"));
        }
        let serde_json::Value::Array(items) = json else {
            let msg = json
                .get("error")
                .and_then(|e| e.as_str())
                .map(str::to_owned)
                .unwrap_or_else(|| format!("HTTP {status}"));
            return Err(server_error(&msg));
        };
        if items.len() != cmds.len() {
            return Err(EngineError::new(
                ErrorKind::Protocol,
                format!("{} replies for {} commands", items.len(), cmds.len()),
            ));
        }
        Ok(items
            .into_iter()
            .map(|mut item| match item.get_mut("error").map(serde_json::Value::take) {
                Some(serde_json::Value::String(e)) => Err(server_error(&e)),
                _ => Ok(to_value(
                    item.get_mut("result").map(serde_json::Value::take).unwrap_or_default(),
                )),
            })
            .collect())
    }
}

fn info_field<'a>(info: &'a str, key: &str) -> Option<&'a str> {
    info.lines()
        .find_map(|l| l.strip_prefix(key)?.strip_prefix(':'))
        .map(str::trim)
}

pub struct UpstashDriver {
    activity: Arc<ActivityLog>,
    ops: Arc<OpRegistry>,
}

impl UpstashDriver {
    pub fn new(activity: Arc<ActivityLog>) -> Self {
        UpstashDriver {
            activity,
            ops: Default::default(),
        }
    }
}

fn check_profile(profile: &ConnectionProfile) -> EngineResult<()> {
    if profile.ssh.enabled || profile.topology != Topology::Standalone {
        return Err(EngineError::new(
            ErrorKind::Unsupported,
            "Upstash REST connections go straight to the REST host: no SSH tunnel, Cluster or Sentinel",
        ));
    }
    if profile.db != 0 {
        return Err(invalid("Upstash has one database (db 0)"));
    }
    Ok(())
}

#[async_trait]
impl StoreDriver for UpstashDriver {
    fn kind(&self) -> StoreKind {
        StoreKind::UpstashRest
    }

    async fn diagnose(&self, profile: ConnectionProfile, secrets: Secrets) -> Vec<DiagResult> {
        let started = Instant::now();
        let r = async {
            check_profile(&profile)?;
            let c = Client::new(&profile, &secrets)?;
            c.pipeline(&[vec![b"PING".to_vec()]])
                .await?
                .pop()
                .unwrap_or(Ok(Value::Nil))
        }
        .await;
        let ms = started.elapsed().as_secs_f64() * 1000.0;
        vec![match r {
            Ok(_) => DiagResult {
                step: DiagStep::Ping,
                ok: true,
                ms,
                detail: "The REST API answered PING".into(),
                error: None,
            },
            Err(e) => DiagResult {
                step: DiagStep::Ping,
                ok: false,
                ms,
                detail: e.message.clone(),
                error: Some(e),
            },
        }]
    }

    async fn connect(&self, profile: ConnectionProfile, secrets: Secrets) -> EngineResult<Arc<dyn StoreSession>> {
        check_profile(&profile)?;
        let client = Client::new(&profile, &secrets)?;
        let mut replies = client
            .pipeline(&[vec![b"PING".to_vec()], vec![b"INFO".to_vec(), b"server".to_vec()]])
            .await?
            .into_iter();
        replies.next().unwrap_or(Ok(Value::Nil))?;
        let mut server = ServerSummary {
            server_name: Some("upstash".into()),
            databases: Some(1),
            ..Default::default()
        };
        match replies.next() {
            Some(Ok(Value::BulkString(b))) => {
                let text = String::from_utf8_lossy(&b);
                server.version = info_field(&text, "redis_version").map(str::to_owned);
            }
            Some(Err(e)) => server.warnings.push(format!("INFO server unavailable: {}", e.message)),
            _ => {}
        }
        Ok(Arc::new(UpstashSession {
            id: uuid::Uuid::new_v4().to_string(),
            profile,
            client,
            server,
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

pub struct UpstashSession {
    id: String,
    profile: ConnectionProfile,
    client: Client,
    server: ServerSummary,
    activity: Arc<ActivityLog>,
    ops: Arc<OpRegistry>,
    closed: AtomicBool,
    /// Cancels everything still running when the session closes.
    cancel_all: CancellationToken,
}

impl UpstashSession {
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            data_types: ["string", "hash", "list", "set", "zset", "stream"]
                .map(String::from)
                .to_vec(),
            key_ttl: true,
            field_ttl: false,
            databases: false,
            scan_pattern: true,
            scan_complete: true,
            raw_commands: true,
            console: false,
            scripting: true,
            pubsub: false,
            topology: false,
            command_catalog: false,
            bulk: false,
            snapshots: false,
            memory_usage: true,
            monitoring: false,
        }
    }

    /// Bytes of each argument (Base64 ones decoded).
    fn arg_bytes(args: Vec<Arg>) -> EngineResult<Vec<Vec<u8>>> {
        args.into_iter()
            .map(|a| {
                a.into_bytes()
                    .map_err(|e| invalid(format!("invalid base64 argument: {e}")))
            })
            .collect()
    }
}

#[async_trait]
impl RespPipe for UpstashSession {
    async fn send(
        &self,
        request_id: &str,
        db: Option<u32>,
        cmds: &[Vec<Vec<u8>>],
        _key: Option<&[u8]>,
    ) -> EngineResult<(Vec<Result<Value, EngineError>>, f64)> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(EngineError::new(ErrorKind::NotConnected, "the connection is closed"));
        }
        if db.is_some_and(|d| d != 0) {
            return Err(invalid("Upstash has one database (db 0)"));
        }
        if self.profile.read_only {
            if let Some(c) = cmds.iter().find(|c| kh_resp::catalog::classify(c).risk != Risk::Read) {
                return Err(EngineError::new(
                    ErrorKind::ReadOnlyMode,
                    format!(
                        "read-only connection: {} is not a verified read",
                        String::from_utf8_lossy(c.first().map(Vec::as_slice).unwrap_or_default())
                    ),
                ));
            }
        }
        let token = self.cancel_all.child_token();
        let _op = self.ops.register(request_id, &self.id, token.clone())?;
        let started = Instant::now();
        let r = tokio::select! {
            r = self.client.pipeline(cmds) => r,
            _ = token.cancelled() => Err(EngineError::new(
                ErrorKind::Cancelled,
                "cancelled; a write already sent may still have been applied",
            )),
        };
        let ms = started.elapsed().as_secs_f64() * 1000.0;
        let first_err = match &r {
            Err(e) => Some((e.kind, e.message.clone())),
            Ok(items) => items
                .iter()
                .find_map(|x| x.as_ref().err())
                .map(|e| (e.kind, e.message.clone())),
        };
        self.activity
            .record(&self.id, 0, cmds, ms, first_err.as_ref().map(|(k, m)| (*k, m.as_str())));
        Ok((r?, ms))
    }
}

impl StoreSession for UpstashSession {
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
            capabilities: self.capabilities(),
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
        Some(self)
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

#[async_trait]
impl KeyspacePort for UpstashSession {
    async fn scan(&self, req: ScanRequest) -> EngineResult<ScanPage> {
        kh_resp::keyspace::scan_page_on(self, req).await
    }

    async fn load(&self, req: LoadRequest) -> EngineResult<KeyDetails> {
        kh_resp::keyspace::load_key_on(self, req).await
    }
}

#[async_trait]
impl KeyCommandPort for UpstashSession {
    async fn apply(&self, request_id: &str, db: Option<u32>, command: KeyCommand) -> EngineResult<KeyCommandResult> {
        kh_resp::key_commands::apply_on(self, request_id, db, command).await
    }
}

#[async_trait]
impl RawCommandPort for UpstashSession {
    async fn exec(&self, req: ExecRequest) -> EngineResult<ExecResponse> {
        if req.target.as_ref().is_some_and(|t| !matches!(t, NodeTarget::Auto)) {
            return Err(invalid("Upstash has no nodes to pick"));
        }
        let args = Self::arg_bytes(req.args)?;
        let classification = kh_resp::catalog::classify(&args);
        let (mut r, ms) = self.send(&req.request_id, req.db, &[args], None).await?;
        let v = r.pop().unwrap_or(Ok(Value::Nil))?;
        Ok(ExecResponse {
            response_bytes: kh_resp::value::approx_size(&v),
            value: kh_resp::value::convert(&v, &Limits::default()),
            duration_ms: ms,
            db: 0,
            target: self.client.base.clone(),
            classification,
        })
    }

    async fn pipeline(&self, req: PipelineRequest) -> EngineResult<PipelineResponse> {
        let cmds = req
            .commands
            .into_iter()
            .map(Self::arg_bytes)
            .collect::<EngineResult<Vec<_>>>()?;
        let (r, ms) = self.send(&req.request_id, req.db, &cmds, None).await?;
        Ok(PipelineResponse {
            items: r
                .into_iter()
                .map(|x| match x {
                    Ok(v) => PipelineItem::Ok {
                        value: kh_resp::value::convert(&v, &Limits::default()),
                    },
                    Err(error) => PipelineItem::Err { error },
                })
                .collect(),
            duration_ms: ms,
        })
    }

    async fn script(
        &self,
        request_id: &str,
        db: Option<u32>,
        text: &str,
    ) -> EngineResult<Vec<EngineResult<ExecResponse>>> {
        let cmds = kh_domain::parser::parse(text).map_err(|e| invalid(e.to_string()))?;
        let mut out = Vec::with_capacity(cmds.len());
        for (i, args) in cmds.into_iter().enumerate() {
            let req = ExecRequest {
                request_id: format!("{request_id}#{i}"),
                connection_id: self.id.clone(),
                db,
                args: args.iter().map(|a| Arg::from_bytes(a)).collect(),
                timeout_ms: None,
                target: None,
            };
            let r = self.exec(req).await;
            let stop =
                matches!(&r, Err(e) if matches!(e.kind, ErrorKind::Network | ErrorKind::Cancelled | ErrorKind::Auth));
            out.push(r);
            if stop {
                break;
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replies_decode_base64_and_keep_numbers() {
        let j = serde_json::json!(["MA==", ["aw==", null], 7, 1.5]);
        let Value::Array(xs) = to_value(j) else { panic!() };
        assert_eq!(xs[0], Value::BulkString(b"0".to_vec()));
        assert_eq!(xs[1], Value::Array(vec![Value::BulkString(b"k".to_vec()), Value::Nil]));
        assert_eq!(xs[2], Value::Int(7));
        assert_eq!(xs[3], Value::Double(1.5));
    }

    #[test]
    fn error_codes_are_classified() {
        assert_eq!(
            server_error("WRONGTYPE Operation against a key").kind,
            ErrorKind::WrongType
        );
        assert_eq!(server_error("NOPERM no").kind, ErrorKind::Permission);
        assert_eq!(server_error("something odd").kind, ErrorKind::Server);
    }
}
