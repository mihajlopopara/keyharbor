//! Secrets of a connection profile: which kinds exist and where one was kept.
//! The values themselves never enter the domain model's serialized data.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum SecretKind {
    Password,
    ClientKeyPassphrase,
    SshPassword,
    SshKeyPassphrase,
    SentinelPassword,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum SecretBackend {
    /// macOS Keychain / Windows Credential Manager / Secret Service.
    Os,
    /// Memory only; forgotten when the app exits.
    Session,
}

/// Where a secret ended up after `set`.
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct SecretStatus {
    pub backend: SecretBackend,
    /// Why the OS store was not used, if it wasn't.
    pub os_store_error: Option<String>,
}
