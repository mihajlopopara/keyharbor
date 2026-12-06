//! The snapshot library with an in-memory index and the committed golden
//! snapshot file: rebuild, import (new and duplicate), rename rules, delete.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use kh_app::persistence::{ProfileRepository, SnapshotIndex};
use kh_app::snapshot_catalog::{suggested_name, SnapshotCatalog};
use kh_app::snapshot_files::SnapshotLibrary;
use kh_domain::error::{EngineError, EngineResult, ErrorKind};
use kh_domain::profile::{ConnectionProfile, StoredProfile};
use kh_domain::snapshot::{
    AutoSnapshotSettings, FileStatus, ImportResult, SnapshotKind, SnapshotListFilter, SnapshotSummary, SnapshotUsage,
};

#[derive(Default)]
struct Index {
    rows: Mutex<Vec<SnapshotSummary>>,
}

impl SnapshotIndex for Index {
    fn put(&self, e: &SnapshotSummary) -> EngineResult<()> {
        let mut rows = self.rows.lock().unwrap();
        rows.retain(|r| r.id != e.id);
        rows.push(e.clone());
        Ok(())
    }
    fn get(&self, id: &str) -> EngineResult<Option<SnapshotSummary>> {
        Ok(self.rows.lock().unwrap().iter().find(|r| r.id == id).cloned())
    }
    fn by_hash(&self, h: &str) -> EngineResult<Option<SnapshotSummary>> {
        Ok(self.rows.lock().unwrap().iter().find(|r| r.file_hash == h).cloned())
    }
    fn list(&self, _p: Option<&str>, _k: Option<SnapshotKind>) -> EngineResult<Vec<SnapshotSummary>> {
        Ok(self.rows.lock().unwrap().clone())
    }
    fn set_name(&self, id: &str, name: String) -> EngineResult<SnapshotSummary> {
        let mut rows = self.rows.lock().unwrap();
        let r = rows
            .iter_mut()
            .find(|r| r.id == id)
            .ok_or_else(|| EngineError::new(ErrorKind::InvalidInput, "missing"))?;
        r.name = name;
        Ok(r.clone())
    }
    fn set_note(&self, _id: &str, _note: Option<String>) -> EngineResult<SnapshotSummary> {
        unimplemented!()
    }
    fn delete(&self, id: &str) -> EngineResult<bool> {
        let mut rows = self.rows.lock().unwrap();
        let n = rows.len();
        rows.retain(|r| r.id != id);
        Ok(rows.len() != n)
    }
    fn replace_all(&self, entries: &[SnapshotSummary]) -> EngineResult<()> {
        *self.rows.lock().unwrap() = entries.to_vec();
        Ok(())
    }
    fn usage(&self) -> EngineResult<SnapshotUsage> {
        Ok(SnapshotUsage::default())
    }
    fn enforce_retention(&self, _d: &Path, _c: u32, _b: f64, _k: Option<&str>) -> EngineResult<Vec<SnapshotSummary>> {
        Ok(vec![])
    }
    fn settings(&self) -> EngineResult<AutoSnapshotSettings> {
        Ok(AutoSnapshotSettings::default())
    }
    fn set_settings(&self, _s: &AutoSnapshotSettings) -> EngineResult<()> {
        Ok(())
    }
}

struct NoProfiles;

impl ProfileRepository for NoProfiles {
    fn list(&self) -> EngineResult<Vec<StoredProfile>> {
        Ok(vec![])
    }
    fn get(&self, _id: &str) -> EngineResult<ConnectionProfile> {
        unimplemented!()
    }
    fn save(&self, _p: &ConnectionProfile) -> EngineResult<()> {
        unimplemented!()
    }
    fn delete(&self, _id: &str) -> EngineResult<bool> {
        unimplemented!()
    }
    fn duplicate(&self, _id: &str) -> EngineResult<ConnectionProfile> {
        unimplemented!()
    }
    fn touch(&self, _id: &str) -> EngineResult<()> {
        unimplemented!()
    }
    fn export(&self, _ids: &[String]) -> EngineResult<String> {
        unimplemented!()
    }
    fn import(&self, _json: &str) -> EngineResult<Vec<ConnectionProfile>> {
        unimplemented!()
    }
}

fn golden() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../domain/tests/data/snapshot-v1.0.khsnap")
}

fn catalog() -> (SnapshotCatalog, Arc<Index>, PathBuf) {
    let dir = std::env::temp_dir().join(format!("kh-catalog-{}", uuid::Uuid::new_v4()));
    kh_app::snapshot_files::ensure_private_dir(&dir).unwrap();
    let index = Arc::new(Index::default());
    let c = SnapshotCatalog::new(
        index.clone(),
        Arc::new(NoProfiles),
        Arc::new(SnapshotLibrary::default()),
        dir.clone(),
    );
    (c, index, dir)
}

#[tokio::test]
async fn import_adds_once_then_reports_the_duplicate() {
    let (c, index, dir) = catalog();
    let ImportResult::Added(h) = c.import("imp-1", golden()).await.unwrap() else {
        panic!("expected added");
    };
    let row = &h.summary;
    assert!(row.imported);
    assert_eq!(row.kind, SnapshotKind::Manual, "imports never count as undo copies");
    assert!(dir.join(&row.file_name).is_file());
    assert_eq!(index.rows.lock().unwrap().len(), 1);

    let ImportResult::DuplicateOf(dup) = c.import("imp-2", golden()).await.unwrap() else {
        panic!("expected duplicate");
    };
    assert_eq!(dup.id, row.id);
    assert_eq!(dup.file_status, FileStatus::Ok);
    assert_eq!(index.rows.lock().unwrap().len(), 1);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn rebuild_keeps_names_and_skips_foreign_files() {
    let (c, index, dir) = catalog();
    let ImportResult::Added(h) = c.import("imp", golden()).await.unwrap() else {
        panic!("expected added");
    };
    let id = h.summary.id.clone();
    c.rename(id.clone(), "  kept name ".into()).await.unwrap();
    std::fs::write(dir.join("junk.khsnap"), b"not a snapshot").unwrap();
    std::fs::write(dir.join("notes.txt"), b"ignored").unwrap();

    let report = c.rebuild_index().await.unwrap();
    assert_eq!((report.snapshots, report.skipped_files), (1.0, 1.0));
    let rows = index.rows.lock().unwrap().clone();
    assert_eq!((rows[0].id.as_str(), rows[0].name.as_str()), (id.as_str(), "kept name"));
    assert!(rows[0].imported);

    let listed = c
        .list(SnapshotListFilter {
            profile_id: None,
            kind: None,
        })
        .await
        .unwrap();
    assert_eq!(listed[0].file_status, FileStatus::Ok);
    assert!(!listed[0].source_profile_exists);

    assert!(c.delete(id.clone()).await.unwrap());
    assert!(!dir.join(&rows[0].file_name).exists());
    assert!(!c.delete(id).await.unwrap(), "already gone");
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn names_are_checked_and_file_names_are_safe() {
    let (c, _index, dir) = catalog();
    let ImportResult::Added(h) = c.import("imp", golden()).await.unwrap() else {
        panic!("expected added");
    };
    let id = h.summary.id.clone();
    for bad in ["   ", &"x".repeat(201)] {
        assert_eq!(
            c.rename(id.clone(), bad.to_string()).await.unwrap_err().kind,
            ErrorKind::InvalidInput
        );
    }
    let mut row = h.summary.clone();
    row.file_name = "../escape.khsnap".into();
    assert!(c.file(&row).is_err(), "index entries can't point outside the folder");
    assert_eq!(suggested_name("prod: users/*", "resp"), "prod_ users__.resp");
    assert_eq!(suggested_name("///", "khsnap"), "snapshot.khsnap");
    let _ = std::fs::remove_dir_all(dir);
}
