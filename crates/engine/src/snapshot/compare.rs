//! Compare a snapshot with a live connection and database.
//!
//! Every snapshot record is looked up live in batches (one pipeline of heads
//! per batch, then the values of the keys whose type matches), and put in one
//! category: identical, value differs, type differs, TTL differs (presence or
//! more than 1 s), only in snapshot. Pattern and whole-db snapshots then scan
//! the same scope live (every primary on Cluster) for keys added since (only
//! live). DUMP records are compared by their payload bytes. Stop is honoured
//! between batches; the result then covers the compared keys and is marked
//! stopped. The result stays in memory (newest 8) for `compare_keys` and
//! `compare_key` until it is discarded or its connection closes.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use tokio_util::sync::CancellationToken;

use super::format::IndexEntry;
use super::live::*;
use super::types::*;
use super::view::matcher;
use super::{format_error, now_ms};
use crate::bulk::BulkFailure;
use crate::error::{EngineError, EngineResult, ErrorKind};
use crate::keyspace::ScanRequest;
use crate::manager::Engine;
use crate::value::{Arg, Blob};

const MAX_COMPARES: usize = 8;
const MAX_ONLY_LIVE: usize = 1_000_000;
const MAX_FAILURES: usize = 50;
const MAX_KEY_BYTES: usize = 1 << 20;
const MAX_ROWS: u32 = 5000;

pub(crate) struct Row {
    pub key: Vec<u8>,
    pub category: CompareCategory,
    pub snap_type: Option<String>,
    pub live_type: Option<String>,
    pub dump: bool,
    pub snap_expiry: Option<i64>,
    pub live_expiry: Option<i64>,
    pub change: ChangeSummary,
}

impl Row {
    fn dto(&self) -> CompareRow {
        CompareRow {
            key: Blob::from_bytes(&self.key, MAX_KEY_BYTES),
            category: self.category,
            snap_type: self.snap_type.clone(),
            live_type: self.live_type.clone(),
            snap_expiry_ms: self.snap_expiry.map(|x| x as f64),
            live_expiry_ms: self.live_expiry.map(|x| x as f64),
            change: self.change,
        }
    }

    fn type_name(&self) -> Option<&str> {
        self.snap_type.as_deref().or(self.live_type.as_deref())
    }
}

pub(crate) struct CompareResult {
    pub id: String,
    pub connection_id: String,
    pub db: u32,
    pub path: PathBuf,
    /// The file as the compare read it; a changed file gives no more diffs.
    pub stamp: super::FileStamp,
    /// Sorted by key bytes.
    pub rows: Vec<Row>,
}

impl CompareResult {
    /// Rows matching categories (empty = all), search and type filter.
    pub(crate) fn matching<'a>(
        &'a self,
        categories: &'a [CompareCategory],
        search: Option<&'a str>,
        type_filter: Option<&'a str>,
    ) -> impl Iterator<Item = &'a Row> + 'a {
        let ok = matcher(search);
        self.rows.iter().filter(move |r| {
            (categories.is_empty() || categories.contains(&r.category))
                && type_matches(type_filter, r.type_name(), r.dump)
                && ok(&r.key)
        })
    }
}

/// Category and change summary of one snapshot record against its live head
/// (and value, when the types match).
pub(crate) fn classify(
    e: &IndexEntry,
    head: &LiveHead,
    snap: Option<&Val>,
    live: Option<&Val>,
) -> (CompareCategory, ChangeSummary, Option<Diff>) {
    let ttl_differs = !ttl_eq(e.expiry_ms, head.expiry, TTL_TOLERANCE_MS);
    let mut change = ChangeSummary {
        ttl_differs,
        serialized: e.record == RecordKind::Dump,
        ..Default::default()
    };
    if e.record == RecordKind::Absent {
        let c = if head.exists() {
            CompareCategory::OnlyLive
        } else {
            CompareCategory::Identical
        };
        change.ttl_differs = false;
        return (c, change, None);
    }
    if !head.exists() {
        return (CompareCategory::OnlyInSnapshot, change, None);
    }
    if head.ty != e.key_type {
        return (CompareCategory::TypeDiffers, change, None);
    }
    let ttl_cat = if ttl_differs {
        CompareCategory::TtlDiffers
    } else {
        CompareCategory::Identical
    };
    if e.record == RecordKind::TtlOnly {
        return (ttl_cat, change, None);
    }
    match (snap, live) {
        (Some(s), Some(l)) => {
            let d = diff(s, l, FieldRule::Same, TTL_TOLERANCE_MS, MAX_ELEMENT_DIFFS);
            let mut ch = d.change;
            ch.ttl_differs = ttl_differs;
            ch.serialized = change.serialized;
            let c = if d.same { ttl_cat } else { CompareCategory::ValueDiffers };
            (c, ch, Some(d))
        }
        // Gone (or changed type) between the head and the value read.
        _ => (CompareCategory::OnlyInSnapshot, change, None),
    }
}

fn type_hint(e: &IndexEntry) -> &str {
    match e.record {
        RecordKind::Absent => "",
        _ => e.key_type.as_str(),
    }
}

impl Engine {
    /// Compares a snapshot file with a live connection + db.
    pub async fn snapshot_compare(&self, req: CompareRequest, path: &Path) -> EngineResult<CompareSummary> {
        let started = Instant::now();
        let token = CancellationToken::new();
        let _op = self.register_op(&req.request_id, &req.connection_id, token.clone())?;
        let progress = self.progress_handle(&req.request_id);
        let t = self.open_target(&req.request_id, &req.connection_id, req.db).await?;
        let stamp = super::FileStamp::of(path)?;
        let idx = self.snapshot_index(path)?;
        let mut file = open_file(path)?;
        let header = file.header().map_err(format_error)?;
        let summary = file.summary().map_err(format_error)?;
        let total = idx.entries.len();
        let mut pipe = Piper::new(&req.request_id);
        let mut rows: Vec<Row> = Vec::with_capacity(total);
        let mut failures: Vec<BulkFailure> = vec![];
        let mut failed = 0u64;
        let mut stopped = false;
        let mut done = 0usize;
        progress.set(JobPhase::Comparing, 0, total as u64, 0, 0);
        let groups = group_by_route(idx.entries.iter().enumerate().map(|(i, e)| (t.route(&e.key), i)));
        'outer: for (route, ids) in &groups {
            for chunk in ids.chunks(BATCH_KEYS) {
                if token.is_cancelled() {
                    stopped = true;
                    break 'outer;
                }
                let es: Vec<&IndexEntry> = chunk.iter().map(|&i| &idx.entries[i]).collect();
                let keys: Vec<(&[u8], &str)> = es.iter().map(|e| (e.key.as_slice(), type_hint(e))).collect();
                let heads = self.live_heads(&t, &mut pipe, route, &keys).await?;
                let mut reads = vec![];
                let mut who = vec![];
                for (j, (e, h)) in es.iter().zip(&heads).enumerate() {
                    if let Ok(h) = h {
                        if h.exists() && h.ty == e.key_type && matches!(e.record, RecordKind::Value | RecordKind::Dump)
                        {
                            reads.push(ValueRead {
                                key: &e.key,
                                ty: &e.key_type,
                                dump: e.record == RecordKind::Dump,
                                len: h.len.unwrap_or(if e.record == RecordKind::Dump {
                                    e.value_bytes
                                } else {
                                    e.elements
                                }),
                            });
                            who.push(j);
                        }
                    }
                }
                let vals = self.live_values(&t, &mut pipe, route, &reads).await?;
                let mut vmap: HashMap<usize, LiveValue> = who.into_iter().zip(vals).collect();
                for (j, (e, h)) in es.iter().zip(heads).enumerate() {
                    let fail = |err: EngineError, failures: &mut Vec<BulkFailure>, failed: &mut u64| {
                        *failed += 1;
                        if failures.len() < MAX_FAILURES {
                            failures.push(BulkFailure {
                                key: Blob::from_bytes(&e.key, 1024),
                                error: err,
                            });
                        }
                    };
                    let h = match h {
                        Ok(h) => h,
                        Err(err) => {
                            fail(err, &mut failures, &mut failed);
                            continue;
                        }
                    };
                    let live = match vmap.remove(&j) {
                        Some(Err(err)) => {
                            fail(err, &mut failures, &mut failed);
                            continue;
                        }
                        Some(Ok(v)) => v,
                        None => None,
                    };
                    let snap = if live.is_some() {
                        match snap_value(&mut file, e) {
                            Ok(v) => v,
                            Err(err) if err.code.as_deref() == Some("SNAP_VALUE_TOO_LARGE") => {
                                fail(err, &mut failures, &mut failed);
                                continue;
                            }
                            Err(err) => return Err(err),
                        }
                    } else {
                        None
                    };
                    let (category, mut change, _) = classify(e, &h, snap.as_ref(), live.as_ref());
                    if category != CompareCategory::ValueDiffers {
                        change.snap_len = None;
                        change.live_len = None;
                    }
                    let gone = category == CompareCategory::OnlyInSnapshot;
                    rows.push(Row {
                        key: e.key.clone(),
                        category,
                        snap_type: (e.record != RecordKind::Absent).then(|| e.key_type.clone()),
                        live_type: (!gone && h.exists()).then(|| h.ty.clone()),
                        dump: e.record == RecordKind::Dump,
                        snap_expiry: e.expiry_ms,
                        live_expiry: if gone { None } else { h.expiry },
                        change,
                    });
                }
                done += chunk.len();
                progress.set(JobPhase::Comparing, done as u64, total as u64, 0, 0);
            }
        }

        // Only live: scan the same scope for keys the snapshot doesn't have.
        let scope_ok = matches!(header.scope_kind, ScopeKind::Db | ScopeKind::Pattern);
        let (only_live_available, only_live_reason) = if !scope_ok {
            (
                false,
                Some("Only for pattern or whole-database snapshots (needs a scan of the same scope live)".to_string()),
            )
        } else if summary.completeness.truncated {
            (
                false,
                Some("Not for truncated snapshots: keys beyond the limit would all show as added".to_string()),
            )
        } else if stopped {
            (false, Some("The compare was stopped before the scan".to_string()))
        } else {
            (true, None)
        };
        let mut only_live_truncated = false;
        if only_live_available {
            let skipped: HashSet<&[u8]> = idx.skipped.iter().map(|s| s.key.as_slice()).collect();
            let mut cursor = "0".to_string();
            let mut page = 0u32;
            let mut found = 0usize;
            let base = rows.len();
            loop {
                if token.is_cancelled() {
                    stopped = true;
                    break;
                }
                let p = self
                    .scan_page(ScanRequest {
                        request_id: format!("{}~l{page}", req.request_id),
                        connection_id: req.connection_id.clone(),
                        db: Some(t.db),
                        cursor: cursor.clone(),
                        pattern: header.scope_pattern.as_ref().map(|p| Arg::Bytes {
                            b64: Blob::from_bytes(p, usize::MAX).b64,
                        }),
                        count: 1000,
                        type_filter: header.type_filter.clone(),
                    })
                    .await?;
                page += 1;
                for k in p.keys {
                    if k.key.truncated {
                        continue;
                    }
                    let Ok(bytes) = (Arg::Bytes { b64: k.key.b64.clone() }).into_bytes() else {
                        continue;
                    };
                    if idx.entries.binary_search_by(|x| x.key.as_slice().cmp(&bytes)).is_ok()
                        || skipped.contains(bytes.as_slice())
                    {
                        continue;
                    }
                    if found >= MAX_ONLY_LIVE {
                        only_live_truncated = true;
                        continue;
                    }
                    found += 1;
                    let expiry = (k.ttl_ms >= 0.0).then(|| t.now().saturating_add(k.ttl_ms as i64));
                    rows.push(Row {
                        key: bytes,
                        category: CompareCategory::OnlyLive,
                        snap_type: None,
                        live_type: k.key_type.clone(),
                        dump: false,
                        snap_expiry: None,
                        live_expiry: expiry,
                        change: ChangeSummary::default(),
                    });
                }
                progress.set(JobPhase::ScanningLive, found as u64, 0, 0, 0);
                cursor = p.cursor;
                if p.complete || only_live_truncated {
                    break;
                }
            }
            // Cluster scans can return a key twice (failover / resharding).
            let mut seen: HashSet<Vec<u8>> = HashSet::new();
            let mut i = base;
            while i < rows.len() {
                if seen.insert(rows[i].key.clone()) {
                    i += 1;
                } else {
                    rows.swap_remove(i);
                }
            }
        }
        rows.sort_by(|a, b| a.key.cmp(&b.key));
        let mut counts = CompareCounts::default();
        for r in &rows {
            counts.add(r.category);
        }
        let compared = done as f64;
        let id = uuid::Uuid::new_v4().to_string();
        {
            let mut list = self.snapshots.compares.lock().unwrap();
            list.push(Arc::new(CompareResult {
                id: id.clone(),
                connection_id: req.connection_id.clone(),
                db: t.db,
                path: path.to_path_buf(),
                stamp,
                rows,
            }));
            let excess = list.len().saturating_sub(MAX_COMPARES);
            list.drain(..excess);
        }
        Ok(CompareSummary {
            compare_id: id,
            snapshot_id: req.snapshot_id,
            target: t.info.clone(),
            counts,
            compared,
            total: total as f64,
            stopped,
            only_live_available,
            only_live_reason,
            only_live_truncated,
            failed: failed as f64,
            failures,
            duration_ms: started.elapsed().as_secs_f64() * 1000.0,
        })
    }

    pub(crate) fn compare_result(&self, compare_id: &str) -> EngineResult<Arc<CompareResult>> {
        self.snapshots
            .compares
            .lock()
            .unwrap()
            .iter()
            .find(|c| c.id == compare_id)
            .cloned()
            .ok_or_else(|| {
                EngineError::new(
                    ErrorKind::InvalidInput,
                    "this compare is no longer available (discarded or its connection was closed); compare again",
                )
            })
    }

    /// Connection a compare belongs to (ownership checks in the desktop layer).
    pub fn compare_connection(&self, compare_id: &str) -> Option<String> {
        self.compare_result(compare_id).ok().map(|c| c.connection_id.clone())
    }

    /// One page of a compare's keys (filters are applied engine side).
    pub fn compare_keys(&self, req: &CompareKeysRequest) -> EngineResult<CompareKeysPage> {
        let c = self.compare_result(&req.compare_id)?;
        let limit = req.limit.clamp(1, MAX_ROWS) as usize;
        let mut matching = 0usize;
        let mut rows = vec![];
        for r in c.matching(&req.categories, req.search.as_deref(), req.type_filter.as_deref()) {
            if matching >= req.offset as usize && rows.len() < limit {
                rows.push(r.dto());
            }
            matching += 1;
        }
        Ok(CompareKeysPage {
            matching: matching as f64,
            rows,
        })
    }

    pub fn compare_discard(&self, compare_id: &str) -> bool {
        let mut list = self.snapshots.compares.lock().unwrap();
        let before = list.len();
        list.retain(|c| c.id != compare_id);
        list.len() != before
    }

    /// One key read again from both sides, with the first 100 element differences.
    pub async fn compare_key(&self, compare_id: &str, key: Arg) -> EngineResult<KeyDiff> {
        let key = key
            .into_bytes()
            .map_err(|e| EngineError::new(ErrorKind::InvalidInput, format!("invalid key: {e}")))?;
        let c = self.compare_result(compare_id)?;
        if super::FileStamp::of(&c.path)? != c.stamp {
            return Err(super::file_changed(&c.path));
        }
        let rid = format!("compare-key-{}", uuid::Uuid::new_v4());
        let t = self.open_target(&rid, &c.connection_id, Some(c.db)).await?;
        let idx = self.snapshot_index(&c.path)?;
        let entry = idx
            .entries
            .binary_search_by(|x| x.key.as_slice().cmp(&key))
            .ok()
            .map(|i| &idx.entries[i]);
        let mut pipe = Piper::new(&rid);
        let route = t.route(&key);
        let hint = entry.map(type_hint).unwrap_or("");
        let head = self
            .live_heads(&t, &mut pipe, &route, &[(key.as_slice(), hint)])
            .await?
            .pop()
            .unwrap()?;
        let read_ms = now_ms() as f64;
        let Some(e) = entry else {
            // Only live (or not part of this compare).
            return Ok(KeyDiff {
                key: Blob::from_bytes(&key, MAX_KEY_BYTES),
                category: CompareCategory::OnlyLive,
                snap_type: None,
                live_type: head.exists().then(|| head.ty.clone()),
                snap_expiry_ms: None,
                live_expiry_ms: head.expiry.map(|x| x as f64),
                change: ChangeSummary::default(),
                elements: vec![],
                elements_truncated: false,
                list_window: None,
                stream: None,
                read_ms,
            });
        };
        let mut file = open_file(&c.path)?;
        let live = if head.exists() && head.ty == e.key_type && matches!(e.record, RecordKind::Value | RecordKind::Dump)
        {
            let r = ValueRead {
                key: &e.key,
                ty: &e.key_type,
                dump: e.record == RecordKind::Dump,
                len: head.len.unwrap_or(e.elements.max(e.value_bytes)),
            };
            self.live_values(&t, &mut pipe, &route, &[r]).await?.pop().unwrap()?
        } else {
            None
        };
        let snap = snap_value(&mut file, e)?;
        let (category, change, d) = classify(e, &head, snap.as_ref(), live.as_ref());
        let stream = match (&snap, &live) {
            (Some(s), Some(l)) => stream_diff(s, l),
            _ => None,
        };
        let gone = category == CompareCategory::OnlyInSnapshot;
        let (elements, elements_truncated, list_window) = match d {
            Some(d) => (d.elements, d.truncated, d.list_window),
            None => (vec![], false, None),
        };
        Ok(KeyDiff {
            key: Blob::from_bytes(&e.key, MAX_KEY_BYTES),
            category,
            snap_type: (e.record != RecordKind::Absent).then(|| e.key_type.clone()),
            live_type: (!gone && head.exists()).then(|| head.ty.clone()),
            snap_expiry_ms: e.expiry_ms.map(|x| x as f64),
            live_expiry_ms: if gone { None } else { head.expiry.map(|x| x as f64) },
            change,
            elements,
            elements_truncated,
            list_window,
            stream,
            read_ms,
        })
    }
}
