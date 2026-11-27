//! Tauri shell: IPC commands, window ownership checks, startup.
//! All Redis work is delegated to `kh-engine`; persistence to `kh-storage`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use kh_engine::activity::ActivityEntry;
use kh_engine::bulk::{BulkPlan, BulkPlanRequest, BulkProgress, BulkReport, BulkRunRequest};
use kh_engine::commands::{CommandCatalog, ServerCommands};
use kh_engine::conn::{diagnose, DiagResult};
use kh_engine::console::ConsoleInfo;
use kh_engine::keyspace::{KeyDetails, LoadRequest, ScanPage, ScanRequest};
use kh_engine::manager::{ExecRequest, ExecResponse, PipelineRequest, PipelineResponse, SessionInfo};
use kh_engine::profile::{ConnectionProfile, Secrets};
use kh_engine::pubsub::PubSubPoll;
use kh_engine::topology::{NodeTarget, TopologyInfo};
use kh_engine::value::Arg;
use kh_engine::{Engine, EngineError, ErrorKind};
use kh_storage::{SavedScript, SecretKind, SecretStatus, SecretStore, Store, StoredProfile, SystemKeyring};
use serde::Serialize;
use tauri::{Manager, State, WebviewWindow};
use ts_rs::TS;

const MAIN_WINDOW: &str = "main";

pub struct AppState {
    engine: Arc<Engine>,
    store: Arc<Store>,
    secrets: Arc<SecretStore>,
    /// connection id -> owning window label.
    owners: Mutex<HashMap<String, String>>,
    data_dir: String,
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
                    kh_engine::profile::SshAuth::Key => SecretKind::SshKeyPassphrase,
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
        kh_engine::profile::SshAuth::Key => SecretKind::SshKeyPassphrase,
        _ => SecretKind::SshPassword,
    };
    let need_ssh = profile.ssh.enabled && override_ssh.is_none() && profile.ssh.has_secret;
    let need_sentinel = profile.topology == kh_engine::profile::Topology::Sentinel && profile.sentinel.has_password;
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
    if profile.topology != kh_engine::profile::Topology::Standalone {
        return Ok(state.engine.diagnose_topology(profile, secrets).await);
    }
    Ok(diagnose(&profile, &secrets, &state.engine.known_hosts()).await)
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
    let info = state.engine.connect(profile, secrets).await?;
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
    Ok(state.engine.disconnect(&connection_id))
}

#[tauri::command]
fn connections_list(window: WebviewWindow, state: State<'_, AppState>) -> CmdResult<Vec<SessionInfo>> {
    let owners = state.owners.lock().unwrap().clone();
    Ok(state
        .engine
        .sessions()
        .into_iter()
        .filter(|s| owners.get(&s.connection_id).is_some_and(|o| o == window.label()))
        .collect())
}

#[tauri::command]
async fn exec(window: WebviewWindow, state: State<'_, AppState>, req: ExecRequest) -> CmdResult<ExecResponse> {
    state.check_owner(&window, &req.connection_id)?;
    state.engine.exec(req).await
}

#[tauri::command]
async fn pipeline(
    window: WebviewWindow,
    state: State<'_, AppState>,
    req: PipelineRequest,
) -> CmdResult<PipelineResponse> {
    state.check_owner(&window, &req.connection_id)?;
    state.engine.pipeline(req).await
}

#[tauri::command]
async fn keys_scan(window: WebviewWindow, state: State<'_, AppState>, req: ScanRequest) -> CmdResult<ScanPage> {
    state.check_owner(&window, &req.connection_id)?;
    state.engine.scan_page(req).await
}

#[tauri::command]
async fn key_load(window: WebviewWindow, state: State<'_, AppState>, req: LoadRequest) -> CmdResult<KeyDetails> {
    state.check_owner(&window, &req.connection_id)?;
    state.engine.load_key(req).await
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
    let results = state.engine.exec_script(&request_id, &connection_id, db, &text).await?;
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
    Ok(state.engine.cancel(&request_id))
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
    let info = state.engine.console_open(&connection_id, db, node).await?;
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
    let cmds = kh_engine::parser::parse(&text).map_err(|e| EngineError::new(ErrorKind::InvalidInput, e.to_string()))?;
    let mut items = Vec::with_capacity(cmds.len());
    for (i, args) in cmds.into_iter().enumerate() {
        let command = kh_engine::activity::redact(&args);
        // Cluster fan-out (all primaries / all nodes) runs on the shared cluster
        // connection with results per node; everything else on the console session.
        let (r, reset) = match &fan_out {
            Some(t @ (NodeTarget::AllPrimaries | NodeTarget::AllNodes)) => (
                state
                    .engine
                    .exec_bytes(
                        &format!("{request_id}#{i}"),
                        &connection_id,
                        Some(0),
                        args,
                        None,
                        None,
                        t,
                    )
                    .await,
                false,
            ),
            _ => {
                state
                    .engine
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
        info: state.engine.console_info(&console_id)?,
    })
}

#[tauri::command]
fn console_close(window: WebviewWindow, state: State<'_, AppState>, console_id: String) -> CmdResult<bool> {
    state.check_owner(&window, &console_id)?;
    state.owners.lock().unwrap().remove(&console_id);
    Ok(state.engine.console_close(&console_id))
}

#[tauri::command]
async fn pubsub_open(window: WebviewWindow, state: State<'_, AppState>, connection_id: String) -> CmdResult<String> {
    state.check_owner(&window, &connection_id)?;
    let id = state.engine.pubsub_open(&connection_id, None).await?;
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
        .engine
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
    state.engine.pubsub_poll(&pubsub_id, after_seq, 2000)
}

#[tauri::command]
fn pubsub_close(window: WebviewWindow, state: State<'_, AppState>, pubsub_id: String) -> CmdResult<bool> {
    state.check_owner(&window, &pubsub_id)?;
    state.owners.lock().unwrap().remove(&pubsub_id);
    Ok(state.engine.pubsub_close(&pubsub_id))
}

#[tauri::command]
async fn topology(window: WebviewWindow, state: State<'_, AppState>, connection_id: String) -> CmdResult<TopologyInfo> {
    state.check_owner(&window, &connection_id)?;
    state.engine.topology(&connection_id).await
}

#[tauri::command]
async fn sentinel_failover(
    window: WebviewWindow,
    state: State<'_, AppState>,
    connection_id: String,
) -> CmdResult<String> {
    state.check_owner(&window, &connection_id)?;
    state.engine.sentinel_failover(&connection_id).await
}

/// Preview of a bulk operation: every key matching the pattern (stored as a plan).
#[tauri::command]
async fn bulk_plan(window: WebviewWindow, state: State<'_, AppState>, req: BulkPlanRequest) -> CmdResult<BulkPlan> {
    state.check_owner(&window, &req.connection_id)?;
    state.engine.bulk_plan(req).await
}

/// Runs an action on the keys of a plan (once). Cancel with `cancel(request_id)`.
#[tauri::command]
async fn bulk_run(window: WebviewWindow, state: State<'_, AppState>, req: BulkRunRequest) -> CmdResult<BulkReport> {
    state.check_owner(&window, &req.connection_id)?;
    state.engine.bulk_run(req).await
}

#[tauri::command]
fn bulk_progress(
    window: WebviewWindow,
    state: State<'_, AppState>,
    request_id: String,
) -> CmdResult<Option<BulkProgress>> {
    require_main(&window)?;
    Ok(state.engine.bulk_progress(&request_id))
}

#[tauri::command]
fn bulk_discard(window: WebviewWindow, state: State<'_, AppState>, plan_id: String) -> CmdResult<bool> {
    require_main(&window)?;
    Ok(state.engine.bulk_discard(&plan_id))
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
    let engine = state.engine.clone();
    if !refresh {
        if let Some(c) = engine.current_catalog(&connection_id)? {
            return Ok(c);
        }
    }
    let identity = engine.catalog_identity(&connection_id)?;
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
        None => match engine.fetch_server_commands(&connection_id).await {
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
    engine.build_catalog(&connection_id, server, from_cache, warnings).await
}

#[tauri::command]
fn activity_since(
    window: WebviewWindow,
    state: State<'_, AppState>,
    connection_id: Option<String>,
    after_seq: f64,
) -> CmdResult<Vec<ActivityEntry>> {
    require_main(&window)?;
    Ok(state.engine.activity.since(after_seq, connection_id.as_deref(), 2000))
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

pub fn run() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info,keyharbor=debug".into()),
        )
        .with_writer(std::io::stderr)
        .init();

    tauri::Builder::default()
        .setup(|app| {
            let dir = app.path().app_data_dir().map_err(|e| format!("no app data dir: {e}"))?;
            let store = Store::open(&dir.join("keyharbor.sqlite"))?;
            let engine = Engine::new();
            // Confirmed SSH host keys live here; ~/.ssh/known_hosts is only read.
            engine.set_known_hosts_file(dir.join("known_hosts"));
            tracing::info!(data_dir = %dir.display(), "storage ready");
            app.manage(AppState {
                engine: Arc::new(engine),
                store: Arc::new(store),
                secrets: Arc::new(SecretStore::new(Box::new(SystemKeyring::new("dev.keyharbor.desktop")))),
                owners: Mutex::new(HashMap::new()),
                data_dir: dir.display().to_string(),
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
                    state.engine.disconnect(&id);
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
            cancel,
            settings_get,
            settings_set
        ])
        .run(tauri::generate_context!())
        .expect("error while running KeyHarbor");
}
