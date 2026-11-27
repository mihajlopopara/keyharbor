//! Local storage: SQLite (profiles, settings) with versioned migrations, and
//! secrets in the OS credential store. Secrets are never written to SQLite or
//! any plaintext file; if the OS store is unavailable they live in memory for
//! the current session only.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;

use kh_engine::profile::ConnectionProfile;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

#[derive(Debug, thiserror::Error)]
pub enum StorageError {
    #[error("database error: {0}")]
    Sql(#[from] rusqlite::Error),
    #[error("invalid stored data: {0}")]
    Json(#[from] serde_json::Error),
    #[error("profile '{0}' not found")]
    NotFound(String),
    #[error("credential store error: {0}")]
    Secret(String),
    #[error("{0}")]
    Invalid(String),
}

pub type StorageResult<T> = Result<T, StorageError>;

/// Ordered migrations. Never edit an applied migration; append a new one.
const MIGRATIONS: &[&str] = &[
    // v1
    "CREATE TABLE profiles (
        id TEXT PRIMARY KEY,
        data TEXT NOT NULL,
        created_at INTEGER NOT NULL,
        updated_at INTEGER NOT NULL,
        last_used_at INTEGER
    );
    CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);",
    // v2: saved Lua scripts (local library, shared by all connections)
    "CREATE TABLE scripts (
        id TEXT PRIMARY KEY,
        name TEXT NOT NULL,
        body TEXT NOT NULL,
        keys TEXT NOT NULL DEFAULT '[]',
        args TEXT NOT NULL DEFAULT '[]',
        updated_at INTEGER NOT NULL
    );",
    // v3: server command catalog (COMMAND + COMMAND DOCS) per profile/server/version
    "CREATE TABLE command_catalog (
        identity TEXT PRIMARY KEY,
        profile_id TEXT NOT NULL,
        data TEXT NOT NULL,
        fetched_at INTEGER NOT NULL
    );
    CREATE INDEX command_catalog_profile ON command_catalog (profile_id);",
];

/// Cached catalogs kept per profile (newest first); older ones are pruned.
pub const CATALOGS_PER_PROFILE: usize = 3;

pub const SCHEMA_VERSION: i64 = MIGRATIONS.len() as i64;

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct StoredProfile {
    pub profile: ConnectionProfile,
    /// Unix millis, as string-free number (always < 2^53).
    pub last_used_at: Option<f64>,
}

/// Versioned, secret-free profile export.
#[derive(Debug, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct ProfileExport {
    pub format: String,
    pub version: u32,
    pub profiles: Vec<ConnectionProfile>,
}

pub const EXPORT_FORMAT: &str = "keyharbor.profiles";

pub struct Store {
    db: Mutex<Connection>,
}

impl Store {
    pub fn open(path: &Path) -> StorageResult<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| StorageError::Invalid(format!("cannot create {dir:?}: {e}")))?;
        }
        Self::init(Connection::open(path)?)
    }

    pub fn open_in_memory() -> StorageResult<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(mut conn: Connection) -> StorageResult<Self> {
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        migrate(&mut conn)?;
        Ok(Store { db: Mutex::new(conn) })
    }

    pub fn schema_version(&self) -> StorageResult<i64> {
        Ok(self
            .db
            .lock()
            .unwrap()
            .pragma_query_value(None, "user_version", |r| r.get(0))?)
    }

    pub fn list_profiles(&self) -> StorageResult<Vec<StoredProfile>> {
        let db = self.db.lock().unwrap();
        let mut stmt = db.prepare("SELECT data, last_used_at FROM profiles ORDER BY created_at")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<i64>>(1)?)))?;
        rows.map(|row| {
            let (data, used) = row?;
            Ok(StoredProfile {
                profile: serde_json::from_str(&data)?,
                last_used_at: used.map(|u| u as f64),
            })
        })
        .collect()
    }

    pub fn get_profile(&self, id: &str) -> StorageResult<ConnectionProfile> {
        let db = self.db.lock().unwrap();
        let data: Option<String> = db
            .query_row("SELECT data FROM profiles WHERE id = ?1", [id], |r| r.get(0))
            .optional()?;
        Ok(serde_json::from_str(
            &data.ok_or_else(|| StorageError::NotFound(id.into()))?,
        )?)
    }

    pub fn save_profile(&self, p: &ConnectionProfile) -> StorageResult<()> {
        validate(p)?;
        let t = now();
        self.db.lock().unwrap().execute(
            "INSERT INTO profiles (id, data, created_at, updated_at) VALUES (?1, ?2, ?3, ?3)
             ON CONFLICT(id) DO UPDATE SET data = excluded.data, updated_at = excluded.updated_at",
            params![p.id, serde_json::to_string(p)?, t],
        )?;
        Ok(())
    }

    pub fn delete_profile(&self, id: &str) -> StorageResult<bool> {
        let db = self.db.lock().unwrap();
        db.execute("DELETE FROM command_catalog WHERE profile_id = ?1", [id])?;
        Ok(db.execute("DELETE FROM profiles WHERE id = ?1", [id])? > 0)
    }

    /// Cached server command catalog (JSON) for an identity
    /// (`profile|server|version|modules`).
    pub fn catalog_get(&self, identity: &str) -> StorageResult<Option<String>> {
        Ok(self
            .db
            .lock()
            .unwrap()
            .query_row(
                "SELECT data FROM command_catalog WHERE identity = ?1",
                [identity],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Stores a catalog and keeps only the newest few for the profile.
    pub fn catalog_put(&self, identity: &str, profile_id: &str, json: &str) -> StorageResult<()> {
        let mut db = self.db.lock().unwrap();
        let tx = db.transaction()?;
        tx.execute(
            "INSERT INTO command_catalog (identity, profile_id, data, fetched_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(identity) DO UPDATE SET data = excluded.data, fetched_at = excluded.fetched_at",
            params![identity, profile_id, json, now()],
        )?;
        tx.execute(
            "DELETE FROM command_catalog WHERE profile_id = ?1 AND identity NOT IN
               (SELECT identity FROM command_catalog WHERE profile_id = ?1 ORDER BY fetched_at DESC, rowid DESC LIMIT ?2)",
            params![profile_id, CATALOGS_PER_PROFILE as i64],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Copy a profile under a new id. Secrets are not copied implicitly.
    pub fn duplicate_profile(&self, id: &str) -> StorageResult<ConnectionProfile> {
        let mut p = self.get_profile(id)?;
        p.id = uuid::Uuid::new_v4().to_string();
        p.name = format!("{} (copy)", p.name);
        p.has_password = false;
        self.save_profile(&p)?;
        Ok(p)
    }

    pub fn touch_profile(&self, id: &str) -> StorageResult<()> {
        self.db.lock().unwrap().execute(
            "UPDATE profiles SET last_used_at = ?2 WHERE id = ?1",
            params![id, now()],
        )?;
        Ok(())
    }

    /// Profiles never hold secrets, so export is secret-free by construction.
    pub fn export_profiles(&self, ids: &[String]) -> StorageResult<String> {
        let profiles = self
            .list_profiles()?
            .into_iter()
            .map(|s| s.profile)
            .filter(|p| ids.is_empty() || ids.contains(&p.id))
            .collect();
        Ok(serde_json::to_string_pretty(&ProfileExport {
            format: EXPORT_FORMAT.into(),
            version: 1,
            profiles,
        })?)
    }

    /// Imports profiles as new entries (fresh ids); returns the imported profiles.
    pub fn import_profiles(&self, json: &str) -> StorageResult<Vec<ConnectionProfile>> {
        let export: ProfileExport = serde_json::from_str(json)?;
        if export.format != EXPORT_FORMAT || export.version != 1 {
            return Err(StorageError::Invalid(format!(
                "unsupported export {} v{}",
                export.format, export.version
            )));
        }
        let mut out = Vec::new();
        for mut p in export.profiles {
            p.id = uuid::Uuid::new_v4().to_string();
            self.save_profile(&p)?;
            out.push(p);
        }
        Ok(out)
    }

    pub fn get_setting(&self, key: &str) -> StorageResult<Option<serde_json::Value>> {
        let db = self.db.lock().unwrap();
        let v: Option<String> = db
            .query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| r.get(0))
            .optional()?;
        Ok(v.map(|s| serde_json::from_str(&s)).transpose()?)
    }

    pub fn set_setting(&self, key: &str, value: &serde_json::Value) -> StorageResult<()> {
        self.db.lock().unwrap().execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value.to_string()],
        )?;
        Ok(())
    }
}

fn validate(p: &ConnectionProfile) -> StorageResult<()> {
    if p.id.trim().is_empty() {
        return Err(StorageError::Invalid("profile id is empty".into()));
    }
    if p.name.trim().is_empty() {
        return Err(StorageError::Invalid("profile name is empty".into()));
    }
    Ok(())
}

fn migrate(conn: &mut Connection) -> StorageResult<()> {
    let current: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if current > SCHEMA_VERSION {
        return Err(StorageError::Invalid(format!(
            "database schema v{current} is newer than this build (v{SCHEMA_VERSION}); refusing to touch it"
        )));
    }
    for (i, sql) in MIGRATIONS.iter().enumerate().skip(current as usize) {
        let tx = conn.transaction()?;
        tx.execute_batch(sql)?;
        tx.pragma_update(None, "user_version", (i + 1) as i64)?;
        tx.commit()?;
    }
    Ok(())
}

// ---------------------------------------------------------------- scripts

/// A saved Lua script with its last-used KEYS and ARGV (as text).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct SavedScript {
    pub id: String,
    pub name: String,
    pub body: String,
    pub keys: Vec<String>,
    pub args: Vec<String>,
    /// Unix millis.
    pub updated_at: f64,
}

impl Store {
    pub fn list_scripts(&self) -> StorageResult<Vec<SavedScript>> {
        let db = self.db.lock().unwrap();
        let mut stmt =
            db.prepare("SELECT id, name, body, keys, args, updated_at FROM scripts ORDER BY name COLLATE NOCASE")?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, i64>(5)?,
            ))
        })?;
        rows.map(|row| {
            let (id, name, body, keys, args, t) = row?;
            Ok(SavedScript {
                id,
                name,
                body,
                keys: serde_json::from_str(&keys)?,
                args: serde_json::from_str(&args)?,
                updated_at: t as f64,
            })
        })
        .collect()
    }

    pub fn save_script(&self, sc: &SavedScript) -> StorageResult<SavedScript> {
        if sc.name.trim().is_empty() {
            return Err(StorageError::Invalid("script name is empty".into()));
        }
        let mut out = sc.clone();
        if out.id.trim().is_empty() {
            out.id = uuid::Uuid::new_v4().to_string();
        }
        out.updated_at = now() as f64;
        self.db.lock().unwrap().execute(
            "INSERT INTO scripts (id, name, body, keys, args, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(id) DO UPDATE SET name = excluded.name, body = excluded.body, keys = excluded.keys,
               args = excluded.args, updated_at = excluded.updated_at",
            params![
                out.id,
                out.name,
                out.body,
                serde_json::to_string(&out.keys)?,
                serde_json::to_string(&out.args)?,
                out.updated_at as i64
            ],
        )?;
        Ok(out)
    }

    pub fn delete_script(&self, id: &str) -> StorageResult<bool> {
        Ok(self
            .db
            .lock()
            .unwrap()
            .execute("DELETE FROM scripts WHERE id = ?1", [id])?
            > 0)
    }
}

// ---------------------------------------------------------------- secrets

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

impl SecretKind {
    fn tag(self) -> &'static str {
        match self {
            SecretKind::Password => "password",
            SecretKind::ClientKeyPassphrase => "tls-key-passphrase",
            SecretKind::SshPassword => "ssh-password",
            SecretKind::SshKeyPassphrase => "ssh-key-passphrase",
            SecretKind::SentinelPassword => "sentinel-password",
        }
    }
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

pub trait OsKeyring: Send + Sync {
    fn get(&self, account: &str) -> Result<Option<String>, String>;
    fn set(&self, account: &str, secret: &str) -> Result<(), String>;
    fn delete(&self, account: &str) -> Result<(), String>;
}

pub struct SystemKeyring {
    service: String,
}

impl SystemKeyring {
    pub fn new(service: &str) -> Self {
        SystemKeyring {
            service: service.into(),
        }
    }

    fn entry(&self, account: &str) -> Result<keyring::Entry, String> {
        keyring::Entry::new(&self.service, account).map_err(|e| e.to_string())
    }
}

impl OsKeyring for SystemKeyring {
    fn get(&self, account: &str) -> Result<Option<String>, String> {
        match self.entry(account)?.get_password() {
            Ok(s) => Ok(Some(s)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    }
    fn set(&self, account: &str, secret: &str) -> Result<(), String> {
        self.entry(account)?.set_password(secret).map_err(|e| e.to_string())
    }
    fn delete(&self, account: &str) -> Result<(), String> {
        match self.entry(account)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(e.to_string()),
        }
    }
}

pub struct SecretStore {
    os: Box<dyn OsKeyring>,
    session: Mutex<HashMap<String, String>>,
}

impl SecretStore {
    pub fn new(os: Box<dyn OsKeyring>) -> Self {
        SecretStore {
            os,
            session: Mutex::new(HashMap::new()),
        }
    }

    fn account(profile_id: &str, kind: SecretKind) -> String {
        format!("{profile_id}:{}", kind.tag())
    }

    /// Store a secret. `remember = false` keeps it for this session only.
    /// If the OS store fails, falls back to session memory and reports why —
    /// never to a plaintext file.
    pub fn set(&self, profile_id: &str, kind: SecretKind, secret: &str, remember: bool) -> SecretStatus {
        let acc = Self::account(profile_id, kind);
        if remember {
            match self.os.set(&acc, secret) {
                Ok(()) => {
                    self.session.lock().unwrap().remove(&acc);
                    return SecretStatus {
                        backend: SecretBackend::Os,
                        os_store_error: None,
                    };
                }
                Err(e) => {
                    self.session.lock().unwrap().insert(acc, secret.into());
                    return SecretStatus {
                        backend: SecretBackend::Session,
                        os_store_error: Some(e),
                    };
                }
            }
        }
        self.session.lock().unwrap().insert(acc, secret.into());
        SecretStatus {
            backend: SecretBackend::Session,
            os_store_error: None,
        }
    }

    pub fn get(&self, profile_id: &str, kind: SecretKind) -> Result<Option<String>, StorageError> {
        let acc = Self::account(profile_id, kind);
        if let Some(s) = self.session.lock().unwrap().get(&acc) {
            return Ok(Some(s.clone()));
        }
        self.os.get(&acc).map_err(StorageError::Secret)
    }

    pub fn delete_all(&self, profile_id: &str) -> Result<(), StorageError> {
        for kind in [
            SecretKind::Password,
            SecretKind::ClientKeyPassphrase,
            SecretKind::SshPassword,
            SecretKind::SshKeyPassphrase,
            SecretKind::SentinelPassword,
        ] {
            let acc = Self::account(profile_id, kind);
            self.session.lock().unwrap().remove(&acc);
            self.os.delete(&acc).map_err(StorageError::Secret)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct FakeKeyring {
        fail: bool,
        map: Mutex<HashMap<String, String>>,
    }

    impl OsKeyring for FakeKeyring {
        fn get(&self, a: &str) -> Result<Option<String>, String> {
            if self.fail {
                return Err("no secret service".into());
            }
            Ok(self.map.lock().unwrap().get(a).cloned())
        }
        fn set(&self, a: &str, s: &str) -> Result<(), String> {
            if self.fail {
                return Err("no secret service".into());
            }
            self.map.lock().unwrap().insert(a.into(), s.into());
            Ok(())
        }
        fn delete(&self, a: &str) -> Result<(), String> {
            if self.fail {
                return Err("no secret service".into());
            }
            self.map.lock().unwrap().remove(a);
            Ok(())
        }
    }

    fn sample() -> ConnectionProfile {
        ConnectionProfile::new_tcp("local", "127.0.0.1", 6379)
    }

    #[test]
    fn migrations_apply_once_and_are_idempotent() {
        let dir = std::env::temp_dir().join(format!("kh-{}", uuid::Uuid::new_v4()));
        let path = dir.join("kh.sqlite");
        let s = Store::open(&path).unwrap();
        assert_eq!(s.schema_version().unwrap(), SCHEMA_VERSION);
        s.save_profile(&sample()).unwrap();
        drop(s);
        let s = Store::open(&path).unwrap();
        assert_eq!(s.list_profiles().unwrap().len(), 1, "upgrade/reopen must keep data");
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn refuses_newer_schema() {
        let dir = std::env::temp_dir().join(format!("kh-{}", uuid::Uuid::new_v4()));
        let path = dir.join("kh.sqlite");
        std::fs::create_dir_all(&dir).unwrap();
        let c = Connection::open(&path).unwrap();
        c.pragma_update(None, "user_version", SCHEMA_VERSION + 1).unwrap();
        drop(c);
        assert!(matches!(Store::open(&path), Err(StorageError::Invalid(_))));
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn profile_crud_duplicate_touch() {
        let s = Store::open_in_memory().unwrap();
        let mut p = sample();
        p.has_password = true;
        s.save_profile(&p).unwrap();
        p.name = "renamed".into();
        s.save_profile(&p).unwrap();
        assert_eq!(s.get_profile(&p.id).unwrap().name, "renamed");
        let d = s.duplicate_profile(&p.id).unwrap();
        assert_ne!(d.id, p.id);
        assert!(!d.has_password, "duplicate must not imply copied secrets");
        s.touch_profile(&p.id).unwrap();
        let list = s.list_profiles().unwrap();
        assert_eq!(list.len(), 2);
        assert!(list
            .iter()
            .find(|x| x.profile.id == p.id)
            .unwrap()
            .last_used_at
            .is_some());
        assert!(s.delete_profile(&p.id).unwrap());
        assert!(matches!(s.get_profile(&p.id), Err(StorageError::NotFound(_))));
    }

    #[test]
    fn rejects_invalid_profile() {
        let s = Store::open_in_memory().unwrap();
        let mut p = sample();
        p.name = " ".into();
        assert!(s.save_profile(&p).is_err());
    }

    #[test]
    fn export_import_roundtrip_without_secrets() {
        let s = Store::open_in_memory().unwrap();
        let (p, pw) = ConnectionProfile::from_uri("prod", "rediss://u:topsecret@h:6380/2").unwrap();
        assert_eq!(pw.as_deref(), Some("topsecret"));
        s.save_profile(&p).unwrap();
        let json = s.export_profiles(&[]).unwrap();
        assert!(!json.contains("topsecret"));
        let s2 = Store::open_in_memory().unwrap();
        let imported = s2.import_profiles(&json).unwrap();
        assert_eq!(imported.len(), 1);
        assert_ne!(imported[0].id, p.id);
        assert_eq!(imported[0].endpoint, p.endpoint);
        assert!(s2
            .import_profiles(r#"{"format":"other","version":1,"profiles":[]}"#)
            .is_err());
    }

    #[test]
    fn scripts_library_crud() {
        let s = Store::open_in_memory().unwrap();
        let mut sc = SavedScript {
            id: String::new(),
            name: "counter".into(),
            body: "return redis.call('INCR', KEYS[1])".into(),
            keys: vec!["c".into()],
            args: vec![],
            updated_at: 0.0,
        };
        sc = s.save_script(&sc).unwrap();
        assert!(!sc.id.is_empty());
        sc.body.push_str(" -- v2");
        s.save_script(&sc).unwrap();
        let all = s.list_scripts().unwrap();
        assert_eq!(all.len(), 1);
        assert!(all[0].body.ends_with("v2"));
        assert!(s
            .save_script(&SavedScript {
                name: " ".into(),
                ..sc.clone()
            })
            .is_err());
        assert!(s.delete_script(&sc.id).unwrap());
        assert!(s.list_scripts().unwrap().is_empty());
    }

    #[test]
    fn v1_database_upgrades_to_current_schema_with_data() {
        let dir = std::env::temp_dir().join(format!("kh-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("kh.sqlite");
        // Build a v1 database by hand, as 0.1.x shipped it.
        let c = Connection::open(&path).unwrap();
        c.execute_batch(MIGRATIONS[0]).unwrap();
        c.pragma_update(None, "user_version", 1).unwrap();
        let p = sample();
        c.execute(
            "INSERT INTO profiles (id, data, created_at, updated_at) VALUES (?1, ?2, 0, 0)",
            params![p.id, serde_json::to_string(&p).unwrap()],
        )
        .unwrap();
        drop(c);
        let s = Store::open(&path).unwrap();
        assert_eq!(s.schema_version().unwrap(), SCHEMA_VERSION);
        assert_eq!(s.list_profiles().unwrap().len(), 1, "profiles survive the upgrade");
        assert!(s.list_scripts().unwrap().is_empty());
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn catalog_cache_is_per_identity_pruned_and_removed_with_profile() {
        let s = Store::open_in_memory().unwrap();
        let p = sample();
        s.save_profile(&p).unwrap();
        assert_eq!(s.catalog_get("x").unwrap(), None);
        for v in 0..5 {
            s.catalog_put(&format!("{}|redis|7.{v}|", p.id), &p.id, &format!("{{\"v\":{v}}}"))
                .unwrap();
        }
        s.catalog_put("other|redis|8.2|", "other", "{}").unwrap();
        // Only the newest three of this profile remain.
        assert_eq!(s.catalog_get(&format!("{}|redis|7.0|", p.id)).unwrap(), None);
        assert_eq!(
            s.catalog_get(&format!("{}|redis|7.4|", p.id)).unwrap().as_deref(),
            Some("{\"v\":4}")
        );
        s.catalog_put(&format!("{}|redis|7.4|", p.id), &p.id, "{\"v\":44}")
            .unwrap();
        assert_eq!(
            s.catalog_get(&format!("{}|redis|7.4|", p.id)).unwrap().as_deref(),
            Some("{\"v\":44}")
        );
        assert!(s.delete_profile(&p.id).unwrap());
        assert_eq!(s.catalog_get(&format!("{}|redis|7.4|", p.id)).unwrap(), None);
        assert_eq!(s.catalog_get("other|redis|8.2|").unwrap().as_deref(), Some("{}"));
    }

    #[test]
    fn settings_roundtrip() {
        let s = Store::open_in_memory().unwrap();
        assert_eq!(s.get_setting("theme").unwrap(), None);
        s.set_setting("theme", &serde_json::json!("dark")).unwrap();
        assert_eq!(s.get_setting("theme").unwrap(), Some(serde_json::json!("dark")));
    }

    #[test]
    fn secrets_prefer_os_store() {
        let st = SecretStore::new(Box::new(FakeKeyring::default()));
        let r = st.set("p1", SecretKind::Password, "pw", true);
        assert_eq!(r.backend, SecretBackend::Os);
        assert_eq!(st.get("p1", SecretKind::Password).unwrap().as_deref(), Some("pw"));
        st.delete_all("p1").unwrap();
        assert_eq!(st.get("p1", SecretKind::Password).unwrap(), None);
    }

    #[test]
    fn secrets_fall_back_to_session_memory_not_disk() {
        let st = SecretStore::new(Box::new(FakeKeyring {
            fail: true,
            ..Default::default()
        }));
        let r = st.set("p1", SecretKind::Password, "pw", true);
        assert_eq!(r.backend, SecretBackend::Session);
        assert!(r.os_store_error.is_some());
        assert_eq!(st.get("p1", SecretKind::Password).unwrap().as_deref(), Some("pw"));
        let r = st.set("p2", SecretKind::Password, "x", false);
        assert_eq!((r.backend, r.os_store_error), (SecretBackend::Session, None));
    }
}
