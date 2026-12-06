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
pub use kh_domain::snapshot::format;
pub(crate) mod live;
pub mod restore;
pub use kh_domain::snapshot::types;
pub mod undo;

pub use kh_app::snapshot_files::*;

use std::path::Path;
use std::sync::{Arc, Mutex};

pub use types::*;

use crate::error::EngineResult;
use crate::manager::Engine;

/// Engine-side state of snapshot jobs that work on a connection.
#[derive(Default)]
pub(crate) struct SnapshotJobs {
    /// Compare results (newest last).
    pub(crate) compares: Mutex<Vec<Arc<compare::CompareResult>>>,
    /// Restore plans (newest last); a run takes its plan out.
    pub(crate) plans: Mutex<Vec<restore::StoredPlan>>,
}

impl Engine {
    /// Live progress of a snapshot job by request id (jobs report to the
    /// shared library).
    pub fn snapshot_progress(&self, request_id: &str) -> Option<JobProgress> {
        self.library.snapshot_progress(request_id)
    }

    pub(crate) fn progress_handle(&self, request_id: &str) -> ProgressHandle {
        self.library.progress_handle(request_id)
    }

    /// Free space a capture leaves in the snapshot folder (default 512 MiB).
    /// Tests raise it to exercise the disk-full path.
    #[doc(hidden)]
    pub fn set_snapshot_min_free_bytes(&self, bytes: u64) {
        self.library.set_snapshot_min_free_bytes(bytes);
    }

    pub(crate) fn snapshot_min_free_bytes(&self) -> u64 {
        self.library.snapshot_min_free_bytes()
    }

    pub(crate) fn snapshot_index(&self, path: &Path) -> EngineResult<Arc<view::LoadedIndex>> {
        self.library.snapshot_index(path)
    }

    pub(crate) fn snapshot_forget(&self, path: &Path) {
        self.library.snapshot_forget(path);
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
