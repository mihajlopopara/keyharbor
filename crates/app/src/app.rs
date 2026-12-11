//! The application facade the desktop shell calls. It owns the open sessions,
//! picks the driver for a profile, routes every request to the session it
//! belongs to, and refuses features the session's store does not have.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, RwLock};

use kh_domain::bulk::{BulkPlan, BulkPlanRequest, BulkProgress, BulkReport, BulkRunRequest};
use kh_domain::catalog::{CommandCatalog, ServerCommands};
use kh_domain::command::{KeyCommand, KeyCommandResult};
use kh_domain::error::{EngineError, EngineResult, ErrorKind};
use kh_domain::keyspace::{KeyDetails, LoadRequest, ScanPage, ScanRequest};
use kh_domain::monitor::{ClientRow, CommandStat, CommandStreamPoll, ServerStats, SlowCommand};
use kh_domain::profile::{ConnectionProfile, Secrets};
use kh_domain::pubsub::PubSubPoll;
use kh_domain::raw::{ConsoleInfo, ExecRequest, ExecResponse, PipelineRequest, PipelineResponse};
use kh_domain::session::{DiagResult, SessionInfo};
use kh_domain::snapshot::{
    AutoSnapshotSettings, CaptureRequest, CompareKeysPage, CompareKeysRequest, CompareRequest, CompareSummary,
    JobProgress, KeyDiff, RestoreCounts, RestorePlan, RestorePlanKeysPage, RestorePlanKeysRequest, RestorePlanRequest,
    RestoreReport, RestoreRunRequest, RestoreSelectRequest, SnapshotSummary, UndoCaptureRequest, UndoCaptureResult,
};
use kh_domain::topology::TopologyInfo;
use kh_domain::value::Arg;

use crate::activity::ActivityLog;
use crate::persistence::CatalogCache;
use crate::ports::{StoreDriver, StoreKind, StoreSession};
use crate::profiles::{Profiles, SecretInput};
use crate::snapshot_files::SnapshotLibrary;

/// Things created on a session and addressed by their own id afterwards.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Handle {
    Console,
    PubSub,
    CommandStream,
    BulkPlan,
    Compare,
    RestorePlan,
}

pub struct App {
    drivers: HashMap<StoreKind, Arc<dyn StoreDriver>>,
    sessions: RwLock<HashMap<String, Arc<dyn StoreSession>>>,
    /// (kind, id) → connection id.
    handles: Mutex<HashMap<(Handle, String), String>>,
    pub activity: Arc<ActivityLog>,
    /// Snapshot files and the progress of every snapshot job.
    pub library: Arc<SnapshotLibrary>,
}

fn unsupported(what: &str) -> EngineError {
    EngineError::new(ErrorKind::Unsupported, format!("this store does not support {what}"))
}

fn unknown(what: &str, id: &str) -> EngineError {
    EngineError::new(ErrorKind::InvalidInput, format!("no {what} '{id}'"))
}

impl App {
    /// Store drivers must report into the same `activity` log and `library`.
    pub fn new(activity: Arc<ActivityLog>, library: Arc<SnapshotLibrary>) -> Self {
        App {
            drivers: HashMap::new(),
            sessions: RwLock::new(HashMap::new()),
            handles: Mutex::new(HashMap::new()),
            activity,
            library,
        }
    }

    pub fn register(&mut self, driver: Arc<dyn StoreDriver>) {
        self.drivers.insert(driver.kind(), driver);
    }

    fn driver_for(&self, profile: &ConnectionProfile) -> EngineResult<&Arc<dyn StoreDriver>> {
        self.drivers
            .get(&profile.kind)
            .ok_or_else(|| unsupported(&format!("connections to {:?} stores", profile.kind)))
    }

    pub fn session(&self, connection_id: &str) -> EngineResult<Arc<dyn StoreSession>> {
        self.sessions
            .read()
            .unwrap()
            .get(connection_id)
            .cloned()
            .ok_or_else(|| EngineError::new(ErrorKind::NotConnected, format!("no open connection '{connection_id}'")))
    }

    fn remember(&self, kind: Handle, id: &str, connection_id: &str) {
        self.handles
            .lock()
            .unwrap()
            .insert((kind, id.to_string()), connection_id.to_string());
    }

    fn forget(&self, kind: Handle, id: &str) {
        self.handles.lock().unwrap().remove(&(kind, id.to_string()));
    }

    fn connection_of(&self, kind: Handle, id: &str) -> Option<String> {
        self.handles.lock().unwrap().get(&(kind, id.to_string())).cloned()
    }

    fn session_of(&self, kind: Handle, id: &str, what: &str) -> EngineResult<Arc<dyn StoreSession>> {
        let c = self.connection_of(kind, id).ok_or_else(|| unknown(what, id))?;
        self.session(&c)
    }

    // ---- connections

    pub async fn diagnose(&self, profile: ConnectionProfile, secrets: Secrets) -> EngineResult<Vec<DiagResult>> {
        Ok(self.driver_for(&profile)?.diagnose(profile, secrets).await)
    }

    pub async fn connect(&self, profile: ConnectionProfile, secrets: Secrets) -> EngineResult<SessionInfo> {
        let session = self.driver_for(&profile)?.connect(profile, secrets).await?;
        let info = session
            .info()
            .ok_or_else(|| EngineError::new(ErrorKind::NotConnected, "the connection closed while opening"))?;
        self.sessions.write().unwrap().insert(session.id().to_string(), session);
        Ok(info)
    }

    /// Opens a saved profile with its stored secrets (typed ones win) and
    /// records that it was used.
    pub async fn open_profile(
        &self,
        profiles: &Profiles,
        profile_id: &str,
        input: SecretInput,
    ) -> EngineResult<SessionInfo> {
        let profile = profiles.get(profile_id).await?;
        let secrets = profiles.secrets_for(&profile, input).await?;
        let info = self.connect(profile, secrets).await?;
        // Only the "recently used" order depends on it.
        let _ = profiles.touch(profile_id).await;
        Ok(info)
    }

    /// Checks a (possibly unsaved) profile step by step.
    pub async fn test_profile(
        &self,
        profiles: &Profiles,
        profile: ConnectionProfile,
        input: SecretInput,
    ) -> EngineResult<Vec<DiagResult>> {
        let secrets = profiles.secrets_for(&profile, input).await?;
        self.diagnose(profile, secrets).await
    }

    pub fn disconnect(&self, connection_id: &str) -> bool {
        let Some(s) = self.sessions.write().unwrap().remove(connection_id) else {
            return false;
        };
        self.handles.lock().unwrap().retain(|_, c| c != connection_id);
        s.close()
    }

    pub fn sessions(&self) -> Vec<SessionInfo> {
        self.sessions
            .read()
            .unwrap()
            .values()
            .filter_map(|s| s.info())
            .collect()
    }

    pub fn cancel(&self, request_id: &str) -> bool {
        // Not `any`: every driver must see the request.
        self.drivers.values().fold(false, |hit, d| d.cancel(request_id) | hit)
    }

    // ---- keys

    pub async fn keys_scan(&self, req: ScanRequest) -> EngineResult<ScanPage> {
        self.session(&req.connection_id)?.keyspace().scan(req).await
    }

    pub async fn key_load(&self, req: LoadRequest) -> EngineResult<KeyDetails> {
        self.session(&req.connection_id)?.keyspace().load(req).await
    }

    pub async fn key_apply(
        &self,
        request_id: &str,
        connection_id: &str,
        db: Option<u32>,
        command: KeyCommand,
    ) -> EngineResult<KeyCommandResult> {
        self.session(connection_id)?
            .key_commands()
            .apply(request_id, db, command)
            .await
    }

    // ---- raw commands and consoles

    pub async fn exec(&self, req: ExecRequest) -> EngineResult<ExecResponse> {
        let s = self.session(&req.connection_id)?;
        s.raw().ok_or_else(|| unsupported("raw commands"))?.exec(req).await
    }

    pub async fn pipeline(&self, req: PipelineRequest) -> EngineResult<PipelineResponse> {
        let s = self.session(&req.connection_id)?;
        s.raw().ok_or_else(|| unsupported("raw commands"))?.pipeline(req).await
    }

    pub async fn exec_script(
        &self,
        request_id: &str,
        connection_id: &str,
        db: Option<u32>,
        text: &str,
    ) -> EngineResult<Vec<EngineResult<ExecResponse>>> {
        let s = self.session(connection_id)?;
        s.raw()
            .ok_or_else(|| unsupported("raw commands"))?
            .script(request_id, db, text)
            .await
    }

    pub async fn console_open(
        &self,
        connection_id: &str,
        db: Option<u32>,
        node: Option<String>,
    ) -> EngineResult<ConsoleInfo> {
        let s = self.session(connection_id)?;
        let info = s
            .console()
            .ok_or_else(|| unsupported("consoles"))?
            .open(db, node)
            .await?;
        self.remember(Handle::Console, &info.console_id, connection_id);
        Ok(info)
    }

    pub async fn console_exec(
        &self,
        console_id: &str,
        request_id: &str,
        args: Vec<Vec<u8>>,
        timeout_ms: Option<u32>,
    ) -> (EngineResult<ExecResponse>, bool) {
        let s = match self.session_of(Handle::Console, console_id, "console") {
            Ok(s) => s,
            Err(e) => return (Err(e), false),
        };
        match s.console() {
            Some(c) => c.exec(console_id, request_id, args, timeout_ms).await,
            None => (Err(unsupported("consoles")), false),
        }
    }

    pub fn console_info(&self, console_id: &str) -> EngineResult<ConsoleInfo> {
        let s = self.session_of(Handle::Console, console_id, "console")?;
        s.console().ok_or_else(|| unsupported("consoles"))?.info(console_id)
    }

    /// A command as the console shows it (secrets hidden by the store's rules).
    pub fn console_describe(&self, console_id: &str, args: &[Vec<u8>]) -> String {
        match self.session_of(Handle::Console, console_id, "console") {
            Ok(s) => match s.console() {
                Some(c) => c.describe(args),
                None => String::new(),
            },
            Err(_) => String::new(),
        }
    }

    pub fn console_close(&self, console_id: &str) -> bool {
        let Ok(s) = self.session_of(Handle::Console, console_id, "console") else {
            return false;
        };
        self.forget(Handle::Console, console_id);
        s.console().is_some_and(|c| c.close(console_id))
    }

    // ---- Pub/Sub

    pub async fn pubsub_open(&self, connection_id: &str, db: Option<u32>) -> EngineResult<String> {
        let s = self.session(connection_id)?;
        let id = s.pubsub().ok_or_else(|| unsupported("Pub/Sub"))?.open(db).await?;
        self.remember(Handle::PubSub, &id, connection_id);
        Ok(id)
    }

    pub async fn pubsub_subscribe(
        &self,
        id: &str,
        channels: Vec<Vec<u8>>,
        patterns: Vec<Vec<u8>>,
        subscribe: bool,
    ) -> EngineResult<()> {
        let s = self.session_of(Handle::PubSub, id, "subscription")?;
        s.pubsub()
            .ok_or_else(|| unsupported("Pub/Sub"))?
            .subscribe(id, channels, patterns, subscribe)
            .await
    }

    pub fn pubsub_poll(&self, id: &str, after_seq: f64, max: usize) -> EngineResult<PubSubPoll> {
        let s = self.session_of(Handle::PubSub, id, "subscription")?;
        s.pubsub()
            .ok_or_else(|| unsupported("Pub/Sub"))?
            .poll(id, after_seq, max)
    }

    pub fn pubsub_close(&self, id: &str) -> bool {
        let Ok(s) = self.session_of(Handle::PubSub, id, "subscription") else {
            return false;
        };
        self.forget(Handle::PubSub, id);
        s.pubsub().is_some_and(|p| p.close(id))
    }

    // ---- monitoring

    pub async fn monitor_stats(&self, connection_id: &str) -> EngineResult<ServerStats> {
        let s = self.session(connection_id)?;
        s.monitor().ok_or_else(|| unsupported("monitoring"))?.stats().await
    }

    pub async fn monitor_slow_log(&self, connection_id: &str, max: u32) -> EngineResult<Vec<SlowCommand>> {
        let s = self.session(connection_id)?;
        s.monitor()
            .ok_or_else(|| unsupported("monitoring"))?
            .slow_log(max)
            .await
    }

    pub async fn monitor_clients(&self, connection_id: &str) -> EngineResult<Vec<ClientRow>> {
        let s = self.session(connection_id)?;
        s.monitor().ok_or_else(|| unsupported("monitoring"))?.clients().await
    }

    pub async fn monitor_command_stats(&self, connection_id: &str) -> EngineResult<Vec<CommandStat>> {
        let s = self.session(connection_id)?;
        s.monitor()
            .ok_or_else(|| unsupported("monitoring"))?
            .command_stats()
            .await
    }

    pub async fn command_stream_open(&self, connection_id: &str) -> EngineResult<String> {
        let s = self.session(connection_id)?;
        let id = s
            .monitor()
            .ok_or_else(|| unsupported("monitoring"))?
            .stream_open()
            .await?;
        self.remember(Handle::CommandStream, &id, connection_id);
        Ok(id)
    }

    pub fn command_stream_poll(&self, id: &str, after_seq: f64, max: usize) -> EngineResult<CommandStreamPoll> {
        let s = self.session_of(Handle::CommandStream, id, "command stream")?;
        s.monitor()
            .ok_or_else(|| unsupported("monitoring"))?
            .stream_poll(id, after_seq, max)
    }

    pub fn command_stream_close(&self, id: &str) -> bool {
        let Ok(s) = self.session_of(Handle::CommandStream, id, "command stream") else {
            return false;
        };
        self.forget(Handle::CommandStream, id);
        s.monitor().is_some_and(|m| m.stream_close(id))
    }

    // ---- topology and command catalog

    pub async fn topology(&self, connection_id: &str) -> EngineResult<TopologyInfo> {
        let s = self.session(connection_id)?;
        s.topology().ok_or_else(|| unsupported("topology"))?.topology().await
    }

    pub async fn failover(&self, connection_id: &str) -> EngineResult<String> {
        let s = self.session(connection_id)?;
        s.topology().ok_or_else(|| unsupported("failover"))?.failover().await
    }

    /// The command catalog of a connection. Without `refresh`, the session's
    /// catalog (or the cached server data for this profile, server and
    /// version) is reused; with it, the server is asked again. When the
    /// server refuses, the built-in list is shown with a warning.
    pub async fn catalog(
        &self,
        connection_id: &str,
        refresh: bool,
        cache: Arc<dyn CatalogCache>,
    ) -> EngineResult<CommandCatalog> {
        if !refresh {
            if let Some(c) = self.catalog_current(connection_id)? {
                return Ok(c);
            }
        }
        let identity = self.catalog_identity(connection_id)?;
        let mut warnings = vec![];
        let cached: Option<ServerCommands> = match (&identity, refresh) {
            (Some(id), false) => {
                let (cache, id) = (cache.clone(), id.clone());
                tokio::task::spawn_blocking(move || cache.get(&id))
                    .await
                    .ok()
                    .and_then(|r| r.ok())
                    .flatten()
                    .and_then(|json| serde_json::from_str(&json).ok())
            }
            _ => None,
        };
        let (server, from_cache) = match cached {
            Some(c) => (Some(c), true),
            None => match self.catalog_fetch(connection_id).await {
                Ok(fresh) => {
                    if let Some(id) = identity {
                        let profile_id = id.split('|').next().unwrap_or_default().to_string();
                        let json = serde_json::to_string(&fresh)
                            .map_err(|e| EngineError::new(ErrorKind::Internal, e.to_string()))?;
                        // A cache write failure only costs a refetch next time.
                        let _ = tokio::task::spawn_blocking(move || cache.put(&id, &profile_id, &json)).await;
                    }
                    (Some(fresh), false)
                }
                Err(e) if matches!(e.kind, ErrorKind::NotConnected | ErrorKind::Cancelled) => return Err(e),
                Err(e) => {
                    warnings.push(format!(
                        "COMMAND failed ({}); showing KeyHarbor's built-in command list",
                        e.message
                    ));
                    (None, false)
                }
            },
        };
        self.catalog_build(connection_id, server, from_cache, warnings).await
    }

    pub fn catalog_current(&self, connection_id: &str) -> EngineResult<Option<CommandCatalog>> {
        let s = self.session(connection_id)?;
        s.catalog().ok_or_else(|| unsupported("a command catalog"))?.current()
    }

    pub fn catalog_identity(&self, connection_id: &str) -> EngineResult<Option<String>> {
        let s = self.session(connection_id)?;
        s.catalog().ok_or_else(|| unsupported("a command catalog"))?.identity()
    }

    pub async fn catalog_fetch(&self, connection_id: &str) -> EngineResult<ServerCommands> {
        let s = self.session(connection_id)?;
        s.catalog()
            .ok_or_else(|| unsupported("a command catalog"))?
            .fetch()
            .await
    }

    pub async fn catalog_build(
        &self,
        connection_id: &str,
        server: Option<ServerCommands>,
        from_cache: bool,
        warnings: Vec<String>,
    ) -> EngineResult<CommandCatalog> {
        let s = self.session(connection_id)?;
        s.catalog()
            .ok_or_else(|| unsupported("a command catalog"))?
            .build(server, from_cache, warnings)
            .await
    }

    // ---- bulk

    pub async fn bulk_plan(&self, req: BulkPlanRequest) -> EngineResult<BulkPlan> {
        let connection_id = req.connection_id.clone();
        let s = self.session(&connection_id)?;
        let plan = s.bulk().ok_or_else(|| unsupported("bulk actions"))?.plan(req).await?;
        self.remember(Handle::BulkPlan, &plan.plan_id, &connection_id);
        Ok(plan)
    }

    pub async fn bulk_run(&self, req: BulkRunRequest) -> EngineResult<BulkReport> {
        let s = self.session(&req.connection_id)?;
        s.bulk().ok_or_else(|| unsupported("bulk actions"))?.run(req).await
    }

    pub fn bulk_progress(&self, request_id: &str) -> Option<BulkProgress> {
        self.open_sessions()
            .iter()
            .find_map(|s| s.bulk().and_then(|b| b.progress(request_id)))
    }

    pub fn bulk_discard(&self, plan_id: &str) -> bool {
        let Ok(s) = self.session_of(Handle::BulkPlan, plan_id, "plan") else {
            return false;
        };
        self.forget(Handle::BulkPlan, plan_id);
        s.bulk().is_some_and(|b| b.discard(plan_id))
    }

    fn open_sessions(&self) -> Vec<Arc<dyn StoreSession>> {
        self.sessions.read().unwrap().values().cloned().collect()
    }

    // ---- snapshots that read or write a store

    pub async fn snapshot_capture(&self, req: CaptureRequest, dir: &Path) -> EngineResult<SnapshotSummary> {
        let s = self.session(&req.connection_id)?;
        s.snapshots()
            .ok_or_else(|| unsupported("snapshots"))?
            .capture(req, dir)
            .await
    }

    /// Progress of any snapshot job: on a session or on files only.
    pub fn snapshot_progress(&self, request_id: &str) -> Option<JobProgress> {
        self.library.snapshot_progress(request_id)
    }

    pub async fn undo_capture(
        &self,
        req: UndoCaptureRequest,
        settings: &AutoSnapshotSettings,
        dir: &Path,
    ) -> EngineResult<UndoCaptureResult> {
        let s = self.session(&req.connection_id)?;
        s.snapshots()
            .ok_or_else(|| unsupported("snapshots"))?
            .undo_capture(req, settings, dir)
            .await
    }

    pub async fn compare(&self, req: CompareRequest, path: &Path) -> EngineResult<CompareSummary> {
        let connection_id = req.connection_id.clone();
        let s = self.session(&connection_id)?;
        let summary = s
            .snapshots()
            .ok_or_else(|| unsupported("snapshots"))?
            .compare(req, path)
            .await?;
        self.remember(Handle::Compare, &summary.compare_id, &connection_id);
        Ok(summary)
    }

    /// The connection a compare result was made on; `None` once it is gone.
    pub fn compare_connection(&self, compare_id: &str) -> Option<String> {
        let s = self.session_of(Handle::Compare, compare_id, "compare result").ok()?;
        s.snapshots()?.compare_connection(compare_id)
    }

    pub fn compare_keys(&self, req: &CompareKeysRequest) -> EngineResult<CompareKeysPage> {
        let s = self.session_of(Handle::Compare, &req.compare_id, "compare result")?;
        s.snapshots().ok_or_else(|| unsupported("snapshots"))?.compare_keys(req)
    }

    pub async fn compare_key(&self, compare_id: &str, key: Arg) -> EngineResult<KeyDiff> {
        let s = self.session_of(Handle::Compare, compare_id, "compare result")?;
        s.snapshots()
            .ok_or_else(|| unsupported("snapshots"))?
            .compare_key(compare_id, key)
            .await
    }

    pub fn compare_discard(&self, compare_id: &str) -> bool {
        let Ok(s) = self.session_of(Handle::Compare, compare_id, "compare result") else {
            return false;
        };
        self.forget(Handle::Compare, compare_id);
        s.snapshots().is_some_and(|p| p.compare_discard(compare_id))
    }

    pub async fn restore_plan(&self, req: RestorePlanRequest, path: &Path) -> EngineResult<RestorePlan> {
        let connection_id = req.connection_id.clone();
        let s = self.session(&connection_id)?;
        let plan = s
            .snapshots()
            .ok_or_else(|| unsupported("snapshots"))?
            .restore_plan(req, path)
            .await?;
        self.remember(Handle::RestorePlan, &plan.plan_id, &connection_id);
        Ok(plan)
    }

    /// The connection a restore plan was made for; `None` once it is gone.
    pub fn restore_plan_connection(&self, plan_id: &str) -> Option<String> {
        let s = self.session_of(Handle::RestorePlan, plan_id, "restore plan").ok()?;
        s.snapshots()?.restore_plan_connection(plan_id)
    }

    pub fn restore_plan_keys(&self, req: &RestorePlanKeysRequest) -> EngineResult<RestorePlanKeysPage> {
        let s = self.session_of(Handle::RestorePlan, &req.plan_id, "restore plan")?;
        s.snapshots()
            .ok_or_else(|| unsupported("snapshots"))?
            .restore_plan_keys(req)
    }

    pub fn restore_select(&self, req: &RestoreSelectRequest) -> EngineResult<RestoreCounts> {
        let s = self.session_of(Handle::RestorePlan, &req.plan_id, "restore plan")?;
        s.snapshots()
            .ok_or_else(|| unsupported("snapshots"))?
            .restore_select(req)
    }

    pub async fn restore_run(&self, req: RestoreRunRequest) -> EngineResult<RestoreReport> {
        let s = self.session(&req.connection_id)?;
        s.snapshots()
            .ok_or_else(|| unsupported("snapshots"))?
            .restore_run(req)
            .await
    }

    pub fn restore_discard(&self, plan_id: &str) -> bool {
        let Ok(s) = self.session_of(Handle::RestorePlan, plan_id, "restore plan") else {
            return false;
        };
        self.forget(Handle::RestorePlan, plan_id);
        s.snapshots().is_some_and(|p| p.restore_discard(plan_id))
    }
}
