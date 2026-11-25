// Every IPC command must be listed here; Tauri then generates per-command
// permissions and only commands granted in capabilities/ are callable.
const COMMANDS: &[&str] = &[
    "app_info",
    "profiles_list",
    "profile_save",
    "profile_delete",
    "profile_duplicate",
    "profile_from_uri",
    "profiles_export",
    "profiles_import",
    "connection_test",
    "connection_open",
    "connection_close",
    "connections_list",
    "exec",
    "exec_script",
    "cancel",
    "settings_get",
    "settings_set",
];

fn main() {
    tauri_build::try_build(
        tauri_build::Attributes::new().app_manifest(tauri_build::AppManifest::new().commands(COMMANDS)),
    )
    .expect("failed to run tauri-build");
}
