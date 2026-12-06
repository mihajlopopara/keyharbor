//! Restore: a preview builds an exact plan; the run
//! executes only that plan, once, in batches.
//!
//! Plan: every snapshot record gets one category. Checks that need no reads
//! come first (not restorable here, expired since capture), then the target
//! is read only as much as the policy needs: `EXISTS` for "missing only",
//! type / TTL / value for "overwrite different" (the compare machinery), and
//! a scan of the scope for mirror deletions.
//!
//! Run, per batch of keys on one route:
//! 1. build every created / overwritten key under its staging name (see
//!    `staging_name`) with a safety expiry of 10 minutes that is refreshed
//!    whenever a build continues in a new pipeline; TTL-only keys get
//!    `PEXPIREAT` / `PERSIST`, deletions `UNLINK`;
//! 2. for keys whose build had no error, one atomic script
//!    (`FINAL_STEP_LUA`): final TTL on the staging key and `RENAMENX` (create;
//!    refused = "created after the preview", the staging key is removed in the
//!    same step) or `RENAME` (overwrite); then `UNLINK` of the staging name (a
//!    no-op after a successful rename, the cleanup otherwise). Without EVAL
//!    (ACL) the TTL and the rename are two commands.
//!
//! A reader never sees a half-written key under its real name. Stop is
//! honoured between batches. A batch lost after sending is "outcome unknown"
//! and ends the run; a NOPERM for a command ends it too ("aborted").

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use tokio_util::sync::CancellationToken;

use super::capture::{module_of, parse_version};
use super::format::{chunk_header, elem, Element, IndexEntry, StreamMeta, FLAG_FIELD_TTLS};
use super::live::*;
use super::types::*;
use super::view::{matcher, score_text, LoadedIndex};
use super::{format_error, now_ms};
use crate::bulk::BulkFailure;
use crate::error::{EngineError, EngineResult, ErrorKind};
use crate::keyspace::{int_of, ScanRequest};
use crate::manager::Engine;
use crate::slot::{crc16, hash_tag, key_slot, SLOT_COUNT};
use crate::value::{Arg, Blob};

const MAX_PLANS: usize = 8;
const MAX_ROWS: u32 = 5000;
const MAX_KEY_BYTES: usize = 1 << 20;
const MAX_FAILURES: usize = 50;
const MAX_PENDING_WARNINGS: usize = 50;
/// Safety expiry of a staging key; refreshed while it is built (≤ 10 min).
pub const STAGING_TTL_MS: u64 = 600_000;
const DEFAULT_BATCH: usize = 100;
/// A batch holds at most this much snapshot value data (a bigger key is a batch of its own).
const BATCH_BYTES: u64 = 16 << 20;
/// One pipeline of build commands stays around these sizes.
const PIPE_CMDS: usize = 1000;
const PIPE_BYTES: usize = 8 << 20;
/// Elements / bytes per write command.
const CMD_ELEMENTS: usize = 1000;
const CMD_BYTES: usize = 1 << 20;
/// Final step of a created / overwritten key, atomic:
/// KEYS = staging, key; ARGV = `RENAMENX` | `RENAME`, absolute expiry in ms
/// (empty = no expiry). The final TTL and the rename happen together; a
/// refused `RENAMENX` removes the staging key in the same step. Replies like
/// the rename command (`1` / `0` / `OK`, or its error, e.g. "no such key"
/// when `PEXPIREAT` in the past already deleted the staging key).
pub const FINAL_STEP_LUA: &str = "if ARGV[2] == '' then redis.call('PERSIST', KEYS[1]) \
else redis.call('PEXPIREAT', KEYS[1], ARGV[2]) end \
local r = redis.call(ARGV[1], KEYS[1], KEYS[2]) \
if r == 0 then redis.call('UNLINK', KEYS[1]) end \
return r";

// ------------------------------------------------------------------ staging names

/// A short hash tag for every slot: `{khN}` with `crc16("khN") % 16384 == slot`.
fn slot_tags() -> &'static Vec<Vec<u8>> {
    static TAGS: OnceLock<Vec<Vec<u8>>> = OnceLock::new();
    TAGS.get_or_init(|| {
        let mut tags: Vec<Vec<u8>> = vec![vec![]; SLOT_COUNT as usize];
        let mut left = SLOT_COUNT as usize;
        let mut n = 0u64;
        while left > 0 {
            let t = format!("kh{n}").into_bytes();
            let s = (crc16(&t) % SLOT_COUNT) as usize;
            if tags[s].is_empty() {
                tags[s] = t;
                left -= 1;
            }
            n += 1;
        }
        tags
    })
}

fn crc16_from(mut crc: u16, data: &[u8]) -> u16 {
    for &b in data {
        crc ^= (b as u16) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 {
                (crc << 1) ^ 0x1021
            } else {
                crc << 1
            };
        }
    }
    crc
}

/// The staging name for `key` in a run:
/// `<key>~kh-stage~<run>`, which keeps the key's name as a prefix (ACL key
/// patterns such as `~app:*` still match), plus whatever keeps the Cluster
/// slot equal to the key's:
/// - the key has a hash tag (`{…}` non-empty): nothing, the first tag still decides;
/// - the key has no `{`: a tag `{khN}` chosen so that `crc16("khN") % 16384`
///   is the key's slot;
/// - the key has a `{` without a usable tag (hashed whole): a decimal counter
///   appended until the whole name hashes to the key's slot.
pub fn staging_name(key: &[u8], run: &str) -> Vec<u8> {
    let slot = key_slot(key);
    let mut s = key.to_vec();
    s.extend_from_slice(b"~kh-stage~");
    s.extend(run.bytes().filter(|c| c.is_ascii_alphanumeric()));
    if hash_tag(key).len() < key.len() {
        // The first `{…}` of the key is the tag of the staging name too.
    } else if !key.contains(&b'{') {
        s.push(b'{');
        s.extend_from_slice(&slot_tags()[slot as usize]);
        s.push(b'}');
    } else {
        let base = crc16(&s);
        let len = s.len();
        let mut n = 0u64;
        loop {
            let d = n.to_string();
            if crc16_from(base, d.as_bytes()) % SLOT_COUNT == slot {
                s.truncate(len);
                s.extend_from_slice(d.as_bytes());
                break;
            }
            n += 1;
        }
    }
    debug_assert_eq!(key_slot(&s), slot);
    s
}

// ------------------------------------------------------------------ plan state

pub(crate) struct PlanEntry {
    pub key: Vec<u8>,
    /// Position in the snapshot index (`None` for mirror deletions).
    pub src: Option<usize>,
    pub category: PlanCategory,
    pub key_type: String,
    pub dump: bool,
    pub note: Option<PlanNote>,
    pub route: RouteKey,
    pub value_bytes: u64,
}

pub(crate) struct StoredPlan {
    pub id: String,
    pub connection_id: String,
    pub db: u32,
    pub path: PathBuf,
    /// The file as the preview read it; the run refuses a changed file.
    pub stamp: super::FileStamp,
    pub idx: Arc<LoadedIndex>,
    pub ttl: TtlPolicy,
    pub drop_field_ttls: bool,
    /// Target clock − local clock (ms), for "TTL after" in the key list.
    pub clock_offset: i64,
    /// Snapshot creation time (base of "remaining" field TTLs without a key TTL).
    pub created_ms: i64,
    pub entries: Vec<PlanEntry>,
    pub selected: Vec<bool>,
    /// Set by `undo_capture` (source `restore_plan`); cleared by a selection change.
    pub undo_snapshot_id: Option<String>,
    /// Deletions come from mirror (not Undo): their count is typed on every environment.
    pub mirror: bool,
}

impl StoredPlan {
    fn counts(&self) -> RestoreCounts {
        let mut c = RestoreCounts::default();
        for (e, &sel) in self.entries.iter().zip(&self.selected) {
            let x = match e.category {
                PlanCategory::Create => &mut c.create,
                PlanCategory::Overwrite => &mut c.overwrite,
                PlanCategory::TtlOnly => &mut c.ttl_only,
                PlanCategory::Delete => &mut c.delete,
                PlanCategory::Identical => &mut c.identical,
                PlanCategory::Skip => &mut c.skip,
                PlanCategory::Expired => &mut c.expired,
                PlanCategory::NotRestorable => &mut c.not_restorable,
            };
            x.total += 1.0;
            if sel {
                x.selected += 1.0;
                c.selected += 1.0;
            }
            if sel || !e.category.writes() {
                c.planned += 1.0;
            }
        }
        c.total = self.entries.len() as f64;
        c
    }

    fn entry_matches(
        &self,
        e: &PlanEntry,
        cats: Option<&[PlanCategory]>,
        search: &dyn Fn(&[u8]) -> bool,
        tf: Option<&str>,
    ) -> bool {
        cats.is_none_or(|c| c.is_empty() || c.contains(&e.category))
            && type_matches(tf, Some(&e.key_type), e.dump)
            && search(&e.key)
    }

    /// Snapshot record of an entry.
    pub(crate) fn source(&self, e: &PlanEntry) -> Option<&IndexEntry> {
        e.src.map(|i| &self.idx.entries[i])
    }

    /// Selected entries changing existing keys, and those it creates.
    pub(crate) fn undo_keys(&self) -> (crate::bulk::KeyNodes, Vec<Vec<u8>>) {
        let mut keys = vec![];
        let mut absent = vec![];
        for (e, &sel) in self.entries.iter().zip(&self.selected) {
            if !sel {
                continue;
            }
            match e.category {
                PlanCategory::Overwrite | PlanCategory::TtlOnly | PlanCategory::Delete => {
                    keys.push((e.key.clone(), e.route.node()))
                }
                PlanCategory::Create => absent.push(e.key.clone()),
                _ => {}
            }
        }
        (keys, absent)
    }
}

/// The key TTL a write gets under the policy (`None` = no expiry).
fn desired_expiry(e: &IndexEntry, ttl: TtlPolicy, now: i64) -> Option<i64> {
    match ttl {
        TtlPolicy::Original => e.expiry_ms,
        TtlPolicy::Remaining => e.expiry_ms.map(|_| now.saturating_add(e.pttl_ms.max(0))),
        TtlPolicy::None => None,
    }
}

/// When the key was read at capture (exact for keys with a TTL).
fn read_time(e: &IndexEntry, created_ms: i64) -> i64 {
    match e.expiry_ms {
        Some(x) if e.pttl_ms >= 0 => x.saturating_sub(e.pttl_ms),
        _ => created_ms,
    }
}

fn field_rule(e: &IndexEntry, ttl: TtlPolicy, drop: bool, now: i64, created_ms: i64) -> FieldRule {
    if drop {
        return FieldRule::NoneAll;
    }
    match ttl {
        TtlPolicy::Original => FieldRule::Same,
        TtlPolicy::Remaining => FieldRule::Shift(now.saturating_sub(read_time(e, created_ms))),
        TtlPolicy::None => FieldRule::NoneAll,
    }
}

fn nr(reason: impl Into<String>) -> Option<PlanNote> {
    Some(PlanNote::NotRestorable { reason: reason.into() })
}

fn version_text(v: Option<&str>) -> String {
    v.map(|v| format!("Redis {v}"))
        .unwrap_or_else(|| "a server of unknown version".into())
}

/// Why a DUMP record can't be restored on this target (`None` = it can, as
/// far as KeyHarbor can tell).
fn dump_reason(t: &Target, source_version: Option<&str>, type_name: &str) -> Option<String> {
    let mut why = vec![];
    if let (Some(tv), Some(sv)) = (t.version, source_version.and_then(parse_version)) {
        if tv < sv {
            why.push(format!("server {}.{} is older than {}.{}", tv.0, tv.1, sv.0, sv.1));
        }
    }
    if let Some(m) = module_of(type_name) {
        if t.version.is_some() && !t.has_module(m) {
            why.push(format!("module {m} not loaded"));
        }
    }
    (!why.is_empty()).then(|| why.join("; "))
}

fn stream_meta_needs_70(m: &StreamMeta) -> bool {
    m.entries_added.is_some()
        || m.max_deleted_id.is_some_and(|x| x.ms > 0 || x.seq > 0)
        || m.groups.iter().any(|g| g.entries_read.is_some())
}

impl Engine {
    /// Builds a restore plan for a snapshot file on a target connection + db.
    pub async fn restore_plan(&self, req: RestorePlanRequest, path: &Path) -> EngineResult<RestorePlan> {
        let started = Instant::now();
        let token = CancellationToken::new();
        let _op = self.register_op(&req.request_id, &req.connection_id, token.clone())?;
        let progress = self.progress_handle(&req.request_id);
        let t = self.open_target(&req.request_id, &req.connection_id, req.db).await?;
        if t.info.read_only {
            return Err(EngineError::new(
                ErrorKind::ReadOnlyMode,
                "The target connection is read-only. KeyHarbor never writes to a read-only connection; pick another target.",
            ));
        }
        let stamp = super::FileStamp::of(path)?;
        let idx = self.snapshot_index(path)?;
        let mut file = open_file(path)?;
        let header = file.header().map_err(format_error)?;
        let summary = file.summary().map_err(format_error)?;
        let undo = req.undo_of.is_some();
        let state = summary.completeness.state();

        // Mirror: complete pattern / whole-db snapshots, on their own profile + db.
        let mirror_reason: Option<String> = if undo {
            Some("Undo deletes the keys the operation created; mirror is not used.".into())
        } else if !matches!(header.scope_kind, ScopeKind::Db | ScopeKind::Pattern) {
            Some("Only for whole-database or pattern snapshots.".into())
        } else if state == SnapshotState::Stopped {
            Some("Not for stopped snapshots.".into())
        } else if state == SnapshotState::Truncated {
            Some("Not for truncated snapshots.".into())
        } else if state == SnapshotState::Incomplete {
            let n = summary.completeness.skipped.total();
            Some(if n > 0.0 {
                format!("Not for incomplete snapshots ({n} keys skipped).")
            } else {
                "Not for incomplete snapshots (the key list is not complete).".into()
            })
        } else if header.source.profile_id != t.info.profile_id || header.db != t.db {
            Some(format!(
                "Only when restoring to the snapshot's own connection and database ({} · db {}).",
                header.source.name, header.db
            ))
        } else {
            None
        };
        // Undo goes back onto where the change happened: its absent
        // markers delete keys by name, which must never hit another database.
        if undo && (header.source.profile_id != t.info.profile_id || header.db != t.db) {
            return Err(EngineError::new(
                ErrorKind::InvalidInput,
                format!(
                    "Undo restores onto where the change happened ({} · db {}); pick that connection and database.",
                    header.source.name, header.db
                ),
            ));
        }
        let mirror_allowed = mirror_reason.is_none();
        if req.mirror && !mirror_allowed {
            return Err(EngineError::new(
                ErrorKind::InvalidInput,
                format!("Mirror is not available: {}", mirror_reason.unwrap_or_default()),
            ));
        }

        // "Restore these N…" from a compare.
        let only: Option<HashSet<Vec<u8>>> = match &req.only {
            None => None,
            Some(o) => {
                let c = self.compare_result(&o.compare_id)?;
                let cats: Vec<CompareCategory> = if o.categories.is_empty() {
                    vec![
                        CompareCategory::Identical,
                        CompareCategory::ValueDiffers,
                        CompareCategory::TypeDiffers,
                        CompareCategory::TtlDiffers,
                        CompareCategory::OnlyInSnapshot,
                    ]
                } else {
                    o.categories
                        .iter()
                        .copied()
                        .filter(|c| *c != CompareCategory::OnlyLive)
                        .collect()
                };
                Some(
                    c.matching(&cats, o.search.as_deref(), o.type_filter.as_deref())
                        .filter(|r| r.snap_type.is_some())
                        .map(|r| r.key.clone())
                        .collect(),
                )
            }
        };

        let now = t.now();
        let overwrite = req.conflict == ConflictPolicy::OverwriteDifferent;
        let drop_fttl = !t.field_ttls && req.field_ttl_fallback == FieldTtlFallback::DropFieldTtls;
        let stream_70 = t.xsetid_meta && t.version.map_or(t.pexpiretime, |v| v >= (7, 0));
        let mut warnings: Vec<RestoreWarning> = vec![];
        if t.cluster {
            warnings.push(RestoreWarning::ClusterTarget);
        }
        if state != SnapshotState::Complete {
            warnings.push(RestoreWarning::SnapshotNotComplete { state });
        }
        let (mut n_fttl, mut n_meta, mut n_dump_may, mut n_forbidden, mut n_expired) = (0u64, 0u64, 0u64, 0u64, 0u64);
        let mut n_undo_expired = 0u64;
        let mut dump_nr: BTreeMap<String, u64> = BTreeMap::new();
        let mut pending: Vec<RestoreWarning> = vec![];

        let mut entries: Vec<PlanEntry> = vec![];
        // Entries that still need a read, by position in `entries`.
        let mut need: Vec<usize> = vec![];
        for (i, e) in idx.entries.iter().enumerate() {
            if only.as_ref().is_some_and(|o| !o.contains(&e.key)) {
                continue;
            }
            let mut pe = PlanEntry {
                key: e.key.clone(),
                src: Some(i),
                category: PlanCategory::Create,
                key_type: e.key_type.clone(),
                dump: e.record == RecordKind::Dump,
                note: None,
                route: t.route(&e.key),
                value_bytes: e.value_bytes,
            };
            let mut decided = None;
            match e.record {
                RecordKind::Absent if !undo => {
                    decided = Some(PlanCategory::NotRestorable);
                    pe.note = nr("an undo marker (the key did not exist before the operation); only Undo uses it");
                }
                RecordKind::Absent => {}
                RecordKind::Dump => {
                    let rec = file.key_at(e.offset).map_err(format_error)?;
                    let why = dump_reason(&t, rec.head.source_version.as_deref(), &e.key_type);
                    if t.restore_forbidden {
                        n_forbidden += 1;
                        decided = Some(PlanCategory::NotRestorable);
                        pe.note = nr("RESTORE is forbidden for this user (ACL)");
                    } else if let Some(w) = why {
                        if req.try_dump {
                            n_dump_may += 1;
                            pe.note = Some(PlanNote::DumpMayFail);
                        } else {
                            *dump_nr.entry(w.clone()).or_default() += 1;
                            decided = Some(PlanCategory::NotRestorable);
                            pe.note = nr(w);
                        }
                    } else if t.version.is_none() {
                        n_dump_may += 1;
                        pe.note = Some(PlanNote::DumpMayFail);
                    }
                }
                RecordKind::Value
                    if e.key_type == "hash"
                        && e.flags & FLAG_FIELD_TTLS != 0
                        && !t.field_ttls
                        && req.ttl != TtlPolicy::None =>
                {
                    n_fttl += 1;
                    if drop_fttl {
                        pe.note = Some(PlanNote::FieldTtlsDropped);
                    } else {
                        decided = Some(PlanCategory::NotRestorable);
                        pe.note = nr(format!(
                            "field TTLs need Redis 7.4; the target is {}",
                            version_text(t.info.server_version.as_deref())
                        ));
                    }
                }
                RecordKind::Value if e.key_type == "stream" => {
                    let rec = file.key_at(e.offset).map_err(format_error)?;
                    let m = rec.stream_meta.unwrap_or_default();
                    let (p, c): (u64, u64) = m.groups.iter().fold((0, 0), |a, g| {
                        (a.0.saturating_add(g.pending), a.1.saturating_add(g.consumers))
                    });
                    if (p > 0 || c > 0) && pending.len() < MAX_PENDING_WARNINGS {
                        pending.push(RestoreWarning::StreamPending {
                            key: Blob::from_bytes(&e.key, 1024),
                            pending: p as f64,
                            consumers: c as f64,
                        });
                    }
                    if !stream_70 && stream_meta_needs_70(&m) {
                        n_meta += 1;
                        pe.note = Some(PlanNote::StreamMetaDropped);
                    }
                }
                _ => {}
            }
            // Undo of a TTL change whose original expiry has passed: read the
            // key, it is deleted below (it would be gone without the change).
            let undo_ttl = undo && e.record == RecordKind::TtlOnly;
            if decided.is_none()
                && !undo_ttl
                && e.record != RecordKind::Absent
                && req.ttl == TtlPolicy::Original
                && e.expiry_ms.is_some_and(|x| x <= now)
            {
                n_expired += 1;
                decided = Some(PlanCategory::Expired);
            }
            match decided {
                Some(c) => pe.category = c,
                None => need.push(entries.len()),
            }
            entries.push(pe);
        }

        // Reads, per route and batch.
        let total = need.len();
        let mut done = 0usize;
        let mut read_failed = 0u64;
        let mut read_msg = String::new();
        let mut pipe = Piper::new(&req.request_id);
        let groups = group_by_route(need.iter().map(|&i| (entries[i].route.clone(), i)));
        let stop = || EngineError::new(ErrorKind::Cancelled, "Preview stopped. Nothing was written.");
        progress.set(JobPhase::Planning, 0, total as u64, 0, 0);
        for (route, ids) in &groups {
            for chunk in ids.chunks(BATCH_KEYS) {
                if token.is_cancelled() {
                    return Err(stop());
                }
                let srcs: Vec<&IndexEntry> = chunk.iter().map(|&i| &idx.entries[entries[i].src.unwrap()]).collect();
                // Existence is enough for "missing only" (and for absent markers).
                let exists_only: Vec<bool> = srcs
                    .iter()
                    .map(|e| e.record == RecordKind::Absent || (!overwrite && e.record != RecordKind::TtlOnly))
                    .collect();
                let ex_keys: Vec<Vec<Vec<u8>>> = srcs
                    .iter()
                    .zip(&exists_only)
                    .filter(|(_, &x)| x)
                    .map(|(e, _)| vec![b"EXISTS".to_vec(), e.key.clone()])
                    .collect();
                let ex = pipe.send(self, &t, route, &ex_keys).await?;
                let head_keys: Vec<(&[u8], &str)> = srcs
                    .iter()
                    .zip(&exists_only)
                    .filter(|(_, &x)| !x)
                    .map(|(e, _)| (e.key.as_slice(), e.key_type.as_str()))
                    .collect();
                let heads = self.live_heads(&t, &mut pipe, route, &head_keys).await?;
                // Values for "overwrite different" when the types match.
                let mut reads = vec![];
                let mut read_of = vec![];
                {
                    let mut hi = 0;
                    for (j, e) in srcs.iter().enumerate() {
                        if exists_only[j] {
                            continue;
                        }
                        if let Ok(h) = &heads[hi] {
                            if h.exists()
                                && h.ty == e.key_type
                                && matches!(e.record, RecordKind::Value | RecordKind::Dump)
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
                                read_of.push(j);
                            }
                        }
                        hi += 1;
                    }
                }
                let vals = self.live_values(&t, &mut pipe, route, &reads).await?;
                let mut vals: Vec<Option<LiveValue>> = {
                    let mut v: Vec<Option<LiveValue>> = (0..srcs.len()).map(|_| None).collect();
                    for (j, x) in read_of.into_iter().zip(vals) {
                        v[j] = Some(x);
                    }
                    v
                };
                let (mut ei, mut hi) = (0usize, 0usize);
                for (j, e) in srcs.iter().enumerate() {
                    let pe = &mut entries[chunk[j]];
                    let mut fail = |err: &EngineError, pe: &mut PlanEntry| {
                        read_failed += 1;
                        if read_msg.is_empty() {
                            read_msg = err.message.clone();
                        }
                        pe.category = PlanCategory::NotRestorable;
                        pe.note = nr(format!("could not read the target: {}", err.message));
                    };
                    if exists_only[j] {
                        let r = &ex[ei];
                        ei += 1;
                        let exists = match r {
                            Ok(v) => int_of(v).unwrap_or(0) > 0,
                            Err(err) => {
                                fail(err, pe);
                                continue;
                            }
                        };
                        pe.category = match (e.record, exists) {
                            (RecordKind::Absent, true) => PlanCategory::Delete,
                            (RecordKind::Absent, false) => PlanCategory::Identical,
                            (_, true) => PlanCategory::Skip,
                            (_, false) => PlanCategory::Create,
                        };
                        if pe.category == PlanCategory::Delete {
                            pe.key_type = "none".into();
                        }
                        continue;
                    }
                    let h = match &heads[hi] {
                        Ok(h) => h.clone(),
                        Err(err) => {
                            hi += 1;
                            fail(err, pe);
                            continue;
                        }
                    };
                    hi += 1;
                    let want = desired_expiry(e, req.ttl, now);
                    let ttl_same = ttl_eq(want, h.expiry, TTL_TOLERANCE_MS);
                    let expired_since = undo && req.ttl == TtlPolicy::Original && want.is_some_and(|x| x <= now);
                    if e.record == RecordKind::TtlOnly && expired_since {
                        pe.category = if !h.exists() {
                            PlanCategory::Identical // already gone, as it would be
                        } else if h.ty != e.key_type {
                            pe.note = nr(format!(
                                "only the TTL was saved, and the key is now a {} (was {})",
                                h.ty, e.key_type
                            ));
                            PlanCategory::NotRestorable
                        } else if !overwrite {
                            PlanCategory::Skip
                        } else {
                            n_undo_expired += 1;
                            pe.note = Some(PlanNote::ExpiredSinceChange);
                            PlanCategory::Delete
                        };
                        continue;
                    }
                    if e.record == RecordKind::TtlOnly {
                        pe.category = if !h.exists() {
                            pe.note = nr("only the TTL was saved, and the key no longer exists");
                            PlanCategory::NotRestorable
                        } else if h.ty != e.key_type {
                            pe.note = nr(format!(
                                "only the TTL was saved, and the key is now a {} (was {})",
                                h.ty, e.key_type
                            ));
                            PlanCategory::NotRestorable
                        } else if !overwrite {
                            PlanCategory::Skip
                        } else if ttl_same {
                            PlanCategory::Identical
                        } else {
                            PlanCategory::TtlOnly
                        };
                        continue;
                    }
                    if !h.exists() {
                        pe.category = PlanCategory::Create;
                        continue;
                    }
                    if h.ty != e.key_type {
                        pe.category = PlanCategory::Overwrite;
                        continue;
                    }
                    let live = match vals[j].take() {
                        Some(Ok(v)) => v,
                        Some(Err(err)) => {
                            fail(&err, pe);
                            continue;
                        }
                        None => None,
                    };
                    let Some(live) = live else {
                        // Gone between the head and the value read.
                        pe.category = PlanCategory::Create;
                        continue;
                    };
                    let snap = match snap_value(&mut file, e) {
                        Ok(v) => v,
                        // Too large to hold for the comparison: written anyway
                        // (the write streams it chunk by chunk).
                        Err(err) if err.code.as_deref() == Some("SNAP_VALUE_TOO_LARGE") => {
                            pe.category = PlanCategory::Overwrite;
                            continue;
                        }
                        Err(err) => return Err(err),
                    };
                    let rule = field_rule(e, req.ttl, drop_fttl, now, header.created_ms);
                    let tol = match req.ttl {
                        TtlPolicy::Remaining => TTL_TOLERANCE_MS.saturating_add(summary.duration_ms as i64),
                        _ => TTL_TOLERANCE_MS,
                    };
                    let same = snap.as_ref().is_some_and(|s| diff(s, &live, rule, tol, 0).same);
                    pe.category = if !same {
                        PlanCategory::Overwrite
                    } else if ttl_same {
                        PlanCategory::Identical
                    } else {
                        PlanCategory::TtlOnly
                    };
                }
                done += chunk.len();
                progress.set(JobPhase::Planning, done as u64, total as u64, 0, 0);
            }
        }

        // Mirror: keys in the scope live that the snapshot doesn't have.
        if req.mirror {
            let mut cursor = "0".to_string();
            let mut page = 0u32;
            let mut seen: HashSet<Vec<u8>> = HashSet::new();
            let mut dels = vec![];
            loop {
                if token.is_cancelled() {
                    return Err(stop());
                }
                let p = self
                    .scan_page(ScanRequest {
                        request_id: format!("{}~m{page}", req.request_id),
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
                        || !seen.insert(bytes.clone())
                    {
                        continue;
                    }
                    dels.push(PlanEntry {
                        route: t.route(&bytes),
                        key: bytes,
                        src: None,
                        category: PlanCategory::Delete,
                        key_type: k.key_type.unwrap_or_else(|| "none".into()),
                        dump: false,
                        note: None,
                        value_bytes: 0,
                    });
                }
                progress.set(JobPhase::ScanningLive, dels.len() as u64, 0, 0, 0);
                cursor = p.cursor;
                if p.complete {
                    break;
                }
            }
            dels.sort_by(|a, b| a.key.cmp(&b.key));
            entries.extend(dels);
        }

        if n_fttl > 0 {
            warnings.push(RestoreWarning::FieldTtlsUnsupported {
                keys: n_fttl as f64,
                target_version: t.info.server_version.clone(),
            });
        }
        if n_meta > 0 {
            warnings.push(RestoreWarning::StreamMetaDropped { keys: n_meta as f64 });
        }
        warnings.extend(pending);
        for (reason, n) in dump_nr {
            warnings.push(RestoreWarning::DumpNotRestorable { keys: n as f64, reason });
        }
        if n_dump_may > 0 {
            warnings.push(RestoreWarning::DumpMayFail {
                keys: n_dump_may as f64,
            });
        }
        if n_forbidden > 0 {
            warnings.push(RestoreWarning::RestoreForbidden {
                keys: n_forbidden as f64,
            });
        }
        if n_undo_expired > 0 {
            warnings.push(RestoreWarning::UndoExpired {
                keys: n_undo_expired as f64,
            });
        }
        if n_expired > 0 {
            warnings.push(RestoreWarning::Expired { keys: n_expired as f64 });
        }
        if read_failed > 0 {
            warnings.push(RestoreWarning::ReadFailed {
                keys: read_failed as f64,
                message: read_msg,
            });
        }

        let selected: Vec<bool> = entries.iter().map(|e| e.category.writes()).collect();
        let plan = StoredPlan {
            id: uuid::Uuid::new_v4().to_string(),
            connection_id: req.connection_id.clone(),
            stamp,
            mirror: req.mirror && !undo,
            db: t.db,
            path: path.to_path_buf(),
            idx: idx.clone(),
            ttl: req.ttl,
            drop_field_ttls: drop_fttl,
            clock_offset: t.now() - now_ms(),
            created_ms: header.created_ms,
            entries,
            selected,
            undo_snapshot_id: None,
        };
        let counts = plan.counts();
        let plan_id = plan.id.clone();
        {
            let mut plans = self.snapshots.plans.lock().unwrap();
            plans.push(plan);
            let excess = plans.len().saturating_sub(MAX_PLANS);
            plans.drain(..excess);
        }
        Ok(RestorePlan {
            plan_id,
            snapshot_id: req.snapshot_id,
            target: t.info.clone(),
            conflict: req.conflict,
            ttl: req.ttl,
            mirror: req.mirror,
            undo,
            counts,
            warnings,
            mirror_allowed,
            mirror_reason,
            restricted_to: only.map(|o| o.len() as f64),
            duration_ms: started.elapsed().as_secs_f64() * 1000.0,
        })
    }

    pub(crate) fn with_plan<T>(
        &self,
        plan_id: &str,
        f: impl FnOnce(&mut StoredPlan) -> EngineResult<T>,
    ) -> EngineResult<T> {
        let mut plans = self.snapshots.plans.lock().unwrap();
        let p = plans.iter_mut().find(|p| p.id == plan_id).ok_or_else(|| {
            EngineError::new(
                ErrorKind::InvalidInput,
                "this preview is no longer available (already run, discarded or the connection was closed); preview again",
            )
        })?;
        f(p)
    }

    /// Connection a plan belongs to (ownership checks in the desktop layer).
    pub fn restore_plan_connection(&self, plan_id: &str) -> Option<String> {
        self.with_plan(plan_id, |p| Ok(p.connection_id.clone())).ok()
    }

    /// One page of a plan's keys.
    pub fn restore_plan_keys(&self, req: &RestorePlanKeysRequest) -> EngineResult<RestorePlanKeysPage> {
        self.with_plan(&req.plan_id, |p| {
            let limit = req.limit.clamp(1, MAX_ROWS) as usize;
            let ok = matcher(req.search.as_deref());
            let tf = req.type_filter.as_deref();
            let now = now_ms().saturating_add(p.clock_offset);
            let mut matching = 0usize;
            let mut rows = vec![];
            for (e, &sel) in p.entries.iter().zip(&p.selected) {
                if !p.entry_matches(e, req.categories.as_deref(), &ok, tf) {
                    continue;
                }
                if matching >= req.offset as usize && rows.len() < limit {
                    let ttl_after_ms = match e.category {
                        PlanCategory::Create | PlanCategory::Overwrite | PlanCategory::TtlOnly => p
                            .source(e)
                            .and_then(|s| desired_expiry(s, p.ttl, now))
                            .map(|x| x.saturating_sub(now) as f64),
                        _ => None,
                    };
                    rows.push(PlanRow {
                        key: Blob::from_bytes(&e.key, MAX_KEY_BYTES),
                        category: e.category,
                        key_type: e.key_type.clone(),
                        ttl_after_ms,
                        selected: sel,
                        note: e.note.clone(),
                    });
                }
                matching += 1;
            }
            Ok(RestorePlanKeysPage {
                matching: matching as f64,
                rows,
            })
        })
    }

    /// Selects or deselects every write key matching the filter.
    pub fn restore_select(&self, req: &RestoreSelectRequest) -> EngineResult<RestoreCounts> {
        let keys: Option<HashSet<Vec<u8>>> = match &req.filter.keys {
            None => None,
            Some(ks) => Some(
                ks.iter()
                    .map(|k| {
                        k.clone()
                            .into_bytes()
                            .map_err(|e| EngineError::new(ErrorKind::InvalidInput, format!("invalid key: {e}")))
                    })
                    .collect::<EngineResult<_>>()?,
            ),
        };
        self.with_plan(&req.plan_id, |p| {
            let ok = matcher(req.filter.search.as_deref());
            let tf = req.filter.type_filter.as_deref();
            let value = req.op == SelectOp::Select;
            let mut changed = false;
            for i in 0..p.entries.len() {
                let e = &p.entries[i];
                if !e.category.writes() || !p.entry_matches(e, req.filter.categories.as_deref(), &ok, tf) {
                    continue;
                }
                if keys.as_ref().is_some_and(|k| !k.contains(&e.key)) {
                    continue;
                }
                changed |= p.selected[i] != value;
                p.selected[i] = value;
            }
            if changed {
                p.undo_snapshot_id = None;
            }
            Ok(p.counts())
        })
    }

    pub fn restore_discard(&self, plan_id: &str) -> bool {
        let mut plans = self.snapshots.plans.lock().unwrap();
        let before = plans.len();
        plans.retain(|p| p.id != plan_id);
        plans.len() != before
    }

    /// Runs a plan once.
    pub async fn restore_run(&self, req: RestoreRunRequest) -> EngineResult<RestoreReport> {
        let started = Instant::now();
        let session = self.session(&req.connection_id)?;
        if session.profile.read_only {
            return Err(EngineError::new(
                ErrorKind::ReadOnlyMode,
                "The target connection is read-only. KeyHarbor never writes to a read-only connection.",
            ));
        }
        // Sentinel: the whole run goes to this master (refused during a failover).
        let pin = session.confirm_master().await?;
        // Take the plan out: a plan runs once. Checks first, so a refused run keeps it.
        let plan = {
            let mut plans = self.snapshots.plans.lock().unwrap();
            let i = plans
                .iter()
                .position(|p| p.id == req.plan_id && p.connection_id == req.connection_id)
                .ok_or_else(|| {
                    EngineError::new(
                        ErrorKind::InvalidInput,
                        "this preview is no longer available (already run, discarded or the connection was closed); preview again",
                    )
                })?;
            let p = &plans[i];
            if super::FileStamp::of(&p.path).ok() != Some(p.stamp) {
                // Changed (or gone) since the preview: the plan no longer describes it.
                let err = super::file_changed(&p.path);
                plans.remove(i);
                return Err(err);
            }
            let changes_existing = p.entries.iter().zip(&p.selected).any(|(e, &s)| {
                s && matches!(
                    e.category,
                    PlanCategory::Overwrite | PlanCategory::TtlOnly | PlanCategory::Delete
                )
            });
            let selected = p.selected.iter().filter(|&&s| s).count();
            if selected > 0 && session.profile.environment == crate::profile::Environment::Production {
                crate::bulk::require_confirmed(req.confirmed_keys, selected, "keys on production")?;
            }
            let deletes = p
                .entries
                .iter()
                .zip(&p.selected)
                .filter(|(e, &s)| s && e.category == PlanCategory::Delete)
                .count();
            if p.mirror && deletes > 0 {
                crate::bulk::require_confirmed(req.confirmed_deletes, deletes, "keys that are not in the snapshot")?;
            }
            match &req.undo_snapshot_id {
                Some(id) if p.undo_snapshot_id.as_deref() != Some(id.as_str()) => {
                    return Err(EngineError::new(
                        ErrorKind::InvalidInput,
                        "this undo copy was not saved for this preview and selection; save the undo copy again",
                    ));
                }
                None if changes_existing && !req.accept_unavailable => {
                    return Err(EngineError {
                        kind: ErrorKind::InvalidInput,
                        code: Some("UNDO_REQUIRED".into()),
                        message: "This restore changes existing keys: save an undo copy first, or confirm to continue without undo.".into(),
                    });
                }
                _ => {}
            }
            plans.remove(i)
        };
        let token = CancellationToken::new();
        let _op = self.register_op(&req.request_id, &req.connection_id, token.clone())?;
        let progress = self.progress_handle(&req.request_id);
        let mut t = self
            .open_target(&req.request_id, &req.connection_id, Some(plan.db))
            .await?;
        t.pin = pin;
        let mut file = open_file(&plan.path)?;
        let counts = plan.counts();
        let mut report = RestoreReport {
            planned: counts.planned,
            created: 0.0,
            overwritten: 0.0,
            ttl_updated: 0.0,
            deleted: 0.0,
            already_gone: 0.0,
            identical: counts.identical.total,
            skipped: counts.skip.total,
            skipped_created_after_preview: 0.0,
            expired: counts.expired.total,
            not_restorable: counts.not_restorable.total,
            failed: 0.0,
            outcome_unknown: 0.0,
            not_attempted: 0.0,
            failures: vec![],
            stopped: false,
            aborted: None,
            dropped: DroppedCounts::default(),
            undo_snapshot_id: req.undo_snapshot_id.clone(),
            duration_ms: 0.0,
        };
        let batch_size = req.batch_size.map_or(DEFAULT_BATCH, |b| b.clamp(1, 1000) as usize);
        let run = uuid::Uuid::new_v4().simple().to_string()[..8].to_string();
        // Writes first, deletions last; each in route groups.
        let writes = group_by_route(
            plan.entries
                .iter()
                .zip(&plan.selected)
                .filter(|(e, &s)| s && e.category != PlanCategory::Delete)
                .map(|(e, _)| (e.route.clone(), e)),
        );
        let deletes = group_by_route(
            plan.entries
                .iter()
                .zip(&plan.selected)
                .filter(|(e, &s)| s && e.category == PlanCategory::Delete)
                .map(|(e, _)| (e.route.clone(), e)),
        );
        let total = counts.selected as usize;
        let mut processed = 0usize;
        let mut pipe = Piper::new(&req.request_id);
        progress.set(JobPhase::Writing, 0, total as u64, 0, 0);
        'outer: for (route, list) in writes.iter().chain(deletes.iter()) {
            let mut i = 0;
            while i < list.len() {
                if token.is_cancelled() {
                    report.stopped = true;
                    break 'outer;
                }
                // A batch: up to `batch_size` keys and BATCH_BYTES of values (at least one key).
                let mut j = i;
                let mut bytes = 0u64;
                while j < list.len()
                    && j - i < batch_size
                    && (j == i || bytes.saturating_add(list[j].value_bytes) <= BATCH_BYTES)
                {
                    bytes = bytes.saturating_add(list[j].value_bytes);
                    j += 1;
                }
                let batch = &list[i..j];
                let mut b = Batch {
                    engine: self,
                    t: &t,
                    pipe: &mut pipe,
                    route,
                    plan: &plan,
                    jobs: batch.iter().map(|e| Job::new(e, &run)).collect(),
                    cur: vec![],
                    tags: vec![],
                    cur_bytes: 0,
                    abort: None,
                };
                b.execute(&mut file).await?;
                let abort = b.abort.take();
                let jobs = std::mem::take(&mut b.jobs);
                for job in jobs {
                    job.settle(&mut report);
                }
                processed += batch.len();
                progress.set(JobPhase::Writing, processed as u64, total as u64, 0, 0);
                if let Some(e) = abort {
                    report.aborted = Some(e);
                    break 'outer;
                }
                i = j;
            }
        }
        report.not_attempted += (total - processed.min(total)) as f64;
        report.duration_ms = started.elapsed().as_secs_f64() * 1000.0;
        Ok(report)
    }
}

// ------------------------------------------------------------------ run

#[derive(Debug, Clone, Copy, PartialEq)]
enum Tag {
    /// A command that builds the staging key.
    Build,
    /// `PEXPIRE staging` at the start of a continued build: 0 = the staging key is gone.
    Refresh,
    /// TTL-only: `EXISTS key`.
    Exists,
    /// TTL-only: `PEXPIREAT` / `PERSIST` on the key.
    Ttl,
    /// Delete: `UNLINK key`.
    Unlink,
    /// Final step: TTL on the staging key.
    FinalTtl,
    /// Final step: `RENAMENX` / `RENAME`.
    Rename,
    /// Final step: `UNLINK staging` (ignored).
    Cleanup,
}

#[derive(Debug)]
enum Outcome {
    Pending,
    Created,
    Overwritten,
    TtlUpdated,
    Deleted,
    AlreadyGone,
    CreatedAfterPreview,
    Expired,
    Failed(EngineError),
    Unknown,
    NotAttempted,
}

struct Job<'a> {
    e: &'a PlanEntry,
    staging: Vec<u8>,
    /// The desired key TTL (create / overwrite / ttl only).
    want: Option<i64>,
    /// A command of this key was sent.
    sent: bool,
    /// The build pushed at least one write.
    started: bool,
    /// The build is complete (all commands pushed).
    built: bool,
    exists: Option<bool>,
    outcome: Outcome,
    dropped_fttl: bool,
    dropped_meta: bool,
    pending_groups: u64,
}

impl<'a> Job<'a> {
    fn new(e: &'a PlanEntry, run: &str) -> Self {
        let staging = if matches!(e.category, PlanCategory::Create | PlanCategory::Overwrite) {
            staging_name(&e.key, run)
        } else {
            vec![]
        };
        Job {
            e,
            staging,
            want: None,
            sent: false,
            started: false,
            built: false,
            exists: None,
            outcome: Outcome::Pending,
            dropped_fttl: false,
            dropped_meta: false,
            pending_groups: 0,
        }
    }

    fn fail(&mut self, e: EngineError) {
        if matches!(self.outcome, Outcome::Pending) {
            self.outcome = Outcome::Failed(e);
        }
    }

    fn settle(self, r: &mut RestoreReport) {
        let written = matches!(self.outcome, Outcome::Created | Outcome::Overwritten);
        if written {
            r.dropped.field_ttls += self.dropped_fttl as u8 as f64;
            r.dropped.stream_meta += self.dropped_meta as u8 as f64;
            r.dropped.pending_groups += self.pending_groups as f64;
        }
        match self.outcome {
            Outcome::Created => r.created += 1.0,
            Outcome::Overwritten => r.overwritten += 1.0,
            Outcome::TtlUpdated => r.ttl_updated += 1.0,
            Outcome::Deleted => r.deleted += 1.0,
            Outcome::AlreadyGone => r.already_gone += 1.0,
            Outcome::CreatedAfterPreview => r.skipped_created_after_preview += 1.0,
            Outcome::Expired => r.expired += 1.0,
            Outcome::Failed(error) => {
                r.failed += 1.0;
                if r.failures.len() < MAX_FAILURES {
                    r.failures.push(BulkFailure {
                        key: Blob::from_bytes(&self.e.key, 1024),
                        error,
                    });
                }
            }
            Outcome::Unknown => r.outcome_unknown += 1.0,
            Outcome::NotAttempted | Outcome::Pending => r.not_attempted += 1.0,
        }
    }
}

/// Sends `prefix + items` as commands of bounded size.
struct CmdBatcher {
    prefix: Vec<Vec<u8>>,
    items: Vec<Vec<u8>>,
    per: usize,
    bytes: usize,
}

impl CmdBatcher {
    fn new(prefix: Vec<Vec<u8>>, per: usize) -> Self {
        CmdBatcher {
            prefix,
            items: vec![],
            per,
            bytes: 0,
        }
    }

    fn add(&mut self, xs: Vec<Vec<u8>>) -> Option<Vec<Vec<u8>>> {
        self.bytes += xs.iter().map(Vec::len).sum::<usize>();
        self.items.extend(xs);
        (self.items.len() >= CMD_ELEMENTS * self.per || self.bytes >= CMD_BYTES).then(|| self.take())
    }

    fn take(&mut self) -> Vec<Vec<u8>> {
        let mut c = self.prefix.clone();
        c.append(&mut self.items);
        self.bytes = 0;
        c
    }

    fn finish(&mut self) -> Option<Vec<Vec<u8>>> {
        (!self.items.is_empty()).then(|| self.take())
    }
}

fn is_permission_for_command(e: &EngineError) -> bool {
    e.kind == ErrorKind::Permission && crate::commands::noperm_command(&e.message).is_some()
}

fn sent_kind(e: &EngineError) -> bool {
    matches!(
        e.kind,
        ErrorKind::OutcomeUnknown | ErrorKind::Timeout | ErrorKind::Network
    )
}

fn no_such_key(e: &EngineError) -> bool {
    e.message.to_ascii_lowercase().contains("no such key")
}

struct Batch<'a, 'p> {
    engine: &'a Engine,
    t: &'a Target,
    pipe: &'p mut Piper,
    route: &'a RouteKey,
    plan: &'a StoredPlan,
    jobs: Vec<Job<'a>>,
    cur: Vec<Vec<Vec<u8>>>,
    tags: Vec<(usize, Tag)>,
    cur_bytes: usize,
    abort: Option<EngineError>,
}

impl<'a> Batch<'a, '_> {
    fn push(&mut self, ji: usize, tag: Tag, cmd: Vec<Vec<u8>>) {
        self.cur_bytes += cmd.iter().map(Vec::len).sum::<usize>();
        self.cur.push(cmd);
        self.tags.push((ji, tag));
        if tag == Tag::Build {
            self.jobs[ji].started = true;
        }
    }

    /// Pushes a build command; flushes first when the pipeline is full, and
    /// refreshes the staging key's safety expiry when its build continues.
    async fn build(&mut self, ji: usize, cmd: Vec<Vec<u8>>) -> EngineResult<bool> {
        if self.cur.len() >= PIPE_CMDS || self.cur_bytes >= PIPE_BYTES {
            if !self.flush().await? {
                return Ok(false);
            }
            if self.jobs[ji].started {
                let s = self.jobs[ji].staging.clone();
                self.push(
                    ji,
                    Tag::Refresh,
                    vec![b"PEXPIRE".to_vec(), s, STAGING_TTL_MS.to_string().into_bytes()],
                );
            }
        }
        if !matches!(self.jobs[ji].outcome, Outcome::Pending) {
            return Ok(true); // failed earlier: stop building this key
        }
        let first = !self.jobs[ji].started;
        let safety = first && !matches!(cmd[0].as_slice(), b"SET" | b"RESTORE");
        self.push(ji, Tag::Build, cmd);
        if safety {
            let s = self.jobs[ji].staging.clone();
            self.push(
                ji,
                Tag::Build,
                vec![b"PEXPIRE".to_vec(), s, STAGING_TTL_MS.to_string().into_bytes()],
            );
        }
        Ok(true)
    }

    /// Sends the pending commands. `false` = the run ends (abort set).
    async fn flush(&mut self) -> EngineResult<bool> {
        if self.cur.is_empty() {
            return Ok(self.abort.is_none());
        }
        let cmds = std::mem::take(&mut self.cur);
        let tags = std::mem::take(&mut self.tags);
        self.cur_bytes = 0;
        let r = self.pipe.send(self.engine, self.t, self.route, &cmds).await;
        let replies = match r {
            Ok(x) => x,
            Err(e) => {
                let sent = sent_kind(&e);
                for &(ji, _) in &tags {
                    if sent {
                        self.jobs[ji].sent = true;
                    }
                }
                for job in &mut self.jobs {
                    if matches!(job.outcome, Outcome::Pending) {
                        job.outcome = if job.sent {
                            Outcome::Unknown
                        } else {
                            Outcome::NotAttempted
                        };
                    }
                }
                self.abort = Some(e);
                return Ok(false);
            }
        };
        for (&(ji, tag), reply) in tags.iter().zip(replies) {
            let job = &mut self.jobs[ji];
            job.sent = true;
            match (tag, reply) {
                (_, Err(e)) if is_permission_for_command(&e) => {
                    if self.abort.is_none() {
                        self.abort = Some(e.clone());
                    }
                    job.fail(e);
                }
                (Tag::Cleanup, _) => {}
                (Tag::Build, Err(e))
                | (Tag::Refresh, Err(e))
                | (Tag::Ttl, Err(e))
                | (Tag::Exists, Err(e))
                | (Tag::Unlink, Err(e))
                | (Tag::FinalTtl, Err(e)) => job.fail(e),
                (Tag::Refresh, Ok(v)) => {
                    if int_of(&v) == Some(0) {
                        job.fail(EngineError::new(
                            ErrorKind::Server,
                            "the staging key expired while it was being built",
                        ));
                    }
                }
                (Tag::Build, Ok(_)) => {}
                (Tag::Exists, Ok(v)) => job.exists = Some(int_of(&v).unwrap_or(0) > 0),
                (Tag::Ttl, Ok(_)) => {
                    if matches!(job.outcome, Outcome::Pending) {
                        job.outcome = if job.exists == Some(false) {
                            Outcome::AlreadyGone
                        } else {
                            Outcome::TtlUpdated
                        };
                    }
                }
                (Tag::Unlink, Ok(v)) => {
                    if matches!(job.outcome, Outcome::Pending) {
                        job.outcome = if int_of(&v).unwrap_or(0) > 0 {
                            Outcome::Deleted
                        } else {
                            Outcome::AlreadyGone
                        };
                    }
                }
                (Tag::FinalTtl, Ok(v)) => {
                    // PEXPIREAT in the past deletes the staging key: the rename then fails.
                    let _ = v;
                }
                (Tag::Rename, Ok(v)) => {
                    if matches!(job.outcome, Outcome::Pending) {
                        job.outcome = match job.e.category {
                            PlanCategory::Create if int_of(&v) == Some(1) => Outcome::Created,
                            PlanCategory::Create => Outcome::CreatedAfterPreview,
                            _ => Outcome::Overwritten,
                        };
                    }
                }
                (Tag::Rename, Err(e)) => {
                    if matches!(job.outcome, Outcome::Pending) {
                        let now = self.t.now();
                        job.outcome = if no_such_key(&e) && job.want.is_some_and(|x| x <= now) {
                            Outcome::Expired
                        } else {
                            Outcome::Failed(e)
                        };
                    }
                }
            }
        }
        if self.abort.is_some() {
            for job in &mut self.jobs {
                if matches!(job.outcome, Outcome::Pending) {
                    job.outcome = if job.sent {
                        Outcome::Failed(self.abort.clone().unwrap())
                    } else {
                        Outcome::NotAttempted
                    };
                }
            }
            return Ok(false);
        }
        Ok(true)
    }

    async fn execute(&mut self, file: &mut FileReader) -> EngineResult<()> {
        let now = self.t.now();
        // 1. builds, TTL-only and deletions.
        for ji in 0..self.jobs.len() {
            if self.abort.is_some() {
                break;
            }
            let e = self.jobs[ji].e;
            let key = e.key.clone();
            match e.category {
                PlanCategory::Delete => self.push(ji, Tag::Unlink, vec![b"UNLINK".to_vec(), key]),
                PlanCategory::TtlOnly => {
                    let plan = self.plan;
                    let src = plan.source(e).unwrap();
                    let want = desired_expiry(src, self.plan.ttl, now);
                    if self.plan.ttl == TtlPolicy::Original && want.is_some_and(|x| x <= now) {
                        self.jobs[ji].outcome = Outcome::Expired;
                        continue;
                    }
                    self.push(ji, Tag::Exists, vec![b"EXISTS".to_vec(), key.clone()]);
                    let cmd = match want {
                        Some(x) => vec![b"PEXPIREAT".to_vec(), key, x.to_string().into_bytes()],
                        None => vec![b"PERSIST".to_vec(), key],
                    };
                    self.push(ji, Tag::Ttl, cmd);
                }
                PlanCategory::Create | PlanCategory::Overwrite => {
                    let plan = self.plan;
                    let src = plan.source(e).unwrap();
                    let want = desired_expiry(src, self.plan.ttl, now);
                    self.jobs[ji].want = want;
                    if self.plan.ttl == TtlPolicy::Original && want.is_some_and(|x| x <= now) {
                        self.jobs[ji].outcome = Outcome::Expired;
                        continue;
                    }
                    if !self.build_key(ji, src, file, now).await? {
                        break;
                    }
                    if matches!(self.jobs[ji].outcome, Outcome::Pending) && !self.jobs[ji].started {
                        // Nothing to write: every hash field had expired.
                        self.jobs[ji].outcome = Outcome::Expired;
                    }
                    self.jobs[ji].built = true;
                }
                _ => {}
            }
        }
        if !self.flush().await? {
            // The run ends before the final step. Staging keys this batch
            // built are removed now, unless the connection itself failed
            // (then their safety expiry removes them).
            if self.abort.as_ref().is_some_and(|e| !sent_kind(e)) {
                self.remove_staging().await;
            }
            return Ok(());
        }
        // 2. final TTL + rename for keys built without an error; cleanup for the others.
        for ji in 0..self.jobs.len() {
            let job = &self.jobs[ji];
            if job.staging.is_empty() || !job.started {
                continue;
            }
            let s = job.staging.clone();
            let k = job.e.key.clone();
            if matches!(job.outcome, Outcome::Pending) && job.built {
                let rename: &[u8] = if job.e.category == PlanCategory::Create {
                    b"RENAMENX"
                } else {
                    b"RENAME"
                };
                let at = job.want.map(|x| x.to_string().into_bytes()).unwrap_or_default();
                if self.t.eval_forbidden {
                    // Fallback without scripts: two commands. A connection lost
                    // between them can leave the staging key behind.
                    let ttl = match job.want {
                        Some(_) => vec![b"PEXPIREAT".to_vec(), s.clone(), at],
                        None => vec![b"PERSIST".to_vec(), s.clone()],
                    };
                    self.push(ji, Tag::FinalTtl, ttl);
                    self.push(ji, Tag::Rename, vec![rename.to_vec(), s.clone(), k]);
                } else {
                    // One atomic step: the staging key never loses its safety
                    // expiry without being renamed (or removed) at the same time.
                    self.push(
                        ji,
                        Tag::Rename,
                        vec![
                            b"EVAL".to_vec(),
                            FINAL_STEP_LUA.as_bytes().to_vec(),
                            b"2".to_vec(),
                            s.clone(),
                            k,
                            rename.to_vec(),
                            at,
                        ],
                    );
                }
            }
            self.push(ji, Tag::Cleanup, vec![b"UNLINK".to_vec(), s]);
        }
        self.flush().await?;
        Ok(())
    }

    /// `UNLINK` of every staging key the batch started (best effort; the
    /// replies don't change any outcome).
    async fn remove_staging(&mut self) {
        let cmds: Vec<Vec<Vec<u8>>> = self
            .jobs
            .iter()
            .filter(|j| j.started && !j.staging.is_empty())
            .map(|j| vec![b"UNLINK".to_vec(), j.staging.clone()])
            .collect();
        if !cmds.is_empty() {
            let _ = self.pipe.send(self.engine, self.t, self.route, &cmds).await;
        }
    }

    /// Streams one key's value from the snapshot into build commands.
    async fn build_key(&mut self, ji: usize, src: &IndexEntry, file: &mut FileReader, now: i64) -> EngineResult<bool> {
        let s = self.jobs[ji].staging.clone();
        let rec = file.key_at(src.offset).map_err(format_error)?;
        let ttl_ms = STAGING_TTL_MS.to_string().into_bytes();
        if src.record == RecordKind::Dump {
            let mut payload = vec![];
            for &c in &rec.chunks {
                let p = file.chunk_payload(c).map_err(format_error)?;
                payload.extend_from_slice(chunk_header(&p).map_err(format_error)?.bytes().map_err(format_error)?);
            }
            return self.build(ji, vec![b"RESTORE".to_vec(), s, ttl_ms, payload]).await;
        }
        let ty = src.key_type.as_str();
        let rule = field_rule(src, self.plan.ttl, self.plan.drop_field_ttls, now, self.plan.created_ms);
        self.jobs[ji].dropped_fttl = self.plan.drop_field_ttls && src.flags & FLAG_FIELD_TTLS != 0;
        let mut field_ttls: BTreeMap<i64, Vec<Vec<u8>>> = BTreeMap::new();
        let mut first_string = true;
        let (cmd, per): (&[u8], usize) = match ty {
            "hash" => (b"HSET", 2),
            "list" => (b"RPUSH", 1),
            "set" => (b"SADD", 1),
            "zset" => (b"ZADD", 2),
            _ => (b"", 1),
        };
        let mut b = CmdBatcher::new(vec![cmd.to_vec(), s.clone()], per);
        let mut had_entries = false;
        for &c in &rec.chunks {
            let p = file.chunk_payload(c).map_err(format_error)?;
            let ch = chunk_header(&p).map_err(format_error)?;
            if matches!(ch.elem_kind, elem::BYTES | elem::DUMP) {
                let bytes = ch.bytes().map_err(format_error)?.to_vec();
                let c = if first_string {
                    first_string = false;
                    vec![b"SET".to_vec(), s.clone(), bytes, b"PX".to_vec(), ttl_ms.clone()]
                } else {
                    vec![b"APPEND".to_vec(), s.clone(), bytes]
                };
                if !self.build(ji, c).await? {
                    return Ok(false);
                }
                continue;
            }
            for el in ch.elements(0, u64::MAX).map_err(format_error)? {
                let full = match el {
                    Element::Hash {
                        field,
                        value,
                        expiry_ms,
                    } => {
                        let want = match rule {
                            FieldRule::Same => expiry_ms,
                            FieldRule::Shift(d) => expiry_ms.map(|x| x.saturating_add(d)),
                            FieldRule::NoneAll => None,
                        };
                        if let Some(x) = want {
                            if x <= now {
                                continue; // expired since capture: not written
                            }
                            field_ttls.entry(x).or_default().push(field.clone());
                        }
                        b.add(vec![field, value])
                    }
                    Element::List(v) | Element::Set(v) => b.add(vec![v]),
                    Element::Zset { member, score } => b.add(vec![score_text(score).into_bytes(), member]),
                    Element::Stream { id, fields } => {
                        had_entries = true;
                        let mut c = vec![b"XADD".to_vec(), s.clone(), id.to_string().into_bytes()];
                        for (f, v) in fields {
                            c.push(f);
                            c.push(v);
                        }
                        Some(c)
                    }
                    Element::Bytes(_) => None,
                };
                if let Some(c) = full {
                    if !self.build(ji, c).await? {
                        return Ok(false);
                    }
                }
            }
        }
        if ty == "string"
            && first_string
            && !self
                .build(
                    ji,
                    vec![b"SET".to_vec(), s.clone(), vec![], b"PX".to_vec(), ttl_ms.clone()],
                )
                .await?
        {
            return Ok(false);
        }
        if let Some(c) = b.finish() {
            if !self.build(ji, c).await? {
                return Ok(false);
            }
        }
        if ty == "stream" {
            let m = rec.stream_meta.clone().unwrap_or_default();
            let stream_70 = self.t.xsetid_meta && self.t.version.map_or(self.t.pexpiretime, |v| v >= (7, 0));
            self.jobs[ji].pending_groups = m.groups.iter().filter(|g| g.pending > 0).count() as u64;
            self.jobs[ji].dropped_meta = !stream_70 && stream_meta_needs_70(&m);
            for c in stream_tail(&s, &m, stream_70, had_entries) {
                if !self.build(ji, c).await? {
                    return Ok(false);
                }
            }
        }
        for (x, fields) in field_ttls {
            for part in fields.chunks(CMD_ELEMENTS) {
                let mut c = vec![
                    b"HPEXPIREAT".to_vec(),
                    s.clone(),
                    x.to_string().into_bytes(),
                    b"FIELDS".to_vec(),
                    part.len().to_string().into_bytes(),
                ];
                c.extend(part.iter().cloned());
                if !self.build(ji, c).await? {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }
}

/// XSETID and the consumer groups (pending entries and consumers are never restored).
fn stream_tail(s: &[u8], m: &StreamMeta, new_meta: bool, had_entries: bool) -> Vec<Vec<Vec<u8>>> {
    let mut out = vec![];
    let k = s.to_vec();
    let mut groups = m.groups.iter();
    if !had_entries {
        // An empty stream is created with its first group (or a temporary one).
        match m.groups.first() {
            Some(g) => {
                let _ = groups.next();
                let mut c = vec![
                    b"XGROUP".to_vec(),
                    b"CREATE".to_vec(),
                    k.clone(),
                    g.name.clone(),
                    g.last_delivered.to_string().into_bytes(),
                    b"MKSTREAM".to_vec(),
                ];
                if new_meta {
                    if let Some(n) = g.entries_read {
                        c.push(b"ENTRIESREAD".to_vec());
                        c.push(n.to_string().into_bytes());
                    }
                }
                out.push(c);
            }
            None => {
                out.push(vec![
                    b"XGROUP".to_vec(),
                    b"CREATE".to_vec(),
                    k.clone(),
                    b"kh-restore-tmp".to_vec(),
                    b"$".to_vec(),
                    b"MKSTREAM".to_vec(),
                ]);
                out.push(vec![
                    b"XGROUP".to_vec(),
                    b"DESTROY".to_vec(),
                    k.clone(),
                    b"kh-restore-tmp".to_vec(),
                ]);
            }
        }
    }
    let mut c = vec![b"XSETID".to_vec(), k.clone(), m.last_id.to_string().into_bytes()];
    if new_meta {
        if let Some(n) = m.entries_added {
            c.push(b"ENTRIESADDED".to_vec());
            c.push(n.to_string().into_bytes());
        }
        if let Some(id) = m.max_deleted_id {
            c.push(b"MAXDELETEDID".to_vec());
            c.push(id.to_string().into_bytes());
        }
    }
    out.push(c);
    for g in groups {
        let mut c = vec![
            b"XGROUP".to_vec(),
            b"CREATE".to_vec(),
            k.clone(),
            g.name.clone(),
            g.last_delivered.to_string().into_bytes(),
        ];
        if new_meta {
            if let Some(n) = g.entries_read {
                c.push(b"ENTRIESREAD".to_vec());
                c.push(n.to_string().into_bytes());
            }
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn staging_names_keep_prefix_and_slot() {
        let keys: Vec<Vec<u8>> = vec![
            b"app:1".to_vec(),
            b"user:{42}:cart".to_vec(),
            b"{tag}a".to_vec(),
            b"a{}b".to_vec(),
            b"foo{bar".to_vec(),
            b"x{".to_vec(),
            b"".to_vec(),
            vec![0x00, 0xff, b'\r', b'\n'],
            b"{".to_vec(),
            b"}{".to_vec(),
        ];
        for k in keys {
            let s = staging_name(&k, "3f2a9c1b");
            assert!(s.starts_with(&k), "{:?}", String::from_utf8_lossy(&s));
            assert_eq!(key_slot(&s), key_slot(&k), "{:?}", String::from_utf8_lossy(&s));
            assert_ne!(s, k);
        }
        assert_eq!(staging_name(b"{tag}a", "r1"), b"{tag}a~kh-stage~r1".to_vec());
        let s = staging_name(b"app:1", "r1");
        assert!(
            s.starts_with(b"app:1~kh-stage~r1{kh"),
            "{}",
            String::from_utf8_lossy(&s)
        );
        // Every slot has a tag.
        assert!(slot_tags().iter().all(|t| !t.is_empty()));
    }

    #[test]
    fn expiry_policies() {
        let e = IndexEntry {
            key: b"k".to_vec(),
            offset: 0,
            record: RecordKind::Value,
            key_type: "string".into(),
            expiry_ms: Some(10_000),
            pttl_ms: 2_000,
            value_bytes: 1,
            elements: 1,
            flags: 0,
            module: None,
        };
        assert_eq!(desired_expiry(&e, TtlPolicy::Original, 50_000), Some(10_000));
        assert_eq!(desired_expiry(&e, TtlPolicy::Remaining, 50_000), Some(52_000));
        assert_eq!(desired_expiry(&e, TtlPolicy::None, 50_000), None);
        assert_eq!(read_time(&e, 1), 8_000);
        assert!(matches!(
            field_rule(&e, TtlPolicy::Remaining, false, 50_000, 0),
            FieldRule::Shift(42_000)
        ));
    }

    #[test]
    fn command_batcher_bounds_elements() {
        let mut b = CmdBatcher::new(vec![b"SADD".to_vec(), b"k".to_vec()], 1);
        let mut full = 0;
        for i in 0..2500 {
            if b.add(vec![i.to_string().into_bytes()]).is_some() {
                full += 1;
            }
        }
        assert_eq!(full, 2);
        assert_eq!(b.finish().unwrap().len(), 2 + 500);
        assert!(b.finish().is_none());
    }
}
