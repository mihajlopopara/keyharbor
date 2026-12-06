//! Persistence ports: where profiles, secrets and cached server data are
//! kept. Implemented by kh-storage (SQLite and the OS credential store).
//! Calls are blocking; the application runs them off the async runtime.

use kh_domain::error::EngineResult;
use kh_domain::profile::{ConnectionProfile, StoredProfile};
use kh_domain::secrets::{SecretKind, SecretStatus};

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
