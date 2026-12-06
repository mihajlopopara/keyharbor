//! The live side of compare and the restore preview:
//! target facts, routing, key heads, value reads (one command for small keys,
//! pages for big ones) and the element-level diff of a snapshot record
//! against a live value.
//!
//! Everything goes through the pipeline path (read-only gate, activity log,
//! Cluster routing). One key's value is held in memory at a time on each side.

use std::collections::{HashMap, HashSet};
use std::io::BufReader;
use std::path::Path;
use std::time::Instant;

use redis::Value;

use super::capture::{len_cmd, parse_entries, parse_stream_meta, parse_version, score_of};
use super::format::{chunk_header, elem, ElementRef, IndexEntry, SnapReader, StreamId, StreamMeta};
use super::types::*;
use super::view::{open_reader, score_text};
use super::{format_error, now_ms};
use crate::error::{EngineError, EngineResult, ErrorKind};
use crate::keyspace::{bytes_of, int_of, items, pairs, string_of};
use crate::manager::Engine;
use crate::slot::key_slot;
use crate::topology::PipelineRoute;
use crate::value::Blob;

/// Keys per batch (heads in one pipeline).
pub(crate) const BATCH_KEYS: usize = 500;
/// Collections up to this many elements (strings up to this many bytes) are
/// read with one command; larger ones in pages.
const ONE_SHOT_ELEMENTS: u64 = 10_000;
const ONE_SHOT_BYTES: u64 = 16 << 20;
/// One pipeline of value reads stays around these sizes.
const ROUND_ELEMENTS: u64 = 50_000;
const ROUND_BYTES: u64 = 32 << 20;
const PAGE: i64 = 1000;
const STRING_PAGE: u64 = 4 << 20;
/// TTLs closer than this are equal (a change needs more than 1 s).
pub(crate) const TTL_TOLERANCE_MS: i64 = 1000;
/// Element differences listed per key.
pub(crate) const MAX_ELEMENT_DIFFS: usize = 100;
const BLOB_MAX: usize = 4096;

// ------------------------------------------------------------------ routing

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum RouteKey {
    Auto,
    /// Cluster primary (redis-rs address) that owns the key's slot.
    Addr(String),
    /// Cluster, owner unknown: let redis-rs route by slot.
    Slot(u16),
}

impl RouteKey {
    pub(crate) fn pipeline(&self) -> PipelineRoute {
        match self {
            RouteKey::Auto => PipelineRoute::Auto,
            RouteKey::Addr(a) => PipelineRoute::Address(a.clone()),
            RouteKey::Slot(s) => PipelineRoute::Slot(*s),
        }
    }

    pub(crate) fn node(&self) -> Option<String> {
        match self {
            RouteKey::Addr(a) => Some(a.clone()),
            _ => None,
        }
    }
}

/// Groups items by route, keeping the order inside each group.
pub(crate) fn group_by_route<T>(items: impl IntoIterator<Item = (RouteKey, T)>) -> Vec<(RouteKey, Vec<T>)> {
    let mut groups: Vec<(RouteKey, Vec<T>)> = vec![];
    let mut at: HashMap<RouteKey, usize> = HashMap::new();
    for (r, x) in items {
        let i = *at.entry(r.clone()).or_insert_with(|| {
            groups.push((r, vec![]));
            groups.len() - 1
        });
        groups[i].1.push(x);
    }
    groups
}

/// Sends pipelines with sub-request ids `<rid>~bN` (not `<rid>#…`, so a
/// cancel of the job never cuts a pipeline off mid-send).
pub(crate) struct Piper {
    rid: String,
    n: u64,
}

impl Piper {
    pub(crate) fn new(rid: &str) -> Self {
        Piper {
            rid: rid.to_string(),
            n: 0,
        }
    }

    pub(crate) async fn send(
        &mut self,
        engine: &Engine,
        t: &Target,
        route: &RouteKey,
        cmds: &[Vec<Vec<u8>>],
    ) -> EngineResult<Vec<Result<Value, EngineError>>> {
        let mut out = Vec::with_capacity(cmds.len());
        for part in cmds.chunks(5000) {
            self.n += 1;
            let rid = format!("{}~b{}", self.rid, self.n);
            let (items, _) = engine
                .pipeline_raw_pinned(&rid, &t.cid, Some(t.db), part, None, route.pipeline(), t.pin.as_ref())
                .await?;
            out.extend(items);
        }
        Ok(out)
    }
}

// ------------------------------------------------------------------ target

/// Facts about the target of a compare or restore, read once per job.
pub(crate) struct Target {
    pub cid: String,
    pub db: u32,
    pub cluster: bool,
    pub info: TargetInfo,
    pub version: Option<(u32, u32)>,
    /// INFO modules `name@version`.
    pub modules: Vec<String>,
    pub pexpiretime: bool,
    pub field_ttls: bool,
    /// XSETID takes ENTRIESADDED / MAXDELETEDID (Redis 7.0+; Dragonfly, which
    /// reports a 7.x Redis level, doesn't).
    pub xsetid_meta: bool,
    /// The command catalog says RESTORE is forbidden for this user.
    pub restore_forbidden: bool,
    /// The command catalog says EVAL is forbidden: the restore's final step
    /// then falls back to separate TTL + rename commands.
    pub eval_forbidden: bool,
    clock_base: i64,
    started: Instant,
    /// Sentinel: the master a restore run writes to, and no other.
    pub pin: Option<(String, u16)>,
    /// Cluster: slot → primary address.
    slots: Option<Vec<Option<String>>>,
}

impl Target {
    /// The target's clock (server TIME at the start + elapsed; local clock
    /// when TIME is refused).
    pub(crate) fn now(&self) -> i64 {
        self.clock_base + self.started.elapsed().as_millis() as i64
    }

    pub(crate) fn route(&self, key: &[u8]) -> RouteKey {
        if !self.cluster {
            return RouteKey::Auto;
        }
        let slot = key_slot(key);
        match self.slots.as_ref().and_then(|s| s[slot as usize].clone()) {
            Some(a) => RouteKey::Addr(a),
            None => RouteKey::Slot(slot),
        }
    }

    pub(crate) fn has_module(&self, name: &str) -> bool {
        self.modules
            .iter()
            .any(|m| m.split('@').next().is_some_and(|n| n.eq_ignore_ascii_case(name)))
    }
}

impl Engine {
    /// Reads what a compare / restore needs to know about its target.
    pub(crate) async fn open_target(&self, rid: &str, cid: &str, db: Option<u32>) -> EngineResult<Target> {
        let session = self.session(cid)?;
        let cluster = self.cluster_conn(cid)?.is_some();
        let db = if cluster { 0 } else { db.unwrap_or(session.profile.db) };
        let server = session.server.lock().unwrap().clone();
        let version = server.version.as_deref().and_then(parse_version);
        let topology = match session.profile.topology {
            crate::profile::Topology::Standalone => "standalone",
            crate::profile::Topology::Cluster => "cluster",
            crate::profile::Topology::Sentinel => "sentinel",
        };
        let mut t = Target {
            cid: cid.to_string(),
            db,
            cluster,
            info: TargetInfo {
                connection_id: cid.to_string(),
                profile_id: session.profile.id.clone(),
                db,
                topology: topology.into(),
                server_version: server.version.clone(),
                cluster_db0: cluster,
                read_only: session.profile.read_only,
            },
            version,
            modules: server.modules.clone(),
            pexpiretime: version.is_some_and(|v| v >= (7, 0)),
            // Asked at connect where possible: Valkey and Dragonfly don't
            // follow Redis versions here.
            field_ttls: server.field_ttl.unwrap_or(version.is_some_and(|v| v >= (7, 4))),
            xsetid_meta: !server
                .server_name
                .as_deref()
                .is_some_and(|n| n.starts_with("dragonfly")),
            restore_forbidden: false,
            eval_forbidden: false,
            clock_base: now_ms(),
            started: Instant::now(),
            pin: None,
            slots: None,
        };
        if cluster {
            if let Ok(crate::topology::TopologyInfo::Cluster { nodes, .. }) = self.topology(cid).await {
                let mut slots: Vec<Option<String>> = vec![None; crate::slot::SLOT_COUNT as usize];
                for n in nodes.iter().filter(|n| n.role == "primary") {
                    for &(a, b) in &n.slots {
                        for s in a..=b.min(crate::slot::SLOT_COUNT - 1) {
                            slots[s as usize] = Some(n.address.clone());
                        }
                    }
                }
                t.slots = Some(slots);
            }
        }
        let mut pipe = Piper::new(&format!("{rid}~probe"));
        if version.is_none() {
            // INFO refused: try each command once (an "unknown command" reply = unsupported).
            let unsupported = |x: &Result<Value, EngineError>| matches!(x, Err(e) if e.kind == ErrorKind::Unsupported);
            let route = t.route(b"kh-probe");
            let r = pipe
                .send(
                    self,
                    &t,
                    &route,
                    &[
                        vec![b"PEXPIRETIME".to_vec(), b"kh-probe".to_vec()],
                        vec![
                            b"HPEXPIRETIME".to_vec(),
                            b"kh-probe".to_vec(),
                            b"FIELDS".to_vec(),
                            b"1".to_vec(),
                            b"f".to_vec(),
                        ],
                    ],
                )
                .await?;
            t.pexpiretime = !unsupported(&r[0]);
            t.field_ttls = !unsupported(&r[1]);
        }
        let time = self
            .exec_bytes(
                &format!("{rid}~time"),
                cid,
                Some(db),
                vec![b"TIME".to_vec()],
                None,
                None,
                &crate::topology::NodeTarget::Auto,
            )
            .await;
        if let Some(ms) = time.ok().and_then(|r| time_ms(&r.value)) {
            t.clock_base = ms;
            t.started = Instant::now();
        }
        if let Ok(Some(c)) = self.current_catalog(cid) {
            let forbidden = |id: &str| {
                c.commands
                    .iter()
                    .any(|s| s.id == id && s.status == crate::commands::CommandStatus::Forbidden)
            };
            t.restore_forbidden = forbidden("restore");
            t.eval_forbidden = forbidden("eval");
        }
        Ok(t)
    }
}

fn time_ms(v: &crate::value::RValue) -> Option<i64> {
    use crate::value::RValue;
    let RValue::Array { items, .. } = v else { return None };
    if items.len() != 2 {
        return None;
    }
    let n = |v: &RValue| match v {
        RValue::Bulk { v } => {
            let b = crate::value::Arg::Bytes { b64: v.b64.clone() }.into_bytes().ok()?;
            String::from_utf8(b).ok()?.parse::<i64>().ok()
        }
        RValue::Int { v } => v.parse().ok(),
        _ => None,
    };
    Some(n(&items[0])? * 1000 + n(&items[1])? / 1000)
}

// ------------------------------------------------------------------ values

/// Stream entries: ID and field/value pairs (repeated names kept).
pub(crate) type StreamEntries = Vec<(StreamId, Fields)>;
pub(crate) type Fields = Vec<(Vec<u8>, Vec<u8>)>;

/// A whole value (either side).
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Val {
    /// String or DUMP payload.
    Bytes(Vec<u8>),
    Hash(Vec<(Vec<u8>, Vec<u8>, Option<i64>)>),
    List(Vec<Vec<u8>>),
    Set(Vec<Vec<u8>>),
    Zset(Vec<(Vec<u8>, f64)>),
    Stream(StreamEntries, StreamMeta),
}

impl Val {
    pub(crate) fn len(&self) -> u64 {
        (match self {
            Val::Bytes(b) => b.len(),
            Val::Hash(x) => x.len(),
            Val::List(x) | Val::Set(x) => x.len(),
            Val::Zset(x) => x.len(),
            Val::Stream(x, _) => x.len(),
        }) as u64
    }
}

pub(crate) type FileReader = SnapReader<BufReader<std::fs::File>>;

pub(crate) fn open_file(path: &Path) -> EngineResult<FileReader> {
    open_reader(path)
}

/// Memory a snapshot value may take when it is read whole (compare, restore
/// preview). The file's value sizes are not trusted for this: the cost is
/// counted while decoding, with a per-element overhead, so a crafted file of
/// empty elements is refused instead of growing to many times its size.
pub(crate) const MAX_SNAP_VALUE_BYTES: u64 = 1 << 30;

fn value_too_large() -> EngineError {
    EngineError {
        kind: ErrorKind::InvalidInput,
        code: Some("SNAP_VALUE_TOO_LARGE".into()),
        message: format!(
            "This key's value is too large to read whole from the snapshot (over {} in memory).",
            super::fmt_mib(MAX_SNAP_VALUE_BYTES)
        ),
    }
}

/// The value of a snapshot record (`None` for TTL-only and absent records).
pub(crate) fn snap_value(r: &mut FileReader, e: &IndexEntry) -> EngineResult<Option<Val>> {
    snap_value_max(r, e, MAX_SNAP_VALUE_BYTES)
}

pub(crate) fn snap_value_max(r: &mut FileReader, e: &IndexEntry, max: u64) -> EngineResult<Option<Val>> {
    if matches!(e.record, RecordKind::TtlOnly | RecordKind::Absent) {
        return Ok(None);
    }
    let rec = r.key_at(e.offset).map_err(format_error)?;
    let as_bytes = e.record == RecordKind::Dump || e.key_type == "string";
    let mut val = match e.key_type.as_str() {
        _ if as_bytes => Val::Bytes(vec![]),
        "hash" => Val::Hash(vec![]),
        "list" => Val::List(vec![]),
        "set" => Val::Set(vec![]),
        "zset" => Val::Zset(vec![]),
        "stream" => Val::Stream(vec![], StreamMeta::default()),
        _ => return Ok(None),
    };
    let mut cost = 0u64;
    let mut over = false;
    for &c in &rec.chunks {
        let p = r.chunk_payload(c).map_err(format_error)?;
        let ch = chunk_header(&p).map_err(format_error)?;
        if matches!(ch.elem_kind, elem::BYTES | elem::DUMP) {
            let b = ch.bytes().map_err(format_error)?;
            cost += b.len() as u64;
            if cost > max {
                return Err(value_too_large());
            }
            if let Val::Bytes(v) = &mut val {
                v.extend_from_slice(b);
            }
            continue;
        }
        ch.visit(0, u64::MAX, |x| {
            // Overheads: the Vec headers and tuple padding of `Val`.
            let add = match &x {
                ElementRef::Hash { field, value, .. } => field.len() + value.len() + 64,
                ElementRef::List(v) | ElementRef::Set(v) => v.len() + 24,
                ElementRef::Zset { member, .. } => member.len() + 32,
                ElementRef::Stream { fields, .. } => {
                    40 + fields.iter().map(|(f, v)| f.len() + v.len() + 48).sum::<usize>()
                }
            } as u64;
            cost += add;
            if over || cost > max {
                over = true;
                return;
            }
            match (&mut val, x) {
                (
                    Val::Hash(h),
                    ElementRef::Hash {
                        field,
                        value,
                        expiry_ms,
                    },
                ) => h.push((field.to_vec(), value.to_vec(), expiry_ms)),
                (Val::List(l), ElementRef::List(v)) => l.push(v.to_vec()),
                (Val::Set(l), ElementRef::Set(v)) => l.push(v.to_vec()),
                (Val::Zset(z), ElementRef::Zset { member, score }) => z.push((member.to_vec(), score)),
                (Val::Stream(st, _), ElementRef::Stream { id, fields }) => {
                    st.push((id, fields.into_iter().map(|(f, v)| (f.to_vec(), v.to_vec())).collect()))
                }
                _ => {} // a chunk of another kind: validation refuses those
            }
        })
        .map_err(format_error)?;
        if over {
            return Err(value_too_large());
        }
    }
    if let Val::Stream(_, m) = &mut val {
        *m = rec.stream_meta.unwrap_or_default();
    }
    Ok(Some(val))
}

/// Type, absolute expiry and length of a live key.
#[derive(Debug, Clone)]
pub(crate) struct LiveHead {
    /// `none` when missing.
    pub ty: String,
    pub expiry: Option<i64>,
    pub len: Option<u64>,
}

impl LiveHead {
    pub(crate) fn exists(&self) -> bool {
        self.ty != "none"
    }
}

/// A value read: key, the type expected, DUMP form, the length from the head.
pub(crate) struct ValueRead<'a> {
    pub key: &'a [u8],
    pub ty: &'a str,
    pub dump: bool,
    pub len: u64,
}

fn read_cmds(r: &ValueRead) -> Vec<Vec<Vec<u8>>> {
    let k = r.key.to_vec();
    if r.dump {
        return vec![vec![b"DUMP".to_vec(), k]];
    }
    match r.ty {
        "string" => vec![vec![b"GET".to_vec(), k]],
        "hash" => vec![vec![b"HGETALL".to_vec(), k]],
        "list" => vec![vec![b"LRANGE".to_vec(), k, b"0".to_vec(), b"-1".to_vec()]],
        "set" => vec![vec![b"SMEMBERS".to_vec(), k]],
        "zset" => vec![vec![
            b"ZRANGE".to_vec(),
            k,
            b"0".to_vec(),
            b"-1".to_vec(),
            b"WITHSCORES".to_vec(),
        ]],
        "stream" => vec![
            vec![b"XRANGE".to_vec(), k.clone(), b"-".to_vec(), b"+".to_vec()],
            vec![b"XINFO".to_vec(), b"STREAM".to_vec(), k.clone()],
            vec![b"XINFO".to_vec(), b"GROUPS".to_vec(), k],
        ],
        _ => vec![vec![b"DUMP".to_vec(), k]],
    }
}

fn is_gone(e: &EngineError) -> bool {
    e.kind == ErrorKind::WrongType || (e.message.to_ascii_lowercase().contains("no such key"))
}

/// Parses one-shot replies. `Ok(None)` = gone or changed type meanwhile.
fn parse_value(r: &ValueRead, replies: &[Result<Value, EngineError>]) -> Result<Option<Val>, EngineError> {
    for x in replies {
        if let Err(e) = x {
            if is_gone(e) {
                return Ok(None);
            }
            return Err(e.clone());
        }
    }
    let v = replies[0].as_ref().unwrap();
    if matches!(v, Value::Nil) {
        return Ok(None);
    }
    if r.dump {
        return Ok(bytes_of(v).map(Val::Bytes));
    }
    let out = match r.ty {
        "string" => Val::Bytes(bytes_of(v).unwrap_or_default()),
        "hash" => Val::Hash(
            pairs(v)
                .iter()
                .filter_map(|(f, x)| Some((bytes_of(f)?, bytes_of(x)?, None)))
                .collect(),
        ),
        "list" => Val::List(items(v).unwrap_or(&[]).iter().filter_map(bytes_of).collect()),
        "set" => Val::Set(items(v).unwrap_or(&[]).iter().filter_map(bytes_of).collect()),
        "zset" => Val::Zset(
            pairs(v)
                .iter()
                .filter_map(|(m, s)| Some((bytes_of(m)?, score_of(s)?)))
                .collect(),
        ),
        "stream" => {
            let info = replies[1].as_ref().unwrap();
            let groups = replies[2].as_ref().unwrap();
            Val::Stream(parse_entries(v), parse_stream_meta(info, Some(groups)))
        }
        _ => Val::Bytes(bytes_of(v).unwrap_or_default()),
    };
    if r.ty != "string" && r.ty != "stream" && out.len() == 0 {
        return Ok(None);
    }
    Ok(Some(out))
}

fn parse_field_ttls(v: &Value) -> Vec<Option<i64>> {
    items(v)
        .unwrap_or(&[])
        .iter()
        .map(|x| int_of(x).filter(|&t| t >= 0))
        .collect()
}

pub(crate) type LiveValue = Result<Option<Val>, EngineError>;

impl Engine {
    /// Heads of keys on one route: TYPE, PTTL, PEXPIRETIME (7.0+) and the
    /// length for the expected type.
    pub(crate) async fn live_heads(
        &self,
        t: &Target,
        pipe: &mut Piper,
        route: &RouteKey,
        keys: &[(&[u8], &str)],
    ) -> EngineResult<Vec<Result<LiveHead, EngineError>>> {
        let mut cmds = vec![];
        let mut per = vec![];
        for (k, hint) in keys {
            let start = cmds.len();
            cmds.push(vec![b"TYPE".to_vec(), k.to_vec()]);
            cmds.push(vec![b"PTTL".to_vec(), k.to_vec()]);
            if t.pexpiretime {
                cmds.push(vec![b"PEXPIRETIME".to_vec(), k.to_vec()]);
            }
            let lc = len_cmd(hint);
            if let Some(c) = lc {
                cmds.push(vec![c.to_vec(), k.to_vec()]);
            }
            per.push((start, lc.is_some()));
        }
        let r = pipe.send(self, t, route, &cmds).await?;
        let mut out = Vec::with_capacity(keys.len());
        for (start, has_len) in per {
            let mut i = start;
            let ty = match &r[i] {
                Ok(v) => string_of(v).unwrap_or_else(|| "none".into()),
                Err(e) => {
                    out.push(Err(e.clone()));
                    continue;
                }
            };
            let pttl = match &r[i + 1] {
                Ok(v) => int_of(v).unwrap_or(-2),
                Err(e) => {
                    out.push(Err(e.clone()));
                    continue;
                }
            };
            i += 2;
            let pexp = if t.pexpiretime {
                i += 1;
                r[i - 1].as_ref().ok().and_then(int_of)
            } else {
                None
            };
            let len = if has_len {
                r[i].as_ref().ok().and_then(int_of).map(|n| n.max(0) as u64)
            } else {
                None
            };
            if ty == "none" || pttl == -2 {
                out.push(Ok(LiveHead {
                    ty: "none".into(),
                    expiry: None,
                    len: None,
                }));
                continue;
            }
            let expiry = if pttl < 0 {
                None
            } else {
                match pexp {
                    Some(x) if x >= 0 => Some(x),
                    _ => Some(t.now().saturating_add(pttl)),
                }
            };
            out.push(Ok(LiveHead { ty, expiry, len }));
        }
        Ok(out)
    }

    /// Values of keys on one route. Small ones in rounds of one command each,
    /// big ones in pages. Hash-field TTLs are read on 7.4+.
    pub(crate) async fn live_values(
        &self,
        t: &Target,
        pipe: &mut Piper,
        route: &RouteKey,
        reqs: &[ValueRead<'_>],
    ) -> EngineResult<Vec<LiveValue>> {
        let mut out: Vec<Option<LiveValue>> = (0..reqs.len()).map(|_| None).collect();
        let mut round: Vec<usize> = vec![];
        let (mut els, mut bytes) = (0u64, 0u64);
        for (i, r) in reqs.iter().enumerate() {
            let string_like = r.dump || r.ty == "string";
            let big = if string_like {
                r.ty == "string" && !r.dump && r.len > ONE_SHOT_BYTES
            } else {
                r.len > ONE_SHOT_ELEMENTS
            };
            if big {
                out[i] = Some(self.read_paged(t, pipe, route, r).await?);
                continue;
            }
            let (n, b) = if string_like { (1, r.len) } else { (r.len.max(1), 0) };
            if !round.is_empty() && (els + n > ROUND_ELEMENTS || bytes + b > ROUND_BYTES) {
                self.read_round(t, pipe, route, reqs, &round, &mut out).await?;
                round.clear();
                els = 0;
                bytes = 0;
            }
            els += n;
            bytes += b;
            round.push(i);
        }
        if !round.is_empty() {
            self.read_round(t, pipe, route, reqs, &round, &mut out).await?;
        }
        Ok(out.into_iter().map(|x| x.unwrap_or(Ok(None))).collect())
    }

    async fn read_round(
        &self,
        t: &Target,
        pipe: &mut Piper,
        route: &RouteKey,
        reqs: &[ValueRead<'_>],
        round: &[usize],
        out: &mut [Option<LiveValue>],
    ) -> EngineResult<()> {
        let mut cmds = vec![];
        let mut at = vec![];
        for &i in round {
            let c = read_cmds(&reqs[i]);
            at.push((cmds.len(), c.len()));
            cmds.extend(c);
        }
        let r = pipe.send(self, t, route, &cmds).await?;
        let mut vals: Vec<LiveValue> = round
            .iter()
            .zip(&at)
            .map(|(&i, &(s, n))| parse_value(&reqs[i], &r[s..s + n]))
            .collect();
        if t.field_ttls {
            let mut c3 = vec![];
            let mut who = vec![];
            for (j, &i) in round.iter().enumerate() {
                if reqs[i].ty != "hash" || reqs[i].dump {
                    continue;
                }
                let Ok(Some(Val::Hash(fs))) = &vals[j] else { continue };
                let mut c = vec![
                    b"HPEXPIRETIME".to_vec(),
                    reqs[i].key.to_vec(),
                    b"FIELDS".to_vec(),
                    fs.len().to_string().into_bytes(),
                ];
                c.extend(fs.iter().map(|(f, _, _)| f.clone()));
                c3.push(c);
                who.push(j);
            }
            if !c3.is_empty() {
                let r3 = pipe.send(self, t, route, &c3).await?;
                for (j, x) in who.into_iter().zip(r3) {
                    match x {
                        Ok(v) => {
                            let ttls = parse_field_ttls(&v);
                            if let Ok(Some(Val::Hash(fs))) = &mut vals[j] {
                                for (k, f) in fs.iter_mut().enumerate() {
                                    f.2 = ttls.get(k).copied().flatten();
                                }
                            }
                        }
                        Err(e) => vals[j] = Err(e),
                    }
                }
            }
        }
        for (&i, v) in round.iter().zip(vals) {
            out[i] = Some(v);
        }
        Ok(())
    }

    /// One big key in pages (as the capture reads it).
    async fn read_paged(
        &self,
        t: &Target,
        pipe: &mut Piper,
        route: &RouteKey,
        r: &ValueRead<'_>,
    ) -> EngineResult<LiveValue> {
        let key = r.key.to_vec();
        macro_rules! one {
            ($cmd:expr) => {{
                let mut x = pipe.send(self, t, route, &[$cmd]).await?;
                match x.pop().unwrap() {
                    Ok(v) => v,
                    Err(e) if is_gone(&e) => return Ok(Ok(None)),
                    Err(e) => return Ok(Err(e)),
                }
            }};
        }
        let page = PAGE.to_string().into_bytes();
        let val = match r.ty {
            "string" => {
                // `len` may come from the snapshot index (untrusted file): reserve at most 64 MiB up front.
                let mut b = Vec::with_capacity(r.len.min(64 << 20) as usize);
                let mut start = 0u64;
                while start < r.len {
                    let end = (start + STRING_PAGE).min(r.len) - 1;
                    let v = one!(vec![
                        b"GETRANGE".to_vec(),
                        key.clone(),
                        start.to_string().into_bytes(),
                        end.to_string().into_bytes()
                    ]);
                    let chunk = bytes_of(&v).unwrap_or_default();
                    if chunk.is_empty() {
                        break;
                    }
                    start += chunk.len() as u64;
                    b.extend_from_slice(&chunk);
                }
                Val::Bytes(b)
            }
            "hash" | "set" => {
                let hash = r.ty == "hash";
                let mut seen: HashSet<Vec<u8>> = HashSet::new();
                let mut fields: Vec<(Vec<u8>, Vec<u8>, Option<i64>)> = vec![];
                let mut members: Vec<Vec<u8>> = vec![];
                let mut cursor = b"0".to_vec();
                loop {
                    let cmd = if hash { b"HSCAN".to_vec() } else { b"SSCAN".to_vec() };
                    let v = one!(vec![cmd, key.clone(), cursor.clone(), b"COUNT".to_vec(), page.clone()]);
                    let parts = items(&v).unwrap_or(&[]);
                    let next = parts.first().and_then(bytes_of).unwrap_or_else(|| b"0".to_vec());
                    let payload = parts.get(1).cloned().unwrap_or(Value::Nil);
                    if hash {
                        let ps: Vec<(Vec<u8>, Vec<u8>)> = pairs(&payload)
                            .iter()
                            .filter_map(|(f, v)| Some((bytes_of(f)?, bytes_of(v)?)))
                            .filter(|(f, _)| seen.insert(f.clone()))
                            .collect();
                        let ttls = if t.field_ttls && !ps.is_empty() {
                            let mut c = vec![
                                b"HPEXPIRETIME".to_vec(),
                                key.clone(),
                                b"FIELDS".to_vec(),
                                ps.len().to_string().into_bytes(),
                            ];
                            c.extend(ps.iter().map(|(f, _)| f.clone()));
                            parse_field_ttls(&one!(c))
                        } else {
                            vec![]
                        };
                        for (i, (f, v)) in ps.into_iter().enumerate() {
                            fields.push((f, v, ttls.get(i).copied().flatten()));
                        }
                    } else {
                        for m in items(&payload).unwrap_or(&[]).iter().filter_map(bytes_of) {
                            if seen.insert(m.clone()) {
                                members.push(m);
                            }
                        }
                    }
                    if next == b"0" {
                        break;
                    }
                    cursor = next;
                }
                if hash {
                    Val::Hash(fields)
                } else {
                    Val::Set(members)
                }
            }
            "list" | "zset" => {
                let list = r.ty == "list";
                let mut xs: Vec<Vec<u8>> = vec![];
                let mut zs: Vec<(Vec<u8>, f64)> = vec![];
                let mut start = 0i64;
                loop {
                    let stop = (start + PAGE - 1).to_string().into_bytes();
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
                        let page: Vec<Vec<u8>> = items(&v).unwrap_or(&[]).iter().filter_map(bytes_of).collect();
                        let n = page.len();
                        xs.extend(page);
                        n
                    } else {
                        let ps = pairs(&v);
                        let n = ps.len();
                        zs.extend(ps.iter().filter_map(|(m, s)| Some((bytes_of(m)?, score_of(s)?))));
                        n
                    };
                    if (got as i64) < PAGE {
                        break;
                    }
                    start += got as i64;
                }
                if list {
                    Val::List(xs)
                } else {
                    Val::Zset(zs)
                }
            }
            "stream" => {
                let mut entries = vec![];
                let mut from = b"-".to_vec();
                loop {
                    let v = one!(vec![
                        b"XRANGE".to_vec(),
                        key.clone(),
                        from.clone(),
                        b"+".to_vec(),
                        b"COUNT".to_vec(),
                        page.clone()
                    ]);
                    let es = parse_entries(&v);
                    let got = es.len();
                    let last = es.last().map(|(id, _)| *id);
                    entries.extend(es);
                    match last {
                        Some(id) if got as i64 == PAGE => from = format!("({id}").into_bytes(),
                        _ => break,
                    }
                }
                let info = one!(vec![b"XINFO".to_vec(), b"STREAM".to_vec(), key.clone()]);
                let groups = one!(vec![b"XINFO".to_vec(), b"GROUPS".to_vec(), key.clone()]);
                Val::Stream(entries, parse_stream_meta(&info, Some(&groups)))
            }
            _ => {
                let v = one!(vec![b"DUMP".to_vec(), key.clone()]);
                match bytes_of(&v) {
                    Some(b) => Val::Bytes(b),
                    None => return Ok(Ok(None)),
                }
            }
        };
        if r.ty != "string" && r.ty != "stream" && val.len() == 0 {
            return Ok(Ok(None));
        }
        Ok(Ok(Some(val)))
    }
}

// ------------------------------------------------------------------ diff

/// What the target should hold for hash-field TTLs.
#[derive(Debug, Clone, Copy)]
pub(crate) enum FieldRule {
    /// The snapshot's absolute expiries (compare; "original expiry time").
    Same,
    /// "Remaining TTL": the snapshot's expiry moved by this many ms.
    Shift(i64),
    /// No field TTLs ("no expiry", or restored without field TTLs).
    NoneAll,
}

impl FieldRule {
    fn want(self, x: Option<i64>) -> Option<i64> {
        match self {
            FieldRule::Same => x,
            FieldRule::Shift(d) => x.map(|x| x.saturating_add(d)),
            FieldRule::NoneAll => None,
        }
    }
}

pub(crate) fn ttl_eq(a: Option<i64>, b: Option<i64>, tol: i64) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => a.abs_diff(b) <= tol.max(0) as u64,
        _ => false,
    }
}

fn blob(b: &[u8]) -> Blob {
    Blob::from_bytes(b, BLOB_MAX)
}

fn text_blob(s: &str) -> Blob {
    Blob::from_bytes(s.as_bytes(), BLOB_MAX)
}

fn expiry_text(x: Option<i64>) -> Blob {
    text_blob(&x.map_or("none".to_string(), |x| x.to_string()))
}

/// Result of comparing one value with another.
#[derive(Debug, Default)]
pub(crate) struct Diff {
    pub change: ChangeSummary,
    pub elements: Vec<ElementDiff>,
    pub truncated: bool,
    pub list_window: Option<ListWindow>,
    /// No element or metadata difference.
    pub same: bool,
}

struct Collector {
    max: usize,
    out: Vec<ElementDiff>,
    more: bool,
}

impl Collector {
    fn push(&mut self, change: ElementChange, name: Blob, snapshot: Option<Blob>, live: Option<Blob>) {
        if self.out.len() < self.max {
            self.out.push(ElementDiff {
                change,
                name,
                snapshot,
                live,
            });
        } else {
            self.more = true;
        }
    }
}

fn same_score(a: f64, b: f64) -> bool {
    a == b || (a.is_nan() && b.is_nan())
}

fn stream_meta_info(m: &StreamMeta) -> StreamMetaInfo {
    StreamMetaInfo {
        last_id: m.last_id.to_string(),
        max_deleted_id: m.max_deleted_id.map(|x| x.to_string()),
        entries_added: m.entries_added.map(|n| n as f64),
        groups: m
            .groups
            .iter()
            .map(|g| StreamGroupInfo {
                name: Blob::from_bytes(&g.name, BLOB_MAX),
                last_delivered: g.last_delivered.to_string(),
                entries_read: g.entries_read.map(|n| n as f64),
                pending: g.pending as f64,
                consumers: g.consumers as f64,
            })
            .collect(),
    }
}

pub(crate) fn stream_diff(snap: &Val, live: &Val) -> Option<StreamDiff> {
    match (snap, live) {
        (Val::Stream(a, ma), Val::Stream(b, mb)) => Some(StreamDiff {
            snap_entries: a.len() as f64,
            live_entries: b.len() as f64,
            snapshot: stream_meta_info(ma),
            live: stream_meta_info(mb),
        }),
        _ => None,
    }
}

/// Stream metadata that KeyHarbor restores: last ID, entries-added and the
/// max-deleted ID where both sides report them, groups by name with their
/// last-delivered ID and entries-read (where both report it). Pending
/// entries and consumers are never restored, so they are not compared.
fn stream_meta_differs(a: &StreamMeta, b: &StreamMeta) -> bool {
    let zero = StreamId::default();
    if a.last_id != b.last_id {
        return true;
    }
    if let (Some(x), Some(y)) = (a.entries_added, b.entries_added) {
        if x != y {
            return true;
        }
    }
    let md = |m: &StreamMeta| m.max_deleted_id.filter(|x| *x != zero);
    if let (Some(x), Some(y)) = (md(a), md(b)) {
        if x != y {
            return true;
        }
    }
    if a.groups.len() != b.groups.len() {
        return true;
    }
    for g in &a.groups {
        let Some(h) = b.groups.iter().find(|h| h.name == g.name) else {
            return true;
        };
        if g.last_delivered != h.last_delivered {
            return true;
        }
        if let (Some(x), Some(y)) = (g.entries_read, h.entries_read) {
            if x != y {
                return true;
            }
        }
    }
    false
}

/// Compares two values of the same type. `rule`/`tol` decide whether hash
/// field TTLs match.
pub(crate) fn diff(snap: &Val, live: &Val, rule: FieldRule, tol: i64, max: usize) -> Diff {
    let mut c = Collector {
        max,
        out: vec![],
        more: false,
    };
    let mut d = Diff {
        change: ChangeSummary {
            snap_len: Some(snap.len() as f64),
            live_len: Some(live.len() as f64),
            ..Default::default()
        },
        ..Default::default()
    };
    let ch = &mut d.change;
    match (snap, live) {
        (Val::Bytes(a), Val::Bytes(b)) => {
            if a != b {
                let first = a
                    .iter()
                    .zip(b.iter())
                    .position(|(x, y)| x != y)
                    .unwrap_or(a.len().min(b.len()));
                ch.first_diff_index = Some(first as f64);
                ch.changed = 1.0;
            }
        }
        (Val::Hash(a), Val::Hash(b)) => {
            let lm: HashMap<&[u8], (&[u8], Option<i64>)> =
                b.iter().map(|(f, v, x)| (f.as_slice(), (v.as_slice(), *x))).collect();
            let sm: HashSet<&[u8]> = a.iter().map(|(f, _, _)| f.as_slice()).collect();
            for (f, v, x) in a {
                match lm.get(f.as_slice()) {
                    None => {
                        ch.removed += 1.0;
                        c.push(ElementChange::Removed, blob(f), Some(blob(v)), None);
                    }
                    Some((lv, lx)) => {
                        if *lv != v.as_slice() {
                            ch.changed += 1.0;
                            c.push(ElementChange::Changed, blob(f), Some(blob(v)), Some(blob(lv)));
                        } else if !ttl_eq(rule.want(*x), *lx, tol) {
                            ch.field_ttls += 1.0;
                            c.push(
                                ElementChange::TtlChanged,
                                blob(f),
                                Some(expiry_text(rule.want(*x))),
                                Some(expiry_text(*lx)),
                            );
                        }
                    }
                }
            }
            for (f, v, _) in b {
                if !sm.contains(f.as_slice()) {
                    ch.added += 1.0;
                    c.push(ElementChange::Added, blob(f), None, Some(blob(v)));
                }
            }
        }
        (Val::Set(a), Val::Set(b)) => {
            let ls: HashSet<&[u8]> = b.iter().map(Vec::as_slice).collect();
            let ss: HashSet<&[u8]> = a.iter().map(Vec::as_slice).collect();
            for m in a {
                if !ls.contains(m.as_slice()) {
                    ch.removed += 1.0;
                    c.push(ElementChange::Removed, blob(m), Some(blob(m)), None);
                }
            }
            for m in b {
                if !ss.contains(m.as_slice()) {
                    ch.added += 1.0;
                    c.push(ElementChange::Added, blob(m), None, Some(blob(m)));
                }
            }
        }
        (Val::Zset(a), Val::Zset(b)) => {
            let lm: HashMap<&[u8], f64> = b.iter().map(|(m, s)| (m.as_slice(), *s)).collect();
            let sm: HashSet<&[u8]> = a.iter().map(|(m, _)| m.as_slice()).collect();
            for (m, s) in a {
                match lm.get(m.as_slice()) {
                    None => {
                        ch.removed += 1.0;
                        c.push(ElementChange::Removed, blob(m), Some(text_blob(&score_text(*s))), None);
                    }
                    Some(ls) if !same_score(*s, *ls) => {
                        ch.changed += 1.0;
                        c.push(
                            ElementChange::Changed,
                            blob(m),
                            Some(text_blob(&score_text(*s))),
                            Some(text_blob(&score_text(*ls))),
                        );
                    }
                    _ => {}
                }
            }
            for (m, s) in b {
                if !sm.contains(m.as_slice()) {
                    ch.added += 1.0;
                    c.push(ElementChange::Added, blob(m), None, Some(text_blob(&score_text(*s))));
                }
            }
        }
        (Val::List(a), Val::List(b)) => {
            let n = a.len().min(b.len());
            let mut first = None;
            for i in 0..n {
                if a[i] != b[i] {
                    first.get_or_insert(i);
                    ch.changed += 1.0;
                    c.push(
                        ElementChange::Changed,
                        text_blob(&i.to_string()),
                        Some(blob(&a[i])),
                        Some(blob(&b[i])),
                    );
                }
            }
            for (i, x) in a.iter().enumerate().skip(n) {
                first.get_or_insert(i);
                ch.removed += 1.0;
                c.push(ElementChange::Removed, text_blob(&i.to_string()), Some(blob(x)), None);
            }
            for (i, x) in b.iter().enumerate().skip(n) {
                first.get_or_insert(i);
                ch.added += 1.0;
                c.push(ElementChange::Added, text_blob(&i.to_string()), None, Some(blob(x)));
            }
            if let Some(f) = first {
                ch.first_diff_index = Some(f as f64);
                let w = |xs: &[Vec<u8>]| xs.iter().skip(f).take(20).map(|x| blob(x)).collect();
                d.list_window = Some(ListWindow {
                    start: f as f64,
                    snapshot: w(a),
                    live: w(b),
                });
            }
        }
        (Val::Stream(a, ma), Val::Stream(b, mb)) => {
            let lm: HashMap<StreamId, &Fields> = b.iter().map(|(id, f)| (*id, f)).collect();
            let sm: HashSet<StreamId> = a.iter().map(|(id, _)| *id).collect();
            let fields_text = |f: &[(Vec<u8>, Vec<u8>)]| {
                let mut s = vec![];
                for (i, (k, v)) in f.iter().enumerate() {
                    if i > 0 {
                        s.push(b' ');
                    }
                    s.extend_from_slice(k);
                    s.push(b'=');
                    s.extend_from_slice(v);
                }
                blob(&s)
            };
            for (id, f) in a {
                match lm.get(id) {
                    None => {
                        ch.removed += 1.0;
                        c.push(
                            ElementChange::Removed,
                            text_blob(&id.to_string()),
                            Some(fields_text(f)),
                            None,
                        );
                    }
                    Some(lf) if *lf != f => {
                        ch.changed += 1.0;
                        c.push(
                            ElementChange::Changed,
                            text_blob(&id.to_string()),
                            Some(fields_text(f)),
                            Some(fields_text(lf)),
                        );
                    }
                    _ => {}
                }
            }
            for (id, f) in b {
                if !sm.contains(id) {
                    ch.added += 1.0;
                    c.push(
                        ElementChange::Added,
                        text_blob(&id.to_string()),
                        None,
                        Some(fields_text(f)),
                    );
                }
            }
            ch.stream_meta = stream_meta_differs(ma, mb);
        }
        _ => {
            // Different shapes: treated as a full change.
            ch.changed = 1.0;
        }
    }
    let ch = d.change;
    d.same = ch.added == 0.0 && ch.removed == 0.0 && ch.changed == 0.0 && ch.field_ttls == 0.0 && !ch.stream_meta;
    d.elements = c.out;
    d.truncated = c.more;
    d
}

/// Snapshot type name for type filters (`module` = DUMP records).
pub(crate) fn type_matches(filter: Option<&str>, ty: Option<&str>, dump: bool) -> bool {
    match filter.filter(|t| !t.is_empty()) {
        None => true,
        Some("module") => dump,
        Some(f) => !dump && ty == Some(f),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// File TTLs at the i64 limits neither panic nor wrap.
    #[test]
    fn ttl_math_saturates() {
        assert!(!ttl_eq(Some(i64::MAX), Some(i64::MIN), 1000));
        assert!(ttl_eq(Some(i64::MAX), Some(i64::MAX - 5), 10));
        assert!(!ttl_eq(Some(0), Some(5), -1));
        let rule = FieldRule::Shift(i64::MAX);
        assert_eq!(rule.want(Some(i64::MAX)), Some(i64::MAX));
    }

    /// A value read whole for compare is capped while it is decoded.
    #[test]
    fn snap_value_is_capped_while_decoding() {
        use super::super::format::{Element, KeyHead, SnapWriter};
        let dir = std::env::temp_dir().join(format!("kh-snapval-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.khsnap");
        let f = std::fs::File::create(&path).unwrap();
        let header = crate::snapshot::FileHeader {
            snapshot_id: "00000000-0000-4000-8000-000000000001".into(),
            writer: "KeyHarbor test".into(),
            name: "capped".into(),
            ..Default::default()
        };
        let mut w = SnapWriter::new(f, &header).unwrap();
        w.begin_key(KeyHead {
            key: b"l".to_vec(),
            key_type: "list".into(),
            pttl_ms: -1,
            ..Default::default()
        })
        .unwrap();
        for _ in 0..10_000 {
            w.push(&Element::List(vec![])).unwrap();
        }
        w.end_key(0).unwrap();
        w.finish(&Default::default()).unwrap();
        let mut r = open_file(&path).unwrap();
        let e = r.index().unwrap().remove(0);
        // 10 000 empty elements cost 240 000 bytes in memory (not 0).
        let err = snap_value_max(&mut r, &e, 200_000).unwrap_err();
        assert_eq!(err.code.as_deref(), Some("SNAP_VALUE_TOO_LARGE"));
        match snap_value_max(&mut r, &e, 300_000).unwrap() {
            Some(Val::List(l)) => assert_eq!(l.len(), 10_000),
            v => panic!("{v:?}"),
        }
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn hash_diff_counts_fields_and_field_ttls() {
        let s = Val::Hash(vec![
            (b"a".to_vec(), b"1".to_vec(), None),
            (b"b".to_vec(), b"2".to_vec(), Some(10_000)),
            (b"c".to_vec(), b"3".to_vec(), None),
        ]);
        let l = Val::Hash(vec![
            (b"a".to_vec(), b"1".to_vec(), None),
            (b"b".to_vec(), b"2".to_vec(), Some(12_000)),
            (b"c".to_vec(), b"x".to_vec(), None),
            (b"d".to_vec(), b"4".to_vec(), None),
        ]);
        let d = diff(&s, &l, FieldRule::Same, 1000, 100);
        assert_eq!(
            (d.change.added, d.change.removed, d.change.changed, d.change.field_ttls),
            (1.0, 0.0, 1.0, 1.0)
        );
        assert!(!d.same);
        assert_eq!(d.elements.len(), 3);
        // Within the tolerance, or field TTLs not wanted on either side.
        let l2 = Val::Hash(vec![
            (b"a".to_vec(), b"1".to_vec(), None),
            (b"b".to_vec(), b"2".to_vec(), Some(10_900)),
            (b"c".to_vec(), b"3".to_vec(), None),
        ]);
        assert!(diff(&s, &l2, FieldRule::Same, 1000, 100).same);
        let l3 = Val::Hash(vec![
            (b"a".to_vec(), b"1".to_vec(), None),
            (b"b".to_vec(), b"2".to_vec(), None),
            (b"c".to_vec(), b"3".to_vec(), None),
        ]);
        assert!(diff(&s, &l3, FieldRule::NoneAll, 1000, 100).same);
        assert!(!diff(&s, &l3, FieldRule::Same, 1000, 100).same);
        assert!(diff(&s, &l2, FieldRule::Shift(500), 1000, 100).same);
    }

    #[test]
    fn list_diff_reports_the_first_index_and_a_window() {
        let s = Val::List((0..30).map(|i| format!("e{i}").into_bytes()).collect());
        let mut v: Vec<Vec<u8>> = (0..30).map(|i| format!("e{i}").into_bytes()).collect();
        v[5] = b"x".to_vec();
        v.push(b"tail".to_vec());
        let d = diff(&s, &Val::List(v), FieldRule::Same, 1000, 100);
        assert_eq!(d.change.first_diff_index, Some(5.0));
        assert_eq!((d.change.changed, d.change.added), (1.0, 1.0));
        let w = d.list_window.unwrap();
        assert_eq!((w.start, w.snapshot.len(), w.live.len()), (5.0, 20, 20));
    }

    #[test]
    fn zset_scores_compare_as_numbers_and_strings_by_bytes() {
        let s = Val::Zset(vec![(b"z".to_vec(), -0.0), (b"a".to_vec(), 1.5)]);
        let l = Val::Zset(vec![(b"z".to_vec(), 0.0), (b"a".to_vec(), 2.5)]);
        let d = diff(&s, &l, FieldRule::Same, 1000, 100);
        assert_eq!(d.change.changed, 1.0, "-0 equals 0 (Redis 8.2 reports -0 as 0)");
        let d = diff(
            &Val::Bytes(b"abcd".to_vec()),
            &Val::Bytes(b"abxd".to_vec()),
            FieldRule::Same,
            0,
            100,
        );
        assert_eq!(d.change.first_diff_index, Some(2.0));
        assert!(diff(&Val::Bytes(vec![]), &Val::Bytes(vec![]), FieldRule::Same, 0, 100).same);
    }

    #[test]
    fn stream_pending_and_consumers_are_not_compared() {
        use super::super::format::StreamGroup;
        let id = |ms| StreamId { ms, seq: 0 };
        let meta = |pending, er| StreamMeta {
            length: 1,
            last_id: id(5),
            max_deleted_id: None,
            entries_added: Some(5),
            groups: vec![StreamGroup {
                name: b"g".to_vec(),
                last_delivered: id(3),
                entries_read: er,
                pending,
                consumers: pending,
            }],
        };
        let e = vec![(id(5), vec![(b"f".to_vec(), b"v".to_vec())])];
        let a = Val::Stream(e.clone(), meta(10, None));
        let b = Val::Stream(e.clone(), meta(0, Some(3)));
        assert!(diff(&a, &b, FieldRule::Same, 0, 100).same);
        let mut m = meta(0, Some(3));
        m.groups[0].last_delivered = id(4);
        assert!(!diff(&a, &Val::Stream(e, m), FieldRule::Same, 0, 100).same);
        assert!(ttl_eq(Some(1000), Some(1999), 1000) && !ttl_eq(Some(1000), None, 1000));
    }
}
