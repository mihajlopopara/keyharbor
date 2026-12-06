//! Tauri shell: IPC commands, window ownership checks, startup.
//! Thin IPC layer over `kh-app`; this file is also the composition root that
//! registers the store drivers (`kh-resp`). Persistence is `kh-storage`.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use kh_app::activity::ActivityEntry;
use kh_app::activity::ActivityLog;
use kh_app::snapshot_files as snap;
use kh_app::snapshot_files::SnapshotLibrary;
use kh_app::App;
use kh_domain::bulk::{BulkPlan, BulkPlanRequest, BulkProgress, BulkReport, BulkRunRequest};
use kh_domain::catalog::{CommandCatalog, ServerCommands};
use kh_domain::keyspace::{KeyDetails, LoadRequest, ScanPage, ScanRequest};
use kh_domain::profile::{ConnectionProfile, Secrets};
use kh_domain::pubsub::PubSubPoll;
use kh_domain::raw::{ConsoleInfo, ExecRequest, ExecResponse, PipelineRequest, PipelineResponse};
use kh_domain::session::{DiagResult, SessionInfo};
use kh_domain::snapshot::{
    CaptureRequest, CompareKeysPage, CompareKeysRequest, CompareRequest, CompareSummary, ExportFormat, ExportReport,
    ExportRequest, FileStatus, ImportResult, ImportStart, JobProgress, KeyDiff, RebuildReport, RestoreCounts,
    RestorePlan, RestorePlanKeysPage, RestorePlanKeysRequest, RestorePlanRequest, RestoreReport, RestoreRunRequest,
    RestoreSelectRequest, SnapshotHeader, SnapshotKeyDetails, SnapshotKeysPage, SnapshotKeysRequest, SnapshotKind,
    SnapshotListFilter, SnapshotSettings, SnapshotSummary, SnapshotValueRequest, UndoCaptureRequest, UndoCaptureResult,
};
use kh_domain::topology::{NodeTarget, TopologyInfo};
use kh_domain::value::Arg;
use kh_domain::{EngineError, ErrorKind};
use kh_resp::driver::RespDriver;
use kh_resp::Engine;
use kh_storage::{SavedScript, SecretKind, SecretStatus, SecretStore, Store, StoredProfile, SystemKeyring};
use serde::Serialize;
use tauri::{Manager, State, WebviewWindow};
use ts_rs::TS;

const MAIN_WINDOW: &str = "main";

pub struct AppState {
    /// Every store operation goes through the application facade.
    app: Arc<App>,
    store: Arc<Store>,
    secrets: Arc<SecretStore>,
    /// connection id -> owning window label.
    owners: Mutex<HashMap<String, String>>,
    data_dir: String,
    /// `<app data>/snapshots`: the snapshot library (0700).
    snap_dir: PathBuf,
    /// Import request id → file picked in the native open dialog (never from the webview).
    pending_imports: Mutex<HashMap<String, PathBuf>>,
}

type CmdResult<T> = Result<T, EngineError>;

fn internal(e: impl std::fmt::Display) -> EngineError {
    EngineError::new(ErrorKind::Internal, e.to_string())
}

fn storage_err(e: kh_storage::StorageError) -> EngineError {
    match e {
        kh_storage::StorageError::NotFound(_) | kh_storage::StorageError::Invalid(_) => {
            EngineError::new(ErrorKind::InvalidInput, e.to_string())
        }
        _ => internal(e),
    }
}

fn require_main(window: &WebviewWindow) -> CmdResult<()> {
    if window.label() == MAIN_WINDOW {
        Ok(())
    } else {
        Err(EngineError::new(
            ErrorKind::InvalidInput,
            "command not allowed from this window",
        ))
    }
}

impl AppState {
    fn check_owner(&self, window: &WebviewWindow, connection_id: &str) -> CmdResult<()> {
        match self.owners.lock().unwrap().get(connection_id) {
            Some(owner) if owner == window.label() => Ok(()),
            Some(_) => Err(EngineError::new(
                ErrorKind::InvalidInput,
                "connection belongs to another window",
            )),
            None => Err(EngineError::new(
                ErrorKind::NotConnected,
                format!("no open connection '{connection_id}'"),
            )),
        }
    }

    /// Run blocking SQLite / keyring work off the async runtime.
    async fn blocking<T: Send + 'static>(
        &self,
        f: impl FnOnce(Arc<Store>, Arc<SecretStore>) -> CmdResult<T> + Send + 'static,
    ) -> CmdResult<T> {
        let (s, k) = (self.store.clone(), self.secrets.clone());
        tokio::task::spawn_blocking(move || f(s, k)).await.map_err(internal)?
    }
}

#[derive(Serialize, TS)]
#[ts(export)]
pub struct AppInfo {
    pub version: String,
    pub data_dir: String,
    pub os: String,
    pub schema_version: f64,
}

#[tauri::command]
async fn app_info(window: WebviewWindow, state: State<'_, AppState>) -> CmdResult<AppInfo> {
    require_main(&window)?;
    let v = state.blocking(|s, _| s.schema_version().map_err(storage_err)).await?;
    Ok(AppInfo {
        version: env!("CARGO_PKG_VERSION").into(),
        data_dir: state.data_dir.clone(),
        os: std::env::consts::OS.into(),
        schema_version: v as f64,
    })
}

#[tauri::command]
async fn profiles_list(window: WebviewWindow, state: State<'_, AppState>) -> CmdResult<Vec<StoredProfile>> {
    require_main(&window)?;
    state.blocking(|s, _| s.list_profiles().map_err(storage_err)).await
}

/// Save a profile. `password`: `None` = leave stored secret untouched,
/// `Some("")` = remove it, `Some(pw)` = store it (OS store if `remember`).
#[tauri::command]
async fn profile_save(
    window: WebviewWindow,
    state: State<'_, AppState>,
    mut profile: ConnectionProfile,
    password: Option<String>,
    remember: bool,
    ssh_secret: Option<String>,
    sentinel_password: Option<String>,
) -> CmdResult<Option<SecretStatus>> {
    require_main(&window)?;
    state
        .blocking(move |s, k| {
            if let Some(sec) = sentinel_password.as_deref().filter(|x| !x.is_empty()) {
                k.set(&profile.id, SecretKind::SentinelPassword, sec, remember);
                profile.sentinel.has_password = true;
            }
            if let Some(sec) = ssh_secret.as_deref().filter(|x| !x.is_empty()) {
                let kind = match profile.ssh.auth {
                    kh_domain::profile::SshAuth::Key => SecretKind::SshKeyPassphrase,
                    _ => SecretKind::SshPassword,
                };
                k.set(&profile.id, kind, sec, remember);
                profile.ssh.has_secret = true;
            }
            let status = match password.as_deref() {
                None => None,
                Some("") => {
                    k.delete_all(&profile.id).map_err(storage_err)?;
                    profile.has_password = false;
                    None
                }
                Some(pw) => {
                    profile.has_password = true;
                    Some(k.set(&profile.id, SecretKind::Password, pw, remember))
                }
            };
            s.save_profile(&profile).map_err(storage_err)?;
            Ok(status)
        })
        .await
}

#[tauri::command]
async fn profile_delete(window: WebviewWindow, state: State<'_, AppState>, id: String) -> CmdResult<bool> {
    require_main(&window)?;
    state
        .blocking(move |s, k| {
            // Keyring failures must not keep a deleted profile alive; report them instead.
            let deleted = s.delete_profile(&id).map_err(storage_err)?;
            if let Err(e) = k.delete_all(&id) {
                tracing::warn!(profile = %id, "could not remove stored secrets: {e}");
            }
            Ok(deleted)
        })
        .await
}

#[tauri::command]
async fn profile_duplicate(
    window: WebviewWindow,
    state: State<'_, AppState>,
    id: String,
) -> CmdResult<ConnectionProfile> {
    require_main(&window)?;
    state
        .blocking(move |s, _| s.duplicate_profile(&id).map_err(storage_err))
        .await
}

#[derive(Serialize, TS)]
#[ts(export)]
pub struct ParsedUri {
    pub profile: ConnectionProfile,
    /// Password found in the URI. Returned once so the form can hold it; it is
    /// only persisted through `profile_save`.
    pub password: Option<String>,
}

#[tauri::command]
fn profile_from_uri(window: WebviewWindow, name: String, uri: String) -> CmdResult<ParsedUri> {
    require_main(&window)?;
    let (profile, password) =
        ConnectionProfile::from_uri(&name, &uri).map_err(|e| EngineError::new(ErrorKind::InvalidInput, e))?;
    Ok(ParsedUri { profile, password })
}

#[tauri::command]
async fn profiles_export(window: WebviewWindow, state: State<'_, AppState>, ids: Vec<String>) -> CmdResult<String> {
    require_main(&window)?;
    state
        .blocking(move |s, _| s.export_profiles(&ids).map_err(storage_err))
        .await
}

#[tauri::command]
async fn profiles_import(
    window: WebviewWindow,
    state: State<'_, AppState>,
    json: String,
) -> CmdResult<Vec<ConnectionProfile>> {
    require_main(&window)?;
    state
        .blocking(move |s, _| {
            s.import_profiles(&json)
                .map_err(|e| EngineError::new(ErrorKind::InvalidInput, e.to_string()))
        })
        .await
}

async fn secrets_for(
    state: &AppState,
    profile: &ConnectionProfile,
    override_pw: Option<String>,
    override_ssh: Option<String>,
    trust_host_key: Option<String>,
) -> CmdResult<Secrets> {
    let id = profile.id.clone();
    let need_pw = override_pw.is_none() && profile.has_password;
    let ssh_kind = match profile.ssh.auth {
        kh_domain::profile::SshAuth::Key => SecretKind::SshKeyPassphrase,
        _ => SecretKind::SshPassword,
    };
    let need_ssh = profile.ssh.enabled && override_ssh.is_none() && profile.ssh.has_secret;
    let need_sentinel = profile.topology == kh_domain::profile::Topology::Sentinel && profile.sentinel.has_password;
    let (stored_pw, stored_ssh, stored_sentinel) = state
        .blocking(move |_, k| {
            let pw = if need_pw {
                k.get(&id, SecretKind::Password).map_err(storage_err)?
            } else {
                None
            };
            let ssh = if need_ssh {
                k.get(&id, ssh_kind).map_err(storage_err)?
            } else {
                None
            };
            let sen = if need_sentinel {
                k.get(&id, SecretKind::SentinelPassword).map_err(storage_err)?
            } else {
                None
            };
            Ok((pw, ssh, sen))
        })
        .await?;
    if need_pw && stored_pw.is_none() {
        return Err(EngineError::new(
            ErrorKind::Auth,
            "password is not stored for this profile; enter it to connect",
        ));
    }
    Ok(Secrets {
        password: override_pw.or(stored_pw),
        ssh_secret: override_ssh.or(stored_ssh),
        sentinel_password: stored_sentinel,
        ssh_accept_host_key: trust_host_key,
        ..Default::default()
    })
}

#[tauri::command]
async fn connection_test(
    window: WebviewWindow,
    state: State<'_, AppState>,
    profile: ConnectionProfile,
    password: Option<String>,
    ssh_secret: Option<String>,
    trust_host_key: Option<String>,
    sentinel_password: Option<String>,
) -> CmdResult<Vec<DiagResult>> {
    require_main(&window)?;
    let mut secrets = secrets_for(&state, &profile, password, ssh_secret, trust_host_key).await?;
    if let Some(sp) = sentinel_password.filter(|x| !x.is_empty()) {
        secrets.sentinel_password = Some(sp);
    }
    state.app.diagnose(profile, secrets).await
}

#[tauri::command]
async fn connection_open(
    window: WebviewWindow,
    state: State<'_, AppState>,
    profile_id: String,
    password: Option<String>,
    trust_host_key: Option<String>,
) -> CmdResult<SessionInfo> {
    require_main(&window)?;
    let pid = profile_id.clone();
    let profile = state
        .blocking(move |s, _| s.get_profile(&pid).map_err(storage_err))
        .await?;
    let secrets = secrets_for(&state, &profile, password, None, trust_host_key).await?;
    let info = state.app.connect(profile, secrets).await?;
    state
        .owners
        .lock()
        .unwrap()
        .insert(info.connection_id.clone(), window.label().to_string());
    let _ = state
        .blocking(move |s, _| s.touch_profile(&profile_id).map_err(storage_err))
        .await;
    Ok(info)
}

#[tauri::command]
fn connection_close(window: WebviewWindow, state: State<'_, AppState>, connection_id: String) -> CmdResult<bool> {
    state.check_owner(&window, &connection_id)?;
    state.owners.lock().unwrap().remove(&connection_id);
    Ok(state.app.disconnect(&connection_id))
}

#[tauri::command]
fn connections_list(window: WebviewWindow, state: State<'_, AppState>) -> CmdResult<Vec<SessionInfo>> {
    let owners = state.owners.lock().unwrap().clone();
    Ok(state
        .app
        .sessions()
        .into_iter()
        .filter(|s| owners.get(&s.connection_id).is_some_and(|o| o == window.label()))
        .collect())
}

#[tauri::command]
async fn exec(window: WebviewWindow, state: State<'_, AppState>, req: ExecRequest) -> CmdResult<ExecResponse> {
    state.check_owner(&window, &req.connection_id)?;
    state.app.exec(req).await
}

#[tauri::command]
async fn pipeline(
    window: WebviewWindow,
    state: State<'_, AppState>,
    req: PipelineRequest,
) -> CmdResult<PipelineResponse> {
    state.check_owner(&window, &req.connection_id)?;
    state.app.pipeline(req).await
}

#[tauri::command]
async fn keys_scan(window: WebviewWindow, state: State<'_, AppState>, req: ScanRequest) -> CmdResult<ScanPage> {
    state.check_owner(&window, &req.connection_id)?;
    state.app.keys_scan(req).await
}

#[tauri::command]
async fn key_load(window: WebviewWindow, state: State<'_, AppState>, req: LoadRequest) -> CmdResult<KeyDetails> {
    state.check_owner(&window, &req.connection_id)?;
    state.app.key_load(req).await
}

#[derive(Serialize, TS)]
#[serde(tag = "status", rename_all = "snake_case")]
#[ts(export)]
pub enum ScriptItem {
    Ok { response: ExecResponse },
    Err { error: EngineError },
}

#[tauri::command]
async fn exec_script(
    window: WebviewWindow,
    state: State<'_, AppState>,
    request_id: String,
    connection_id: String,
    db: Option<u32>,
    text: String,
) -> CmdResult<Vec<ScriptItem>> {
    state.check_owner(&window, &connection_id)?;
    let results = state.app.exec_script(&request_id, &connection_id, db, &text).await?;
    Ok(results
        .into_iter()
        .map(|r| match r {
            Ok(response) => ScriptItem::Ok { response },
            Err(error) => ScriptItem::Err { error },
        })
        .collect())
}

#[tauri::command]
fn cancel(window: WebviewWindow, state: State<'_, AppState>, request_id: String) -> CmdResult<bool> {
    require_main(&window)?;
    Ok(state.app.cancel(&request_id))
}

/// UI settings only (layout, theme); never secrets.
#[tauri::command]
async fn settings_get(
    window: WebviewWindow,
    state: State<'_, AppState>,
    key: String,
) -> CmdResult<Option<serde_json::Value>> {
    require_main(&window)?;
    state
        .blocking(move |s, _| s.get_setting(&key).map_err(storage_err))
        .await
}

#[tauri::command]
async fn settings_set(
    window: WebviewWindow,
    state: State<'_, AppState>,
    key: String,
    value: serde_json::Value,
) -> CmdResult<()> {
    require_main(&window)?;
    if !key.starts_with("ui.") {
        return Err(EngineError::new(
            ErrorKind::InvalidInput,
            "only ui.* settings can be written from the UI",
        ));
    }
    state
        .blocking(move |s, _| s.set_setting(&key, &value).map_err(storage_err))
        .await
}

fn own(state: &AppState, window: &WebviewWindow, id: &str) {
    state
        .owners
        .lock()
        .unwrap()
        .insert(id.to_string(), window.label().to_string());
}

#[tauri::command]
async fn console_open(
    window: WebviewWindow,
    state: State<'_, AppState>,
    connection_id: String,
    db: Option<u32>,
    node: Option<String>,
) -> CmdResult<ConsoleInfo> {
    state.check_owner(&window, &connection_id)?;
    let info = state.app.console_open(&connection_id, db, node).await?;
    own(&state, &window, &info.console_id);
    Ok(info)
}

#[derive(Serialize, TS)]
#[ts(export)]
pub struct ConsoleItem {
    pub command: String,
    pub result: ScriptItem,
    /// The console connection was re-created before or by this command.
    pub reset: bool,
}

#[derive(Serialize, TS)]
#[ts(export)]
pub struct ConsoleRun {
    pub items: Vec<ConsoleItem>,
    pub info: ConsoleInfo,
}

/// Runs console text line by line on the console's own session.
#[tauri::command]
async fn console_exec(
    window: WebviewWindow,
    state: State<'_, AppState>,
    console_id: String,
    request_id: String,
    text: String,
    connection_id: String,
    fan_out: Option<NodeTarget>,
) -> CmdResult<ConsoleRun> {
    state.check_owner(&window, &console_id)?;
    state.check_owner(&window, &connection_id)?;
    let cmds = kh_domain::parser::parse(&text).map_err(|e| EngineError::new(ErrorKind::InvalidInput, e.to_string()))?;
    let mut items = Vec::with_capacity(cmds.len());
    for (i, args) in cmds.into_iter().enumerate() {
        let command = state.app.console_describe(&console_id, &args);
        // Cluster fan-out (all primaries / all nodes) runs on the shared cluster
        // connection with results per node; everything else on the console session.
        let (r, reset) = match &fan_out {
            Some(t @ (NodeTarget::AllPrimaries | NodeTarget::AllNodes)) => (
                state
                    .app
                    .exec(ExecRequest {
                        request_id: format!("{request_id}#{i}"),
                        connection_id: connection_id.clone(),
                        db: Some(0),
                        args: args.iter().map(|a| Arg::from_bytes(a)).collect(),
                        timeout_ms: None,
                        target: Some(t.clone()),
                    })
                    .await,
                false,
            ),
            _ => {
                state
                    .app
                    .console_exec(&console_id, &format!("{request_id}#{i}"), args, None)
                    .await
            }
        };
        let stop = matches!(&r, Err(e) if matches!(e.kind, ErrorKind::OutcomeUnknown | ErrorKind::Network | ErrorKind::NotConnected | ErrorKind::Cancelled | ErrorKind::Timeout));
        items.push(ConsoleItem {
            command,
            result: match r {
                Ok(response) => ScriptItem::Ok { response },
                Err(error) => ScriptItem::Err { error },
            },
            reset,
        });
        if stop {
            break;
        }
    }
    Ok(ConsoleRun {
        items,
        info: state.app.console_info(&console_id)?,
    })
}

#[tauri::command]
fn console_close(window: WebviewWindow, state: State<'_, AppState>, console_id: String) -> CmdResult<bool> {
    state.check_owner(&window, &console_id)?;
    state.owners.lock().unwrap().remove(&console_id);
    Ok(state.app.console_close(&console_id))
}

#[tauri::command]
async fn pubsub_open(window: WebviewWindow, state: State<'_, AppState>, connection_id: String) -> CmdResult<String> {
    state.check_owner(&window, &connection_id)?;
    let id = state.app.pubsub_open(&connection_id, None).await?;
    own(&state, &window, &id);
    Ok(id)
}

fn args_bytes(a: Vec<Arg>) -> CmdResult<Vec<Vec<u8>>> {
    a.into_iter()
        .map(|x| {
            x.into_bytes()
                .map_err(|e| EngineError::new(ErrorKind::InvalidInput, e.to_string()))
        })
        .collect()
}

#[tauri::command]
async fn pubsub_subscribe(
    window: WebviewWindow,
    state: State<'_, AppState>,
    pubsub_id: String,
    channels: Vec<Arg>,
    patterns: Vec<Arg>,
    subscribe: bool,
) -> CmdResult<()> {
    state.check_owner(&window, &pubsub_id)?;
    state
        .app
        .pubsub_subscribe(&pubsub_id, args_bytes(channels)?, args_bytes(patterns)?, subscribe)
        .await
}

#[tauri::command]
fn pubsub_poll(
    window: WebviewWindow,
    state: State<'_, AppState>,
    pubsub_id: String,
    after_seq: f64,
) -> CmdResult<PubSubPoll> {
    state.check_owner(&window, &pubsub_id)?;
    state.app.pubsub_poll(&pubsub_id, after_seq, 2000)
}

#[tauri::command]
fn pubsub_close(window: WebviewWindow, state: State<'_, AppState>, pubsub_id: String) -> CmdResult<bool> {
    state.check_owner(&window, &pubsub_id)?;
    state.owners.lock().unwrap().remove(&pubsub_id);
    Ok(state.app.pubsub_close(&pubsub_id))
}

#[tauri::command]
async fn topology(window: WebviewWindow, state: State<'_, AppState>, connection_id: String) -> CmdResult<TopologyInfo> {
    state.check_owner(&window, &connection_id)?;
    state.app.topology(&connection_id).await
}

#[tauri::command]
async fn sentinel_failover(
    window: WebviewWindow,
    state: State<'_, AppState>,
    connection_id: String,
) -> CmdResult<String> {
    state.check_owner(&window, &connection_id)?;
    state.app.failover(&connection_id).await
}

/// Preview of a bulk operation: every key matching the pattern (stored as a plan).
#[tauri::command]
async fn bulk_plan(window: WebviewWindow, state: State<'_, AppState>, req: BulkPlanRequest) -> CmdResult<BulkPlan> {
    state.check_owner(&window, &req.connection_id)?;
    state.app.bulk_plan(req).await
}

/// Runs an action on the keys of a plan (once). Cancel with `cancel(request_id)`.
#[tauri::command]
async fn bulk_run(window: WebviewWindow, state: State<'_, AppState>, req: BulkRunRequest) -> CmdResult<BulkReport> {
    state.check_owner(&window, &req.connection_id)?;
    state.app.bulk_run(req).await
}

#[tauri::command]
fn bulk_progress(
    window: WebviewWindow,
    state: State<'_, AppState>,
    request_id: String,
) -> CmdResult<Option<BulkProgress>> {
    require_main(&window)?;
    Ok(state.app.bulk_progress(&request_id))
}

#[tauri::command]
fn bulk_discard(window: WebviewWindow, state: State<'_, AppState>, plan_id: String) -> CmdResult<bool> {
    require_main(&window)?;
    Ok(state.app.bulk_discard(&plan_id))
}

/// Command catalog of an open connection. Without `refresh`, the session's
/// catalog (or the cached server data for this profile/server/version) is
/// reused; with it, `COMMAND`/`COMMAND DOCS` are fetched again.
#[tauri::command]
async fn catalog_get(
    window: WebviewWindow,
    state: State<'_, AppState>,
    connection_id: String,
    refresh: bool,
) -> CmdResult<CommandCatalog> {
    state.check_owner(&window, &connection_id)?;
    let app = state.app.clone();
    if !refresh {
        if let Some(c) = app.catalog_current(&connection_id)? {
            return Ok(c);
        }
    }
    let identity = app.catalog_identity(&connection_id)?;
    let mut warnings = vec![];
    let cached: Option<ServerCommands> = match (&identity, refresh) {
        (Some(id), false) => {
            let id = id.clone();
            state
                .blocking(move |s, _| s.catalog_get(&id).map_err(storage_err))
                .await
                .ok()
                .flatten()
                .and_then(|json| serde_json::from_str(&json).ok())
        }
        _ => None,
    };
    let (server, from_cache) = match cached {
        Some(c) => (Some(c), true),
        None => match app.catalog_fetch(&connection_id).await {
            Ok(fresh) => {
                if let Some(id) = identity {
                    let profile_id = id.split('|').next().unwrap_or_default().to_string();
                    let json = serde_json::to_string(&fresh).map_err(internal)?;
                    // A cache write failure only costs a refetch next time.
                    let _ = state
                        .blocking(move |s, _| s.catalog_put(&id, &profile_id, &json).map_err(storage_err))
                        .await;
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
    app.catalog_build(&connection_id, server, from_cache, warnings).await
}

#[tauri::command]
fn activity_since(
    window: WebviewWindow,
    state: State<'_, AppState>,
    connection_id: Option<String>,
    after_seq: f64,
) -> CmdResult<Vec<ActivityEntry>> {
    require_main(&window)?;
    Ok(state.app.activity.since(after_seq, connection_id.as_deref(), 2000))
}

#[tauri::command]
async fn scripts_list(window: WebviewWindow, state: State<'_, AppState>) -> CmdResult<Vec<SavedScript>> {
    require_main(&window)?;
    state.blocking(|s, _| s.list_scripts().map_err(storage_err)).await
}

#[tauri::command]
async fn script_save(window: WebviewWindow, state: State<'_, AppState>, script: SavedScript) -> CmdResult<SavedScript> {
    require_main(&window)?;
    state
        .blocking(move |s, _| s.save_script(&script).map_err(storage_err))
        .await
}

#[tauri::command]
async fn script_delete(window: WebviewWindow, state: State<'_, AppState>, id: String) -> CmdResult<bool> {
    require_main(&window)?;
    state
        .blocking(move |s, _| s.delete_script(&id).map_err(storage_err))
        .await
}

// ------------------------------------------------------------------ snapshots
//
// No snapshot command takes a path from the webview: files live in
// the snapshot folder under names the index holds, and export/import paths
// come from native dialogs opened here, in Rust. The webview only ever sees
// display strings.

/// The library file of an index entry. File names are checked to be plain
/// names inside the snapshot folder.
fn snapshot_file(state: &AppState, s: &SnapshotSummary) -> CmdResult<PathBuf> {
    let n = &s.file_name;
    if n.is_empty() || n.contains('/') || n.contains('\\') || n.contains("..") {
        return Err(EngineError::new(
            ErrorKind::Internal,
            "invalid snapshot file name in the index",
        ));
    }
    Ok(state.snap_dir.join(n))
}

async fn snapshot_entry(state: &AppState, id: String) -> CmdResult<SnapshotSummary> {
    state
        .blocking(move |s, _| s.snapshot_get(&id).map_err(storage_err))
        .await?
        .ok_or_else(|| EngineError::new(ErrorKind::InvalidInput, "this snapshot is no longer in the library"))
}

/// Fills the fields that depend on this machine (file present, profile exists).
fn with_local_status(state: &AppState, mut s: SnapshotSummary, profiles: &HashSet<String>) -> SnapshotSummary {
    s.file_status = match snapshot_file(state, &s) {
        Ok(p) if p.is_file() => FileStatus::Ok,
        _ => FileStatus::Missing,
    };
    s.source_profile_exists = profiles.contains(&s.source_profile_id);
    s
}

async fn profile_ids(state: &AppState) -> CmdResult<HashSet<String>> {
    Ok(state
        .blocking(|s, _| s.list_profiles().map_err(storage_err))
        .await?
        .into_iter()
        .map(|p| p.profile.id)
        .collect())
}

async fn run_blocking<T: Send + 'static>(f: impl FnOnce() -> CmdResult<T> + Send + 'static) -> CmdResult<T> {
    tokio::task::spawn_blocking(f).await.map_err(internal)?
}

#[tauri::command]
async fn snapshot_list(
    window: WebviewWindow,
    state: State<'_, AppState>,
    filter: SnapshotListFilter,
) -> CmdResult<Vec<SnapshotSummary>> {
    require_main(&window)?;
    let profiles = profile_ids(&state).await?;
    let rows = state
        .blocking(move |s, _| {
            s.snapshot_list(filter.profile_id.as_deref(), filter.kind)
                .map_err(storage_err)
        })
        .await?;
    Ok(rows
        .into_iter()
        .map(|r| with_local_status(&state, r, &profiles))
        .collect())
}

#[tauri::command]
async fn snapshot_open(window: WebviewWindow, state: State<'_, AppState>, id: String) -> CmdResult<SnapshotHeader> {
    require_main(&window)?;
    let profiles = profile_ids(&state).await?;
    let row = with_local_status(&state, snapshot_entry(&state, id).await?, &profiles);
    let path = snapshot_file(&state, &row)?;
    if row.file_status == FileStatus::Missing {
        return Err(EngineError {
            kind: ErrorKind::InvalidInput,
            code: Some("SNAP_FILE_MISSING".into()),
            message: format!("The snapshot file is missing: {}", path.display()),
        });
    }
    let p = path.clone();
    let info = run_blocking(move || snap::read_file_info(&p)).await?;
    Ok(snap::header_dto(row, &info, 0, path.display().to_string()))
}

#[tauri::command]
async fn snapshot_keys(
    window: WebviewWindow,
    state: State<'_, AppState>,
    req: SnapshotKeysRequest,
) -> CmdResult<SnapshotKeysPage> {
    require_main(&window)?;
    let path = snapshot_file(&state, &snapshot_entry(&state, req.snapshot_id.clone()).await?)?;
    let library = state.app.library.clone();
    run_blocking(move || library.snapshot_keys(&path, &req)).await
}

#[tauri::command]
async fn snapshot_value(
    window: WebviewWindow,
    state: State<'_, AppState>,
    req: SnapshotValueRequest,
) -> CmdResult<SnapshotKeyDetails> {
    require_main(&window)?;
    let path = snapshot_file(&state, &snapshot_entry(&state, req.snapshot_id.clone()).await?)?;
    let library = state.app.library.clone();
    run_blocking(move || library.snapshot_value(&path, &req)).await
}

#[tauri::command]
async fn snapshot_rename(
    window: WebviewWindow,
    state: State<'_, AppState>,
    id: String,
    name: String,
) -> CmdResult<SnapshotSummary> {
    require_main(&window)?;
    let name = name.trim().to_string();
    if name.is_empty() || name.chars().count() > 200 {
        return Err(EngineError::new(
            ErrorKind::InvalidInput,
            "Enter a name (at most 200 characters).",
        ));
    }
    let profiles = profile_ids(&state).await?;
    let row = state
        .blocking(move |s, _| {
            s.snapshot_update(&id, |x| {
                x.name = name;
                Ok(())
            })
            .map_err(storage_err)
        })
        .await?;
    Ok(with_local_status(&state, row, &profiles))
}

#[tauri::command]
async fn snapshot_set_note(
    window: WebviewWindow,
    state: State<'_, AppState>,
    id: String,
    note: Option<String>,
) -> CmdResult<SnapshotSummary> {
    require_main(&window)?;
    let note = note.filter(|n| !n.trim().is_empty());
    if note.as_ref().is_some_and(|n| n.chars().count() > 2000) {
        return Err(EngineError::new(
            ErrorKind::InvalidInput,
            "The note is limited to 2,000 characters.",
        ));
    }
    let profiles = profile_ids(&state).await?;
    let row = state
        .blocking(move |s, _| {
            s.snapshot_update(&id, |x| {
                x.note = note;
                Ok(())
            })
            .map_err(storage_err)
        })
        .await?;
    Ok(with_local_status(&state, row, &profiles))
}

/// Removes the file and the index row; with a missing file, the row only.
#[tauri::command]
async fn snapshot_delete(window: WebviewWindow, state: State<'_, AppState>, id: String) -> CmdResult<bool> {
    require_main(&window)?;
    let row = match state
        .blocking({
            let id = id.clone();
            move |s, _| s.snapshot_get(&id).map_err(storage_err)
        })
        .await?
    {
        Some(r) => r,
        None => return Ok(false),
    };
    let path = snapshot_file(&state, &row)?;
    state.app.library.snapshot_forget(&path);
    match std::fs::remove_file(&path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(internal(format!("cannot delete {}: {e}", path.display()))),
    }
    state
        .blocking(move |s, _| s.snapshot_delete(&id).map_err(storage_err))
        .await
}

/// Reads every snapshot file in the folder again and replaces the index.
/// Names, notes and the imported flag of entries that still exist are kept.
#[tauri::command]
async fn snapshot_rebuild_index(window: WebviewWindow, state: State<'_, AppState>) -> CmdResult<RebuildReport> {
    require_main(&window)?;
    let old: HashMap<String, SnapshotSummary> = state
        .blocking(|s, _| s.snapshot_list(None, None).map_err(storage_err))
        .await?
        .into_iter()
        .map(|r| (r.id.clone(), r))
        .collect();
    let dir = state.snap_dir.clone();
    let (rows, skipped) = run_blocking(move || {
        let mut rows: Vec<SnapshotSummary> = vec![];
        let mut seen = HashSet::new();
        let mut skipped = 0u64;
        let entries = std::fs::read_dir(&dir).map_err(|e| internal(format!("cannot read {}: {e}", dir.display())))?;
        for ent in entries.flatten() {
            let path = ent.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()).map(str::to_owned) else {
                continue;
            };
            if !name.ends_with(".khsnap") || !path.is_file() {
                continue;
            }
            // The same full validation as an import: the folder may
            // hold files that were copied in by hand.
            let valid = std::fs::File::open(&path)
                .ok()
                .and_then(|f| kh_domain::snapshot::format::validate(std::io::BufReader::new(f), |_| true).ok());
            if valid.is_none() {
                skipped += 1;
                continue;
            }
            let (info, hash) = match snap::read_file_info(&path).and_then(|i| Ok((i, snap::file_sha256(&path)?))) {
                Ok(x) => x,
                Err(_) => {
                    skipped += 1;
                    continue;
                }
            };
            let mut row = snap::summary_from_file(&info, &name, &hash);
            // Imported files may have been given a new id (the file name).
            let stem = name.trim_end_matches(".khsnap");
            if uuid::Uuid::parse_str(stem).is_ok() {
                row.id = stem.to_string();
            }
            if !seen.insert(row.id.clone()) {
                skipped += 1;
                continue;
            }
            if let Some(o) = old.get(&row.id) {
                row.name = o.name.clone();
                row.note = o.note.clone();
                row.imported = o.imported;
            }
            rows.push(row);
        }
        Ok((rows, skipped))
    })
    .await?;
    let n = rows.len();
    state
        .blocking(move |s, _| s.snapshot_replace_all(&rows).map_err(storage_err))
        .await?;
    Ok(RebuildReport {
        snapshots: n as f64,
        skipped_files: skipped as f64,
    })
}

/// Opens the snapshot folder in the system file manager (Rust picks the path).
#[tauri::command]
fn snapshot_reveal_folder(window: WebviewWindow, state: State<'_, AppState>) -> CmdResult<()> {
    require_main(&window)?;
    snap::ensure_private_dir(&state.snap_dir)?;
    #[cfg(target_os = "macos")]
    let mut c = std::process::Command::new("open");
    #[cfg(target_os = "windows")]
    let mut c = std::process::Command::new("explorer");
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut c = std::process::Command::new("xdg-open");
    let mut child = c
        .arg(&state.snap_dir)
        .spawn()
        .map_err(|e| internal(format!("cannot open the file manager: {e}")))?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

async fn load_snapshot_settings(state: &AppState) -> CmdResult<SnapshotSettings> {
    let (auto, usage) = state
        .blocking(|s, _| {
            Ok((
                s.snapshot_settings().map_err(storage_err)?,
                s.snapshot_usage().map_err(storage_err)?,
            ))
        })
        .await?;
    Ok(SnapshotSettings {
        auto,
        folder_display: state.snap_dir.display().to_string(),
        usage,
    })
}

#[tauri::command]
async fn snapshot_settings_get(window: WebviewWindow, state: State<'_, AppState>) -> CmdResult<SnapshotSettings> {
    require_main(&window)?;
    load_snapshot_settings(&state).await
}

/// Validated against the hard limits here; folder and usage are ignored.
#[tauri::command]
async fn snapshot_settings_set(
    window: WebviewWindow,
    state: State<'_, AppState>,
    settings: SnapshotSettings,
) -> CmdResult<SnapshotSettings> {
    require_main(&window)?;
    settings
        .auto
        .validate()
        .map_err(|e| EngineError::new(ErrorKind::InvalidInput, e))?;
    let auto = settings.auto;
    state
        .blocking(move |s, _| s.set_snapshot_settings(&auto).map_err(storage_err))
        .await?;
    // Lowered limits apply at once (the Settings dialog asks first).
    apply_retention(&state, String::new()).await;
    load_snapshot_settings(&state).await
}

/// Captures into the library. Returns when complete or stopped (Stop =
/// `cancel(request_id)`; a stop while listing returns `cancelled`, nothing saved).
#[tauri::command]
async fn snapshot_capture(
    window: WebviewWindow,
    state: State<'_, AppState>,
    req: CaptureRequest,
) -> CmdResult<SnapshotSummary> {
    state.check_owner(&window, &req.connection_id)?;
    let mut summary = state.app.snapshot_capture(req, &state.snap_dir).await?;
    summary.source_profile_exists = true;
    let row = summary.clone();
    let path = snapshot_file(&state, &row)?;
    if let Err(e) = state
        .blocking(move |s, _| s.snapshot_put(&row).map_err(storage_err))
        .await
    {
        let _ = std::fs::remove_file(&path);
        return Err(e);
    }
    Ok(summary)
}

#[tauri::command]
fn snapshot_progress(
    window: WebviewWindow,
    state: State<'_, AppState>,
    request_id: String,
) -> CmdResult<Option<JobProgress>> {
    require_main(&window)?;
    Ok(state.app.snapshot_progress(&request_id))
}

/// A file name for the save dialog: the snapshot name without characters
/// that file systems refuse.
fn suggested_name(name: &str, ext: &str) -> String {
    let clean: String = name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || " -_.".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect::<String>()
        .trim()
        .chars()
        .take(80)
        .collect();
    let base = if clean.trim_matches(['.', '_', ' ']).is_empty() {
        "snapshot".to_string()
    } else {
        clean
    };
    format!("{base}.{ext}")
}

/// Exports a snapshot. Rust opens the native save dialog; `None` = cancelled there.
#[tauri::command]
async fn snapshot_export(
    window: WebviewWindow,
    state: State<'_, AppState>,
    req: ExportRequest,
) -> CmdResult<Option<ExportReport>> {
    use tauri_plugin_dialog::DialogExt;
    require_main(&window)?;
    if req.strip_source {
        return Err(EngineError::new(
            ErrorKind::Unsupported,
            "Removing source details on export is not available yet",
        ));
    }
    let row = snapshot_entry(&state, req.snapshot_id.clone()).await?;
    let src = snapshot_file(&state, &row)?;
    if !src.is_file() {
        return Err(EngineError::new(
            ErrorKind::InvalidInput,
            "The snapshot file is missing",
        ));
    }
    let (ext, label) = match req.format {
        ExportFormat::Khsnap => ("khsnap", "KeyHarbor snapshot"),
        ExportFormat::Resp => ("resp", "Redis commands for redis-cli --pipe"),
        ExportFormat::Ndjson => ("ndjson", "NDJSON"),
    };
    let (tx, rx) = tokio::sync::oneshot::channel();
    window
        .dialog()
        .file()
        .set_parent(&window)
        .set_title("Export snapshot")
        .set_file_name(suggested_name(&row.name, ext))
        .add_filter(label, &[ext])
        .save_file(move |p| {
            let _ = tx.send(p);
        });
    let Some(picked) = rx.await.map_err(internal)? else {
        return Ok(None);
    };
    let out = picked.into_path().map_err(internal)?;
    let report = state
        .app
        .library
        .snapshot_export(
            &req.request_id,
            src,
            out,
            req.format,
            req.resp_level,
            Some(row.file_hash),
        )
        .await?;
    Ok(Some(report))
}

/// Opens the native open dialog. `None` = cancelled. The file is checked by
/// `snapshot_import_wait(request_id)` (progress: `snapshot_progress`, stop: `cancel`).
#[tauri::command]
async fn snapshot_import(window: WebviewWindow, state: State<'_, AppState>) -> CmdResult<Option<ImportStart>> {
    use tauri_plugin_dialog::DialogExt;
    require_main(&window)?;
    let (tx, rx) = tokio::sync::oneshot::channel();
    window
        .dialog()
        .file()
        .set_parent(&window)
        .set_title("Import snapshot")
        .add_filter("KeyHarbor snapshot", &["khsnap"])
        .pick_file(move |p| {
            let _ = tx.send(p);
        });
    let Some(picked) = rx.await.map_err(internal)? else {
        return Ok(None);
    };
    let path = picked.into_path().map_err(internal)?;
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let request_id = uuid::Uuid::new_v4().to_string();
    state.pending_imports.lock().unwrap().insert(request_id.clone(), path);
    Ok(Some(ImportStart { request_id, file_name }))
}

/// Validates the picked file completely, then adds it to the library (or
/// reports a duplicate / refusal). Never writes to Redis.
#[tauri::command]
async fn snapshot_import_wait(
    window: WebviewWindow,
    state: State<'_, AppState>,
    request_id: String,
) -> CmdResult<ImportResult> {
    require_main(&window)?;
    let path = state
        .pending_imports
        .lock()
        .unwrap()
        .remove(&request_id)
        .ok_or_else(|| EngineError::new(ErrorKind::InvalidInput, "no import is waiting under this id"))?;
    // Copied first, and the copy is what gets checked and kept; it removes
    // itself on every early return below.
    let copy = match state
        .app
        .library
        .snapshot_import_copy(&request_id, path, &state.snap_dir)
        .await
    {
        Ok(c) => c,
        Err(e) => {
            return match snap::export::refusal_of(&e) {
                Some(r) => Ok(ImportResult::Refused(r)),
                None => Err(e),
            }
        }
    };
    let v = &copy.validated;
    let profiles = profile_ids(&state).await?;
    let hash = v.file_hash.clone();
    if let Some(dup) = state
        .blocking(move |s, _| s.snapshot_by_hash(&hash).map_err(storage_err))
        .await?
    {
        return Ok(ImportResult::DuplicateOf(Box::new(with_local_status(
            &state, dup, &profiles,
        ))));
    }
    let mut id = v.header.snapshot_id.clone();
    let taken = {
        let id = id.clone();
        state
            .blocking(move |s, _| s.snapshot_get(&id).map_err(storage_err))
            .await?
    };
    if uuid::Uuid::parse_str(&id).is_err() || taken.is_some() || state.snap_dir.join(format!("{id}.khsnap")).exists() {
        id = uuid::Uuid::new_v4().to_string();
    }
    let file_name = format!("{id}.khsnap");
    let dest = state.snap_dir.join(&file_name);
    copy.commit(&dest)?;
    let info = snap::FileInfo {
        minor: v.minor,
        header: v.header.clone(),
        summary: v.summary.clone(),
        key_count: v.trailer.key_count,
        skipped_count: v.trailer.skipped_count,
        size: v.size,
    };
    let mut row = snap::summary_from_file(&info, &file_name, &v.file_hash);
    row.id = id;
    row.imported = true;
    // An imported file is never an undo copy of this machine: it must not
    // enable Undo mode (absent markers become deletions) nor take part in
    // the automatic retention (a far-future creation time would evict real undo copies).
    row.kind = SnapshotKind::Manual;
    let put = row.clone();
    if let Err(e) = state
        .blocking(move |s, _| s.snapshot_put(&put).map_err(storage_err))
        .await
    {
        let _ = std::fs::remove_file(&dest);
        return Err(e);
    }
    let row = with_local_status(&state, row, &profiles);
    Ok(ImportResult::Added(Box::new(snap::header_dto(
        row,
        &info,
        v.unknown_record_kinds,
        dest.display().to_string(),
    ))))
}

// ---- Compare, restore, undo. Plans and compares live in
// the engine, bound to the connection they read; every call checks that the
// calling window owns that connection.

/// Library entry and file of a snapshot (refused when the file is missing).
async fn snapshot_source(state: &AppState, id: String) -> CmdResult<(SnapshotSummary, PathBuf)> {
    let row = snapshot_entry(state, id).await?;
    let path = snapshot_file(state, &row)?;
    if !path.is_file() {
        return Err(EngineError {
            kind: ErrorKind::InvalidInput,
            code: Some("SNAP_FILE_MISSING".into()),
            message: format!("The snapshot file is missing: {}", path.display()),
        });
    }
    Ok((row, path))
}

fn check_owner_of(
    state: &AppState,
    window: &WebviewWindow,
    connection_id: Option<String>,
    what: &str,
) -> CmdResult<()> {
    match connection_id {
        Some(c) => state.check_owner(window, &c),
        None => Err(EngineError::new(
            ErrorKind::InvalidInput,
            format!("this {what} is no longer available (discarded, already run or its connection was closed)"),
        )),
    }
}

/// Snapshot vs live. Progress: `snapshot_progress`; Stop: `cancel`
/// (partial results are kept and marked stopped).
#[tauri::command]
async fn snapshot_compare(
    window: WebviewWindow,
    state: State<'_, AppState>,
    req: CompareRequest,
) -> CmdResult<CompareSummary> {
    state.check_owner(&window, &req.connection_id)?;
    let (row, path) = snapshot_source(&state, req.snapshot_id.clone()).await?;
    state
        .app
        .library
        .snapshot_verify(&req.request_id, &path, &row.file_hash)
        .await?;
    state.app.compare(req, &path).await
}

#[tauri::command]
fn compare_keys(
    window: WebviewWindow,
    state: State<'_, AppState>,
    req: CompareKeysRequest,
) -> CmdResult<CompareKeysPage> {
    check_owner_of(
        &state,
        &window,
        state.app.compare_connection(&req.compare_id),
        "compare",
    )?;
    state.app.compare_keys(&req)
}

#[tauri::command]
async fn compare_key(
    window: WebviewWindow,
    state: State<'_, AppState>,
    compare_id: String,
    key: Arg,
) -> CmdResult<KeyDiff> {
    check_owner_of(&state, &window, state.app.compare_connection(&compare_id), "compare")?;
    state.app.compare_key(&compare_id, key).await
}

#[tauri::command]
fn compare_discard(window: WebviewWindow, state: State<'_, AppState>, compare_id: String) -> CmdResult<bool> {
    match state.app.compare_connection(&compare_id) {
        Some(c) => state.check_owner(&window, &c)?,
        None => return Ok(false),
    }
    Ok(state.app.compare_discard(&compare_id))
}

/// Builds the exact restore plan. Undo mode (`undo_of`) only for
/// an automatic snapshot, restoring itself.
#[tauri::command]
async fn restore_plan(
    window: WebviewWindow,
    state: State<'_, AppState>,
    req: RestorePlanRequest,
) -> CmdResult<RestorePlan> {
    state.check_owner(&window, &req.connection_id)?;
    if let Some(o) = &req.only {
        check_owner_of(&state, &window, state.app.compare_connection(&o.compare_id), "compare")?;
    }
    let (row, path) = snapshot_source(&state, req.snapshot_id.clone()).await?;
    if let Some(u) = &req.undo_of {
        if u != &req.snapshot_id || row.kind != SnapshotKind::Automatic {
            return Err(EngineError::new(
                ErrorKind::InvalidInput,
                "Undo restores an automatic snapshot (undo copy) onto where the change happened",
            ));
        }
    }
    state
        .app
        .library
        .snapshot_verify(&req.request_id, &path, &row.file_hash)
        .await?;
    state.app.restore_plan(req, &path).await
}

#[tauri::command]
fn restore_plan_keys(
    window: WebviewWindow,
    state: State<'_, AppState>,
    req: RestorePlanKeysRequest,
) -> CmdResult<RestorePlanKeysPage> {
    check_owner_of(
        &state,
        &window,
        state.app.restore_plan_connection(&req.plan_id),
        "preview",
    )?;
    state.app.restore_plan_keys(&req)
}

#[tauri::command]
fn restore_select(
    window: WebviewWindow,
    state: State<'_, AppState>,
    req: RestoreSelectRequest,
) -> CmdResult<RestoreCounts> {
    check_owner_of(
        &state,
        &window,
        state.app.restore_plan_connection(&req.plan_id),
        "preview",
    )?;
    state.app.restore_select(&req)
}

/// Runs the plan once. Progress: `snapshot_progress`
/// (phase `writing`); Stop: `cancel` (between batches).
#[tauri::command]
async fn restore_run(
    window: WebviewWindow,
    state: State<'_, AppState>,
    req: RestoreRunRequest,
) -> CmdResult<RestoreReport> {
    state.check_owner(&window, &req.connection_id)?;
    if let Some(id) = &req.undo_snapshot_id {
        snapshot_entry(&state, id.clone()).await?;
    }
    state.app.restore_run(req).await
}

#[tauri::command]
fn restore_discard(window: WebviewWindow, state: State<'_, AppState>, plan_id: String) -> CmdResult<bool> {
    match state.app.restore_plan_connection(&plan_id) {
        Some(c) => state.check_owner(&window, &c)?,
        None => return Ok(false),
    }
    Ok(state.app.restore_discard(&plan_id))
}

/// Deletes the automatic snapshots beyond the retention limits (never `keep_id`).
async fn apply_retention(state: &AppState, keep_id: String) {
    let dir = state.snap_dir.clone();
    let r = state
        .blocking(move |s, _| {
            let a = s.snapshot_settings().map_err(storage_err)?;
            s.snapshot_enforce_retention(&dir, a.keep_count, a.keep_bytes, Some(&keep_id))
                .map_err(storage_err)
        })
        .await;
    match r {
        Ok(removed) => {
            for x in removed {
                state.app.library.snapshot_forget(&state.snap_dir.join(&x.file_name));
            }
        }
        Err(e) => tracing::warn!("snapshot retention: {}", e.message),
    }
}

/// Saves the undo copy before a destructive operation: call it
/// before `bulk_run`, a key delete (`UNLINK` via `exec`) or `restore_run`.
/// Progress: `snapshot_progress` (phase `saving_undo`); Stop: `cancel`.
#[tauri::command]
async fn undo_capture(
    window: WebviewWindow,
    state: State<'_, AppState>,
    req: UndoCaptureRequest,
) -> CmdResult<UndoCaptureResult> {
    state.check_owner(&window, &req.connection_id)?;
    let settings = state
        .blocking(|s, _| s.snapshot_settings().map_err(storage_err))
        .await?;
    let mut r = state.app.undo_capture(req, &settings, &state.snap_dir).await?;
    if let Some(s) = r.snapshot.as_mut() {
        s.source_profile_exists = true;
        let row = s.clone();
        let path = snapshot_file(&state, &row)?;
        if let Err(e) = state
            .blocking(move |st, _| st.snapshot_put(&row).map_err(storage_err))
            .await
        {
            let _ = std::fs::remove_file(&path);
            return Err(e);
        }
        apply_retention(&state, s.id.clone()).await;
    }
    Ok(r)
}

pub fn run() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info,keyharbor=debug".into()),
        )
        .with_writer(std::io::stderr)
        .init();

    tauri::Builder::default()
        // Native dialogs are opened from Rust only; capabilities/ grant the
        // webview no dialog permission.
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            let dir = app.path().app_data_dir().map_err(|e| format!("no app data dir: {e}"))?;
            let store = Store::open(&dir.join("keyharbor.sqlite"))?;
            // Composition root: the application, its shared activity log, and
            // one driver per kind of store.
            let activity = Arc::new(ActivityLog::default());
            let library = Arc::new(SnapshotLibrary::default());
            let engine = Arc::new(Engine::with_shared(activity.clone(), library.clone()));
            // Confirmed SSH host keys live here; ~/.ssh/known_hosts is only read.
            engine.set_known_hosts_file(dir.join("known_hosts"));
            let mut application = App::new(activity, library);
            application.register(Arc::new(RespDriver::new(engine.clone())));
            let snap_dir = dir.join("snapshots");
            if let Err(e) = snap::ensure_private_dir(&snap_dir) {
                tracing::warn!("snapshot folder: {}", e.message);
            }
            let stale = std::time::Duration::from_secs(24 * 3600);
            let n = snap::export::remove_stale_import_parts(&snap_dir, stale);
            if n > 0 {
                tracing::info!("removed {n} unfinished import file(s)");
            }
            tracing::info!(data_dir = %dir.display(), "storage ready");
            app.manage(AppState {
                app: Arc::new(application),
                store: Arc::new(store),
                secrets: Arc::new(SecretStore::new(Box::new(SystemKeyring::new("dev.keyharbor.desktop")))),
                owners: Mutex::new(HashMap::new()),
                data_dir: dir.display().to_string(),
                snap_dir,
                pending_imports: Mutex::new(HashMap::new()),
            });
            Ok(())
        })
        .on_window_event(|window, event| {
            // Closing a window tears down every connection it owns.
            if let tauri::WindowEvent::Destroyed = event {
                let state = window.state::<AppState>();
                let owned: Vec<String> = state
                    .owners
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|(_, o)| o.as_str() == window.label())
                    .map(|(id, _)| id.clone())
                    .collect();
                for id in owned {
                    state.owners.lock().unwrap().remove(&id);
                    state.app.disconnect(&id);
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            app_info,
            profiles_list,
            profile_save,
            profile_delete,
            profile_duplicate,
            profile_from_uri,
            profiles_export,
            profiles_import,
            connection_test,
            connection_open,
            connection_close,
            connections_list,
            exec,
            exec_script,
            pipeline,
            keys_scan,
            key_load,
            console_open,
            console_exec,
            console_close,
            pubsub_open,
            pubsub_subscribe,
            pubsub_poll,
            pubsub_close,
            activity_since,
            catalog_get,
            bulk_plan,
            bulk_run,
            bulk_progress,
            bulk_discard,
            topology,
            sentinel_failover,
            scripts_list,
            script_save,
            script_delete,
            snapshot_list,
            snapshot_open,
            snapshot_keys,
            snapshot_value,
            snapshot_rename,
            snapshot_set_note,
            snapshot_delete,
            snapshot_rebuild_index,
            snapshot_reveal_folder,
            snapshot_settings_get,
            snapshot_settings_set,
            snapshot_capture,
            snapshot_progress,
            snapshot_export,
            snapshot_import,
            snapshot_import_wait,
            snapshot_compare,
            compare_keys,
            compare_key,
            compare_discard,
            restore_plan,
            restore_plan_keys,
            restore_select,
            restore_run,
            restore_discard,
            undo_capture,
            cancel,
            settings_get,
            settings_set
        ])
        .run(tauri::generate_context!())
        .expect("error while running KeyHarbor");
}
