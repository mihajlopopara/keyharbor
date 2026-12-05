//! Snapshots: typed capture of a database (or part of it) into a KeyHarbor
//! snapshot file, the library viewer, and file export / import.
//!
//! - `format`: the `.khsnap` binary format.
//! - `capture`: the capture job (key list first, then values in batches).
//! - `view`: key list and value pages read from a file's index.
//! - `export`: `.khsnap` copy, RESP command file, NDJSON; import validation.
//! - `live`: the live side of compare / restore (heads, values, diff).
//! - `compare`: snapshot vs live.
//! - `restore`: exact plan, selection, staged run.
//! - `undo`: automatic undo copies before destructive operations.
//!
//! The engine never chooses paths: the desktop layer passes the snapshot
//! folder and the files picked in native dialogs.
//!
//! Long jobs follow the bulk pattern: a request id, progress in
//! `snapshot_progress(request_id)` (see `JobPhase`), and `cancel(request_id)`.

pub mod capture;
pub mod compare;
pub mod export;
pub use kh_domain::snapshot::format;
pub(crate) mod live;
pub mod restore;
pub use kh_domain::snapshot::types;
pub mod undo;
pub mod view;

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

pub use types::*;

use crate::error::{EngineError, ErrorKind};
use crate::manager::Engine;
use format::{FormatError, SnapReader};

/// Engine-side state of snapshot jobs.
pub(crate) struct SnapshotJobs {
    progress: Arc<Mutex<HashMap<String, JobProgress>>>,
    /// Loaded file indexes (viewer), most recent last.
    indexes: Mutex<Vec<(PathBuf, Arc<view::LoadedIndex>)>>,
    min_free_bytes: AtomicU64,
    /// Compare results (newest last).
    pub(crate) compares: Mutex<Vec<Arc<compare::CompareResult>>>,
    /// Restore plans (newest last); a run takes its plan out.
    pub(crate) plans: Mutex<Vec<restore::StoredPlan>>,
    /// Library files whose SHA-256 was checked: path -> (stamp, hash).
    verified: Mutex<HashMap<PathBuf, (FileStamp, String)>>,
}

/// Size and modification time of a file: a change of either means the
/// content must be checked again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FileStamp {
    len: u64,
    modified: Option<std::time::SystemTime>,
}

impl FileStamp {
    pub(crate) fn of(path: &Path) -> Result<FileStamp, EngineError> {
        let m = std::fs::metadata(path).map_err(|e| io_error("cannot open", path, e))?;
        Ok(FileStamp {
            len: m.len(),
            modified: m.modified().ok(),
        })
    }
}

/// Error for a library file whose content is no longer what was added.
pub(crate) fn file_changed(path: &Path) -> EngineError {
    EngineError {
        kind: ErrorKind::InvalidInput,
        code: Some("SNAP_FILE_CHANGED".into()),
        message: format!(
            "The snapshot file was changed or damaged after it was added to the library (its checksum no longer matches), so it is not used. Delete it from the library, or import the original file again. File: {}",
            path.display()
        ),
    }
}

impl Default for SnapshotJobs {
    fn default() -> Self {
        SnapshotJobs {
            progress: Default::default(),
            indexes: Default::default(),
            min_free_bytes: AtomicU64::new(MIN_FREE_BYTES),
            compares: Default::default(),
            plans: Default::default(),
            verified: Default::default(),
        }
    }
}

/// Publishes a job's progress under its request id until dropped.
/// Reusable by every snapshot job (capture, compare, restore, undo, export, import).
pub(crate) struct ProgressHandle {
    map: Arc<Mutex<HashMap<String, JobProgress>>>,
    id: String,
    owner: bool,
}

impl ProgressHandle {
    pub(crate) fn set(&self, phase: JobPhase, count: u64, total: u64, bytes: u64, bytes_total: u64) {
        self.map.lock().unwrap().insert(
            self.id.clone(),
            JobProgress {
                phase,
                count: count as f64,
                total: total as f64,
                bytes: bytes as f64,
                bytes_total: bytes_total as f64,
            },
        );
    }

    /// A copy that doesn't clear the progress when dropped (for worker threads).
    pub(crate) fn shared(&self) -> ProgressHandle {
        ProgressHandle {
            map: self.map.clone(),
            id: self.id.clone(),
            owner: false,
        }
    }
}

impl Drop for ProgressHandle {
    fn drop(&mut self) {
        if self.owner {
            self.map.lock().unwrap().remove(&self.id);
        }
    }
}

impl Engine {
    /// Live progress of a snapshot job (capture, export, import, …) by request id.
    pub fn snapshot_progress(&self, request_id: &str) -> Option<JobProgress> {
        self.snapshots.progress.lock().unwrap().get(request_id).cloned()
    }

    pub(crate) fn progress_handle(&self, request_id: &str) -> ProgressHandle {
        ProgressHandle {
            map: self.snapshots.progress.clone(),
            id: request_id.to_string(),
            owner: true,
        }
    }

    /// Free space a capture leaves in the snapshot folder (default 512 MiB).
    /// Tests raise it to exercise the disk-full path.
    #[doc(hidden)]
    pub fn set_snapshot_min_free_bytes(&self, bytes: u64) {
        self.snapshots.min_free_bytes.store(bytes, Ordering::Relaxed);
    }

    pub(crate) fn snapshot_min_free_bytes(&self) -> u64 {
        self.snapshots.min_free_bytes.load(Ordering::Relaxed)
    }

    /// Drops a cached index (after delete or replace).
    pub fn snapshot_forget(&self, path: &Path) {
        self.snapshots.indexes.lock().unwrap().retain(|(p, _)| p != path);
        self.snapshots.verified.lock().unwrap().remove(path);
    }

    /// Checks that a library file still has the SHA-256 the library recorded
    /// when it was captured or imported (compare and restore read it as
    /// trusted after that). The whole file is hashed once, then again only
    /// when its size or modification time changes. Progress: phase
    /// `validating`; Stop: `cancel(request_id)`. Error code `SNAP_FILE_CHANGED`.
    pub async fn snapshot_verify(
        &self,
        request_id: &str,
        path: &Path,
        expected_sha256: &str,
    ) -> Result<(), EngineError> {
        let stamp = FileStamp::of(path)?;
        let cached = self.snapshots.verified.lock().unwrap().get(path).cloned();
        if let Some((s, h)) = cached {
            if s == stamp {
                return if h.eq_ignore_ascii_case(expected_sha256) {
                    Ok(())
                } else {
                    Err(file_changed(path))
                };
            }
        }
        // Content may differ from what an earlier read cached.
        self.snapshots.indexes.lock().unwrap().retain(|(p, _)| p != path);
        let token = tokio_util::sync::CancellationToken::new();
        let _op = self.register_op(request_id, "", token.clone())?;
        let progress = self.progress_handle(request_id);
        let shared = progress.shared();
        let p = path.to_path_buf();
        let hash = tokio::task::spawn_blocking(move || -> Result<String, EngineError> {
            use sha2::Digest;
            let mut f = std::fs::File::open(&p).map_err(|e| io_error("cannot open", &p, e))?;
            let mut h = sha2::Sha256::new();
            let mut buf = vec![0u8; 1 << 20];
            let mut done = 0u64;
            loop {
                if token.is_cancelled() {
                    return Err(EngineError::new(
                        ErrorKind::Cancelled,
                        "Stopped. Nothing was read or written.",
                    ));
                }
                let n = f.read(&mut buf).map_err(|e| io_error("cannot read", &p, e))?;
                if n == 0 {
                    break;
                }
                h.update(&buf[..n]);
                done += n as u64;
                shared.set(JobPhase::Validating, 0, 0, done, stamp.len);
            }
            Ok(hex::encode(h.finalize()))
        })
        .await
        .map_err(|e| EngineError::new(ErrorKind::Internal, e.to_string()))??;
        drop(progress);
        // Cached only if the file didn't change while it was read.
        if FileStamp::of(path)? == stamp {
            self.snapshots
                .verified
                .lock()
                .unwrap()
                .insert(path.to_path_buf(), (stamp, hash.clone()));
        }
        if hash.eq_ignore_ascii_case(expected_sha256) {
            Ok(())
        } else {
            Err(file_changed(path))
        }
    }

    /// Drops the compares and restore plans of a closed connection.
    pub(crate) fn snapshots_close_for(&self, connection_id: &str) {
        self.snapshots
            .compares
            .lock()
            .unwrap()
            .retain(|c| c.connection_id != connection_id);
        self.snapshots
            .plans
            .lock()
            .unwrap()
            .retain(|p| p.connection_id != connection_id);
    }
}

/// Maps a format error to an engine error with a stable code (`SNAP_*`).
pub fn format_error(e: FormatError) -> EngineError {
    let code = match &e {
        FormatError::NotSnapshot => "SNAP_NOT_SNAPSHOT",
        FormatError::NewerMajor { .. } => "SNAP_NEWER_MAJOR",
        FormatError::Incomplete => "SNAP_INCOMPLETE",
        FormatError::Integrity => "SNAP_INTEGRITY",
        FormatError::Damaged(_) => "SNAP_DAMAGED",
        FormatError::Cancelled => "SNAP_CANCELLED",
        FormatError::Io(_) => "SNAP_IO",
    };
    let kind = match &e {
        FormatError::Cancelled => ErrorKind::Cancelled,
        FormatError::Io(_) => ErrorKind::Internal,
        _ => ErrorKind::InvalidInput,
    };
    EngineError {
        kind,
        code: Some(code.into()),
        message: e.to_string(),
    }
}

pub(crate) fn io_error(what: &str, path: &Path, e: std::io::Error) -> EngineError {
    EngineError {
        kind: ErrorKind::Internal,
        code: Some("SNAP_IO".into()),
        message: format!("{what} {}: {e}", path.display()),
    }
}

/// Header, summary and trailer of a library file (cheap: no full read).
#[derive(Debug, Clone)]
pub struct FileInfo {
    pub minor: u16,
    pub header: FileHeader,
    pub summary: FileSummary,
    pub key_count: u64,
    pub skipped_count: u64,
    pub size: u64,
}

pub fn read_file_info(path: &Path) -> Result<FileInfo, EngineError> {
    let f = std::fs::File::open(path).map_err(|e| io_error("cannot open", path, e))?;
    let mut r = SnapReader::open(std::io::BufReader::new(f)).map_err(format_error)?;
    Ok(FileInfo {
        minor: r.minor,
        header: r.header().map_err(format_error)?,
        summary: r.summary().map_err(format_error)?,
        key_count: r.trailer.key_count,
        skipped_count: r.trailer.skipped_count,
        size: r.file_len(),
    })
}

/// SHA-256 (hex) of a whole file, as `sha256sum` prints it.
pub fn file_sha256(path: &Path) -> Result<String, EngineError> {
    use sha2::Digest;
    let mut f = std::fs::File::open(path).map_err(|e| io_error("cannot open", path, e))?;
    let mut h = sha2::Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf).map_err(|e| io_error("cannot read", path, e))?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(hex::encode(h.finalize()))
}

/// Library entry for a file (name and note from the file; the index may override them).
pub fn summary_from_file(info: &FileInfo, file_name: &str, file_hash: &str) -> SnapshotSummary {
    let h = &info.header;
    let c = &info.summary.completeness;
    SnapshotSummary {
        id: h.snapshot_id.clone(),
        name: h.name.clone(),
        note: h.note.clone(),
        kind: h.kind,
        imported: false,
        operation: h.operation.clone(),
        source_profile_id: h.source.profile_id.clone(),
        source_name: h.source.name.clone(),
        source_profile_exists: false,
        address: h.source.address.clone(),
        server_version: h.source.server_version.clone(),
        topology: h.source.topology.clone(),
        db: h.db,
        scope: h.scope(),
        created_ms: h.created_ms as f64,
        duration_ms: info.summary.duration_ms,
        key_count: info.key_count as f64,
        planned_keys: c.planned_keys,
        size_bytes: info.size as f64,
        state: c.state(),
        file_status: FileStatus::Ok,
        file_hash: file_hash.to_string(),
        file_name: file_name.to_string(),
    }
}

/// The detail header DTO for a library entry and its file.
pub fn header_dto(
    summary: SnapshotSummary,
    info: &FileInfo,
    unknown_record_kinds: u64,
    file_display: String,
) -> SnapshotHeader {
    let h = &info.header;
    SnapshotHeader {
        writer_version: h.writer.clone(),
        format_version: format!("{}.{}", format::FORMAT_MAJOR, info.minor),
        server_name: h.source.server_name.clone(),
        server_mode: h.source.server_mode.clone(),
        modules: h.source.modules.clone(),
        nodes: info.summary.nodes.iter().map(|(a, n)| (a.clone(), *n as f64)).collect(),
        clock_basis: h.clock_basis,
        limits: h.limits,
        completeness: info.summary.completeness,
        warnings: info.summary.warnings.clone(),
        field_ttls: h.field_ttls,
        unknown_record_kinds: unknown_record_kinds as f64,
        file_display,
        summary,
    }
}

/// Creates the snapshot folder, readable only by the user (0700 on Unix; on
/// Windows the per-user app data folder already carries a user-only ACL).
pub fn ensure_private_dir(dir: &Path) -> Result<(), EngineError> {
    std::fs::create_dir_all(dir).map_err(|e| io_error("cannot create", dir, e))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| io_error("cannot restrict", dir, e))?;
    }
    Ok(())
}

/// Creates (or truncates) a file readable only by the user (0600 on Unix).
pub fn create_private_file(path: &Path) -> Result<std::fs::File, EngineError> {
    let mut o = std::fs::OpenOptions::new();
    o.read(true).write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    let f = o.open(path).map_err(|e| io_error("cannot create", path, e))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // An existing file keeps its mode with `mode()`; force it.
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
            .map_err(|e| io_error("cannot restrict", path, e))?;
    }
    Ok(f)
}

/// Copies a file into the library with user-only permissions.
pub fn copy_private(from: &Path, to: &Path) -> Result<u64, EngineError> {
    let mut src = std::fs::File::open(from).map_err(|e| io_error("cannot open", from, e))?;
    let mut dst = create_private_file(to)?;
    let n = std::io::copy(&mut src, &mut dst).map_err(|e| io_error("cannot write", to, e))?;
    dst.sync_all().map_err(|e| io_error("cannot write", to, e))?;
    Ok(n)
}

/// Free bytes on the volume holding `dir`.
pub(crate) fn free_space(dir: &Path) -> Option<u64> {
    fs4::available_space(dir).ok()
}

pub(crate) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub(crate) fn fmt_mib(bytes: u64) -> String {
    format!("{:.1} MiB", bytes as f64 / (1u64 << 20) as f64)
}
