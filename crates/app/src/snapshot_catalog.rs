//! The user's snapshot library: index entries and their files in the snapshot
//! folder. Listing, renaming, deleting, rebuilding the index, settings and
//! retention of automatic copies, import, export, and recording what a
//! capture produced. Paths never come from the UI: files live in the folder
//! under names the index holds; export and import paths come from native
//! dialogs opened by the desktop shell.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use kh_domain::error::{EngineError, EngineResult, ErrorKind};
use kh_domain::snapshot::{
    ExportFormat, ExportReport, ExportRequest, FileStatus, ImportResult, RebuildReport, RestorePlanRequest,
    SnapshotHeader, SnapshotKeyDetails, SnapshotKeysPage, SnapshotKeysRequest, SnapshotKind, SnapshotListFilter,
    SnapshotSettings, SnapshotSummary, SnapshotValueRequest, UndoCaptureResult,
};

use crate::persistence::{ProfileRepository, SnapshotIndex};
use crate::snapshot_files::{self as files, SnapshotLibrary};

pub struct SnapshotCatalog {
    index: Arc<dyn SnapshotIndex>,
    profiles: Arc<dyn ProfileRepository>,
    library: Arc<SnapshotLibrary>,
    /// The snapshot folder (user-only permissions).
    dir: PathBuf,
}

/// Where a snapshot goes when exported: what the save dialog suggests.
pub struct ExportTarget {
    pub file_name: String,
    pub extension: &'static str,
    pub label: &'static str,
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> EngineResult<T> + Send + 'static) -> EngineResult<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| EngineError::new(ErrorKind::Internal, e.to_string()))?
}

fn internal(message: String) -> EngineError {
    EngineError::new(ErrorKind::Internal, message)
}

fn file_missing(path: &Path) -> EngineError {
    EngineError {
        kind: ErrorKind::InvalidInput,
        code: Some("SNAP_FILE_MISSING".into()),
        message: format!("The snapshot file is missing: {}", path.display()),
    }
}

/// A file name for the save dialog: the snapshot name without characters
/// that file systems refuse.
pub fn suggested_name(name: &str, ext: &str) -> String {
    let clean: String = name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || " -_.".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect::<String>()
        .trim()
        .chars()
        .take(80)
        .collect();
    let base = if clean.trim_matches(['.', '_', ' ']).is_empty() {
        "snapshot".to_string()
    } else {
        clean
    };
    format!("{base}.{ext}")
}

impl SnapshotCatalog {
    pub fn new(
        index: Arc<dyn SnapshotIndex>,
        profiles: Arc<dyn ProfileRepository>,
        library: Arc<SnapshotLibrary>,
        dir: PathBuf,
    ) -> Self {
        SnapshotCatalog {
            index,
            profiles,
            library,
            dir,
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The file of an index entry. File names are checked to be plain names
    /// inside the snapshot folder.
    pub fn file(&self, s: &SnapshotSummary) -> EngineResult<PathBuf> {
        let n = &s.file_name;
        if n.is_empty() || n.contains('/') || n.contains('\\') || n.contains("..") {
            return Err(internal("invalid snapshot file name in the index".into()));
        }
        Ok(self.dir.join(n))
    }

    pub async fn entry(&self, id: String) -> EngineResult<SnapshotSummary> {
        let index = self.index.clone();
        blocking(move || index.get(&id))
            .await?
            .ok_or_else(|| EngineError::new(ErrorKind::InvalidInput, "this snapshot is no longer in the library"))
    }

    /// Entry and file of a snapshot, refused when the file is missing.
    pub async fn source(&self, id: String) -> EngineResult<(SnapshotSummary, PathBuf)> {
        let row = self.entry(id).await?;
        let path = self.file(&row)?;
        if !path.is_file() {
            return Err(file_missing(&path));
        }
        Ok((row, path))
    }

    /// Like `source`, and the file still has the checksum recorded when it
    /// was added (compare and restore trust its content after that).
    pub async fn verified_source(&self, request_id: &str, id: String) -> EngineResult<(SnapshotSummary, PathBuf)> {
        let (row, path) = self.source(id).await?;
        self.verify(request_id, &row, &path).await?;
        Ok((row, path))
    }

    /// The file still has the checksum recorded for its entry (hashed again
    /// only when its size or modification time changed). Stop: `cancel`.
    pub async fn verify(&self, request_id: &str, row: &SnapshotSummary, path: &Path) -> EngineResult<()> {
        self.library.snapshot_verify(request_id, path, &row.file_hash).await
    }

    /// Undo mode (`undo_of`) only restores an automatic snapshot onto
    /// itself.
    pub fn check_undo(req: &RestorePlanRequest, row: &SnapshotSummary) -> EngineResult<()> {
        if let Some(u) = &req.undo_of {
            if u != &req.snapshot_id || row.kind != SnapshotKind::Automatic {
                return Err(EngineError::new(
                    ErrorKind::InvalidInput,
                    "Undo restores an automatic snapshot (undo copy) onto where the change happened",
                ));
            }
        }
        Ok(())
    }

    async fn profile_ids(&self) -> EngineResult<HashSet<String>> {
        let profiles = self.profiles.clone();
        Ok(blocking(move || profiles.list())
            .await?
            .into_iter()
            .map(|p| p.profile.id)
            .collect())
    }

    /// Fills the fields that depend on this machine (file present, profile
    /// exists).
    fn with_local_status(&self, mut s: SnapshotSummary, profiles: &HashSet<String>) -> SnapshotSummary {
        s.file_status = match self.file(&s) {
            Ok(p) if p.is_file() => FileStatus::Ok,
            _ => FileStatus::Missing,
        };
        s.source_profile_exists = profiles.contains(&s.source_profile_id);
        s
    }

    pub async fn list(&self, filter: SnapshotListFilter) -> EngineResult<Vec<SnapshotSummary>> {
        let profiles = self.profile_ids().await?;
        let index = self.index.clone();
        let rows = blocking(move || index.list(filter.profile_id.as_deref(), filter.kind)).await?;
        Ok(rows.into_iter().map(|r| self.with_local_status(r, &profiles)).collect())
    }

    pub async fn open(&self, id: String) -> EngineResult<SnapshotHeader> {
        let profiles = self.profile_ids().await?;
        let row = self.with_local_status(self.entry(id).await?, &profiles);
        let path = self.file(&row)?;
        if row.file_status == FileStatus::Missing {
            return Err(file_missing(&path));
        }
        let p = path.clone();
        let info = blocking(move || files::read_file_info(&p)).await?;
        Ok(files::header_dto(row, &info, 0, path.display().to_string()))
    }

    pub async fn keys(&self, req: SnapshotKeysRequest) -> EngineResult<SnapshotKeysPage> {
        let path = self.file(&self.entry(req.snapshot_id.clone()).await?)?;
        let library = self.library.clone();
        blocking(move || library.snapshot_keys(&path, &req)).await
    }

    pub async fn value(&self, req: SnapshotValueRequest) -> EngineResult<SnapshotKeyDetails> {
        let path = self.file(&self.entry(req.snapshot_id.clone()).await?)?;
        let library = self.library.clone();
        blocking(move || library.snapshot_value(&path, &req)).await
    }

    pub async fn rename(&self, id: String, name: String) -> EngineResult<SnapshotSummary> {
        let name = name.trim().to_string();
        if name.is_empty() || name.chars().count() > 200 {
            return Err(EngineError::new(
                ErrorKind::InvalidInput,
                "Enter a name (at most 200 characters).",
            ));
        }
        let profiles = self.profile_ids().await?;
        let index = self.index.clone();
        let row = blocking(move || index.set_name(&id, name)).await?;
        Ok(self.with_local_status(row, &profiles))
    }

    pub async fn set_note(&self, id: String, note: Option<String>) -> EngineResult<SnapshotSummary> {
        let note = note.filter(|n| !n.trim().is_empty());
        if note.as_ref().is_some_and(|n| n.chars().count() > 2000) {
            return Err(EngineError::new(
                ErrorKind::InvalidInput,
                "The note is limited to 2,000 characters.",
            ));
        }
        let profiles = self.profile_ids().await?;
        let index = self.index.clone();
        let row = blocking(move || index.set_note(&id, note)).await?;
        Ok(self.with_local_status(row, &profiles))
    }

    /// Removes the file and the index entry; with a missing file, the entry
    /// only.
    pub async fn delete(&self, id: String) -> EngineResult<bool> {
        let index = self.index.clone();
        let lookup = id.clone();
        let Some(row) = blocking(move || index.get(&lookup)).await? else {
            return Ok(false);
        };
        let path = self.file(&row)?;
        self.library.snapshot_forget(&path);
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(internal(format!("cannot delete {}: {e}", path.display()))),
        }
        let index = self.index.clone();
        blocking(move || index.delete(&id)).await
    }

    /// Reads every snapshot file in the folder again and replaces the index.
    /// Names, notes and the imported flag of entries that still exist are
    /// kept.
    pub async fn rebuild_index(&self) -> EngineResult<RebuildReport> {
        let index = self.index.clone();
        let old: HashMap<String, SnapshotSummary> = blocking(move || index.list(None, None))
            .await?
            .into_iter()
            .map(|r| (r.id.clone(), r))
            .collect();
        let dir = self.dir.clone();
        let (rows, skipped) = blocking(move || {
            let mut rows: Vec<SnapshotSummary> = vec![];
            let mut seen = HashSet::new();
            let mut skipped = 0u64;
            let entries =
                std::fs::read_dir(&dir).map_err(|e| internal(format!("cannot read {}: {e}", dir.display())))?;
            for ent in entries.flatten() {
                let path = ent.path();
                let Some(name) = path.file_name().and_then(|n| n.to_str()).map(str::to_owned) else {
                    continue;
                };
                if !name.ends_with(".khsnap") || !path.is_file() {
                    continue;
                }
                // The same full validation as an import: the folder may
                // hold files that were copied in by hand.
                let valid = std::fs::File::open(&path)
                    .ok()
                    .and_then(|f| kh_domain::snapshot::format::validate(std::io::BufReader::new(f), |_| true).ok());
                if valid.is_none() {
                    skipped += 1;
                    continue;
                }
                let (info, hash) = match files::read_file_info(&path).and_then(|i| Ok((i, files::file_sha256(&path)?)))
                {
                    Ok(x) => x,
                    Err(_) => {
                        skipped += 1;
                        continue;
                    }
                };
                let mut row = files::summary_from_file(&info, &name, &hash);
                // Imported files may have been given a new id (the file name).
                let stem = name.trim_end_matches(".khsnap");
                if uuid::Uuid::parse_str(stem).is_ok() {
                    row.id = stem.to_string();
                }
                if !seen.insert(row.id.clone()) {
                    skipped += 1;
                    continue;
                }
                if let Some(o) = old.get(&row.id) {
                    row.name = o.name.clone();
                    row.note = o.note.clone();
                    row.imported = o.imported;
                }
                rows.push(row);
            }
            Ok((rows, skipped))
        })
        .await?;
        let n = rows.len();
        let index = self.index.clone();
        blocking(move || index.replace_all(&rows)).await?;
        Ok(RebuildReport {
            snapshots: n as f64,
            skipped_files: skipped as f64,
        })
    }

    pub async fn settings(&self) -> EngineResult<SnapshotSettings> {
        let index = self.index.clone();
        let (auto, usage) = blocking(move || Ok((index.settings()?, index.usage()?))).await?;
        Ok(SnapshotSettings {
            auto,
            folder_display: self.dir.display().to_string(),
            usage,
        })
    }

    /// Validated against the hard limits; folder and usage are ignored.
    /// Lowered limits apply at once (the Settings dialog asks first).
    pub async fn set_settings(&self, settings: SnapshotSettings) -> EngineResult<SnapshotSettings> {
        settings
            .auto
            .validate()
            .map_err(|e| EngineError::new(ErrorKind::InvalidInput, e))?;
        let (index, auto) = (self.index.clone(), settings.auto);
        blocking(move || index.set_settings(&auto)).await?;
        self.apply_retention(String::new()).await;
        self.settings().await
    }

    /// Deletes the automatic snapshots beyond the retention limits (never
    /// `keep_id`). Failures are logged: retention never fails the work that
    /// triggered it.
    pub async fn apply_retention(&self, keep_id: String) {
        let (index, dir) = (self.index.clone(), self.dir.clone());
        let r = blocking(move || {
            let a = index.settings()?;
            index.enforce_retention(&dir, a.keep_count, a.keep_bytes, Some(&keep_id))
        })
        .await;
        match r {
            Ok(removed) => {
                for x in removed {
                    self.library.snapshot_forget(&self.dir.join(&x.file_name));
                }
            }
            Err(e) => tracing::warn!("snapshot retention: {}", e.message),
        }
    }

    /// Adds what a capture wrote to the index; the file is removed if that
    /// fails, so the folder never holds a file the library doesn't list.
    pub async fn record_capture(&self, mut summary: SnapshotSummary) -> EngineResult<SnapshotSummary> {
        summary.source_profile_exists = true;
        let row = summary.clone();
        let path = self.file(&row)?;
        let index = self.index.clone();
        if let Err(e) = blocking(move || index.put(&row)).await {
            let _ = std::fs::remove_file(&path);
            return Err(e);
        }
        Ok(summary)
    }

    /// Records an undo copy (if one was saved) and applies the retention
    /// limits, keeping that copy.
    pub async fn record_undo(&self, mut r: UndoCaptureResult) -> EngineResult<UndoCaptureResult> {
        if let Some(s) = r.snapshot.take() {
            let s = self.record_capture(s).await?;
            self.apply_retention(s.id.clone()).await;
            r.snapshot = Some(s);
        }
        Ok(r)
    }

    pub async fn undo_settings(&self) -> EngineResult<kh_domain::snapshot::AutoSnapshotSettings> {
        let index = self.index.clone();
        blocking(move || index.settings()).await
    }

    /// The source file of an export and what the save dialog should offer.
    pub async fn export_target(&self, req: &ExportRequest) -> EngineResult<ExportTarget> {
        if req.strip_source {
            return Err(EngineError::new(
                ErrorKind::Unsupported,
                "Removing source details on export is not available yet",
            ));
        }
        let row = self.entry(req.snapshot_id.clone()).await?;
        if !self.file(&row)?.is_file() {
            return Err(EngineError::new(
                ErrorKind::InvalidInput,
                "The snapshot file is missing",
            ));
        }
        let (extension, label) = match req.format {
            ExportFormat::Khsnap => ("khsnap", "KeyHarbor snapshot"),
            ExportFormat::Resp => ("resp", "Redis commands for redis-cli --pipe"),
            ExportFormat::Ndjson => ("ndjson", "NDJSON"),
        };
        Ok(ExportTarget {
            file_name: suggested_name(&row.name, extension),
            extension,
            label,
        })
    }

    /// Writes the export to `out` (a path picked in the native dialog).
    pub async fn export(&self, req: ExportRequest, out: PathBuf) -> EngineResult<ExportReport> {
        let row = self.entry(req.snapshot_id.clone()).await?;
        let src = self.file(&row)?;
        self.library
            .snapshot_export(
                &req.request_id,
                src,
                out,
                req.format,
                req.resp_level,
                Some(row.file_hash),
            )
            .await
    }

    /// Validates a picked file completely, then adds it to the library (or
    /// reports a duplicate or a refusal). Never writes to a store.
    pub async fn import(&self, request_id: &str, path: PathBuf) -> EngineResult<ImportResult> {
        // Copied first, and the copy is what gets checked and kept; it
        // removes itself on every early return below.
        let copy = match self.library.snapshot_import_copy(request_id, path, &self.dir).await {
            Ok(c) => c,
            Err(e) => {
                return match files::export::refusal_of(&e) {
                    Some(r) => Ok(ImportResult::Refused(r)),
                    None => Err(e),
                }
            }
        };
        let v = &copy.validated;
        let profiles = self.profile_ids().await?;
        let (index, hash) = (self.index.clone(), v.file_hash.clone());
        if let Some(dup) = blocking(move || index.by_hash(&hash)).await? {
            return Ok(ImportResult::DuplicateOf(Box::new(
                self.with_local_status(dup, &profiles),
            )));
        }
        let mut id = v.header.snapshot_id.clone();
        let (index, lookup) = (self.index.clone(), id.clone());
        let taken = blocking(move || index.get(&lookup)).await?;
        if uuid::Uuid::parse_str(&id).is_err() || taken.is_some() || self.dir.join(format!("{id}.khsnap")).exists() {
            id = uuid::Uuid::new_v4().to_string();
        }
        let file_name = format!("{id}.khsnap");
        let dest = self.dir.join(&file_name);
        copy.commit(&dest)?;
        let info = files::FileInfo {
            minor: v.minor,
            header: v.header.clone(),
            summary: v.summary.clone(),
            key_count: v.trailer.key_count,
            skipped_count: v.trailer.skipped_count,
            size: v.size,
        };
        let mut row = files::summary_from_file(&info, &file_name, &v.file_hash);
        row.id = id;
        row.imported = true;
        // An imported file is never an undo copy of this machine: it must not
        // enable Undo mode (absent markers become deletions) nor take part in
        // the automatic retention (a far-future creation time would evict
        // real undo copies).
        row.kind = SnapshotKind::Manual;
        let (index, put) = (self.index.clone(), row.clone());
        if let Err(e) = blocking(move || index.put(&put)).await {
            let _ = std::fs::remove_file(&dest);
            return Err(e);
        }
        let row = self.with_local_status(row, &profiles);
        Ok(ImportResult::Added(Box::new(files::header_dto(
            row,
            &info,
            v.unknown_record_kinds,
            dest.display().to_string(),
        ))))
    }
}
