//! Connection profiles and their secrets: saving, deleting, and gathering the
//! secrets a connection needs.

use std::sync::Arc;

use kh_domain::error::{EngineError, EngineResult, ErrorKind};
use kh_domain::profile::{ConnectionProfile, Secrets, SshAuth, StoredProfile, Topology};
use kh_domain::secrets::{SecretKind, SecretStatus};

use crate::persistence::{ProfileRepository, SecretVault};

/// Secrets typed in a form, overriding what is stored. `None` means "use the
/// stored one".
#[derive(Debug, Clone, Default)]
pub struct SecretInput {
    pub password: Option<String>,
    pub ssh_secret: Option<String>,
    pub sentinel_password: Option<String>,
    /// SHA256 fingerprint of an SSH host key the user just confirmed.
    pub trust_host_key: Option<String>,
}

pub struct Profiles {
    repo: Arc<dyn ProfileRepository>,
    vault: Arc<dyn SecretVault>,
}

/// Runs blocking storage work off the async runtime.
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> EngineResult<T> + Send + 'static) -> EngineResult<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| EngineError::new(ErrorKind::Internal, e.to_string()))?
}

fn ssh_kind(profile: &ConnectionProfile) -> SecretKind {
    match profile.ssh.auth {
        SshAuth::Key => SecretKind::SshKeyPassphrase,
        _ => SecretKind::SshPassword,
    }
}

impl Profiles {
    pub fn new(repo: Arc<dyn ProfileRepository>, vault: Arc<dyn SecretVault>) -> Self {
        Profiles { repo, vault }
    }

    pub async fn list(&self) -> EngineResult<Vec<StoredProfile>> {
        let repo = self.repo.clone();
        blocking(move || repo.list()).await
    }

    pub async fn get(&self, id: &str) -> EngineResult<ConnectionProfile> {
        let (repo, id) = (self.repo.clone(), id.to_string());
        blocking(move || repo.get(&id)).await
    }

    pub async fn duplicate(&self, id: &str) -> EngineResult<ConnectionProfile> {
        let (repo, id) = (self.repo.clone(), id.to_string());
        blocking(move || repo.duplicate(&id)).await
    }

    pub async fn touch(&self, id: &str) -> EngineResult<()> {
        let (repo, id) = (self.repo.clone(), id.to_string());
        blocking(move || repo.touch(&id)).await
    }

    pub async fn export(&self, ids: Vec<String>) -> EngineResult<String> {
        let repo = self.repo.clone();
        blocking(move || repo.export(&ids)).await
    }

    pub async fn import(&self, json: String) -> EngineResult<Vec<ConnectionProfile>> {
        let repo = self.repo.clone();
        blocking(move || repo.import(&json)).await
    }

    /// Saves a profile and the secrets typed with it. `password`: `None`
    /// leaves the stored one untouched, `Some("")` removes every stored
    /// secret of the profile, `Some(pw)` stores it (OS store if `remember`).
    /// SSH and Sentinel secrets are stored when given and not empty.
    pub async fn save(
        &self,
        mut profile: ConnectionProfile,
        input: SecretInput,
        remember: bool,
    ) -> EngineResult<Option<SecretStatus>> {
        let (repo, vault) = (self.repo.clone(), self.vault.clone());
        blocking(move || {
            if let Some(sec) = input.sentinel_password.as_deref().filter(|x| !x.is_empty()) {
                vault.set(&profile.id, SecretKind::SentinelPassword, sec, remember);
                profile.sentinel.has_password = true;
            }
            if let Some(sec) = input.ssh_secret.as_deref().filter(|x| !x.is_empty()) {
                vault.set(&profile.id, ssh_kind(&profile), sec, remember);
                profile.ssh.has_secret = true;
            }
            let status = match input.password.as_deref() {
                None => None,
                Some("") => {
                    vault.delete_all(&profile.id)?;
                    profile.has_password = false;
                    None
                }
                Some(pw) => {
                    profile.has_password = true;
                    Some(vault.set(&profile.id, SecretKind::Password, pw, remember))
                }
            };
            repo.save(&profile)?;
            Ok(status)
        })
        .await
    }

    /// Deletes a profile and its stored secrets. A credential store failure
    /// does not keep a deleted profile alive; it is logged instead.
    pub async fn delete(&self, id: &str) -> EngineResult<bool> {
        let (repo, vault, id) = (self.repo.clone(), self.vault.clone(), id.to_string());
        blocking(move || {
            let deleted = repo.delete(&id)?;
            if let Err(e) = vault.delete_all(&id) {
                tracing::warn!(profile = %id, "could not remove stored secrets: {}", e.message);
            }
            Ok(deleted)
        })
        .await
    }

    /// The secrets a connection with `profile` needs: typed ones first, then
    /// stored ones. A profile that has a password but none stored is refused
    /// (`auth`) so the user is asked for it.
    pub async fn secrets_for(&self, profile: &ConnectionProfile, input: SecretInput) -> EngineResult<Secrets> {
        let id = profile.id.clone();
        let need_pw = input.password.is_none() && profile.has_password;
        let ssh_kind = ssh_kind(profile);
        let need_ssh = profile.ssh.enabled && input.ssh_secret.is_none() && profile.ssh.has_secret;
        let need_sentinel = profile.topology == Topology::Sentinel && profile.sentinel.has_password;
        let vault = self.vault.clone();
        let (stored_pw, stored_ssh, stored_sentinel) = blocking(move || {
            let pw = if need_pw {
                vault.get(&id, SecretKind::Password)?
            } else {
                None
            };
            let ssh = if need_ssh { vault.get(&id, ssh_kind)? } else { None };
            let sen = if need_sentinel {
                vault.get(&id, SecretKind::SentinelPassword)?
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
            password: input.password.or(stored_pw),
            ssh_secret: input.ssh_secret.or(stored_ssh),
            sentinel_password: input.sentinel_password.filter(|x| !x.is_empty()).or(stored_sentinel),
            ssh_accept_host_key: input.trust_host_key,
            ..Default::default()
        })
    }
}
