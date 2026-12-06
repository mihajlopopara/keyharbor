//! Files: `.khsnap` copy, RESP command file for
//! `redis-cli --pipe`, NDJSON, and the full validation before an import.
//!
//! All of them run on a blocking thread, report progress under the request
//! id and stop on `cancel(request_id)`. Exports write `<file>.khpart` next to
//! the chosen file and rename it at the end, so a stopped or failed export
//! leaves nothing behind (and never half-overwrites an existing file).

use std::collections::{BTreeMap, HashMap};
use std::io::{self, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

use base64::Engine as _;
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

use super::view::score_text;
use super::SnapshotLibrary;
use super::{format_error, io_error, now_ms, ProgressHandle};
use kh_domain::error::{EngineError, EngineResult, ErrorKind};
use kh_domain::snapshot::format::{
    self, chunk_header, Element, IndexEntry, KeyRecord, SnapReader, StreamMeta, Validated,
};
use kh_domain::snapshot::types::*;
use kh_domain::value::Blob;

const MAX_OMISSIONS: usize = 1000;
/// Elements per write command in the RESP file.
const RESP_BATCH: usize = 1000;
const RESP_BATCH_BYTES: usize = 1 << 20;

fn cancelled() -> EngineError {
    EngineError::new(ErrorKind::Cancelled, "Export stopped. The partial file was deleted.")
}

struct Ctx<'a> {
    token: &'a CancellationToken,
    progress: &'a ProgressHandle,
}

type Reader = SnapReader<io::BufReader<std::fs::File>>;

fn open(path: &Path) -> EngineResult<Reader> {
    let f = std::fs::File::open(path).map_err(|e| io_error("cannot open", path, e))?;
    SnapReader::open(io::BufReader::with_capacity(1 << 20, f)).map_err(format_error)
}

/// Every element of a key, in order (callback per element).
fn for_each_element(r: &mut Reader, rec: &KeyRecord, mut f: impl FnMut(Element) -> io::Result<()>) -> EngineResult<()> {
    for &c in &rec.chunks {
        let p = r.chunk_payload(c).map_err(format_error)?;
        let ch = chunk_header(&p).map_err(format_error)?;
        if matches!(ch.elem_kind, format::elem::BYTES | format::elem::DUMP) {
            f(Element::Bytes(ch.bytes().map_err(format_error)?.to_vec())).map_err(werr)?;
            continue;
        }
        for e in ch.elements(0, u64::MAX).map_err(format_error)? {
            f(e).map_err(werr)?;
        }
    }
    Ok(())
}

fn werr(e: io::Error) -> EngineError {
    EngineError {
        kind: ErrorKind::Internal,
        code: Some("SNAP_IO".into()),
        message: format!("cannot write the export file: {e}"),
    }
}

/// Counts what was left out (or exported without some metadata).
#[derive(Default)]
struct Omissions {
    list: Vec<ExportOmission>,
    counts: BTreeMap<u8, (OmitReason, f64)>,
}

impl Omissions {
    fn add(&mut self, key: &[u8], reason: OmitReason) {
        if self.list.len() < MAX_OMISSIONS {
            self.list.push(ExportOmission {
                key: Blob::from_bytes(key, 1 << 20),
                reason,
            });
        }
        self.counts.entry(reason as u8).or_insert((reason, 0.0)).1 += 1.0;
    }
}

/// Writer that hashes what it writes (NDJSON trailer).
struct Hashed<W: Write> {
    w: W,
    h: Sha256,
    n: u64,
}

impl<W: Write> Write for Hashed<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.w.write(buf)?;
        self.h.update(&buf[..n]);
        self.n += n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.w.flush()
    }
}

fn resp(out: &mut impl Write, args: &[&[u8]]) -> io::Result<()> {
    write!(out, "*{}\r\n", args.len())?;
    for a in args {
        write!(out, "${}\r\n", a.len())?;
        out.write_all(a)?;
        out.write_all(b"\r\n")?;
    }
    Ok(())
}

/// Sends `prefix + items` as several commands of bounded size.
struct Batcher {
    prefix: Vec<Vec<u8>>,
    items: Vec<Vec<u8>>,
    bytes: usize,
    per: usize,
}

impl Batcher {
    fn new(prefix: Vec<Vec<u8>>, per: usize) -> Self {
        Batcher {
            prefix,
            items: vec![],
            bytes: 0,
            per,
        }
    }
    fn add(&mut self, out: &mut impl Write, xs: Vec<Vec<u8>>) -> io::Result<()> {
        self.bytes += xs.iter().map(Vec::len).sum::<usize>();
        self.items.extend(xs);
        if self.items.len() >= RESP_BATCH * self.per || self.bytes >= RESP_BATCH_BYTES {
            self.flush(out)?;
        }
        Ok(())
    }
    fn flush(&mut self, out: &mut impl Write) -> io::Result<()> {
        if self.items.is_empty() {
            return Ok(());
        }
        let mut args: Vec<&[u8]> = self.prefix.iter().map(Vec::as_slice).collect();
        args.extend(self.items.iter().map(Vec::as_slice));
        resp(out, &args)?;
        self.items.clear();
        self.bytes = 0;
        Ok(())
    }
}

fn level_has_field_ttls(l: RespLevel) -> bool {
    matches!(l, RespLevel::R74 | RespLevel::Same)
}

fn stream_tail(
    out: &mut impl Write,
    key: &[u8],
    m: &StreamMeta,
    level: RespLevel,
    had_entries: bool,
) -> io::Result<bool> {
    let mut dropped = false;
    let new_meta = level != RespLevel::R62;
    let k = key.to_vec();
    if !had_entries {
        // Create the empty stream: with the first group, or a temporary group.
        match m.groups.first() {
            Some(g) => {
                let ld = g.last_delivered.to_string();
                resp(out, &[b"XGROUP", b"CREATE", &k, &g.name, ld.as_bytes(), b"MKSTREAM"])?;
            }
            None => {
                resp(out, &[b"XGROUP", b"CREATE", &k, b"kh-restore-tmp", b"$", b"MKSTREAM"])?;
                resp(out, &[b"XGROUP", b"DESTROY", &k, b"kh-restore-tmp"])?;
            }
        }
    }
    let last = m.last_id.to_string();
    let mut args: Vec<Vec<u8>> = vec![b"XSETID".to_vec(), k.clone(), last.into_bytes()];
    if new_meta {
        if let Some(n) = m.entries_added {
            args.push(b"ENTRIESADDED".to_vec());
            args.push(n.to_string().into_bytes());
        }
        if let Some(id) = m.max_deleted_id {
            args.push(b"MAXDELETEDID".to_vec());
            args.push(id.to_string().into_bytes());
        }
    } else {
        dropped |= m.entries_added.is_some() || m.max_deleted_id.is_some_and(|x| x.ms > 0 || x.seq > 0);
    }
    let refs: Vec<&[u8]> = args.iter().map(Vec::as_slice).collect();
    resp(out, &refs)?;
    for (i, g) in m.groups.iter().enumerate() {
        let ld = g.last_delivered.to_string();
        if i == 0 && !had_entries {
            // Already created above; fix its read counter.
            if new_meta {
                if let Some(n) = g.entries_read {
                    let n = n.to_string();
                    resp(
                        out,
                        &[
                            b"XGROUP",
                            b"SETID",
                            &k,
                            &g.name,
                            ld.as_bytes(),
                            b"ENTRIESREAD",
                            n.as_bytes(),
                        ],
                    )?;
                }
            } else {
                dropped |= g.entries_read.is_some();
            }
            continue;
        }
        match (new_meta, g.entries_read) {
            (true, Some(n)) => {
                let n = n.to_string();
                resp(
                    out,
                    &[
                        b"XGROUP",
                        b"CREATE",
                        &k,
                        &g.name,
                        ld.as_bytes(),
                        b"ENTRIESREAD",
                        n.as_bytes(),
                    ],
                )?
            }
            (false, Some(_)) => {
                dropped = true;
                resp(out, &[b"XGROUP", b"CREATE", &k, &g.name, ld.as_bytes()])?
            }
            (_, None) => resp(out, &[b"XGROUP", b"CREATE", &k, &g.name, ld.as_bytes()])?,
        }
    }
    Ok(dropped)
}

fn export_resp(src: &Path, out: &mut impl Write, level: RespLevel, ctx: &Ctx) -> EngineResult<(u64, Omissions)> {
    let mut r = open(src)?;
    let idx = r.index().map_err(format_error)?;
    let now = now_ms();
    let mut om = Omissions::default();
    let mut keys = 0u64;
    for (n, e) in idx.iter().enumerate() {
        if ctx.token.is_cancelled() {
            return Err(cancelled());
        }
        ctx.progress.set(JobPhase::Exporting, n as u64, idx.len() as u64, 0, 0);
        match e.record {
            RecordKind::TtlOnly | RecordKind::Absent => {
                om.add(&e.key, OmitReason::NoValue);
                continue;
            }
            RecordKind::Dump if level != RespLevel::Same => {
                om.add(&e.key, OmitReason::ModuleKey);
                continue;
            }
            _ => {}
        }
        if e.expiry_ms.is_some_and(|x| x <= now) {
            om.add(&e.key, OmitReason::Expired);
            continue;
        }
        let rec = r.key_at(e.offset).map_err(format_error)?;
        resp_key(&mut r, out, e, &rec, level, &mut om)?;
        keys += 1;
    }
    Ok((keys, om))
}

fn resp_key(
    r: &mut Reader,
    out: &mut impl Write,
    e: &IndexEntry,
    rec: &KeyRecord,
    level: RespLevel,
    om: &mut Omissions,
) -> EngineResult<()> {
    let k = e.key.clone();
    if e.record == RecordKind::Dump {
        let mut payload = vec![];
        for_each_element(r, rec, |x| {
            if let Element::Bytes(b) = x {
                payload.extend_from_slice(&b);
            }
            Ok(())
        })?;
        let ttl = e.expiry_ms.unwrap_or(0).to_string();
        resp(out, &[b"RESTORE", &k, ttl.as_bytes(), &payload, b"REPLACE", b"ABSTTL"]).map_err(werr)?;
        return Ok(());
    }
    resp(out, &[b"DEL", &k]).map_err(werr)?;
    let ty = e.key_type.as_str();
    let mut field_ttls: BTreeMap<i64, Vec<Vec<u8>>> = BTreeMap::new();
    let mut had_entries = false;
    match ty {
        "string" => {
            let mut first = true;
            for_each_element(r, rec, |x| {
                if let Element::Bytes(b) = x {
                    let cmd: &[u8] = if first { b"SET" } else { b"APPEND" };
                    first = false;
                    resp(out, &[cmd, &k, &b])?;
                }
                Ok(())
            })?;
            if first {
                resp(out, &[b"SET", &k, b""]).map_err(werr)?;
            }
        }
        "hash" | "list" | "set" | "zset" | "stream" => {
            let (cmd, per): (&[u8], usize) = match ty {
                "hash" => (b"HSET", 2),
                "list" => (b"RPUSH", 1),
                "set" => (b"SADD", 1),
                "zset" => (b"ZADD", 2),
                _ => (b"XADD", 0),
            };
            let mut b = Batcher::new(vec![cmd.to_vec(), k.clone()], per.max(1));
            for_each_element(r, rec, |x| match x {
                Element::Hash {
                    field,
                    value,
                    expiry_ms,
                } => {
                    if let Some(t) = expiry_ms {
                        field_ttls.entry(t).or_default().push(field.clone());
                    }
                    b.add(out, vec![field, value])
                }
                Element::List(v) | Element::Set(v) => b.add(out, vec![v]),
                Element::Zset { member, score } => b.add(out, vec![score_text(score).into_bytes(), member]),
                Element::Stream { id, fields } => {
                    had_entries = true;
                    let id = id.to_string();
                    let mut args: Vec<&[u8]> = vec![b"XADD", &k, id.as_bytes()];
                    for (f, v) in &fields {
                        args.push(f);
                        args.push(v);
                    }
                    resp(out, &args)
                }
                Element::Bytes(_) => Ok(()),
            })?;
            b.flush(out).map_err(werr)?;
            if ty == "stream" {
                let meta = rec.stream_meta.clone().unwrap_or_default();
                if stream_tail(out, &k, &meta, level, had_entries).map_err(werr)? {
                    om.add(&k, OmitReason::StreamMetaDropped);
                }
            }
        }
        _ => return Ok(()),
    }
    if !field_ttls.is_empty() {
        if level_has_field_ttls(level) {
            for (t, fields) in &field_ttls {
                let t = t.to_string();
                for part in fields.chunks(RESP_BATCH) {
                    let n = part.len().to_string();
                    let mut args: Vec<&[u8]> = vec![b"HPEXPIREAT", &k, t.as_bytes(), b"FIELDS", n.as_bytes()];
                    args.extend(part.iter().map(Vec::as_slice));
                    resp(out, &args).map_err(werr)?;
                }
            }
        } else {
            om.add(&k, OmitReason::FieldTtlsDropped);
        }
    }
    if let Some(x) = e.expiry_ms {
        let x = x.to_string();
        resp(out, &[b"PEXPIREAT", &k, x.as_bytes()]).map_err(werr)?;
    }
    Ok(())
}

// ------------------------------------------------------------------ NDJSON

fn json_bytes(out: &mut impl Write, b: &[u8]) -> io::Result<()> {
    match std::str::from_utf8(b) {
        Ok(s) => serde_json::to_writer(&mut *out, s).map_err(io::Error::other),
        Err(_) => write!(
            out,
            "{{\"$b64\":\"{}\"}}",
            base64::engine::general_purpose::STANDARD.encode(b)
        ),
    }
}

fn json_value(b: &[u8]) -> serde_json::Value {
    match std::str::from_utf8(b) {
        Ok(s) => serde_json::Value::String(s.into()),
        Err(_) => serde_json::json!({ "$b64": base64::engine::general_purpose::STANDARD.encode(b) }),
    }
}

fn export_ndjson(src: &Path, out: &mut impl Write, ctx: &Ctx) -> EngineResult<(u64, Omissions)> {
    let mut r = open(src)?;
    let header = r.header().map_err(format_error)?;
    let summary = r.summary().map_err(format_error)?;
    let idx = r.index().map_err(format_error)?;
    let mut out = Hashed {
        w: out,
        h: Sha256::new(),
        n: 0,
    };
    let head = serde_json::json!({
        "format": "keyharbor.snapshot.ndjson",
        "version": 1,
        "snapshot_id": header.snapshot_id,
        "name": header.name,
        "note": header.note,
        "created_ms": header.created_ms,
        "writer": header.writer,
        "kind": header.kind,
        "operation": header.operation,
        "source": header.source,
        "db": header.db,
        "scope": {
            "kind": header.scope_kind,
            "pattern": header.scope_pattern.as_deref().map(json_value),
            "key": header.scope_key.as_deref().map(json_value),
            "type_filter": header.type_filter,
        },
        "clock_basis": header.clock_basis,
        "completeness": summary.completeness,
        "warnings": summary.warnings,
    });
    serde_json::to_writer(&mut out, &head).map_err(|e| werr(io::Error::other(e)))?;
    out.write_all(b"\n").map_err(werr)?;
    let mut keys = 0u64;
    for (n, e) in idx.iter().enumerate() {
        if ctx.token.is_cancelled() {
            return Err(cancelled());
        }
        ctx.progress
            .set(JobPhase::Exporting, n as u64, idx.len() as u64, out.n, 0);
        let rec = r.key_at(e.offset).map_err(format_error)?;
        ndjson_key(&mut r, &mut out, e, &rec)?;
        keys += 1;
    }
    let skipped = r.trailer.skipped_count;
    let sha = hex::encode(out.h.clone().finalize());
    let trailer = serde_json::json!({ "trailer": { "keys": keys, "skipped": skipped, "sha256": sha } });
    serde_json::to_writer(&mut out.w, &trailer).map_err(|e| werr(io::Error::other(e)))?;
    out.w.write_all(b"\n").map_err(werr)?;
    Ok((keys, Omissions::default()))
}

fn ndjson_key(r: &mut Reader, out: &mut impl Write, e: &IndexEntry, rec: &KeyRecord) -> EngineResult<()> {
    let w = |out: &mut dyn Write, s: &str| out.write_all(s.as_bytes()).map_err(werr);
    w(out, "{\"key\":")?;
    json_bytes(out, &e.key).map_err(werr)?;
    w(out, ",\"type\":")?;
    serde_json::to_writer(&mut *out, &e.key_type).map_err(|x| werr(io::Error::other(x)))?;
    let record = serde_json::to_string(&e.record).unwrap_or_default();
    w(out, &format!(",\"record\":{record}"))?;
    let expiry = e.expiry_ms.map_or("null".to_string(), |x| x.to_string());
    w(out, &format!(",\"expiry_ms\":{expiry},\"ttl_ms\":{}", e.pttl_ms))?;
    match (e.record, e.key_type.as_str()) {
        (RecordKind::TtlOnly | RecordKind::Absent, _) => {}
        (RecordKind::Dump, _) | (_, "string") => {
            let mut b = vec![];
            for_each_element(r, rec, |x| {
                if let Element::Bytes(p) = x {
                    b.extend_from_slice(&p);
                }
                Ok(())
            })?;
            w(out, ",\"value\":")?;
            if e.record == RecordKind::Dump {
                write!(
                    out,
                    "{{\"$b64\":\"{}\"}}",
                    base64::engine::general_purpose::STANDARD.encode(&b)
                )
                .map_err(werr)?;
                let meta = serde_json::json!({
                    "module": rec.head.module,
                    "module_version": rec.head.module_version,
                    "source_version": rec.head.source_version,
                });
                for (k, v) in meta.as_object().unwrap() {
                    write!(out, ",\"{k}\":{v}").map_err(werr)?;
                }
            } else {
                json_bytes(out, &b).map_err(werr)?;
            }
        }
        (_, ty) => {
            w(
                out,
                if ty == "stream" {
                    ",\"value\":{\"entries\":["
                } else {
                    ",\"value\":["
                },
            )?;
            let mut first = true;
            let mut fx: Vec<(Vec<u8>, i64)> = vec![];
            for_each_element(r, rec, |x| {
                if !first {
                    out.write_all(b",")?;
                }
                first = false;
                match x {
                    Element::Hash {
                        field,
                        value,
                        expiry_ms,
                    } => {
                        if let Some(t) = expiry_ms {
                            fx.push((field.clone(), t));
                        }
                        out.write_all(b"[")?;
                        json_bytes(out, &field)?;
                        out.write_all(b",")?;
                        json_bytes(out, &value)?;
                        out.write_all(b"]")
                    }
                    Element::List(v) | Element::Set(v) => json_bytes(out, &v),
                    Element::Zset { member, score } => {
                        out.write_all(b"[")?;
                        json_bytes(out, &member)?;
                        write!(out, ",\"{}\"]", score_text(score))
                    }
                    Element::Stream { id, fields } => {
                        write!(out, "[\"{id}\",[")?;
                        for (i, (f, v)) in fields.iter().enumerate() {
                            if i > 0 {
                                out.write_all(b",")?;
                            }
                            out.write_all(b"[")?;
                            json_bytes(out, f)?;
                            out.write_all(b",")?;
                            json_bytes(out, v)?;
                            out.write_all(b"]")?;
                        }
                        out.write_all(b"]]")
                    }
                    Element::Bytes(_) => Ok(()),
                }
            })?;
            w(out, "]")?;
            if ty == "stream" {
                let m = rec.stream_meta.clone().unwrap_or_default();
                let groups: Vec<serde_json::Value> = m
                    .groups
                    .iter()
                    .map(|g| {
                        serde_json::json!({
                            "name": json_value(&g.name),
                            "last_delivered": g.last_delivered.to_string(),
                            "entries_read": g.entries_read,
                            "pending": g.pending,
                            "consumers": g.consumers,
                        })
                    })
                    .collect();
                let tail = serde_json::json!({
                    "last_id": m.last_id.to_string(),
                    "max_deleted_id": m.max_deleted_id.map(|x| x.to_string()),
                    "entries_added": m.entries_added,
                    "groups": groups,
                });
                for (k, v) in tail.as_object().unwrap() {
                    write!(out, ",\"{k}\":{v}").map_err(werr)?;
                }
                w(out, "}")?;
            }
            if !fx.is_empty() {
                w(out, ",\"field_expiry_ms\":[")?;
                for (i, (f, t)) in fx.iter().enumerate() {
                    if i > 0 {
                        w(out, ",")?;
                    }
                    w(out, "[")?;
                    json_bytes(out, f).map_err(werr)?;
                    w(out, &format!(",{t}]"))?;
                }
                w(out, "]")?;
            }
        }
    }
    w(out, "}\n")
}

// ------------------------------------------------------------------ jobs

fn part_path(out: &Path) -> PathBuf {
    let mut s = out.as_os_str().to_owned();
    s.push(".khpart");
    PathBuf::from(s)
}

fn copy_with_hash(src: &Path, out: &mut impl Write, ctx: &Ctx) -> EngineResult<String> {
    use std::io::Read;
    let mut f = std::fs::File::open(src).map_err(|e| io_error("cannot open", src, e))?;
    let total = f.metadata().map(|m| m.len()).unwrap_or(0);
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut done = 0u64;
    loop {
        if ctx.token.is_cancelled() {
            return Err(cancelled());
        }
        let n = f.read(&mut buf).map_err(|e| io_error("cannot read", src, e))?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
        out.write_all(&buf[..n]).map_err(werr)?;
        done += n as u64;
        ctx.progress.set(JobPhase::Exporting, 0, 0, done, total);
    }
    Ok(hex::encode(h.finalize()))
}

impl SnapshotLibrary {
    /// Exports a library file to `out` (a path the user picked in a native
    /// dialog). `expected_hash` is the library file's SHA-256 (khsnap check).
    pub async fn snapshot_export(
        &self,
        request_id: &str,
        src: PathBuf,
        out: PathBuf,
        kind: ExportFormat,
        level: Option<RespLevel>,
        expected_hash: Option<String>,
    ) -> EngineResult<ExportReport> {
        let started = Instant::now();
        let token = CancellationToken::new();
        let _op = self.register_op(request_id, "", token.clone())?;
        let progress = self.progress_handle(request_id);
        let shared = progress.shared();
        let t = token.clone();
        let res = tokio::task::spawn_blocking(move || -> EngineResult<ExportReport> {
            let ctx = Ctx {
                token: &t,
                progress: &shared,
            };
            let part = part_path(&out);
            let run = || -> EngineResult<(u64, Omissions, Option<bool>)> {
                let file = super::create_private_file(&part)?;
                let mut w = BufWriter::with_capacity(1 << 20, file);
                let r = match kind {
                    ExportFormat::Khsnap => {
                        let h = copy_with_hash(&src, &mut w, &ctx)?;
                        let keys = super::read_file_info(&src).map(|i| i.key_count).unwrap_or(0);
                        (
                            keys,
                            Omissions::default(),
                            Some(expected_hash.as_deref() == Some(h.as_str())),
                        )
                    }
                    ExportFormat::Resp => {
                        let (k, o) = export_resp(&src, &mut w, level.unwrap_or(RespLevel::R74), &ctx)?;
                        (k, o, None)
                    }
                    ExportFormat::Ndjson => {
                        let (k, o) = export_ndjson(&src, &mut w, &ctx)?;
                        (k, o, None)
                    }
                };
                let file = w.into_inner().map_err(|e| werr(e.into_error()))?;
                file.sync_all().map_err(werr)?;
                Ok(r)
            };
            let (keys, om, sha) = match run() {
                Ok(x) => x,
                Err(e) => {
                    let _ = std::fs::remove_file(&part);
                    return Err(e);
                }
            };
            if let Err(e) = std::fs::rename(&part, &out) {
                let _ = std::fs::remove_file(&part);
                return Err(io_error("cannot save", &out, e));
            }
            let size = std::fs::metadata(&out).map(|m| m.len()).unwrap_or(0);
            Ok(ExportReport {
                file_name: out
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                size_bytes: size as f64,
                keys: keys as f64,
                sha256_matches: sha,
                omitted: om.list,
                counts_by_reason: om.counts.into_values().collect(),
                duration_ms: started.elapsed().as_secs_f64() * 1000.0,
            })
        })
        .await
        .map_err(|e| EngineError::new(ErrorKind::Internal, e.to_string()))?;
        drop(progress);
        res
    }

    /// Full check of a file before it is added to the library.
    /// Errors carry the codes `SNAP_INTEGRITY`, `SNAP_INCOMPLETE`,
    /// `SNAP_NEWER_MAJOR`, `SNAP_NOT_SNAPSHOT`, `SNAP_DAMAGED`.
    pub async fn snapshot_validate(&self, request_id: &str, path: PathBuf) -> EngineResult<Validated> {
        let token = CancellationToken::new();
        let _op = self.register_op(request_id, "", token.clone())?;
        let progress = self.progress_handle(request_id);
        let shared = progress.shared();
        let t = token.clone();
        tokio::task::spawn_blocking(move || {
            let f = std::fs::File::open(&path).map_err(|e| io_error("cannot open", &path, e))?;
            let total = f.metadata().map(|m| m.len()).unwrap_or(0);
            format::validate(f, |done| {
                shared.set(JobPhase::Validating, 0, 0, done, total);
                !t.is_cancelled()
            })
            .map_err(|e| match e {
                format::FormatError::Cancelled => {
                    EngineError::new(ErrorKind::Cancelled, "Import stopped. Nothing was added.")
                }
                e => format_error(e),
            })
        })
        .await
        .map_err(|e| EngineError::new(ErrorKind::Internal, e.to_string()))?
    }
}

/// A picked file copied into the library folder and checked there. The copy
/// is removed when this is dropped, unless `commit` made it a library file.
#[derive(Debug)]
pub struct ImportCopy {
    pub validated: Validated,
    part: PartFile,
}

#[derive(Debug)]
struct PartFile(PathBuf);

impl Drop for PartFile {
    fn drop(&mut self) {
        // Renamed by `commit`, or left over by a refusal / error / stop.
        let _ = std::fs::remove_file(&self.0);
    }
}

impl ImportCopy {
    /// Renames the checked copy to `dest` (same folder).
    pub fn commit(&self, dest: &Path) -> EngineResult<()> {
        std::fs::rename(&self.part.0, dest).map_err(|e| io_error("cannot write", dest, e))
    }
}

const IMPORT_PART_PREFIX: &str = ".import-";
const IMPORT_PART_SUFFIX: &str = ".khsnap.part";

impl SnapshotLibrary {
    /// Import: a file that doesn't start like a snapshot is refused
    /// before anything is copied; otherwise it is copied into `dir` and the
    /// **copy** is validated, so what is checked is what is stored.
    pub async fn snapshot_import_copy(&self, request_id: &str, src: PathBuf, dir: &Path) -> EngineResult<ImportCopy> {
        let token = CancellationToken::new();
        let _op = self.register_op(request_id, "", token.clone())?;
        let progress = self.progress_handle(request_id);
        let shared = progress.shared();
        let dir = dir.to_path_buf();
        tokio::task::spawn_blocking(move || {
            let stopped = || EngineError::new(ErrorKind::Cancelled, "Import stopped. Nothing was added.");
            let mut f = std::fs::File::open(&src).map_err(|e| io_error("cannot open", &src, e))?;
            let total = f.metadata().map(|m| m.len()).unwrap_or(0);
            let mut head = vec![];
            io::Read::take(&mut f, format::PREAMBLE_LEN)
                .read_to_end(&mut head)
                .map_err(|e| io_error("cannot read", &src, e))?;
            format::check_preamble(&head).map_err(format_error)?;
            super::ensure_private_dir(&dir)?;
            let part = PartFile(dir.join(format!(
                "{IMPORT_PART_PREFIX}{}{IMPORT_PART_SUFFIX}",
                uuid::Uuid::new_v4()
            )));
            let mut out = super::create_private_file(&part.0)?;
            out.write_all(&head).map_err(|e| io_error("cannot write", &part.0, e))?;
            let mut buf = vec![0u8; 1 << 20];
            loop {
                if token.is_cancelled() {
                    return Err(stopped());
                }
                let n = f.read(&mut buf).map_err(|e| io_error("cannot read", &src, e))?;
                if n == 0 {
                    break;
                }
                out.write_all(&buf[..n])
                    .map_err(|e| io_error("cannot write", &part.0, e))?;
            }
            out.sync_all().map_err(|e| io_error("cannot write", &part.0, e))?;
            drop(out);
            let copy = std::fs::File::open(&part.0).map_err(|e| io_error("cannot open", &part.0, e))?;
            let validated = format::validate(copy, |done| {
                shared.set(JobPhase::Validating, 0, 0, done, total);
                !token.is_cancelled()
            })
            .map_err(|e| match e {
                format::FormatError::Cancelled => stopped(),
                e => format_error(e),
            })?;
            Ok(ImportCopy { validated, part })
        })
        .await
        .map_err(|e| EngineError::new(ErrorKind::Internal, e.to_string()))?
    }
}

/// Removes import copies a crash left behind (older than `age`, so a running
/// import of another window is never touched). Returns how many.
pub fn remove_stale_import_parts(dir: &Path, age: std::time::Duration) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .filter(|e| {
            let name = e.file_name();
            let name = name.to_string_lossy();
            let id = name
                .strip_prefix(IMPORT_PART_PREFIX)
                .and_then(|n| n.strip_suffix(IMPORT_PART_SUFFIX));
            id.is_some_and(|id| uuid::Uuid::parse_str(id).is_ok())
                && e.file_type().is_ok_and(|t| t.is_file())
                && e.metadata()
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|m| m.elapsed().ok())
                    .is_some_and(|x| x >= age)
                && std::fs::remove_file(e.path()).is_ok()
        })
        .count()
}

/// Import refusal for a validation error (`None`: not a refusal, e.g. cancelled or I/O).
pub fn refusal_of(e: &EngineError) -> Option<ImportRefusal> {
    let code = match e.code.as_deref()? {
        "SNAP_INTEGRITY" => ImportRefusalCode::Integrity,
        "SNAP_INCOMPLETE" => ImportRefusalCode::Incomplete,
        "SNAP_NEWER_MAJOR" => ImportRefusalCode::NewerMajor,
        "SNAP_NOT_SNAPSHOT" => ImportRefusalCode::NotSnapshot,
        "SNAP_DAMAGED" => ImportRefusalCode::Damaged,
        _ => return None,
    };
    Some(ImportRefusal {
        code,
        message: e.message.clone(),
    })
}

/// Counts per key type of a file (for tests and reports).
pub fn type_counts(path: &Path) -> EngineResult<HashMap<String, u64>> {
    let mut r = open(path)?;
    let mut out = HashMap::new();
    for e in r.index().map_err(format_error)? {
        *out.entry(e.key_type).or_default() += 1;
    }
    Ok(out)
}
