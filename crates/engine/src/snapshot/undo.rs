//! Undo copies: before bulk Delete / Set TTL / Remove TTL, a
//! single-key delete and a restore that changes existing keys, the affected
//! keys are captured as an automatic snapshot (exact key list). Set / Remove
//! TTL save TTL-only records; a restore saves the keys it overwrites, changes
//! the TTL of or deletes, plus absent markers for the keys it creates.
//!
//! Undo is a restore of that snapshot with `undo_of` set: overwrite
//! different, original expiry, and the absent markers become deletions of
//! the keys the operation created.
//!
//! The copy is all or nothing: over the key or byte limit of the settings,
//! or with keys that could not be read (e.g. NOPERM), nothing is kept and the
//! caller gets `unavailable` with the reason.

use std::path::Path;

use super::capture::{CaptureJob, CaptureMode, CaptureSource};
use super::types::*;
use crate::bulk::BulkAction;
use crate::error::{EngineError, EngineResult, ErrorKind};
use crate::manager::Engine;

fn unavailable(
    reason: UndoUnavailableReason,
    keys: usize,
    s: &AutoSnapshotSettings,
    skipped: SkippedCounts,
    message: String,
) -> UndoCaptureResult {
    UndoCaptureResult {
        snapshot: None,
        unavailable: Some(UndoUnavailable {
            reason,
            keys: keys as f64,
            limit_keys: s.max_keys as f64,
            limit_bytes: s.max_bytes,
            skipped,
            message,
        }),
    }
}

impl Engine {
    /// Saves the undo copy for an operation into `dir` (the library folder).
    /// `Cancelled` when stopped (nothing is kept). The caller adds the
    /// returned snapshot to the library index and applies the retention.
    pub async fn undo_capture(
        &self,
        req: UndoCaptureRequest,
        settings: &AutoSnapshotSettings,
        dir: &Path,
    ) -> EngineResult<UndoCaptureResult> {
        let label = req.operation_label.trim().to_string();
        if label.is_empty() {
            return Err(EngineError::new(
                ErrorKind::InvalidInput,
                "an operation label is required",
            ));
        }
        let (db, keys, absent, mode, kind) = match &req.source {
            UndoSource::BulkPlan { plan_id, action } => {
                let (db, keys) = self.bulk_plan_keys(plan_id, &req.connection_id)?;
                let (mode, kind) = match action {
                    BulkAction::Delete => (CaptureMode::Values, OperationKind::BulkDelete),
                    BulkAction::Expire { .. } => (CaptureMode::TtlOnly, OperationKind::BulkExpire),
                    BulkAction::Persist => (CaptureMode::TtlOnly, OperationKind::BulkPersist),
                };
                (Some(db), keys, vec![], mode, kind)
            }
            UndoSource::RestorePlan { plan_id } => {
                let (db, keys, absent) = self.with_plan(plan_id, |p| {
                    if p.connection_id != req.connection_id {
                        return Err(EngineError::new(
                            ErrorKind::InvalidInput,
                            "this preview belongs to another connection",
                        ));
                    }
                    let (k, a) = p.undo_keys();
                    Ok((p.db, k, a))
                })?;
                (Some(db), keys, absent, CaptureMode::Values, OperationKind::Restore)
            }
            UndoSource::Keys { keys } => {
                let ks = keys
                    .iter()
                    .map(|k| {
                        k.clone()
                            .into_bytes()
                            .map(|b| (b, None))
                            .map_err(|e| EngineError::new(ErrorKind::InvalidInput, format!("invalid key: {e}")))
                    })
                    .collect::<EngineResult<Vec<_>>>()?;
                (req.db, ks, vec![], CaptureMode::Values, OperationKind::KeyDelete)
            }
        };
        let n = keys.len();
        if !settings.enabled {
            return Ok(unavailable(
                UndoUnavailableReason::Disabled,
                n,
                settings,
                SkippedCounts::default(),
                "Automatic undo copies are off (Settings › Snapshots).".into(),
            ));
        }
        if n > settings.max_keys as usize {
            return Ok(unavailable(
                UndoUnavailableReason::TooManyKeys,
                n,
                settings,
                SkippedCounts::default(),
                format!("{n} keys is more than the undo limit of {} keys", settings.max_keys),
            ));
        }
        let max_bytes = settings.max_bytes.max(0.0) as u64;
        let limits = SnapshotLimits {
            max_keys: (n as u32).clamp(1, HARD_MAX_KEYS),
            max_value_bytes: (max_bytes.min(HARD_MAX_VALUE_BYTES as u64) as u32).max(1 << 20),
            page_elements: DEFAULT_PAGE_ELEMENTS,
        };
        let job = CaptureJob {
            request_id: req.request_id.clone(),
            connection_id: req.connection_id.clone(),
            db,
            source: CaptureSource::Keys(keys),
            mode,
            absent,
            name: format!("Before {label}"),
            note: None,
            kind: SnapshotKind::Automatic,
            operation: Some(SnapshotOperation { kind, label }),
            limits,
            read_phase: JobPhase::SavingUndo,
        };
        let summary = match self.capture_with_limit(job, dir, Some(max_bytes)).await {
            Ok(s) => s,
            Err(e) if e.code.as_deref() == Some("SNAP_UNDO_TOO_LARGE") => {
                return Ok(unavailable(
                    UndoUnavailableReason::TooLarge,
                    n,
                    settings,
                    SkippedCounts::default(),
                    e.message,
                ))
            }
            Err(e) if matches!(e.code.as_deref(), Some("SNAP_DISK_FULL" | "SNAP_IO")) => {
                return Ok(unavailable(
                    UndoUnavailableReason::WriteFailed,
                    n,
                    settings,
                    SkippedCounts::default(),
                    e.message,
                ))
            }
            Err(e) if e.kind == ErrorKind::Cancelled => {
                return Err(EngineError::new(
                    ErrorKind::Cancelled,
                    "Stopped while saving the undo copy. Nothing was changed.",
                ))
            }
            Err(e) => return Err(e),
        };
        let path = dir.join(&summary.file_name);
        let info = super::read_file_info(&path)?;
        let c = info.summary.completeness;
        let discard = || {
            self.snapshot_forget(&path);
            let _ = std::fs::remove_file(&path);
        };
        if c.stopped {
            discard();
            return Err(EngineError::new(
                ErrorKind::Cancelled,
                "Stopped while saving the undo copy. Nothing was changed.",
            ));
        }
        if c.skipped.total() > 0.0 {
            discard();
            let (reason, message) = if c.skipped.too_large > 0.0 {
                (
                    UndoUnavailableReason::TooLarge,
                    format!(
                        "{} keys are larger than the undo limit of {}",
                        c.skipped.too_large,
                        super::fmt_mib(max_bytes)
                    ),
                )
            } else {
                let mut parts = vec![];
                if c.skipped.forbidden > 0.0 {
                    parts.push(format!("forbidden by ACL: {}", c.skipped.forbidden));
                }
                if c.skipped.unsupported > 0.0 {
                    parts.push(format!("unsupported: {}", c.skipped.unsupported));
                }
                if c.skipped.error > 0.0 {
                    parts.push(format!("errors: {}", c.skipped.error));
                }
                (
                    UndoUnavailableReason::Incomplete,
                    format!("{} keys could not be saved ({})", c.skipped.total(), parts.join(", ")),
                )
            };
            return Ok(unavailable(reason, n, settings, c.skipped, message));
        }
        if let UndoSource::RestorePlan { plan_id } = &req.source {
            let id = summary.id.clone();
            let _ = self.with_plan(plan_id, |p| {
                p.undo_snapshot_id = Some(id);
                Ok(())
            });
        }
        Ok(UndoCaptureResult {
            snapshot: Some(summary),
            unavailable: None,
        })
    }
}
