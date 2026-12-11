//! The RESP store adapter: implements the application's ports on top of the
//! engine. One `RespSession` per open connection; every capability is
//! available, since Redis has them all.

use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use kh_app::ports::{
    BulkPort, CatalogPort, ConsolePort, KeyCommandPort, KeyspacePort, MonitorPort, PubSubPort, RawCommandPort,
    SnapshotPort, StoreDriver, StoreKind, StoreSession, TopologyPort,
};

use crate::bulk::{BulkPlan, BulkPlanRequest, BulkProgress, BulkReport, BulkRunRequest};
use crate::command::{KeyCommand, KeyCommandResult};
use crate::commands::{CommandCatalog, ServerCommands};
use crate::conn::DiagResult;
use crate::console::ConsoleInfo;
use crate::error::EngineResult;
use crate::keyspace::{KeyDetails, LoadRequest, ScanPage, ScanRequest};
use crate::manager::{Engine, ExecRequest, ExecResponse, PipelineRequest, PipelineResponse, SessionInfo};
use crate::monitor::{ClientRow, CommandStat, CommandStreamPoll, ServerStats, SlowCommand};
use crate::profile::{ConnectionProfile, Secrets, Topology};
use crate::pubsub::PubSubPoll;
use crate::snapshot::{
    AutoSnapshotSettings, CaptureRequest, CompareKeysPage, CompareKeysRequest, CompareRequest, CompareSummary, KeyDiff,
    RestoreCounts, RestorePlan, RestorePlanKeysPage, RestorePlanKeysRequest, RestorePlanRequest, RestoreReport,
    RestoreRunRequest, RestoreSelectRequest, SnapshotSummary, UndoCaptureRequest, UndoCaptureResult,
};
use crate::topology::TopologyInfo;
use crate::value::Arg;

pub struct RespDriver {
    engine: Arc<Engine>,
}

impl RespDriver {
    pub fn new(engine: Arc<Engine>) -> Self {
        RespDriver { engine }
    }

    pub fn engine(&self) -> &Arc<Engine> {
        &self.engine
    }
}

#[async_trait]
impl StoreDriver for RespDriver {
    fn kind(&self) -> StoreKind {
        StoreKind::Resp
    }

    async fn diagnose(&self, profile: ConnectionProfile, secrets: Secrets) -> Vec<DiagResult> {
        if profile.topology != Topology::Standalone {
            return self.engine.diagnose_topology(profile, secrets).await;
        }
        crate::conn::diagnose(&profile, &secrets, &self.engine.known_hosts()).await
    }

    async fn connect(&self, profile: ConnectionProfile, secrets: Secrets) -> EngineResult<Arc<dyn StoreSession>> {
        let info = self.engine.connect(profile, secrets).await?;
        Ok(Arc::new(RespSession {
            engine: self.engine.clone(),
            id: info.connection_id,
        }))
    }

    fn cancel(&self, request_id: &str) -> bool {
        self.engine.cancel(request_id)
    }
}

pub struct RespSession {
    engine: Arc<Engine>,
    id: String,
}

impl StoreSession for RespSession {
    fn id(&self) -> &str {
        &self.id
    }

    fn info(&self) -> Option<SessionInfo> {
        self.engine.session_info(&self.id)
    }

    fn close(&self) -> bool {
        self.engine.disconnect(&self.id)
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
        Some(self)
    }

    fn pubsub(&self) -> Option<&dyn PubSubPort> {
        Some(self)
    }

    fn topology(&self) -> Option<&dyn TopologyPort> {
        Some(self)
    }

    fn catalog(&self) -> Option<&dyn CatalogPort> {
        Some(self)
    }

    fn bulk(&self) -> Option<&dyn BulkPort> {
        Some(self)
    }

    fn snapshots(&self) -> Option<&dyn SnapshotPort> {
        Some(self)
    }

    fn monitor(&self) -> Option<&dyn MonitorPort> {
        Some(self)
    }
}

#[async_trait]
impl KeyspacePort for RespSession {
    async fn scan(&self, req: ScanRequest) -> EngineResult<ScanPage> {
        self.engine.scan_page(req).await
    }

    async fn load(&self, req: LoadRequest) -> EngineResult<KeyDetails> {
        self.engine.load_key(req).await
    }
}

#[async_trait]
impl KeyCommandPort for RespSession {
    async fn apply(&self, request_id: &str, db: Option<u32>, command: KeyCommand) -> EngineResult<KeyCommandResult> {
        self.engine.apply_key_command(request_id, &self.id, db, command).await
    }
}

#[async_trait]
impl RawCommandPort for RespSession {
    async fn exec(&self, req: ExecRequest) -> EngineResult<ExecResponse> {
        self.engine.exec(req).await
    }

    async fn pipeline(&self, req: PipelineRequest) -> EngineResult<PipelineResponse> {
        self.engine.pipeline(req).await
    }

    async fn script(
        &self,
        request_id: &str,
        db: Option<u32>,
        text: &str,
    ) -> EngineResult<Vec<EngineResult<ExecResponse>>> {
        self.engine.exec_script(request_id, &self.id, db, text).await
    }
}

#[async_trait]
impl ConsolePort for RespSession {
    async fn open(&self, db: Option<u32>, node: Option<String>) -> EngineResult<ConsoleInfo> {
        self.engine.console_open(&self.id, db, node).await
    }

    async fn exec(
        &self,
        console_id: &str,
        request_id: &str,
        args: Vec<Vec<u8>>,
        timeout_ms: Option<u32>,
    ) -> (EngineResult<ExecResponse>, bool) {
        self.engine.console_exec(console_id, request_id, args, timeout_ms).await
    }

    fn info(&self, console_id: &str) -> EngineResult<ConsoleInfo> {
        self.engine.console_info(console_id)
    }

    fn close(&self, console_id: &str) -> bool {
        self.engine.console_close(console_id)
    }

    fn describe(&self, args: &[Vec<u8>]) -> String {
        crate::activity::redact(args)
    }
}

#[async_trait]
impl PubSubPort for RespSession {
    async fn open(&self, db: Option<u32>) -> EngineResult<String> {
        self.engine.pubsub_open(&self.id, db).await
    }

    async fn subscribe(
        &self,
        id: &str,
        channels: Vec<Vec<u8>>,
        patterns: Vec<Vec<u8>>,
        subscribe: bool,
    ) -> EngineResult<()> {
        self.engine.pubsub_subscribe(id, channels, patterns, subscribe).await
    }

    fn poll(&self, id: &str, after_seq: f64, max: usize) -> EngineResult<PubSubPoll> {
        self.engine.pubsub_poll(id, after_seq, max)
    }

    fn close(&self, id: &str) -> bool {
        self.engine.pubsub_close(id)
    }
}

#[async_trait]
impl MonitorPort for RespSession {
    async fn stats(&self) -> EngineResult<ServerStats> {
        self.engine.monitor_stats(&self.id).await
    }

    async fn slow_log(&self, max: u32) -> EngineResult<Vec<SlowCommand>> {
        self.engine.monitor_slow_log(&self.id, max).await
    }

    async fn clients(&self) -> EngineResult<Vec<ClientRow>> {
        self.engine.monitor_clients(&self.id).await
    }

    async fn command_stats(&self) -> EngineResult<Vec<CommandStat>> {
        self.engine.monitor_command_stats(&self.id).await
    }

    async fn stream_open(&self) -> EngineResult<String> {
        self.engine.command_stream_open(&self.id).await
    }

    fn stream_poll(&self, id: &str, after_seq: f64, max: usize) -> EngineResult<CommandStreamPoll> {
        self.engine.command_stream_poll(id, after_seq, max)
    }

    fn stream_close(&self, id: &str) -> bool {
        self.engine.command_stream_close(id)
    }
}

#[async_trait]
impl TopologyPort for RespSession {
    async fn topology(&self) -> EngineResult<TopologyInfo> {
        self.engine.topology(&self.id).await
    }

    async fn failover(&self) -> EngineResult<String> {
        self.engine.sentinel_failover(&self.id).await
    }
}

#[async_trait]
impl CatalogPort for RespSession {
    fn current(&self) -> EngineResult<Option<CommandCatalog>> {
        self.engine.current_catalog(&self.id)
    }

    fn identity(&self) -> EngineResult<Option<String>> {
        self.engine.catalog_identity(&self.id)
    }

    async fn fetch(&self) -> EngineResult<ServerCommands> {
        self.engine.fetch_server_commands(&self.id).await
    }

    async fn build(
        &self,
        server: Option<ServerCommands>,
        from_cache: bool,
        warnings: Vec<String>,
    ) -> EngineResult<CommandCatalog> {
        self.engine.build_catalog(&self.id, server, from_cache, warnings).await
    }
}

#[async_trait]
impl BulkPort for RespSession {
    async fn plan(&self, req: BulkPlanRequest) -> EngineResult<BulkPlan> {
        self.engine.bulk_plan(req).await
    }

    async fn run(&self, req: BulkRunRequest) -> EngineResult<BulkReport> {
        self.engine.bulk_run(req).await
    }

    fn progress(&self, request_id: &str) -> Option<BulkProgress> {
        self.engine.bulk_progress(request_id)
    }

    fn discard(&self, plan_id: &str) -> bool {
        self.engine.bulk_discard(plan_id)
    }
}

#[async_trait]
impl SnapshotPort for RespSession {
    async fn capture(&self, req: CaptureRequest, dir: &Path) -> EngineResult<SnapshotSummary> {
        self.engine.snapshot_capture(req, dir).await
    }

    async fn undo_capture(
        &self,
        req: UndoCaptureRequest,
        settings: &AutoSnapshotSettings,
        dir: &Path,
    ) -> EngineResult<UndoCaptureResult> {
        self.engine.undo_capture(req, settings, dir).await
    }

    async fn compare(&self, req: CompareRequest, path: &Path) -> EngineResult<CompareSummary> {
        self.engine.snapshot_compare(req, path).await
    }

    fn compare_keys(&self, req: &CompareKeysRequest) -> EngineResult<CompareKeysPage> {
        self.engine.compare_keys(req)
    }

    async fn compare_key(&self, compare_id: &str, key: Arg) -> EngineResult<KeyDiff> {
        self.engine.compare_key(compare_id, key).await
    }

    fn compare_discard(&self, compare_id: &str) -> bool {
        self.engine.compare_discard(compare_id)
    }

    fn compare_connection(&self, compare_id: &str) -> Option<String> {
        self.engine.compare_connection(compare_id)
    }

    async fn restore_plan(&self, req: RestorePlanRequest, path: &Path) -> EngineResult<RestorePlan> {
        self.engine.restore_plan(req, path).await
    }

    fn restore_plan_keys(&self, req: &RestorePlanKeysRequest) -> EngineResult<RestorePlanKeysPage> {
        self.engine.restore_plan_keys(req)
    }

    fn restore_select(&self, req: &RestoreSelectRequest) -> EngineResult<RestoreCounts> {
        self.engine.restore_select(req)
    }

    async fn restore_run(&self, req: RestoreRunRequest) -> EngineResult<RestoreReport> {
        self.engine.restore_run(req).await
    }

    fn restore_discard(&self, plan_id: &str) -> bool {
        self.engine.restore_discard(plan_id)
    }

    fn restore_plan_connection(&self, plan_id: &str) -> Option<String> {
        self.engine.restore_plan_connection(plan_id)
    }
}
