//! Tauri shell: IPC commands, window ownership checks, startup.
//! All Redis work is delegated to `kh-engine`; persistence to `kh-storage`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use kh_engine::conn::{diagnose, DiagResult};
use kh_engine::manager::{ExecRequest, ExecResponse, SessionInfo};
use kh_engine::profile::{ConnectionProfile, Secrets};
use kh_engine::{Engine, EngineError, ErrorKind};
use kh_storage::{SecretKind, SecretStatus, SecretStore, Store, StoredProfile, SystemKeyring};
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
) -> CmdResult<Option<SecretStatus>> {
    require_main(&window)?;
    state
        .blocking(move |s, k| {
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

async fn secrets_for(state: &AppState, profile: &ConnectionProfile, override_pw: Option<String>) -> CmdResult<Secrets> {
    if override_pw.is_some() {
        return Ok(Secrets {
            password: override_pw,
            ..Default::default()
        });
    }
    if !profile.has_password {
        return Ok(Secrets::default());
    }
    let id = profile.id.clone();
    let password = state
        .blocking(move |_, k| k.get(&id, SecretKind::Password).map_err(storage_err))
        .await?;
    if password.is_none() {
        return Err(EngineError::new(
            ErrorKind::Auth,
            "password is not stored for this profile; enter it to connect",
        ));
    }
    Ok(Secrets {
        password,
        ..Default::default()
    })
}

#[tauri::command]
async fn connection_test(
    window: WebviewWindow,
    state: State<'_, AppState>,
    profile: ConnectionProfile,
    password: Option<String>,
) -> CmdResult<Vec<DiagResult>> {
    require_main(&window)?;
    let secrets = secrets_for(&state, &profile, password).await?;
    Ok(diagnose(&profile, &secrets).await)
}

#[tauri::command]
async fn connection_open(
    window: WebviewWindow,
    state: State<'_, AppState>,
    profile_id: String,
    password: Option<String>,
) -> CmdResult<SessionInfo> {
    require_main(&window)?;
    let pid = profile_id.clone();
    let profile = state
        .blocking(move |s, _| s.get_profile(&pid).map_err(storage_err))
        .await?;
    let secrets = secrets_for(&state, &profile, password).await?;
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
            tracing::info!(data_dir = %dir.display(), "storage ready");
            app.manage(AppState {
                engine: Arc::new(Engine::new()),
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
            cancel,
            settings_get,
            settings_set
        ])
        .run(tauri::generate_context!())
        .expect("error while running KeyHarbor");
}
