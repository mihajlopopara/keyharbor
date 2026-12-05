//! Capture: the exact key list first (SCAN on every primary, deduplicated,
//! as `bulk_plan`), then the values of that list in batches through the
//! normal pipeline path (read-only gate, activity log, Cluster routing).
//!
//! Per batch:
//! 1. head: `TYPE`, `PTTL`, `PEXPIRETIME` (7.0+), the length (`STRLEN`,
//!    `HLEN`, …) and `MEMORY USAGE … SAMPLES 5` for collections;
//! 2. values of small keys in one command each (`GET`, `HGETALL`,
//!    `LRANGE 0 -1`, `SMEMBERS`, `ZRANGE … WITHSCORES`, `XRANGE`, `DUMP`),
//!    plus `XINFO STREAM` / `XINFO GROUPS` for streams;
//! 3. `HPEXPIRETIME` for the hashes read (7.4+).
//!
//! Larger collections are read in pages of 1,000 (`read_in_pages`); if the
//! length changed meanwhile the key is flagged `changed_while_reading`.
//! Values go to the file as they are read; a key that outgrows the value
//! limit is rolled back and listed as `too_large`. Stop is honoured between
//! batches (the batch in flight completes).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Instant;

use redis::Value;
use tokio_util::sync::CancellationToken;

use super::format::{
    stream_entry_over_limit, stream_groups_over_limit, Element, KeyHead, SkippedEntry, SnapWriter, StreamGroup,
    StreamId, StreamMeta, FLAG_CHANGED_WHILE_READING, FLAG_FIELD_TTLS, FLAG_READ_IN_PAGES,
};
use super::types::*;
use super::{create_private_file, ensure_private_dir, fmt_mib, free_space, io_error, now_ms};
use crate::error::{EngineError, EngineResult, ErrorKind};
use crate::keyspace::{bytes_of, int_of, items, pairs, string_of, ScanRequest};
use crate::manager::Engine;
use crate::slot::key_slot;
use crate::topology::PipelineRoute;
use crate::value::{Arg, Blob};

/// Keys per batch (one pipeline per round).
const BATCH_KEYS: usize = 500;
/// Round 2 is split so one pipeline reads about this many elements / bytes.
const ROUND_ELEMENTS: u64 = 50_000;
const ROUND_BYTES: u64 = 64 << 20;
/// Free disk space is checked again after this many bytes.
const DISK_CHECK_BYTES: u64 = 64 << 20;
const MAX_KEY_BYTES: usize = 1 << 20;
const CORE_TYPES: &[&str] = &["string", "hash", "list", "set", "zset", "stream"];

/// What to capture (engine-level; the UI scopes are `CaptureScope`).
#[derive(Debug, Clone)]
pub enum CaptureSource {
    Scope(CaptureScope),
    /// Exact key list (automatic snapshots), each with the Cluster node that
    /// holds it when known (e.g. from a bulk plan).
    Keys(Vec<(Vec<u8>, Option<String>)>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureMode {
    /// Typed values (or DUMP for module types).
    Values,
    /// Only TYPE and TTL per key (`ttl_only` records; undo of bulk Set TTL / Remove TTL).
    TtlOnly,
}

/// A capture with every option (automatic snapshots use this directly).
#[derive(Debug, Clone)]
pub struct CaptureJob {
    pub request_id: String,
    pub connection_id: String,
    pub db: Option<u32>,
    pub source: CaptureSource,
    pub mode: CaptureMode,
    /// Keys written as `absent` markers (no Redis reads): the keys a restore will create.
    pub absent: Vec<Vec<u8>>,
    pub name: String,
    pub note: Option<String>,
    pub kind: SnapshotKind,
    pub operation: Option<SnapshotOperation>,
    pub limits: SnapshotLimits,
    /// Progress phase while values are read (`Reading`; `SavingUndo` for undo copies).
    pub read_phase: JobPhase,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Route {
    Auto,
    Node(String),
    Slot(u16),
}

impl Route {
    fn pipeline(&self) -> PipelineRoute {
        match self {
            Route::Auto => PipelineRoute::Auto,
            Route::Node(a) => PipelineRoute::Address(a.clone()),
            Route::Slot(s) => PipelineRoute::Slot(*s),
        }
    }
}

struct Listed {
    key: Vec<u8>,
    ty: Option<String>,
    route: Route,
}

#[derive(Clone, Copy)]
struct Caps {
    pexpiretime: bool,
    field_ttls: bool,
}

#[derive(Debug, Clone)]
struct Head {
    ty: String,
    pttl: i64,
    expiry: Option<i64>,
    len: Option<u64>,
    mem: Option<u64>,
}

enum Outcome {
    Written,
    Vanished,
    Skip(SkipReason, String, Option<u64>),
    /// The type changed between steps: read the key again.
    Retry,
}

fn write_err(e: std::io::Error) -> EngineError {
    EngineError {
        kind: ErrorKind::Internal,
        code: Some("SNAP_IO".into()),
        message: format!("cannot write the snapshot file: {e}"),
    }
}

fn invalid(msg: impl Into<String>) -> EngineError {
    EngineError::new(ErrorKind::InvalidInput, msg)
}

/// `8.2.1` → (8, 2).
pub(crate) fn parse_version(v: &str) -> Option<(u32, u32)> {
    let mut it = v.split('.');
    Some((it.next()?.parse().ok()?, it.next()?.parse().ok()?))
}

/// Module that defines a type, as INFO modules names it.
pub(crate) fn module_of(type_name: &str) -> Option<&'static str> {
    Some(match type_name {
        "ReJSON-RL" => "ReJSON",
        "TSDB-TYPE" => "timeseries",
        "MBbloom--" | "MBbloomCF" | "TopK-TYPE" | "CMSk-TYPE" | "TDIS-TYPE" => "bf",
        "vectorset" => "vectorset",
        _ => return None,
    })
}

pub(crate) fn len_cmd(ty: &str) -> Option<&'static [u8]> {
    Some(match ty {
        "string" => b"STRLEN",
        "hash" => b"HLEN",
        "list" => b"LLEN",
        "set" => b"SCARD",
        "zset" => b"ZCARD",
        "stream" => b"XLEN",
        _ => return None,
    })
}

pub(crate) fn score_of(v: &Value) -> Option<f64> {
    match v {
        Value::Double(d) => Some(*d),
        other => string_of(other)?.trim().parse::<f64>().ok(),
    }
}

fn skip_of(e: &EngineError) -> (SkipReason, String) {
    match e.kind {
        ErrorKind::Permission => (SkipReason::Forbidden, e.message.clone()),
        _ => (SkipReason::Error, e.message.clone()),
    }
}

fn field<'a>(p: &'a [(Value, Value)], name: &str) -> Option<&'a Value> {
    p.iter()
        .find(|(k, _)| string_of(k).as_deref() == Some(name))
        .map(|(_, v)| v)
}

/// A stream entry: id and its field/value pairs (repeated names kept).
pub(crate) type StreamEntryBytes = (StreamId, Vec<(Vec<u8>, Vec<u8>)>);

pub(crate) fn parse_entries(v: &Value) -> Vec<StreamEntryBytes> {
    items(v)
        .unwrap_or(&[])
        .iter()
        .filter_map(|e| {
            let e = items(e)?;
            let id = StreamId::parse(&string_of(e.first()?)?)?;
            let fields = items(e.get(1)?)?
                .chunks(2)
                .filter(|c| c.len() == 2)
                .filter_map(|c| Some((bytes_of(&c[0])?, bytes_of(&c[1])?)))
                .collect();
            Some((id, fields))
        })
        .collect()
}

pub(crate) fn parse_stream_meta(info: &Value, groups: Option<&Value>) -> StreamMeta {
    let p = pairs(info);
    let id = |n: &str| field(&p, n).and_then(string_of).and_then(|s| StreamId::parse(&s));
    let mut m = StreamMeta {
        length: field(&p, "length").and_then(int_of).unwrap_or(0).max(0) as u64,
        last_id: id("last-generated-id").unwrap_or_default(),
        max_deleted_id: id("max-deleted-entry-id"),
        entries_added: field(&p, "entries-added").and_then(int_of).map(|n| n.max(0) as u64),
        groups: vec![],
    };
    for g in groups.and_then(items).unwrap_or(&[]) {
        let gp = pairs(g);
        m.groups.push(StreamGroup {
            name: field(&gp, "name").and_then(bytes_of).unwrap_or_default(),
            last_delivered: field(&gp, "last-delivered-id")
                .and_then(string_of)
                .and_then(|s| StreamId::parse(&s))
                .unwrap_or_default(),
            entries_read: field(&gp, "entries-read").and_then(int_of).map(|n| n.max(0) as u64),
            pending: field(&gp, "pending").and_then(int_of).unwrap_or(0).max(0) as u64,
            consumers: field(&gp, "consumers").and_then(int_of).unwrap_or(0).max(0) as u64,
        });
    }
    m
}

struct Capturer<'a> {
    engine: &'a Engine,
    cid: String,
    rid: String,
    db: u32,
    caps: Caps,
    mode: CaptureMode,
    limits: SnapshotLimits,
    server_version: Option<String>,
    /// INFO modules `name@version`.
    modules: Vec<String>,
    /// Approximate clock: server time at the start (ms) + elapsed.
    clock_base: i64,
    started: Instant,
    w: SnapWriter<std::fs::File>,
    c: Completeness,
    n: u64,
}

impl Capturer<'_> {
    async fn pipe(&mut self, route: &Route, cmds: &[Vec<Vec<u8>>]) -> EngineResult<Vec<Result<Value, EngineError>>> {
        let mut out = Vec::with_capacity(cmds.len());
        for part in cmds.chunks(5000) {
            self.n += 1;
            // Not "<id>#…": cancelling must not cut a batch off mid-send.
            let rid = format!("{}~b{}", self.rid, self.n);
            let (items, _) = self
                .engine
                .pipeline_raw_routed(&rid, &self.cid, Some(self.db), part, None, route.pipeline())
                .await?;
            out.extend(items);
        }
        Ok(out)
    }

    fn expiry(&self, pttl: i64, pexpiretime: Option<i64>) -> Option<i64> {
        if pttl < 0 {
            return None;
        }
        match pexpiretime {
            Some(t) if t >= 0 => Some(t),
            _ => Some(self.clock_base + self.started.elapsed().as_millis() as i64 + pttl),
        }
    }

    fn skip(&mut self, key: &[u8], reason: SkipReason, detail: String, size: Option<u64>) {
        match reason {
            SkipReason::TooLarge => self.c.skipped.too_large += 1.0,
            SkipReason::Forbidden => self.c.skipped.forbidden += 1.0,
            SkipReason::Unsupported => self.c.skipped.unsupported += 1.0,
            SkipReason::Error => self.c.skipped.error += 1.0,
        }
        self.w.skip(SkippedEntry {
            key: key.to_vec(),
            reason,
            detail,
            size,
        });
    }

    /// TYPE for keys whose type isn't known yet.
    async fn types(&mut self, route: &Route, keys: &mut [Listed]) -> EngineResult<()> {
        let need: Vec<usize> = (0..keys.len()).filter(|&i| keys[i].ty.is_none()).collect();
        if need.is_empty() {
            return Ok(());
        }
        let cmds: Vec<Vec<Vec<u8>>> = need
            .iter()
            .map(|&i| vec![b"TYPE".to_vec(), keys[i].key.clone()])
            .collect();
        let r = self.pipe(route, &cmds).await?;
        for (&i, v) in need.iter().zip(r) {
            keys[i].ty = Some(match v {
                Ok(v) => string_of(&v).unwrap_or_else(|| "none".into()),
                Err(_) => "none".into(), // the head round reports the error
            });
        }
        Ok(())
    }

    /// Head round. Returns per key: head, or the outcome when it can't be read.
    async fn heads(&mut self, route: &Route, keys: &[Listed]) -> EngineResult<Vec<Result<Head, Outcome>>> {
        let mut per = Vec::with_capacity(keys.len());
        let mut cmds = vec![];
        for k in keys {
            let ty = k.ty.as_deref().unwrap_or("none");
            let start = cmds.len();
            cmds.push(vec![b"TYPE".to_vec(), k.key.clone()]);
            cmds.push(vec![b"PTTL".to_vec(), k.key.clone()]);
            if self.caps.pexpiretime {
                cmds.push(vec![b"PEXPIRETIME".to_vec(), k.key.clone()]);
            }
            let mut has_len = false;
            let mut has_mem = false;
            if self.mode == CaptureMode::Values {
                if let Some(c) = len_cmd(ty) {
                    cmds.push(vec![c.to_vec(), k.key.clone()]);
                    has_len = true;
                }
                if CORE_TYPES.contains(&ty) && ty != "string" {
                    cmds.push(vec![
                        b"MEMORY".to_vec(),
                        b"USAGE".to_vec(),
                        k.key.clone(),
                        b"SAMPLES".to_vec(),
                        b"5".to_vec(),
                    ]);
                    has_mem = true;
                }
            }
            per.push((start, has_len, has_mem));
        }
        let r = self.pipe(route, &cmds).await?;
        let mut out = Vec::with_capacity(keys.len());
        for (k, (start, has_len, has_mem)) in keys.iter().zip(per) {
            let mut i = start;
            let ty_r = &r[i];
            let pttl_r = &r[i + 1];
            i += 2;
            let pexp_r = if self.caps.pexpiretime {
                i += 1;
                Some(&r[i - 1])
            } else {
                None
            };
            let len_r = if has_len {
                i += 1;
                Some(&r[i - 1])
            } else {
                None
            };
            let mem_r = if has_mem { Some(&r[i]) } else { None };
            let ty = match ty_r {
                Ok(v) => string_of(v).unwrap_or_default(),
                Err(e) => {
                    let (reason, d) = skip_of(e);
                    out.push(Err(Outcome::Skip(reason, d, None)));
                    continue;
                }
            };
            if ty == "none" || ty.is_empty() {
                out.push(Err(Outcome::Vanished));
                continue;
            }
            if Some(ty.as_str()) != k.ty.as_deref() {
                out.push(Err(Outcome::Retry));
                continue;
            }
            let pttl = match pttl_r {
                Ok(v) => int_of(v).unwrap_or(-2),
                Err(e) => {
                    let (reason, d) = skip_of(e);
                    out.push(Err(Outcome::Skip(reason, d, None)));
                    continue;
                }
            };
            if pttl == -2 {
                out.push(Err(Outcome::Vanished));
                continue;
            }
            let pexp = match pexp_r {
                Some(Ok(v)) => int_of(v),
                Some(Err(e)) if e.kind == ErrorKind::Permission => {
                    let (reason, d) = skip_of(e);
                    out.push(Err(Outcome::Skip(reason, d, None)));
                    continue;
                }
                _ => None,
            };
            let len = match len_r {
                Some(Ok(v)) => int_of(v).map(|n| n.max(0) as u64),
                Some(Err(e)) if e.kind == ErrorKind::WrongType => {
                    out.push(Err(Outcome::Retry));
                    continue;
                }
                Some(Err(e)) => {
                    let (reason, d) = skip_of(e);
                    out.push(Err(Outcome::Skip(reason, d, None)));
                    continue;
                }
                None => None,
            };
            let mem = mem_r
                .and_then(|r| r.as_ref().ok())
                .and_then(int_of)
                .map(|n| n.max(0) as u64);
            out.push(Ok(Head {
                expiry: self.expiry(pttl, pexp),
                ty,
                pttl,
                len,
                mem,
            }));
        }
        Ok(out)
    }

    fn begin(&mut self, key: &[u8], h: &Head, record: RecordKind) -> EngineResult<super::format::KeyMark> {
        let (module, module_version, source_version) = if record == RecordKind::Dump {
            let m = module_of(&h.ty);
            let ver = m.and_then(|m| {
                self.modules
                    .iter()
                    .find_map(|s| s.strip_prefix(&format!("{m}@")).map(str::to_owned))
            });
            (m.map(str::to_owned), ver, self.server_version.clone())
        } else {
            (None, None, None)
        };
        self.w
            .begin_key(KeyHead {
                key: key.to_vec(),
                key_type: h.ty.clone(),
                record,
                expiry_ms: h.expiry,
                pttl_ms: h.pttl,
                module,
                module_version,
                source_version,
            })
            .map_err(write_err)
    }

    fn too_big(&self, n: u64) -> bool {
        n > self.limits.max_value_bytes as u64
    }

    /// Reads a batch of keys (all on one route) and writes their records.
    async fn batch(&mut self, route: &Route, mut keys: Vec<Listed>) -> EngineResult<()> {
        for pass in 0..2 {
            self.types(route, &mut keys).await?;
            let heads = self.heads(route, &keys).await?;
            let mut retry: Vec<Listed> = vec![];
            let mut ready: Vec<(Listed, Head)> = vec![];
            for (k, h) in keys.into_iter().zip(heads) {
                match h {
                    Ok(h) => ready.push((k, h)),
                    Err(o) => self.settle(&k, o, pass, &mut retry),
                }
            }
            if self.mode == CaptureMode::TtlOnly {
                for (k, h) in ready {
                    self.begin(&k.key, &h, RecordKind::TtlOnly)?;
                    self.w.end_key(0).map_err(write_err)?;
                    self.c.captured += 1.0;
                }
            } else {
                // Atomic reads in rounds bounded by elements and bytes; big keys paged.
                let mut round: Vec<(Listed, Head)> = vec![];
                let (mut els, mut bytes) = (0u64, 0u64);
                for (k, h) in ready {
                    let len = h.len.unwrap_or(0);
                    if h.ty == "string" && self.too_big(len) {
                        self.skip(&k.key, SkipReason::TooLarge, String::new(), Some(len));
                        continue;
                    }
                    let collection = CORE_TYPES.contains(&h.ty.as_str()) && h.ty != "string";
                    let big = collection
                        && (len > self.limits.page_elements as u64
                            || h.mem.is_some_and(|m| m > self.limits.max_value_bytes as u64 / 2));
                    if big {
                        let o = self.paged(route, &k, &h).await?;
                        self.settle(&k, o, pass, &mut retry);
                        continue;
                    }
                    let (n, est) = if collection {
                        (len.max(1), h.mem.unwrap_or(0))
                    } else {
                        (1, len)
                    };
                    if !round.is_empty() && (els + n > ROUND_ELEMENTS || bytes + est > ROUND_BYTES) {
                        self.round(route, std::mem::take(&mut round), pass, &mut retry).await?;
                        els = 0;
                        bytes = 0;
                    }
                    els += n;
                    bytes += est;
                    round.push((k, h));
                }
                if !round.is_empty() {
                    self.round(route, round, pass, &mut retry).await?;
                }
            }
            if retry.is_empty() {
                break;
            }
            for k in &mut retry {
                k.ty = None;
            }
            keys = retry;
        }
        Ok(())
    }

    fn settle(&mut self, k: &Listed, o: Outcome, pass: usize, retry: &mut Vec<Listed>) {
        match o {
            Outcome::Written => self.c.captured += 1.0,
            Outcome::Vanished => self.c.vanished += 1.0,
            Outcome::Skip(r, d, s) => self.skip(&k.key, r, d, s),
            Outcome::Retry if pass == 0 => retry.push(Listed {
                key: k.key.clone(),
                ty: None,
                route: k.route.clone(),
            }),
            Outcome::Retry => self.skip(
                &k.key,
                SkipReason::Error,
                "the key changed type while it was being read".into(),
                None,
            ),
        }
    }

    /// Round 2 (+3): atomic value reads for small keys.
    async fn round(
        &mut self,
        route: &Route,
        keys: Vec<(Listed, Head)>,
        pass: usize,
        retry: &mut Vec<Listed>,
    ) -> EngineResult<()> {
        let mut cmds = vec![];
        let mut at = vec![];
        for (k, h) in &keys {
            at.push(cmds.len());
            let key = k.key.clone();
            match h.ty.as_str() {
                "string" => cmds.push(vec![b"GET".to_vec(), key]),
                "hash" => cmds.push(vec![b"HGETALL".to_vec(), key]),
                "list" => cmds.push(vec![b"LRANGE".to_vec(), key, b"0".to_vec(), b"-1".to_vec()]),
                "set" => cmds.push(vec![b"SMEMBERS".to_vec(), key]),
                "zset" => cmds.push(vec![
                    b"ZRANGE".to_vec(),
                    key,
                    b"0".to_vec(),
                    b"-1".to_vec(),
                    b"WITHSCORES".to_vec(),
                ]),
                "stream" => {
                    cmds.push(vec![b"XRANGE".to_vec(), key.clone(), b"-".to_vec(), b"+".to_vec()]);
                    cmds.push(vec![b"XINFO".to_vec(), b"STREAM".to_vec(), key.clone()]);
                    cmds.push(vec![b"XINFO".to_vec(), b"GROUPS".to_vec(), key]);
                }
                _ => cmds.push(vec![b"DUMP".to_vec(), key]),
            }
        }
        let r = self.pipe(route, &cmds).await?;
        // Round 3: field TTLs of the hashes just read.
        let mut fttl: HashMap<usize, Result<Value, EngineError>> = HashMap::new();
        if self.caps.field_ttls {
            let mut c3 = vec![];
            let mut who = vec![];
            for (i, (k, h)) in keys.iter().enumerate() {
                if h.ty != "hash" {
                    continue;
                }
                let Ok(v) = &r[at[i]] else { continue };
                let fields: Vec<Vec<u8>> = pairs(v).iter().filter_map(|(f, _)| bytes_of(f)).collect();
                if fields.is_empty() {
                    continue;
                }
                let mut c = vec![
                    b"HPEXPIRETIME".to_vec(),
                    k.key.clone(),
                    b"FIELDS".to_vec(),
                    fields.len().to_string().into_bytes(),
                ];
                c.extend(fields);
                c3.push(c);
                who.push(i);
            }
            if !c3.is_empty() {
                let r3 = self.pipe(route, &c3).await?;
                for (i, v) in who.into_iter().zip(r3) {
                    fttl.insert(i, v);
                }
            }
        }
        for (i, (k, h)) in keys.iter().enumerate() {
            let j = at[i];
            let o = match h.ty.as_str() {
                "stream" => {
                    let b = [&r[j], &r[j + 1], &r[j + 2]];
                    self.write_stream(k, h, b)?
                }
                _ => self.write_small(k, h, &r[j], fttl.remove(&i))?,
            };
            self.settle(k, o, pass, retry);
        }
        Ok(())
    }

    fn write_small(
        &mut self,
        k: &Listed,
        h: &Head,
        body: &Result<Value, EngineError>,
        fttl: Option<Result<Value, EngineError>>,
    ) -> EngineResult<Outcome> {
        let v = match body {
            Ok(v) => v,
            Err(e) if e.kind == ErrorKind::WrongType => return Ok(Outcome::Retry),
            Err(e) if !CORE_TYPES.contains(&h.ty.as_str()) => {
                // DUMP refused: forbidden by ACL, otherwise no form we can store.
                let reason = if e.kind == ErrorKind::Permission {
                    SkipReason::Forbidden
                } else {
                    SkipReason::Unsupported
                };
                return Ok(Outcome::Skip(reason, e.message.clone(), None));
            }
            Err(e) => {
                let (r, d) = skip_of(e);
                return Ok(Outcome::Skip(r, d, None));
            }
        };
        if matches!(v, Value::Nil) {
            return Ok(Outcome::Vanished);
        }
        match h.ty.as_str() {
            "string" => {
                let b = bytes_of(v).unwrap_or_default();
                if self.too_big(b.len() as u64) {
                    return Ok(Outcome::Skip(SkipReason::TooLarge, String::new(), Some(b.len() as u64)));
                }
                self.begin(&k.key, h, RecordKind::Value)?;
                self.w.push_bytes(&b, false).map_err(write_err)?;
            }
            "hash" => {
                let ps = pairs(v);
                if ps.is_empty() {
                    return Ok(Outcome::Vanished);
                }
                let ttls: Vec<i64> = match &fttl {
                    Some(Ok(t)) => items(t)
                        .unwrap_or(&[])
                        .iter()
                        .map(|x| int_of(x).unwrap_or(-1))
                        .collect(),
                    _ => vec![],
                };
                if let Some(Err(e)) = &fttl {
                    if e.kind == ErrorKind::Permission {
                        return Ok(Outcome::Skip(SkipReason::Forbidden, e.message.clone(), None));
                    }
                }
                let mark = self.begin(&k.key, h, RecordKind::Value)?;
                let mut any = false;
                for (i, (f, val)) in ps.iter().enumerate() {
                    let (Some(f), Some(val)) = (bytes_of(f), bytes_of(val)) else {
                        continue;
                    };
                    let x = ttls.get(i).copied().filter(|&t| t >= 0);
                    any |= x.is_some();
                    self.w
                        .push(&Element::Hash {
                            field: f,
                            value: val,
                            expiry_ms: x,
                        })
                        .map_err(write_err)?;
                }
                let n = self.w.key_value_bytes();
                if self.too_big(n) {
                    self.w.rollback(mark).map_err(write_err)?;
                    return Ok(Outcome::Skip(SkipReason::TooLarge, String::new(), Some(n)));
                }
                let flags = if any { FLAG_FIELD_TTLS } else { 0 };
                self.w.end_key(flags).map_err(write_err)?;
                return Ok(Outcome::Written);
            }
            "list" | "set" => {
                let xs: Vec<Vec<u8>> = items(v).unwrap_or(&[]).iter().filter_map(bytes_of).collect();
                if xs.is_empty() {
                    return Ok(Outcome::Vanished);
                }
                let mark = self.begin(&k.key, h, RecordKind::Value)?;
                for x in xs {
                    let e = if h.ty == "list" {
                        Element::List(x)
                    } else {
                        Element::Set(x)
                    };
                    self.w.push(&e).map_err(write_err)?;
                }
                let n = self.w.key_value_bytes();
                if self.too_big(n) {
                    self.w.rollback(mark).map_err(write_err)?;
                    return Ok(Outcome::Skip(SkipReason::TooLarge, String::new(), Some(n)));
                }
            }
            "zset" => {
                let ps = pairs(v);
                if ps.is_empty() {
                    return Ok(Outcome::Vanished);
                }
                let mark = self.begin(&k.key, h, RecordKind::Value)?;
                for (m, s) in &ps {
                    let (Some(m), Some(s)) = (bytes_of(m), score_of(s)) else {
                        continue;
                    };
                    self.w.push(&Element::Zset { member: m, score: s }).map_err(write_err)?;
                }
                let n = self.w.key_value_bytes();
                if self.too_big(n) {
                    self.w.rollback(mark).map_err(write_err)?;
                    return Ok(Outcome::Skip(SkipReason::TooLarge, String::new(), Some(n)));
                }
            }
            _ => {
                let b = bytes_of(v).unwrap_or_default();
                if self.too_big(b.len() as u64) {
                    return Ok(Outcome::Skip(SkipReason::TooLarge, String::new(), Some(b.len() as u64)));
                }
                self.begin(&k.key, h, RecordKind::Dump)?;
                self.w.push_bytes(&b, true).map_err(write_err)?;
            }
        }
        self.w.end_key(0).map_err(write_err)?;
        Ok(Outcome::Written)
    }

    fn write_stream(&mut self, k: &Listed, h: &Head, r: [&Result<Value, EngineError>; 3]) -> EngineResult<Outcome> {
        for x in r {
            if let Err(e) = x {
                if e.kind == ErrorKind::WrongType {
                    return Ok(Outcome::Retry);
                }
                if matches!(e.code.as_deref(), Some("ERR")) && e.message.contains("no such key") {
                    return Ok(Outcome::Vanished);
                }
                let (reason, d) = skip_of(e);
                return Ok(Outcome::Skip(reason, d, None));
            }
        }
        let (Ok(body), Ok(info), Ok(groups)) = (r[0], r[1], r[2]) else {
            unreachable!()
        };
        let meta = parse_stream_meta(info, Some(groups));
        let entries = parse_entries(body);
        let why = stream_groups_over_limit(meta.groups.len())
            .or_else(|| entries.iter().find_map(|(_, f)| stream_entry_over_limit(f.len())));
        if let Some(why) = why {
            return Ok(Outcome::Skip(SkipReason::Unsupported, why, None));
        }
        let mark = self.begin(&k.key, h, RecordKind::Value)?;
        for (id, fields) in entries {
            self.w.push(&Element::Stream { id, fields }).map_err(write_err)?;
        }
        let n = self.w.key_value_bytes();
        if self.too_big(n) {
            self.w.rollback(mark).map_err(write_err)?;
            return Ok(Outcome::Skip(SkipReason::TooLarge, String::new(), Some(n)));
        }
        self.w.stream_meta(&meta).map_err(write_err)?;
        self.w.end_key(0).map_err(write_err)?;
        Ok(Outcome::Written)
    }

    /// Big collection: pages of 1,000, written as they arrive.
    async fn paged(&mut self, route: &Route, k: &Listed, h: &Head) -> EngineResult<Outcome> {
        let key = k.key.clone();
        let route = match route {
            Route::Auto => Route::Auto,
            _ => Route::Slot(key_slot(&key)),
        };
        let page = crate::snapshot::types::PAGE_SIZE as i64;
        let before = h.len.unwrap_or(0);
        let mark = self.begin(&key, h, RecordKind::Value)?;
        let mut flags = FLAG_READ_IN_PAGES;
        let mut count = 0u64;
        // On error inside the key: roll it back and report.
        macro_rules! bail {
            ($o:expr) => {{
                self.w.rollback(mark).map_err(write_err)?;
                return Ok($o);
            }};
        }
        macro_rules! one {
            ($cmd:expr) => {{
                let mut r = self.pipe(&route, &[$cmd]).await?;
                match r.pop().unwrap() {
                    Ok(v) => v,
                    Err(e) if e.kind == ErrorKind::WrongType => bail!(Outcome::Retry),
                    Err(e) => {
                        let (reason, d) = skip_of(&e);
                        bail!(Outcome::Skip(reason, d, None))
                    }
                }
            }};
        }
        match h.ty.as_str() {
            "hash" | "set" => {
                let hash = h.ty == "hash";
                let mut seen: HashSet<Vec<u8>> = HashSet::new();
                let mut cursor = b"0".to_vec();
                loop {
                    let cmd = if hash { b"HSCAN".to_vec() } else { b"SSCAN".to_vec() };
                    let v = one!(vec![
                        cmd,
                        key.clone(),
                        cursor.clone(),
                        b"COUNT".to_vec(),
                        page.to_string().into_bytes()
                    ]);
                    let parts = items(&v).unwrap_or(&[]);
                    let next = parts.first().and_then(bytes_of).unwrap_or_else(|| b"0".to_vec());
                    let payload = parts.get(1).cloned().unwrap_or(Value::Nil);
                    if hash {
                        let ps: Vec<(Vec<u8>, Vec<u8>)> = pairs(&payload)
                            .iter()
                            .filter_map(|(f, v)| Some((bytes_of(f)?, bytes_of(v)?)))
                            .filter(|(f, _)| seen.insert(f.clone()))
                            .collect();
                        let ttls: Vec<i64> = if self.caps.field_ttls && !ps.is_empty() {
                            let mut c = vec![
                                b"HPEXPIRETIME".to_vec(),
                                key.clone(),
                                b"FIELDS".to_vec(),
                                ps.len().to_string().into_bytes(),
                            ];
                            c.extend(ps.iter().map(|(f, _)| f.clone()));
                            let t = one!(c);
                            items(&t)
                                .unwrap_or(&[])
                                .iter()
                                .map(|x| int_of(x).unwrap_or(-1))
                                .collect()
                        } else {
                            vec![]
                        };
                        for (i, (f, val)) in ps.into_iter().enumerate() {
                            let x = ttls.get(i).copied().filter(|&t| t >= 0);
                            if x.is_some() {
                                flags |= FLAG_FIELD_TTLS;
                            }
                            if ttls.get(i) == Some(&-2) {
                                flags |= FLAG_CHANGED_WHILE_READING; // field gone meanwhile
                            }
                            self.w
                                .push(&Element::Hash {
                                    field: f,
                                    value: val,
                                    expiry_ms: x,
                                })
                                .map_err(write_err)?;
                            count += 1;
                        }
                    } else {
                        for m in items(&payload).unwrap_or(&[]).iter().filter_map(bytes_of) {
                            if seen.insert(m.clone()) {
                                self.w.push(&Element::Set(m)).map_err(write_err)?;
                                count += 1;
                            }
                        }
                    }
                    let n = self.w.key_value_bytes();
                    if self.too_big(n) {
                        bail!(Outcome::Skip(SkipReason::TooLarge, String::new(), Some(n)));
                    }
                    if next == b"0" {
                        break;
                    }
                    cursor = next;
                }
            }
            "list" | "zset" => {
                let list = h.ty == "list";
                let mut start = 0i64;
                while (start as u64) < before {
                    let stop = (start + page - 1).to_string().into_bytes();
                    let mut cmd = vec![
                        if list { b"LRANGE".to_vec() } else { b"ZRANGE".to_vec() },
                        key.clone(),
                        start.to_string().into_bytes(),
                        stop,
                    ];
                    if !list {
                        cmd.push(b"WITHSCORES".to_vec());
                    }
                    let v = one!(cmd);
                    let got = if list {
                        let xs: Vec<Vec<u8>> = items(&v).unwrap_or(&[]).iter().filter_map(bytes_of).collect();
                        let n = xs.len();
                        for x in xs {
                            self.w.push(&Element::List(x)).map_err(write_err)?;
                        }
                        n
                    } else {
                        let ps = pairs(&v);
                        let n = ps.len();
                        for (m, s) in &ps {
                            let (Some(m), Some(s)) = (bytes_of(m), score_of(s)) else {
                                continue;
                            };
                            self.w.push(&Element::Zset { member: m, score: s }).map_err(write_err)?;
                        }
                        n
                    };
                    count += got as u64;
                    let n = self.w.key_value_bytes();
                    if self.too_big(n) {
                        bail!(Outcome::Skip(SkipReason::TooLarge, String::new(), Some(n)));
                    }
                    if got == 0 {
                        break;
                    }
                    start += got as i64;
                }
            }
            "stream" => {
                let mut from = b"-".to_vec();
                loop {
                    let v = one!(vec![
                        b"XRANGE".to_vec(),
                        key.clone(),
                        from.clone(),
                        b"+".to_vec(),
                        b"COUNT".to_vec(),
                        page.to_string().into_bytes()
                    ]);
                    let es = parse_entries(&v);
                    let got = es.len();
                    let last = es.last().map(|(id, _)| *id);
                    for (id, fields) in es {
                        if let Some(why) = stream_entry_over_limit(fields.len()) {
                            bail!(Outcome::Skip(SkipReason::Unsupported, why, None));
                        }
                        self.w.push(&Element::Stream { id, fields }).map_err(write_err)?;
                        count += 1;
                    }
                    let n = self.w.key_value_bytes();
                    if self.too_big(n) {
                        bail!(Outcome::Skip(SkipReason::TooLarge, String::new(), Some(n)));
                    }
                    match last {
                        Some(id) if got as i64 == page => from = format!("({id}").into_bytes(),
                        _ => break,
                    }
                }
                let info = one!(vec![b"XINFO".to_vec(), b"STREAM".to_vec(), key.clone()]);
                let groups = one!(vec![b"XINFO".to_vec(), b"GROUPS".to_vec(), key.clone()]);
                let meta = parse_stream_meta(&info, Some(&groups));
                if let Some(why) = stream_groups_over_limit(meta.groups.len()) {
                    bail!(Outcome::Skip(SkipReason::Unsupported, why, None));
                }
                self.w.stream_meta(&meta).map_err(write_err)?;
            }
            _ => unreachable!("only collections are paged"),
        }
        if count == 0 {
            bail!(Outcome::Vanished);
        }
        let after = {
            let lc = len_cmd(&h.ty).unwrap().to_vec();
            let v = one!(vec![lc, key.clone()]);
            int_of(&v).unwrap_or(0).max(0) as u64
        };
        if after != before || (h.ty != "list" && h.ty != "zset" && count != after) {
            flags |= FLAG_CHANGED_WHILE_READING;
        }
        if flags & FLAG_CHANGED_WHILE_READING != 0 {
            self.c.changed_while_reading += 1.0;
        }
        self.c.read_in_pages += 1.0;
        self.w.end_key(flags).map_err(write_err)?;
        Ok(Outcome::Written)
    }
}

struct ListResult {
    keys: Vec<Listed>,
    complete: bool,
    truncated: bool,
    topology_changed: bool,
    nodes: Vec<(String, u64)>,
    vanished: u64,
    /// Keys whose name is longer than the 1 MiB the engine handles.
    long_names: Vec<Vec<u8>>,
}

impl Engine {
    /// Captures a snapshot from a UI scope into `dir` (the library folder).
    /// Returns when the capture is complete or stopped; a stop during the key
    /// list phase saves nothing and returns `Cancelled`.
    pub async fn snapshot_capture(&self, req: CaptureRequest, dir: &Path) -> EngineResult<SnapshotSummary> {
        self.snapshot_capture_job(
            CaptureJob {
                request_id: req.request_id,
                connection_id: req.connection_id,
                db: req.db,
                source: CaptureSource::Scope(req.scope),
                mode: CaptureMode::Values,
                absent: vec![],
                name: req.name,
                note: req.note,
                kind: SnapshotKind::Manual,
                operation: None,
                limits: req.limits.unwrap_or_default(),
                read_phase: JobPhase::Reading,
            },
            dir,
        )
        .await
    }

    async fn capture_list(
        &self,
        job: &CaptureJob,
        db: u32,
        pattern: Option<Vec<u8>>,
        type_filter: Option<String>,
        token: &CancellationToken,
        progress: &super::ProgressHandle,
    ) -> EngineResult<ListResult> {
        let max = job.limits.max_keys as usize;
        let mut cursor = "0".to_string();
        let mut seen = HashSet::new();
        let mut out = ListResult {
            keys: vec![],
            complete: false,
            truncated: false,
            topology_changed: false,
            nodes: vec![],
            vanished: 0,
            long_names: vec![],
        };
        let mut nodes: HashMap<String, u64> = HashMap::new();
        let mut dropped = false;
        let mut page = 0u32;
        while out.keys.len() < max {
            if token.is_cancelled() {
                return Err(EngineError::new(
                    ErrorKind::Cancelled,
                    "Stopped before any values were read. Nothing was saved.",
                ));
            }
            let p = self
                .scan_page(ScanRequest {
                    request_id: format!("{}#l{page}", job.request_id),
                    connection_id: job.connection_id.clone(),
                    db: Some(db),
                    cursor: cursor.clone(),
                    pattern: pattern.as_ref().map(|p| Arg::Bytes {
                        b64: Blob::from_bytes(p, usize::MAX).b64,
                    }),
                    count: 1000,
                    type_filter: type_filter.clone(),
                })
                .await
                .map_err(|e| {
                    if token.is_cancelled() {
                        EngineError::new(
                            ErrorKind::Cancelled,
                            "Stopped before any values were read. Nothing was saved.",
                        )
                    } else {
                        e
                    }
                })?;
            page += 1;
            out.topology_changed |= p.topology_changed;
            for e in p.keys {
                let Ok(bytes) = (Arg::Bytes { b64: e.key.b64.clone() }).into_bytes() else {
                    continue;
                };
                if !seen.insert(bytes.clone()) {
                    continue;
                }
                if out.keys.len() >= max {
                    dropped = true;
                    continue;
                }
                if let Some(n) = &e.node {
                    *nodes.entry(n.clone()).or_default() += 1;
                }
                if e.key.truncated {
                    out.long_names.push(bytes);
                    continue;
                }
                // No type: gone meanwhile, or TYPE refused (ACL). The head round tells.
                let route = match &e.node {
                    Some(n) => Route::Node(n.clone()),
                    None => Route::Auto,
                };
                out.keys.push(Listed {
                    key: bytes,
                    ty: e.key_type,
                    route,
                });
            }
            progress.set(JobPhase::Listing, out.keys.len() as u64, 0, 0, 0);
            cursor = p.cursor;
            if p.complete {
                out.complete = true;
                break;
            }
        }
        out.truncated = dropped || !out.complete;
        let mut nodes: Vec<(String, u64)> = nodes.into_iter().collect();
        nodes.sort();
        out.nodes = nodes;
        Ok(out)
    }

    fn check_disk(&self, dir: &Path) -> EngineResult<()> {
        let min = self.snapshot_min_free_bytes();
        if let Some(free) = free_space(dir) {
            if free < min {
                return Err(EngineError {
                    kind: ErrorKind::Internal,
                    code: Some("SNAP_DISK_FULL".into()),
                    message: format!(
                        "Not enough free disk space in {}: {} free, at least {} needed. The partial file was deleted.",
                        dir.display(),
                        fmt_mib(free),
                        fmt_mib(min)
                    ),
                });
            }
        }
        Ok(())
    }

    /// Captures with every option (automatic snapshots: exact key lists,
    /// TTL-only records, absent markers). The file is `<dir>/<id>.khsnap`.
    pub async fn snapshot_capture_job(&self, job: CaptureJob, dir: &Path) -> EngineResult<SnapshotSummary> {
        self.capture_with_limit(job, dir, None).await
    }

    /// As `snapshot_capture_job`; with `max_file_bytes` the capture fails
    /// (code `SNAP_UNDO_TOO_LARGE`, partial file deleted) once the file grows
    /// past it (undo copies).
    pub(crate) async fn capture_with_limit(
        &self,
        job: CaptureJob,
        dir: &Path,
        max_file_bytes: Option<u64>,
    ) -> EngineResult<SnapshotSummary> {
        let started = Instant::now();
        let created_ms = now_ms();
        job.limits.validate().map_err(invalid)?;
        let name = job.name.trim().to_string();
        if name.is_empty() {
            return Err(invalid("Enter a name."));
        }
        if name.chars().count() > 200 || job.note.as_ref().is_some_and(|n| n.chars().count() > 2000) {
            return Err(invalid("the name is limited to 200 and the note to 2,000 characters"));
        }
        let session = self.session(&job.connection_id)?;
        let cluster = self.cluster_conn(&job.connection_id)?.is_some();
        let db = if cluster {
            0
        } else {
            job.db.unwrap_or(session.profile.db)
        };
        let token = CancellationToken::new();
        let _op = self.register_op(&job.request_id, &job.connection_id, token.clone())?;
        let progress = self.progress_handle(&job.request_id);
        ensure_private_dir(dir)?;
        self.check_disk(dir)?;

        let server = session.server.lock().unwrap().clone();
        let version = server.version.as_deref().and_then(parse_version);
        // Sentinel: start from the master reported now; a connection still on
        // the old one (failover not noticed yet) is dropped first.
        let reported = session.reported_master().await;
        let mut failover = reported.as_ref().is_some_and(|v| v.failover);
        let reported = reported.map(|v| v.addr);
        if reported.is_some() && session.sentinel_master() != reported {
            self.forget_master(&job.connection_id);
        }
        let master_before = reported.or_else(|| session.sentinel_master());

        // ---- key list
        let (scope_kind, scope_pattern, scope_key, type_filter) = match &job.source {
            CaptureSource::Scope(CaptureScope::Db) => (ScopeKind::Db, None, None, None),
            CaptureSource::Scope(CaptureScope::Pattern { pattern, type_filter }) => {
                let p = pattern
                    .clone()
                    .into_bytes()
                    .map_err(|e| invalid(format!("invalid pattern: {e}")))?;
                if p.is_empty() {
                    return Err(invalid("Enter a pattern."));
                }
                let tf = type_filter.clone().filter(|t| !t.is_empty());
                (ScopeKind::Pattern, Some(p), None, tf)
            }
            CaptureSource::Scope(CaptureScope::Key { key }) => {
                let k = key
                    .clone()
                    .into_bytes()
                    .map_err(|e| invalid(format!("invalid key: {e}")))?;
                (ScopeKind::Key, None, Some(k), None)
            }
            CaptureSource::Keys(_) => (ScopeKind::KeyList, None, None, None),
        };
        let listed = match &job.source {
            CaptureSource::Scope(CaptureScope::Db | CaptureScope::Pattern { .. }) => {
                self.capture_list(&job, db, scope_pattern.clone(), type_filter.clone(), &token, &progress)
                    .await?
            }
            CaptureSource::Scope(CaptureScope::Key { .. }) | CaptureSource::Keys(_) => {
                let given: Vec<(Vec<u8>, Option<String>)> = match &job.source {
                    CaptureSource::Keys(ks) => ks.clone(),
                    _ => vec![(scope_key.clone().unwrap_or_default(), None)],
                };
                let mut seen = HashSet::new();
                let mut keys = vec![];
                let mut truncated = false;
                for (k, node) in given {
                    if !seen.insert(k.clone()) {
                        continue;
                    }
                    if keys.len() >= job.limits.max_keys as usize {
                        truncated = true;
                        break;
                    }
                    let route = match (cluster, node) {
                        (true, Some(n)) => Route::Node(n),
                        (true, None) => Route::Slot(key_slot(&k)),
                        _ => Route::Auto,
                    };
                    keys.push(Listed {
                        key: k,
                        ty: None,
                        route,
                    });
                }
                ListResult {
                    keys,
                    complete: true,
                    truncated,
                    topology_changed: false,
                    nodes: vec![],
                    vanished: 0,
                    long_names: vec![],
                }
            }
        };
        if token.is_cancelled() {
            return Err(EngineError::new(
                ErrorKind::Cancelled,
                "Stopped before any values were read. Nothing was saved.",
            ));
        }

        // ---- capabilities (by version; probed once when INFO was refused)
        let mut caps = Caps {
            pexpiretime: version.is_some_and(|v| v >= (7, 0)),
            field_ttls: version.is_some_and(|v| v >= (7, 4)),
        };
        if version.is_none() {
            // INFO refused: try each command once (an "unknown command" reply = unsupported).
            let unsupported = |x: &Result<Value, EngineError>| matches!(x, Err(e) if e.kind == ErrorKind::Unsupported);
            if let Some(first) = listed.keys.first() {
                let probe = [vec![b"PEXPIRETIME".to_vec(), first.key.clone()]];
                let r = self
                    .pipeline_raw_routed(
                        &format!("{}~probe", job.request_id),
                        &job.connection_id,
                        Some(db),
                        &probe,
                        None,
                        first.route.pipeline(),
                    )
                    .await?;
                caps.pexpiretime = !unsupported(&r.0[0]);
            }
            // Field TTLs only matter for hashes; unknown types are checked on the first hash read.
            let hash = listed
                .keys
                .iter()
                .find(|k| k.ty.as_deref() == Some("hash"))
                .or_else(|| listed.keys.iter().find(|k| k.ty.is_none()));
            if let Some(h) = hash {
                let probe = [vec![
                    b"HPEXPIRETIME".to_vec(),
                    h.key.clone(),
                    b"FIELDS".to_vec(),
                    b"1".to_vec(),
                    b"kh-probe".to_vec(),
                ]];
                let r = self
                    .pipeline_raw_routed(
                        &format!("{}~probe2", job.request_id),
                        &job.connection_id,
                        Some(db),
                        &probe,
                        None,
                        h.route.pipeline(),
                    )
                    .await?;
                caps.field_ttls = !unsupported(&r.0[0]);
            }
        }
        let mut warnings = vec![];
        let mut clock_base = created_ms;
        let mut server_time_ms = None;
        if !caps.pexpiretime {
            let t = self
                .exec_bytes(
                    &format!("{}~time", job.request_id),
                    &job.connection_id,
                    Some(db),
                    vec![b"TIME".to_vec()],
                    None,
                    None,
                    &crate::topology::NodeTarget::Auto,
                )
                .await;
            let parsed = t.ok().and_then(|r| match r.value {
                crate::value::RValue::Array { items, .. } if items.len() == 2 => {
                    let n = |v: &crate::value::RValue| match v {
                        crate::value::RValue::Bulk { v } => {
                            let b = Arg::Bytes { b64: v.b64.clone() }.into_bytes().ok()?;
                            String::from_utf8(b).ok()?.parse::<i64>().ok()
                        }
                        crate::value::RValue::Int { v } => v.parse().ok(),
                        _ => None,
                    };
                    Some(n(&items[0])? * 1000 + n(&items[1])? / 1000)
                }
                _ => None,
            });
            match parsed {
                Some(ms) => {
                    clock_base = ms - started.elapsed().as_millis() as i64;
                    server_time_ms = Some(ms);
                }
                None => warnings.push(SnapshotWarning::LocalClock),
            }
        }
        if cluster && session.profile.cluster.read_from_replicas {
            warnings.push(SnapshotWarning::FromReplica);
        }
        if listed.topology_changed {
            warnings.push(SnapshotWarning::TopologyChanged);
        }

        let topology = match session.profile.topology {
            crate::profile::Topology::Standalone => "standalone",
            crate::profile::Topology::Cluster => "cluster",
            crate::profile::Topology::Sentinel => "sentinel",
        };
        let id = uuid::Uuid::new_v4().to_string();
        let header = FileHeader {
            snapshot_id: id.clone(),
            writer: format!("KeyHarbor {}", env!("CARGO_PKG_VERSION")),
            created_ms,
            name: name.clone(),
            note: job.note.clone().filter(|n| !n.trim().is_empty()),
            kind: job.kind,
            operation: job.operation.clone(),
            source: SnapshotSource {
                profile_id: session.profile.id.clone(),
                name: session.profile.name.clone(),
                address: session.target(),
                topology: topology.into(),
                server_name: server.server_name.clone(),
                server_version: server.version.clone(),
                server_mode: server.mode.clone(),
                modules: server.modules.clone(),
            },
            db,
            scope_kind,
            type_filter,
            clock_basis: if caps.pexpiretime {
                ClockBasis::Pexpiretime
            } else {
                ClockBasis::Approximate
            },
            server_time_ms,
            limits: job.limits,
            field_ttls: caps.field_ttls,
            scope_pattern,
            scope_key,
        };
        let part: PathBuf = dir.join(format!("{id}.khsnap.part"));
        let fin: PathBuf = dir.join(format!("{id}.khsnap"));
        let file = create_private_file(&part)?;
        let w = SnapWriter::new(file, &header).map_err(|e| io_error("cannot write", &part, e))?;
        let planned = listed.keys.len() as u64 + listed.vanished + listed.long_names.len() as u64;
        let mut cap = Capturer {
            engine: self,
            cid: job.connection_id.clone(),
            rid: job.request_id.clone(),
            db,
            caps,
            mode: job.mode,
            limits: job.limits,
            server_version: server.version.clone(),
            modules: server.modules.clone(),
            clock_base,
            started,
            w,
            c: Completeness {
                key_list_complete: listed.complete,
                truncated: listed.truncated,
                planned_keys: (planned + job.absent.len() as u64) as f64,
                vanished: listed.vanished as f64,
                ..Default::default()
            },
            n: 0,
        };
        for k in &listed.long_names {
            cap.skip(
                &k[..MAX_KEY_BYTES.min(k.len())],
                SkipReason::Error,
                "key name longer than 1 MiB".into(),
                Some(k.len() as u64),
            );
        }

        let result: EngineResult<()> = async {
            // Batches stay on one route (node / slot) so each is one pipeline.
            let mut groups: Vec<(Route, Vec<Listed>)> = vec![];
            let mut at: HashMap<Route, usize> = HashMap::new();
            for k in listed.keys {
                let i = *at.entry(k.route.clone()).or_insert_with(|| {
                    groups.push((k.route.clone(), vec![]));
                    groups.len() - 1
                });
                groups[i].1.push(k);
            }
            let total = planned;
            let mut done = cap.c.vanished as u64 + listed.long_names.len() as u64;
            let mut last_check = 0u64;
            'outer: for (route, keys) in groups {
                let mut keys = keys.into_iter().peekable();
                while keys.peek().is_some() {
                    if token.is_cancelled() {
                        cap.c.stopped = true;
                        break 'outer;
                    }
                    let batch: Vec<Listed> = keys.by_ref().take(BATCH_KEYS).collect();
                    let n = batch.len() as u64;
                    cap.batch(&route, batch).await?;
                    done += n;
                    let pos = cap.w.position();
                    if let Some(max) = max_file_bytes.filter(|&m| pos > m) {
                        return Err(EngineError {
                            kind: ErrorKind::InvalidInput,
                            code: Some("SNAP_UNDO_TOO_LARGE".into()),
                            message: format!("the keys are larger than {} in total, the undo limit", fmt_mib(max)),
                        });
                    }
                    progress.set(job.read_phase, done, total, pos, 0);
                    if pos - last_check > DISK_CHECK_BYTES {
                        last_check = pos;
                        self.check_disk(dir)?;
                    }
                }
            }
            cap.c.not_read = (total - done.min(total)) as f64;
            if !cap.c.stopped {
                for k in &job.absent {
                    cap.w
                        .begin_key(KeyHead {
                            key: k.clone(),
                            key_type: "none".into(),
                            record: RecordKind::Absent,
                            expiry_ms: None,
                            pttl_ms: -2,
                            ..Default::default()
                        })
                        .map_err(write_err)?;
                    cap.w.end_key(0).map_err(write_err)?;
                    cap.c.captured += 1.0;
                }
            } else {
                cap.c.not_read += job.absent.len() as f64;
            }
            Ok(())
        }
        .await;
        if let Err(e) = result {
            drop(cap);
            let _ = std::fs::remove_file(&part);
            return Err(e);
        }
        // The Sentinels and the connection are both asked: the old master may
        // still have served every read.
        let after = session.reported_master().await;
        failover |= after.as_ref().is_some_and(|v| v.failover);
        let master_after = after.map(|v| v.addr).or_else(|| session.sentinel_master());
        failover |= master_before.is_some()
            && (master_after != master_before || session.sentinel_master().is_some_and(|m| Some(m) != master_before));
        if failover {
            warnings.push(SnapshotWarning::Failover);
        }
        let value_bytes = cap.w.total_value_bytes();
        let summary = FileSummary {
            duration_ms: started.elapsed().as_secs_f64() * 1000.0,
            completeness: cap.c,
            warnings,
            nodes: listed.nodes,
            value_bytes,
        };
        let completeness = cap.c;
        let (file, finished) = match cap.w.finish(&summary) {
            Ok(x) => x,
            Err(e) => {
                let _ = std::fs::remove_file(&part);
                return Err(io_error("cannot write", &part, e));
            }
        };
        if let Err(e) = file.sync_all().and_then(|_| std::fs::rename(&part, &fin)) {
            let _ = std::fs::remove_file(&part);
            return Err(io_error("cannot save", &fin, e));
        }
        let info = super::FileInfo {
            minor: super::format::FORMAT_MINOR,
            header,
            summary,
            key_count: finished.key_count,
            skipped_count: completeness.skipped.total() as u64,
            size: finished.size,
        };
        Ok(super::summary_from_file(
            &info,
            &format!("{id}.khsnap"),
            &finished.file_hash,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_and_modules() {
        assert_eq!(parse_version("8.2.11"), Some((8, 2)));
        assert_eq!(parse_version("7.4"), Some((7, 4)));
        assert_eq!(parse_version("x"), None);
        assert_eq!(module_of("ReJSON-RL"), Some("ReJSON"));
        assert_eq!(module_of("MBbloom--"), Some("bf"));
        assert_eq!(module_of("hash"), None);
    }

    #[test]
    fn scores_parse_exactly_from_both_protocols() {
        for s in [
            "inf",
            "-inf",
            "0",
            "-0",
            "1e-300",
            "9007199254740993",
            "0.1",
            "0.10000000000000001",
        ] {
            let want: f64 = s.parse().unwrap();
            let got = score_of(&Value::BulkString(s.as_bytes().to_vec())).unwrap();
            assert_eq!(got.to_bits(), want.to_bits(), "{s}");
        }
        assert_eq!(score_of(&Value::Double(-0.0)).unwrap().to_bits(), (-0.0f64).to_bits());
    }

    #[test]
    fn stream_info_parses_resp2_and_resp3() {
        let s = |x: &str| Value::BulkString(x.as_bytes().to_vec());
        let info = Value::Array(vec![
            s("length"),
            Value::Int(2),
            s("last-generated-id"),
            s("5-0"),
            s("max-deleted-entry-id"),
            s("3-0"),
            s("entries-added"),
            Value::Int(5),
        ]);
        let groups = Value::Array(vec![Value::Map(vec![
            (s("name"), s("g")),
            (s("consumers"), Value::Int(2)),
            (s("pending"), Value::Int(10)),
            (s("last-delivered-id"), s("4-0")),
            (s("entries-read"), Value::Nil),
        ])]);
        let m = parse_stream_meta(&info, Some(&groups));
        assert_eq!(m.last_id, StreamId { ms: 5, seq: 0 });
        assert_eq!(m.max_deleted_id, Some(StreamId { ms: 3, seq: 0 }));
        assert_eq!(m.entries_added, Some(5));
        assert_eq!(m.groups[0].pending, 10);
        assert_eq!(m.groups[0].entries_read, None);
    }
}
