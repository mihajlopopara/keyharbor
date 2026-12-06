//! Persistence ports: where profiles, secrets, cached server data and the
//! snapshot index are kept. Implemented by kh-storage (SQLite and the OS credential store).
//! Calls are blocking; the application runs them off the async runtime.

use std::path::Path;

use kh_domain::error::EngineResult;
use kh_domain::profile::{ConnectionProfile, StoredProfile};
use kh_domain::secrets::{SecretKind, SecretStatus};
use kh_domain::snapshot::{AutoSnapshotSettings, SnapshotKind, SnapshotSummary, SnapshotUsage};

pub trait ProfileRepository: Send + Sync {
    fn list(&self) -> EngineResult<Vec<StoredProfile>>;
    fn get(&self, id: &str) -> EngineResult<ConnectionProfile>;
    fn save(&self, profile: &ConnectionProfile) -> EngineResult<()>;
    fn delete(&self, id: &str) -> EngineResult<bool>;
    fn duplicate(&self, id: &str) -> EngineResult<ConnectionProfile>;
    /// Records that the profile was just used.
    fn touch(&self, id: &str) -> EngineResult<()>;
    /// Secret-free JSON export of the given profiles.
    fn export(&self, ids: &[String]) -> EngineResult<String>;
    fn import(&self, json: &str) -> EngineResult<Vec<ConnectionProfile>>;
}

/// Secrets per profile. Never a plaintext file: when the OS store fails,
/// secrets live in memory for this session and `set` says so.
pub trait SecretVault: Send + Sync {
    fn get(&self, profile_id: &str, kind: SecretKind) -> EngineResult<Option<String>>;
    /// `remember = false` keeps the secret for this session only.
    fn set(&self, profile_id: &str, kind: SecretKind, secret: &str, remember: bool) -> SecretStatus;
    fn delete_all(&self, profile_id: &str) -> EngineResult<()>;
}

/// Server command data cached per server identity (profile, server, version).
pub trait CatalogCache: Send + Sync {
    fn get(&self, identity: &str) -> EngineResult<Option<String>>;
    fn put(&self, identity: &str, profile_id: &str, json: &str) -> EngineResult<()>;
}

/// The snapshot library's index: one entry per file in the snapshot folder.
pub trait SnapshotIndex: Send + Sync {
    fn put(&self, entry: &SnapshotSummary) -> EngineResult<()>;
    fn get(&self, id: &str) -> EngineResult<Option<SnapshotSummary>>;
    fn by_hash(&self, file_hash: &str) -> EngineResult<Option<SnapshotSummary>>;
    /// Newest first, optionally for one profile or one kind.
    fn list(&self, profile_id: Option<&str>, kind: Option<SnapshotKind>) -> EngineResult<Vec<SnapshotSummary>>;
    fn set_name(&self, id: &str, name: String) -> EngineResult<SnapshotSummary>;
    fn set_note(&self, id: &str, note: Option<String>) -> EngineResult<SnapshotSummary>;
    fn delete(&self, id: &str) -> EngineResult<bool>;
    fn replace_all(&self, entries: &[SnapshotSummary]) -> EngineResult<()>;
    fn usage(&self) -> EngineResult<SnapshotUsage>;
    /// Deletes the files (in `dir`) and entries of the automatic snapshots
    /// beyond the limits, oldest first, never `keep_id`; returns them.
    fn enforce_retention(
        &self,
        dir: &Path,
        keep_count: u32,
        keep_bytes: f64,
        keep_id: Option<&str>,
    ) -> EngineResult<Vec<SnapshotSummary>>;
    fn settings(&self) -> EngineResult<AutoSnapshotSettings>;
    fn set_settings(&self, settings: &AutoSnapshotSettings) -> EngineResult<()>;
}
