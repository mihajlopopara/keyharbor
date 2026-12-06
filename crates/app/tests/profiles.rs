//! Profiles and their secrets with in-memory fakes of the persistence ports.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use kh_app::persistence::{ProfileRepository, SecretVault};
use kh_app::profiles::{Profiles, SecretInput};
use kh_domain::error::{EngineError, EngineResult, ErrorKind};
use kh_domain::profile::{ConnectionProfile, SshAuth, StoredProfile, Topology};
use kh_domain::secrets::{SecretBackend, SecretKind, SecretStatus};

#[derive(Default)]
struct Repo(Mutex<HashMap<String, ConnectionProfile>>);

impl ProfileRepository for Repo {
    fn list(&self) -> EngineResult<Vec<StoredProfile>> {
        Ok(self
            .0
            .lock()
            .unwrap()
            .values()
            .map(|p| StoredProfile {
                profile: p.clone(),
                last_used_at: None,
            })
            .collect())
    }
    fn get(&self, id: &str) -> EngineResult<ConnectionProfile> {
        self.0
            .lock()
            .unwrap()
            .get(id)
            .cloned()
            .ok_or_else(|| EngineError::new(ErrorKind::InvalidInput, "not found"))
    }
    fn save(&self, p: &ConnectionProfile) -> EngineResult<()> {
        self.0.lock().unwrap().insert(p.id.clone(), p.clone());
        Ok(())
    }
    fn delete(&self, id: &str) -> EngineResult<bool> {
        Ok(self.0.lock().unwrap().remove(id).is_some())
    }
    fn duplicate(&self, _id: &str) -> EngineResult<ConnectionProfile> {
        unimplemented!()
    }
    fn touch(&self, _id: &str) -> EngineResult<()> {
        Ok(())
    }
    fn export(&self, _ids: &[String]) -> EngineResult<String> {
        unimplemented!()
    }
    fn import(&self, _json: &str) -> EngineResult<Vec<ConnectionProfile>> {
        unimplemented!()
    }
}

#[derive(Default)]
struct Vault {
    map: Mutex<HashMap<(String, String), String>>,
    fail_delete: bool,
}

impl SecretVault for Vault {
    fn get(&self, id: &str, kind: SecretKind) -> EngineResult<Option<String>> {
        Ok(self
            .map
            .lock()
            .unwrap()
            .get(&(id.to_string(), format!("{kind:?}")))
            .cloned())
    }
    fn set(&self, id: &str, kind: SecretKind, secret: &str, _remember: bool) -> SecretStatus {
        self.map
            .lock()
            .unwrap()
            .insert((id.to_string(), format!("{kind:?}")), secret.into());
        SecretStatus {
            backend: SecretBackend::Os,
            os_store_error: None,
        }
    }
    fn delete_all(&self, id: &str) -> EngineResult<()> {
        if self.fail_delete {
            return Err(EngineError::new(ErrorKind::Internal, "keyring locked"));
        }
        self.map.lock().unwrap().retain(|(p, _), _| p != id);
        Ok(())
    }
}

fn setup(vault: Vault) -> (Profiles, Arc<Repo>, Arc<Vault>) {
    let (repo, vault) = (Arc::new(Repo::default()), Arc::new(vault));
    (Profiles::new(repo.clone(), vault.clone()), repo, vault)
}

fn input(password: Option<&str>) -> SecretInput {
    SecretInput {
        password: password.map(Into::into),
        ..Default::default()
    }
}

#[tokio::test]
async fn save_stores_clears_or_keeps_the_password() {
    let (profiles, repo, vault) = setup(Vault::default());
    let p = ConnectionProfile::new_tcp("a", "h", 1);
    let id = p.id.clone();

    let status = profiles.save(p.clone(), input(Some("pw")), true).await.unwrap();
    assert_eq!(status.unwrap().backend, SecretBackend::Os);
    assert!(repo.get(&id).unwrap().has_password);
    assert_eq!(vault.get(&id, SecretKind::Password).unwrap().as_deref(), Some("pw"));

    // `None` leaves it untouched (the flag comes from the saved profile).
    let mut again = repo.get(&id).unwrap();
    again.name = "renamed".into();
    assert!(profiles.save(again, input(None), true).await.unwrap().is_none());
    assert_eq!(vault.get(&id, SecretKind::Password).unwrap().as_deref(), Some("pw"));

    // `Some("")` removes every stored secret.
    profiles
        .save(repo.get(&id).unwrap(), input(Some("")), true)
        .await
        .unwrap();
    assert!(!repo.get(&id).unwrap().has_password);
    assert!(vault.get(&id, SecretKind::Password).unwrap().is_none());
}

#[tokio::test]
async fn ssh_and_sentinel_secrets_go_to_their_own_kinds() {
    let (profiles, repo, vault) = setup(Vault::default());
    let mut p = ConnectionProfile::new_tcp("a", "h", 1);
    p.ssh.enabled = true;
    p.ssh.auth = SshAuth::Key;
    p.topology = Topology::Sentinel;
    let id = p.id.clone();
    let typed = SecretInput {
        ssh_secret: Some("phrase".into()),
        sentinel_password: Some("sen".into()),
        ..Default::default()
    };
    profiles.save(p, typed, false).await.unwrap();
    let saved = repo.get(&id).unwrap();
    assert!(saved.ssh.has_secret && saved.sentinel.has_password);
    assert_eq!(
        vault.get(&id, SecretKind::SshKeyPassphrase).unwrap().as_deref(),
        Some("phrase")
    );

    let s = profiles.secrets_for(&saved, SecretInput::default()).await.unwrap();
    assert_eq!(s.ssh_secret.as_deref(), Some("phrase"));
    assert_eq!(s.sentinel_password.as_deref(), Some("sen"));
    let typed = SecretInput {
        sentinel_password: Some("typed".into()),
        ..Default::default()
    };
    let s = profiles.secrets_for(&saved, typed).await.unwrap();
    assert_eq!(s.sentinel_password.as_deref(), Some("typed"), "typed secrets win");
}

#[tokio::test]
async fn a_password_that_is_not_stored_must_be_typed() {
    let (profiles, _repo, _vault) = setup(Vault::default());
    let mut p = ConnectionProfile::new_tcp("a", "h", 1);
    p.has_password = true;
    let err = profiles.secrets_for(&p, SecretInput::default()).await.unwrap_err();
    assert_eq!(err.kind, ErrorKind::Auth);
    let s = profiles.secrets_for(&p, input(Some("typed"))).await.unwrap();
    assert_eq!(s.password.as_deref(), Some("typed"));
}

#[tokio::test]
async fn delete_survives_a_credential_store_failure() {
    let (profiles, repo, _vault) = setup(Vault {
        fail_delete: true,
        ..Default::default()
    });
    let p = ConnectionProfile::new_tcp("a", "h", 1);
    repo.save(&p).unwrap();
    assert!(profiles.delete(&p.id).await.unwrap());
    assert!(repo.get(&p.id).is_err());
}
