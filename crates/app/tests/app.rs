//! The application facade with an in-memory fake store: routing by
//! connection, refusal of features the store lacks, and cleanup on close.
//! No server needed.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use kh_app::activity::ActivityLog;
use kh_app::ports::{KeyCommandPort, KeyspacePort, StoreDriver, StoreKind, StoreSession};
use kh_app::App;
use kh_domain::command::{CommandOutcome, KeyCommand, KeyCommandResult};
use kh_domain::error::{EngineError, EngineResult, ErrorKind};
use kh_domain::keyspace::{KeyDetails, LoadRequest, ScanPage, ScanRequest};
use kh_domain::profile::{ConnectionProfile, Secrets};
use kh_domain::raw::ExecRequest;
use kh_domain::session::{ConnState, DiagResult, ServerSummary, SessionInfo};
use kh_domain::value::Arg;

/// A store with keys and key commands only: no raw commands, consoles,
/// Pub/Sub, topology, catalog, bulk actions or snapshots.
struct FakeSession {
    id: String,
    profile_id: String,
    closed: AtomicBool,
    applied: Mutex<Vec<KeyCommand>>,
}

impl StoreSession for FakeSession {
    fn id(&self) -> &str {
        &self.id
    }
    fn info(&self) -> Option<SessionInfo> {
        (!self.closed.load(Ordering::SeqCst)).then(|| SessionInfo {
            connection_id: self.id.clone(),
            profile_id: self.profile_id.clone(),
            state: ConnState::Connected,
            read_only: false,
            server: ServerSummary::default(),
            capabilities: Default::default(),
        })
    }
    fn close(&self) -> bool {
        !self.closed.swap(true, Ordering::SeqCst)
    }
    fn keyspace(&self) -> &dyn KeyspacePort {
        self
    }
    fn key_commands(&self) -> &dyn KeyCommandPort {
        self
    }
    fn raw(&self) -> Option<&dyn kh_app::ports::RawCommandPort> {
        None
    }
    fn console(&self) -> Option<&dyn kh_app::ports::ConsolePort> {
        None
    }
    fn pubsub(&self) -> Option<&dyn kh_app::ports::PubSubPort> {
        None
    }
    fn topology(&self) -> Option<&dyn kh_app::ports::TopologyPort> {
        None
    }
    fn catalog(&self) -> Option<&dyn kh_app::ports::CatalogPort> {
        None
    }
    fn bulk(&self) -> Option<&dyn kh_app::ports::BulkPort> {
        None
    }
    fn snapshots(&self) -> Option<&dyn kh_app::ports::SnapshotPort> {
        None
    }
    fn monitor(&self) -> Option<&dyn kh_app::ports::MonitorPort> {
        None
    }
}

#[async_trait]
impl KeyspacePort for FakeSession {
    async fn scan(&self, _req: ScanRequest) -> EngineResult<ScanPage> {
        Err(EngineError::new(ErrorKind::Internal, "not used"))
    }
    async fn load(&self, _req: LoadRequest) -> EngineResult<KeyDetails> {
        Err(EngineError::new(ErrorKind::Internal, "not used"))
    }
}

#[async_trait]
impl KeyCommandPort for FakeSession {
    async fn apply(&self, _request_id: &str, _db: Option<u32>, command: KeyCommand) -> EngineResult<KeyCommandResult> {
        self.applied.lock().unwrap().push(command);
        Ok(KeyCommandResult {
            outcome: CommandOutcome::Applied,
            duration_ms: 0.0,
        })
    }
}

#[derive(Default)]
struct FakeDriver {
    opened: AtomicUsize,
    sessions: Mutex<Vec<Arc<FakeSession>>>,
    cancelled: Mutex<Vec<String>>,
}

#[async_trait]
impl StoreDriver for FakeDriver {
    fn kind(&self) -> StoreKind {
        StoreKind::Resp
    }
    async fn diagnose(&self, _p: ConnectionProfile, _s: Secrets) -> Vec<DiagResult> {
        vec![]
    }
    async fn connect(&self, profile: ConnectionProfile, _s: Secrets) -> EngineResult<Arc<dyn StoreSession>> {
        let n = self.opened.fetch_add(1, Ordering::SeqCst);
        let s = Arc::new(FakeSession {
            id: format!("conn-{n}"),
            profile_id: profile.id,
            closed: AtomicBool::new(false),
            applied: Mutex::new(vec![]),
        });
        self.sessions.lock().unwrap().push(s.clone());
        Ok(s)
    }
    fn cancel(&self, request_id: &str) -> bool {
        self.cancelled.lock().unwrap().push(request_id.into());
        true
    }
}

fn app_with(driver: Arc<FakeDriver>) -> App {
    let mut app = App::new(Arc::new(ActivityLog::default()), Default::default());
    app.register(driver);
    app
}

fn profile() -> ConnectionProfile {
    ConnectionProfile::new_tcp("fake", "localhost", 1)
}

fn key(s: &str) -> Arg {
    Arg::Text { text: s.into() }
}

#[tokio::test]
async fn routes_key_commands_to_the_right_session() {
    let driver = Arc::new(FakeDriver::default());
    let app = app_with(driver.clone());
    let a = app.connect(profile(), Secrets::default()).await.unwrap();
    let b = app.connect(profile(), Secrets::default()).await.unwrap();
    assert_eq!(app.sessions().len(), 2);

    let r = app
        .key_apply("r1", &b.connection_id, None, KeyCommand::Delete { key: key("k") })
        .await
        .unwrap();
    assert_eq!(r.outcome, CommandOutcome::Applied);
    let sessions = driver.sessions.lock().unwrap().clone();
    assert!(sessions[0].applied.lock().unwrap().is_empty());
    assert_eq!(sessions[1].applied.lock().unwrap().len(), 1);

    let err = app
        .key_apply("r2", "missing", None, KeyCommand::Delete { key: key("k") })
        .await
        .unwrap_err();
    assert_eq!(err.kind, ErrorKind::NotConnected);

    assert!(app.disconnect(&a.connection_id));
    assert!(sessions[0].closed.load(Ordering::SeqCst));
    assert!(!app.disconnect(&a.connection_id), "already closed");
    assert_eq!(app.sessions().len(), 1);
}

#[tokio::test]
async fn features_the_store_lacks_are_refused_as_unsupported() {
    let app = app_with(Arc::new(FakeDriver::default()));
    let c = app.connect(profile(), Secrets::default()).await.unwrap().connection_id;

    let exec = app
        .exec(ExecRequest {
            request_id: "x".into(),
            connection_id: c.clone(),
            db: None,
            args: vec![key("PING")],
            timeout_ms: None,
            target: None,
        })
        .await
        .unwrap_err();
    assert_eq!(exec.kind, ErrorKind::Unsupported);
    assert_eq!(
        app.console_open(&c, None, None).await.unwrap_err().kind,
        ErrorKind::Unsupported
    );
    assert_eq!(
        app.pubsub_open(&c, None).await.unwrap_err().kind,
        ErrorKind::Unsupported
    );
    assert_eq!(app.topology(&c).await.unwrap_err().kind, ErrorKind::Unsupported);
    assert_eq!(app.monitor_stats(&c).await.unwrap_err().kind, ErrorKind::Unsupported);
    assert_eq!(
        app.command_stream_open(&c).await.unwrap_err().kind,
        ErrorKind::Unsupported
    );
    assert_eq!(app.catalog_current(&c).unwrap_err().kind, ErrorKind::Unsupported);

    // Ids nobody handed out are unknown, not routed somewhere by chance.
    assert_eq!(app.console_info("nope").unwrap_err().kind, ErrorKind::InvalidInput);
    assert!(!app.pubsub_close("nope"));
    assert!(!app.command_stream_close("nope"));
    assert!(app.compare_connection("nope").is_none());
    assert!(app.snapshot_progress("nope").is_none());
}

#[tokio::test]
async fn cancel_reaches_the_driver() {
    let driver = Arc::new(FakeDriver::default());
    let app = app_with(driver.clone());
    assert!(app.cancel("req-7"));
    assert_eq!(driver.cancelled.lock().unwrap().as_slice(), ["req-7"]);
}
