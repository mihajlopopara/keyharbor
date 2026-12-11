//! Ports: what the application needs from a store, as traits. Each store kind
//! implements them in its own adapter crate (Redis-compatible stores in
//! kh-resp). Every session supports browsing keys and key commands; every
//! other capability is an optional port, and a store that lacks it returns
//! `None`, so the UI can leave that feature out.

use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use kh_domain::bulk::{BulkPlan, BulkPlanRequest, BulkProgress, BulkReport, BulkRunRequest};
use kh_domain::catalog::{CommandCatalog, ServerCommands};
use kh_domain::command::{KeyCommand, KeyCommandResult};
use kh_domain::error::EngineResult;
use kh_domain::keyspace::{KeyDetails, LoadRequest, ScanPage, ScanRequest};
use kh_domain::monitor::{ClientRow, CommandStat, CommandStreamPoll, ServerStats, SlowCommand};
use kh_domain::profile::{ConnectionProfile, Secrets};
use kh_domain::pubsub::PubSubPoll;
use kh_domain::raw::{ConsoleInfo, ExecRequest, ExecResponse, PipelineRequest, PipelineResponse};
use kh_domain::session::{DiagResult, SessionInfo};
use kh_domain::snapshot::{
    AutoSnapshotSettings, CaptureRequest, CompareKeysPage, CompareKeysRequest, CompareRequest, CompareSummary, KeyDiff,
    RestoreCounts, RestorePlan, RestorePlanKeysPage, RestorePlanKeysRequest, RestorePlanRequest, RestoreReport,
    RestoreRunRequest, RestoreSelectRequest, SnapshotSummary, UndoCaptureRequest, UndoCaptureResult,
};
use kh_domain::topology::TopologyInfo;
use kh_domain::value::Arg;

pub use kh_domain::profile::StoreKind;

/// Opens sessions for one store kind (Strategy; looked up in the registry).
#[async_trait]
pub trait StoreDriver: Send + Sync {
    fn kind(&self) -> StoreKind;

    /// Step-by-step connection check, without opening a session.
    async fn diagnose(&self, profile: ConnectionProfile, secrets: Secrets) -> Vec<DiagResult>;

    async fn connect(&self, profile: ConnectionProfile, secrets: Secrets) -> EngineResult<Arc<dyn StoreSession>>;

    /// Requests cancellation of a running request (and its `#n` children).
    fn cancel(&self, request_id: &str) -> bool;
}

/// One open connection. Required ports are plain getters; optional ones are
/// `None` when the store has no such feature.
pub trait StoreSession: Send + Sync {
    fn id(&self) -> &str;
    /// Current state and server facts; `None` once closed.
    fn info(&self) -> Option<SessionInfo>;
    /// Closes the session and everything opened on it (consoles,
    /// subscriptions, plans, running requests).
    fn close(&self) -> bool;

    fn keyspace(&self) -> &dyn KeyspacePort;
    fn key_commands(&self) -> &dyn KeyCommandPort;

    fn raw(&self) -> Option<&dyn RawCommandPort>;
    fn console(&self) -> Option<&dyn ConsolePort>;
    fn pubsub(&self) -> Option<&dyn PubSubPort>;
    fn topology(&self) -> Option<&dyn TopologyPort>;
    fn catalog(&self) -> Option<&dyn CatalogPort>;
    fn bulk(&self) -> Option<&dyn BulkPort>;
    fn snapshots(&self) -> Option<&dyn SnapshotPort>;
    fn monitor(&self) -> Option<&dyn MonitorPort>;
}

#[async_trait]
pub trait KeyspacePort: Send + Sync {
    async fn scan(&self, req: ScanRequest) -> EngineResult<ScanPage>;
    async fn load(&self, req: LoadRequest) -> EngineResult<KeyDetails>;
}

#[async_trait]
pub trait KeyCommandPort: Send + Sync {
    async fn apply(&self, request_id: &str, db: Option<u32>, command: KeyCommand) -> EngineResult<KeyCommandResult>;
}

/// Commands in the store's own syntax, as typed by the user.
#[async_trait]
pub trait RawCommandPort: Send + Sync {
    async fn exec(&self, req: ExecRequest) -> EngineResult<ExecResponse>;
    async fn pipeline(&self, req: PipelineRequest) -> EngineResult<PipelineResponse>;
    /// Runs a multi-line script, one command per line.
    async fn script(
        &self,
        request_id: &str,
        db: Option<u32>,
        text: &str,
    ) -> EngineResult<Vec<EngineResult<ExecResponse>>>;
}

/// Isolated interactive sessions (own connection: transactions, blocking
/// commands, selected database).
#[async_trait]
pub trait ConsolePort: Send + Sync {
    async fn open(&self, db: Option<u32>, node: Option<String>) -> EngineResult<ConsoleInfo>;
    /// Runs one command; the flag tells whether the console is still usable.
    async fn exec(
        &self,
        console_id: &str,
        request_id: &str,
        args: Vec<Vec<u8>>,
        timeout_ms: Option<u32>,
    ) -> (EngineResult<ExecResponse>, bool);
    fn info(&self, console_id: &str) -> EngineResult<ConsoleInfo>;
    fn close(&self, console_id: &str) -> bool;
    /// One command as shown in the console history, with secrets hidden.
    fn describe(&self, args: &[Vec<u8>]) -> String;
}

#[async_trait]
pub trait PubSubPort: Send + Sync {
    async fn open(&self, db: Option<u32>) -> EngineResult<String>;
    async fn subscribe(
        &self,
        id: &str,
        channels: Vec<Vec<u8>>,
        patterns: Vec<Vec<u8>>,
        subscribe: bool,
    ) -> EngineResult<()>;
    fn poll(&self, id: &str, after_seq: f64, max: usize) -> EngineResult<PubSubPoll>;
    fn close(&self, id: &str) -> bool;
}

#[async_trait]
pub trait TopologyPort: Send + Sync {
    async fn topology(&self) -> EngineResult<TopologyInfo>;
    /// Starts a failover of a replicated deployment; returns a status text.
    async fn failover(&self) -> EngineResult<String>;
}

/// What the server is doing: counters, slow commands, clients and the live
/// command stream.
#[async_trait]
pub trait MonitorPort: Send + Sync {
    /// One reading of the server's counters; polled, so it stays out of the
    /// activity log.
    async fn stats(&self) -> EngineResult<ServerStats>;
    /// Slowest-logged commands, newest first.
    async fn slow_log(&self, max: u32) -> EngineResult<Vec<SlowCommand>>;
    async fn clients(&self) -> EngineResult<Vec<ClientRow>>;
    async fn command_stats(&self) -> EngineResult<Vec<CommandStat>>;
    /// Starts streaming every command the server runs. It slows the server
    /// down while open.
    async fn stream_open(&self) -> EngineResult<String>;
    fn stream_poll(&self, id: &str, after_seq: f64, max: usize) -> EngineResult<CommandStreamPoll>;
    fn stream_close(&self, id: &str) -> bool;
}

/// The server's command catalog (specs, docs, permissions).
#[async_trait]
pub trait CatalogPort: Send + Sync {
    fn current(&self) -> EngineResult<Option<CommandCatalog>>;
    /// Cache key for this server build; `None` when it can't be told apart.
    fn identity(&self) -> EngineResult<Option<String>>;
    async fn fetch(&self) -> EngineResult<ServerCommands>;
    async fn build(
        &self,
        server: Option<ServerCommands>,
        from_cache: bool,
        warnings: Vec<String>,
    ) -> EngineResult<CommandCatalog>;
}

/// Bulk delete / expire by pattern: an exact plan first, then the run.
#[async_trait]
pub trait BulkPort: Send + Sync {
    async fn plan(&self, req: BulkPlanRequest) -> EngineResult<BulkPlan>;
    async fn run(&self, req: BulkRunRequest) -> EngineResult<BulkReport>;
    fn progress(&self, request_id: &str) -> Option<BulkProgress>;
    fn discard(&self, plan_id: &str) -> bool;
}

/// Snapshot work that reads or writes this store.
#[async_trait]
pub trait SnapshotPort: Send + Sync {
    /// Progress is reported to the application's snapshot library.
    async fn capture(&self, req: CaptureRequest, dir: &Path) -> EngineResult<SnapshotSummary>;
    async fn undo_capture(
        &self,
        req: UndoCaptureRequest,
        settings: &AutoSnapshotSettings,
        dir: &Path,
    ) -> EngineResult<UndoCaptureResult>;

    async fn compare(&self, req: CompareRequest, path: &Path) -> EngineResult<CompareSummary>;
    fn compare_keys(&self, req: &CompareKeysRequest) -> EngineResult<CompareKeysPage>;
    async fn compare_key(&self, compare_id: &str, key: Arg) -> EngineResult<KeyDiff>;
    fn compare_discard(&self, compare_id: &str) -> bool;
    /// The connection a compare result belongs to; `None` once it is gone.
    fn compare_connection(&self, compare_id: &str) -> Option<String>;

    async fn restore_plan(&self, req: RestorePlanRequest, path: &Path) -> EngineResult<RestorePlan>;
    fn restore_plan_keys(&self, req: &RestorePlanKeysRequest) -> EngineResult<RestorePlanKeysPage>;
    fn restore_select(&self, req: &RestoreSelectRequest) -> EngineResult<RestoreCounts>;
    async fn restore_run(&self, req: RestoreRunRequest) -> EngineResult<RestoreReport>;
    fn restore_discard(&self, plan_id: &str) -> bool;
    /// The connection a restore plan belongs to; `None` once it is gone.
    fn restore_plan_connection(&self, plan_id: &str) -> Option<String>;
}
