//! Snapshot viewer: the key list comes from the file's index (no
//! values are loaded); a key's value is read page by page from its chunks.

use std::path::Path;
use std::sync::Arc;

use super::SnapshotLibrary;
use super::{format_error, io_error};
use kh_domain::error::{EngineError, EngineResult, ErrorKind};
use kh_domain::keyspace::{KeyDetails, KeyValue, StreamEntry};
use kh_domain::snapshot::format::{
    chunk_header, elem, ElementRef, IndexEntry, SkippedEntry, SnapReader, FLAG_CHANGED_WHILE_READING, FLAG_FIELD_TTLS,
    FLAG_READ_IN_PAGES,
};
use kh_domain::snapshot::types::*;
use kh_domain::value::Blob;

const MAX_ROWS: u32 = 5000;
const MAX_KEY_BYTES: usize = 1 << 20;
/// Bytes shown of one value or element (more is marked truncated).
const MAX_SHOWN_BYTES: u32 = 16 << 20;
/// Bytes shown per page of a value; the page ends early (with a cursor) past it.
const PAGE_BYTES: usize = 32 << 20;
const CACHED_INDEXES: usize = 3;

/// A file's index in memory (sorted by key bytes).
pub struct LoadedIndex {
    pub entries: Vec<IndexEntry>,
    pub skipped: Vec<SkippedEntry>,
    pub approximate: bool,
}

/// Redis glob (`*`, `?`, `[...]` with `^` and ranges, `\` escapes), on bytes,
/// as `stringmatchlen` in Redis.
pub fn glob_match(pattern: &[u8], s: &[u8]) -> bool {
    fn m(p: &[u8], s: &[u8], depth: u32) -> bool {
        if depth > 64 {
            return false; // pathological pattern
        }
        let (mut pi, mut si) = (0, 0);
        while pi < p.len() {
            match p[pi] {
                b'*' => {
                    while pi + 1 < p.len() && p[pi + 1] == b'*' {
                        pi += 1;
                    }
                    if pi + 1 == p.len() {
                        return true;
                    }
                    for start in si..=s.len() {
                        if m(&p[pi + 1..], &s[start..], depth + 1) {
                            return true;
                        }
                    }
                    return false;
                }
                b'?' => {
                    if si >= s.len() {
                        return false;
                    }
                    si += 1;
                    pi += 1;
                }
                b'[' => {
                    if si >= s.len() {
                        return false;
                    }
                    pi += 1;
                    let not = p.get(pi) == Some(&b'^');
                    if not {
                        pi += 1;
                    }
                    let mut hit = false;
                    loop {
                        if pi >= p.len() {
                            pi -= 1; // unterminated: treat like Redis (end of pattern)
                            break;
                        }
                        if p[pi] == b'\\' && pi + 1 < p.len() {
                            pi += 1;
                            hit |= p[pi] == s[si];
                        } else if p[pi] == b']' {
                            break;
                        } else if pi + 2 < p.len() && p[pi + 1] == b'-' {
                            let (mut a, mut b) = (p[pi], p[pi + 2]);
                            if a > b {
                                std::mem::swap(&mut a, &mut b);
                            }
                            hit |= (a..=b).contains(&s[si]);
                            pi += 2;
                        } else {
                            hit |= p[pi] == s[si];
                        }
                        pi += 1;
                    }
                    if hit == not {
                        return false;
                    }
                    pi += 1;
                    si += 1;
                }
                b'\\' if pi + 1 < p.len() => {
                    if si >= s.len() || p[pi + 1] != s[si] {
                        return false;
                    }
                    pi += 2;
                    si += 1;
                }
                c => {
                    if si >= s.len() || c != s[si] {
                        return false;
                    }
                    pi += 1;
                    si += 1;
                }
            }
        }
        si == s.len()
    }
    m(pattern, s, 0)
}

/// The key browser's search rule: glob characters → glob, else "contains".
pub fn matcher(search: Option<&str>) -> impl Fn(&[u8]) -> bool + '_ {
    let s = search.map(str::trim).filter(|s| !s.is_empty());
    let glob = s.is_some_and(|s| s.bytes().any(|c| matches!(c, b'*' | b'?' | b'[' | b']')));
    move |key: &[u8]| match s {
        None => true,
        Some(p) if glob => glob_match(p.as_bytes(), key),
        Some(p) => key.windows(p.len()).any(|w| w == p.as_bytes()),
    }
}

fn row(e: &IndexEntry, approximate: bool) -> SnapshotKeyRow {
    SnapshotKeyRow {
        key: Blob::from_bytes(&e.key, MAX_KEY_BYTES),
        key_type: e.key_type.clone(),
        module: e.module.clone(),
        record: e.record,
        expiry_ms: e.expiry_ms.map(|x| x as f64),
        ttl_ms_at_read: e.pttl_ms as f64,
        ttl_approximate: approximate && e.expiry_ms.is_some(),
        size_bytes: e.value_bytes as f64,
        len: (e.record == RecordKind::Value).then_some(e.elements as f64),
        flags: flags_of(e.flags),
        skipped_reason: None,
        skipped_detail: None,
    }
}

pub fn flags_of(f: u64) -> KeyFlags {
    KeyFlags {
        read_in_pages: f & FLAG_READ_IN_PAGES != 0,
        changed_while_reading: f & FLAG_CHANGED_WHILE_READING != 0,
        field_ttls: f & FLAG_FIELD_TTLS != 0,
    }
}

pub fn open_reader(path: &Path) -> EngineResult<SnapReader<std::io::BufReader<std::fs::File>>> {
    let f = std::fs::File::open(path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            EngineError {
                kind: ErrorKind::InvalidInput,
                code: Some("SNAP_FILE_MISSING".into()),
                message: format!("The snapshot file is missing: {}", path.display()),
            }
        } else {
            io_error("cannot open", path, e)
        }
    })?;
    SnapReader::open(std::io::BufReader::with_capacity(1 << 16, f)).map_err(format_error)
}

/// Redis-style score text: integers without a fraction, otherwise the
/// shortest form that reads back to the same double.
pub fn score_text(s: f64) -> String {
    if s.is_infinite() {
        return if s > 0.0 { "inf".into() } else { "-inf".into() };
    }
    if s.is_nan() {
        return "nan".into();
    }
    if s == 0.0 {
        return if s.is_sign_negative() { "-0".into() } else { "0".into() };
    }
    if s.fract() == 0.0 && s.abs() < 1e17 {
        return format!("{}", s as i64);
    }
    // Shortest round-trip form (1e-300, 1.5e20, 0.1); Redis parses all of them.
    format!("{s:?}")
}

impl SnapshotLibrary {
    /// Index of a library file (cached for the last few files opened).
    pub fn snapshot_index(&self, path: &Path) -> EngineResult<Arc<LoadedIndex>> {
        {
            let mut cache = self.indexes.lock().unwrap();
            if let Some(i) = cache.iter().position(|(p, _)| p == path) {
                let hit = cache.remove(i);
                let idx = hit.1.clone();
                cache.push(hit);
                return Ok(idx);
            }
        }
        let mut r = open_reader(path)?;
        let header = r.header().map_err(format_error)?;
        let entries = r.index().map_err(format_error)?;
        // Lookups binary-search the index; a file whose index is not strictly
        // sorted (import validates this; a file changed on disk may not be)
        // would make a mirror restore delete keys the snapshot holds.
        if entries.windows(2).any(|w| w[0].key >= w[1].key) {
            return Err(format_error(super::format::FormatError::Damaged(
                "the index is not sorted or names a key twice".into(),
            )));
        }
        let loaded = Arc::new(LoadedIndex {
            entries,
            skipped: r.skipped().map_err(format_error)?,
            approximate: header.clock_basis == ClockBasis::Approximate,
        });
        let mut cache = self.indexes.lock().unwrap();
        cache.retain(|(p, _)| p != path);
        cache.push((path.to_path_buf(), loaded.clone()));
        let excess = cache.len().saturating_sub(CACHED_INDEXES);
        cache.drain(..excess);
        Ok(loaded)
    }

    /// One page of the snapshot's key list (or of its skipped keys).
    pub fn snapshot_keys(&self, path: &Path, req: &SnapshotKeysRequest) -> EngineResult<SnapshotKeysPage> {
        let idx = self.snapshot_index(path)?;
        let limit = req.limit.clamp(1, MAX_ROWS) as usize;
        let offset = req.offset as usize;
        let ok = matcher(req.search.as_deref());
        let tf = req.type_filter.as_deref().filter(|t| !t.is_empty());
        if req.skipped {
            let mut matching = 0usize;
            let mut rows = vec![];
            for s in idx.skipped.iter().filter(|s| ok(&s.key)) {
                if matching >= offset && rows.len() < limit {
                    rows.push(SnapshotKeyRow {
                        key: Blob::from_bytes(&s.key, MAX_KEY_BYTES),
                        key_type: String::new(),
                        module: None,
                        record: RecordKind::Value,
                        expiry_ms: None,
                        ttl_ms_at_read: -1.0,
                        ttl_approximate: false,
                        size_bytes: s.size.unwrap_or(0) as f64,
                        len: None,
                        flags: KeyFlags::default(),
                        skipped_reason: Some(s.reason),
                        skipped_detail: Some(match (s.reason, s.size) {
                            (SkipReason::TooLarge, Some(n)) => super::fmt_mib(n),
                            _ => s.detail.clone(),
                        }),
                    });
                }
                matching += 1;
            }
            return Ok(SnapshotKeysPage {
                total: idx.skipped.len() as f64,
                matching: matching as f64,
                rows,
            });
        }
        let type_ok = |e: &IndexEntry| match tf {
            None => true,
            Some("module") => e.record == RecordKind::Dump,
            Some(t) => e.key_type == t && e.record != RecordKind::Dump,
        };
        let mut matching = 0usize;
        let mut rows = vec![];
        for e in idx.entries.iter().filter(|e| type_ok(e) && ok(&e.key)) {
            if matching >= offset && rows.len() < limit {
                rows.push(row(e, idx.approximate));
            }
            matching += 1;
        }
        Ok(SnapshotKeysPage {
            total: idx.entries.len() as f64,
            matching: matching as f64,
            rows,
        })
    }

    /// One page of a key's value, in the key browser's `KeyDetails` shape.
    pub fn snapshot_value(&self, path: &Path, req: &SnapshotValueRequest) -> EngineResult<SnapshotKeyDetails> {
        let started = std::time::Instant::now();
        let key = req
            .key
            .clone()
            .into_bytes()
            .map_err(|e| EngineError::new(ErrorKind::InvalidInput, format!("invalid key: {e}")))?;
        let idx = self.snapshot_index(path)?;
        let e = idx
            .entries
            .binary_search_by(|x| x.key.as_slice().cmp(&key))
            .ok()
            .map(|i| &idx.entries[i])
            .ok_or_else(|| EngineError::new(ErrorKind::InvalidInput, "this key is not in the snapshot"))?;
        let limit = req.limit.clamp(1, MAX_ROWS) as u64;
        let max = req.max_bytes.clamp(16, MAX_SHOWN_BYTES) as usize;
        let start: u64 = req.cursor.as_deref().and_then(|c| c.parse().ok()).unwrap_or(0);
        let mut r = open_reader(path)?;
        let rec = r.key_at(e.offset).map_err(format_error)?;
        let blob = |b: &[u8]| Blob::from_bytes(b, max);

        // Collect elements [start, start + limit) (string: the first `max` bytes).
        // Elements are borrowed from one chunk at a time and only the shown
        // prefix of each is kept; a page also stops at PAGE_BYTES shown.
        let string_like = matches!(e.record, RecordKind::Value | RecordKind::Dump)
            && (e.key_type == "string" || e.record == RecordKind::Dump);
        let mut prefix: Vec<u8> = vec![];
        let mut seen = 0u64;
        let mut got = 0u64;
        let mut shown = 0usize;
        let mut hash: Vec<(Blob, Blob)> = vec![];
        let mut fx: Vec<(Blob, f64)> = vec![];
        let mut items: Vec<Blob> = vec![];
        let mut zs: Vec<(Blob, String)> = vec![];
        let mut st: Vec<StreamEntry> = vec![];
        for &c in &rec.chunks {
            let (k, count) = r.chunk_count(c).map_err(format_error)?;
            if string_like {
                if prefix.len() >= max || k == elem::DUMP {
                    break;
                }
                let p = r.chunk_payload(c).map_err(format_error)?;
                let b = chunk_header(&p).map_err(format_error)?.bytes().map_err(format_error)?;
                prefix.extend_from_slice(&b[..b.len().min(max - prefix.len())]);
                continue;
            }
            if seen + count <= start {
                seen += count;
                continue;
            }
            if got >= limit || shown >= PAGE_BYTES {
                break;
            }
            let p = r.chunk_payload(c).map_err(format_error)?;
            let skip = start.saturating_sub(seen);
            let take = limit - got;
            chunk_header(&p)
                .map_err(format_error)?
                .visit(skip, take, |x| {
                    if shown >= PAGE_BYTES {
                        return;
                    }
                    got += 1;
                    let mut b = |v: &[u8]| {
                        shown += v.len().min(max);
                        blob(v)
                    };
                    match x {
                        ElementRef::Hash {
                            field,
                            value,
                            expiry_ms,
                        } => {
                            if let Some(t) = expiry_ms {
                                fx.push((Blob::from_bytes(field, max), t as f64));
                            }
                            hash.push((b(field), b(value)));
                        }
                        ElementRef::List(v) | ElementRef::Set(v) => items.push(b(v)),
                        ElementRef::Zset { member, score } => zs.push((b(member), score_text(score))),
                        ElementRef::Stream { id, fields } => st.push(StreamEntry {
                            id: id.to_string(),
                            fields: fields.into_iter().map(|(f, v)| (b(f), b(v))).collect(),
                        }),
                    }
                })
                .map_err(format_error)?;
            seen += count;
        }
        let total = rec.end.elements;
        let end = start + got;
        let next = (end < total && !string_like).then(|| end.to_string());
        let mut field_expiries = None;
        let value = match (e.record, e.key_type.as_str()) {
            (RecordKind::Absent, _) => KeyValue::Missing,
            (RecordKind::TtlOnly, t) | (RecordKind::Dump, t) => KeyValue::Other { type_name: t.into() },
            (_, "string") => KeyValue::String {
                value: Blob {
                    truncated: (prefix.len() as u64) < total,
                    len: total as usize,
                    ..blob(&prefix)
                },
            },
            (_, "hash") => {
                field_expiries = Some(fx);
                KeyValue::Hash { entries: hash, next }
            }
            (_, "list") => KeyValue::List {
                items,
                offset: start as f64,
                next,
            },
            (_, "set") => KeyValue::Set { members: items, next },
            (_, "zset") => KeyValue::Zset {
                members: zs,
                offset: start as f64,
                next,
            },
            (_, "stream") => KeyValue::Stream { entries: st, next },
            (_, t) => KeyValue::Other { type_name: t.into() },
        };
        let stream_meta = rec.stream_meta.as_ref().map(|m| StreamMetaInfo {
            last_id: m.last_id.to_string(),
            max_deleted_id: m.max_deleted_id.map(|x| x.to_string()),
            entries_added: m.entries_added.map(|n| n as f64),
            groups: m
                .groups
                .iter()
                .map(|g| StreamGroupInfo {
                    name: Blob::from_bytes(&g.name, MAX_KEY_BYTES),
                    last_delivered: g.last_delivered.to_string(),
                    entries_read: g.entries_read.map(|n| n as f64),
                    pending: g.pending as f64,
                    consumers: g.consumers as f64,
                })
                .collect(),
        });
        let dump = (e.record == RecordKind::Dump).then(|| DumpInfo {
            type_name: e.key_type.clone(),
            module: rec.head.module.clone(),
            module_version: rec.head.module_version.clone(),
            source_version: rec.head.source_version.clone(),
            len: total as f64,
        });
        Ok(SnapshotKeyDetails {
            details: KeyDetails {
                key: Blob::from_bytes(&e.key, MAX_KEY_BYTES),
                key_type: e.key_type.clone(),
                ttl_ms: e.pttl_ms as f64,
                len: (e.record == RecordKind::Value).then_some(total as f64),
                encoding: None,
                memory_bytes: None,
                value,
                duration_ms: started.elapsed().as_secs_f64() * 1000.0,
            },
            record: e.record,
            expiry_ms: e.expiry_ms.map(|x| x as f64),
            field_expiries,
            stream_meta,
            dump,
            flags: flags_of(e.flags),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glob_matches_like_redis() {
        let g = |p: &str, s: &str| glob_match(p.as_bytes(), s.as_bytes());
        assert!(g("user:*", "user:1"));
        assert!(!g("user:*", "cart:1"));
        assert!(g("user:\\[x\\]", "user:[x]"));
        assert!(!g("user:\\[x\\]", "user:x"));
        assert!(g("user:a\\*b", "user:a*b"));
        assert!(!g("user:a\\*b", "user:aXb"));
        assert!(g("h?llo", "hello") && !g("h?llo", "hllo"));
        assert!(g("h[ae]llo", "hallo") && !g("h[ae]llo", "hillo"));
        assert!(g("h[^e]llo", "hallo") && !g("h[^e]llo", "hello"));
        assert!(g("h[a-b]llo", "hbllo") && !g("h[a-b]llo", "hcllo"));
        assert!(g("*", "") && g("**", "x"));
        assert!(glob_match(b"\x00*", b"\x00\xff\r\n"));
    }

    #[test]
    fn search_is_contains_unless_glob() {
        let m = matcher(Some("ser:1"));
        assert!(m(b"user:10"));
        let m = matcher(Some("user:[x]"));
        assert!(!m(b"user:[x]"), "[x] is a glob class: matches user:x");
        assert!(m(b"user:x"));
        let m = matcher(None);
        assert!(m(b"anything"));
    }

    #[test]
    fn scores_render_like_redis() {
        assert_eq!(score_text(f64::INFINITY), "inf");
        assert_eq!(score_text(-0.0), "-0");
        assert_eq!(score_text(100.0), "100");
        assert_eq!(score_text(0.1), "0.1");
        assert_eq!(score_text(9007199254740992.0), "9007199254740992");
        assert_eq!(score_text(1e-300).parse::<f64>().unwrap(), 1e-300);
    }
}
