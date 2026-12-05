//! The `.khsnap` file format, version 1.0.
//!
//! Layout (all integers little-endian):
//! ```text
//! preamble   magic[8] = 89 'K' 'H' 'S' 'N' 'A' 'P' 0A, u16 major, u16 minor, u32 required_features
//! frames     u8 kind, u64 len, payload[len]           (repeated)
//!            HEADER, { KEY, CHUNK*, STREAM_META?, KEY_END }*, SKIPPED*, INDEX*, SUMMARY, TRAILER
//! tail       u64 trailer_offset, "KHSNEND\n"
//! ```
//! The trailer holds a SHA-256 over every byte before the trailer frame.
//!
//! Streaming: the writer never seeks back (except to drop a key it rolled
//! back); values are written in chunks of about 1 MiB as they are read, and
//! the reader decodes one frame at a time. Every length read from a file is
//! checked against the bytes that are left before anything is allocated, so a
//! crafted length (2^62) is refused, not allocated.

use std::collections::HashMap;
use std::io::{self, Read, Seek, SeekFrom, Write};

use sha2::{Digest, Sha256};

use super::types::{FileHeader, FileSummary, RecordKind, SkipReason};

pub const MAGIC: [u8; 8] = [0x89, b'K', b'H', b'S', b'N', b'A', b'P', b'\n'];
pub const END_MAGIC: [u8; 8] = *b"KHSNEND\n";
pub const FORMAT_MAJOR: u16 = 1;
pub const FORMAT_MINOR: u16 = 0;
/// Feature bits a reader must understand (none in 1.0; e.g. a future zstd
/// block compression sets one, and older readers refuse the file).
pub const KNOWN_FEATURES: u32 = 0;
pub const PREAMBLE_LEN: u64 = 16;
pub const FRAME_HEADER_LEN: u64 = 9;
pub const TAIL_LEN: u64 = 16;
/// No single frame may be larger than this (a value is split into chunks;
/// only one huge element needs a frame this big).
pub const MAX_FRAME_BYTES: u64 = 768 << 20;
/// Writer: a chunk is flushed once it holds this many bytes.
pub const CHUNK_TARGET_BYTES: usize = 1 << 20;
pub const INDEX_ENTRIES_PER_FRAME: usize = 10_000;

// Decoding caps: a crafted file of tiny items (empty TLVs, empty list
// elements, empty stream groups) must not make a reader allocate many times
// the file size. The writer stays far below each of them.
/// KEY_END and SUMMARY records (a few fields and a small JSON).
pub const MAX_SMALL_FRAME_BYTES: u64 = 1 << 20;
/// TLV fields in one record (1.0 writes at most 8; newer minors may add some).
pub const MAX_RECORD_FIELDS: usize = 256;
/// Consumer groups per stream (capture skips a stream with more and says why).
pub const MAX_STREAM_GROUPS: usize = 1 << 16;
/// Elements in one CHUNK (the writer cuts chunks at ~1 MiB, at most 2^17 elements).
pub const MAX_CHUNK_ELEMENTS: u64 = 1 << 18;
/// Stream field/value pairs in one CHUNK, over all its entries.
pub const MAX_CHUNK_STREAM_FIELDS: u64 = 1 << 22;

/// Why a stream can't be stored (`None` = it can). Capture lists such a key as
/// skipped; nothing is ever cut off to make it fit.
pub fn stream_groups_over_limit(groups: usize) -> Option<String> {
    (groups > MAX_STREAM_GROUPS)
        .then(|| format!("the stream has {groups} consumer groups (a snapshot holds at most {MAX_STREAM_GROUPS})"))
}

/// Same for the field/value pairs of one stream entry.
pub fn stream_entry_over_limit(fields: usize) -> Option<String> {
    (fields as u64 > MAX_CHUNK_STREAM_FIELDS).then(|| {
        format!("a stream entry has {fields} fields (a snapshot holds at most {MAX_CHUNK_STREAM_FIELDS} per entry)")
    })
}

/// Largest payload a frame of `kind` may have.
fn frame_limit(kind: u8) -> u64 {
    match kind {
        kind::KEY_END | kind::SUMMARY => MAX_SMALL_FRAME_BYTES,
        kind::TRAILER => 64 << 10,
        _ => MAX_FRAME_BYTES,
    }
}

pub mod kind {
    pub const HEADER: u8 = 0x01;
    pub const KEY: u8 = 0x10;
    pub const CHUNK: u8 = 0x11;
    pub const KEY_END: u8 = 0x12;
    pub const STREAM_META: u8 = 0x13;
    pub const SKIPPED: u8 = 0x20;
    pub const INDEX: u8 = 0x30;
    pub const SUMMARY: u8 = 0x40;
    pub const TRAILER: u8 = 0x7F;
}

/// Element kinds inside a CHUNK.
pub mod elem {
    /// Raw bytes of a string value (fragment).
    pub const BYTES: u8 = 1;
    pub const HASH: u8 = 2;
    pub const LIST: u8 = 3;
    pub const SET: u8 = 4;
    pub const ZSET: u8 = 5;
    pub const STREAM: u8 = 6;
    /// Raw bytes of a DUMP payload (fragment).
    pub const DUMP: u8 = 7;
}

pub const FLAG_READ_IN_PAGES: u64 = 1;
pub const FLAG_CHANGED_WHILE_READING: u64 = 2;
pub const FLAG_FIELD_TTLS: u64 = 4;

/// "No expiry" in fixed-width integer fields.
pub const NO_EXPIRY: i64 = i64::MIN;

#[derive(Debug, thiserror::Error)]
pub enum FormatError {
    #[error("this is not a KeyHarbor snapshot file")]
    NotSnapshot,
    #[error("made by a newer KeyHarbor (format {major}.{minor}); this version reads format {FORMAT_MAJOR}.x")]
    NewerMajor { major: u16, minor: u16 },
    #[error("the file is incomplete (it ends before its trailer)")]
    Incomplete,
    #[error("integrity check failed: the file was changed or damaged after it was written")]
    Integrity,
    #[error("the file is damaged: {0}")]
    Damaged(String),
    #[error("stopped")]
    Cancelled,
    #[error("file error: {0}")]
    Io(#[from] io::Error),
}

fn damaged(msg: impl Into<String>) -> FormatError {
    FormatError::Damaged(msg.into())
}

pub type FormatResult<T> = Result<T, FormatError>;

// ------------------------------------------------------------------ records

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct StreamId {
    pub ms: u64,
    pub seq: u64,
}

impl StreamId {
    pub fn parse(s: &str) -> Option<StreamId> {
        let (a, b) = s.split_once('-')?;
        Some(StreamId {
            ms: a.parse().ok()?,
            seq: b.parse().ok()?,
        })
    }
}

impl std::fmt::Display for StreamId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}-{}", self.ms, self.seq)
    }
}

/// Start of one key.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct KeyHead {
    pub key: Vec<u8>,
    /// Redis type (`hash`, …, or the module type name); `none` for absent markers.
    pub key_type: String,
    pub record: RecordKind,
    /// Absolute expiry (ms, source clock).
    pub expiry_ms: Option<i64>,
    /// PTTL at read (-1 = no expiry).
    pub pttl_ms: i64,
    pub module: Option<String>,
    pub module_version: Option<String>,
    pub source_version: Option<String>,
}

/// End of one key: what was actually written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct KeyEnd {
    pub elements: u64,
    pub value_bytes: u64,
    pub flags: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Element {
    /// String / DUMP fragment.
    Bytes(Vec<u8>),
    Hash {
        field: Vec<u8>,
        value: Vec<u8>,
        /// Absolute field expiry (ms).
        expiry_ms: Option<i64>,
    },
    List(Vec<u8>),
    Set(Vec<u8>),
    Zset {
        member: Vec<u8>,
        score: f64,
    },
    Stream {
        id: StreamId,
        fields: Vec<(Vec<u8>, Vec<u8>)>,
    },
}

impl Element {
    fn kind(&self) -> u8 {
        match self {
            Element::Bytes(_) => elem::BYTES,
            Element::Hash { .. } => elem::HASH,
            Element::List(_) => elem::LIST,
            Element::Set(_) => elem::SET,
            Element::Zset { .. } => elem::ZSET,
            Element::Stream { .. } => elem::STREAM,
        }
    }

    /// Value bytes this element contributes (for size limits and reports).
    pub fn value_bytes(&self) -> u64 {
        (match self {
            Element::Bytes(b) | Element::List(b) | Element::Set(b) => b.len(),
            Element::Hash { field, value, .. } => field.len() + value.len(),
            Element::Zset { member, .. } => member.len() + 8,
            Element::Stream { fields, .. } => 16 + fields.iter().map(|(f, v)| f.len() + v.len()).sum::<usize>(),
        }) as u64
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct StreamGroup {
    pub name: Vec<u8>,
    pub last_delivered: StreamId,
    pub entries_read: Option<u64>,
    pub pending: u64,
    pub consumers: u64,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct StreamMeta {
    pub length: u64,
    pub last_id: StreamId,
    pub max_deleted_id: Option<StreamId>,
    pub entries_added: Option<u64>,
    pub groups: Vec<StreamGroup>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct IndexEntry {
    pub key: Vec<u8>,
    /// File offset of the KEY frame.
    pub offset: u64,
    pub record: RecordKind,
    pub key_type: String,
    pub expiry_ms: Option<i64>,
    pub pttl_ms: i64,
    pub value_bytes: u64,
    pub elements: u64,
    pub flags: u64,
    pub module: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SkippedEntry {
    pub key: Vec<u8>,
    pub reason: SkipReason,
    pub detail: String,
    /// `too_large`: the size that was over the limit (or read before stopping).
    pub size: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Trailer {
    pub index_offset: u64,
    pub index_frames: u64,
    pub skipped_offset: u64,
    pub key_count: u64,
    pub skipped_count: u64,
    pub summary_offset: u64,
    /// SHA-256 over bytes `[0, trailer frame offset)`.
    pub sha256: [u8; 32],
}

fn record_code(r: RecordKind) -> u8 {
    match r {
        RecordKind::Value => 0,
        RecordKind::Dump => 1,
        RecordKind::TtlOnly => 2,
        RecordKind::Absent => 3,
    }
}

fn record_from(code: u8) -> FormatResult<RecordKind> {
    Ok(match code {
        0 => RecordKind::Value,
        1 => RecordKind::Dump,
        2 => RecordKind::TtlOnly,
        3 => RecordKind::Absent,
        x => return Err(damaged(format!("unknown record kind {x}"))),
    })
}

fn reason_code(r: SkipReason) -> u8 {
    match r {
        SkipReason::TooLarge => 1,
        SkipReason::Forbidden => 2,
        SkipReason::Unsupported => 3,
        SkipReason::Error => 4,
    }
}

fn reason_from(code: u8) -> SkipReason {
    match code {
        1 => SkipReason::TooLarge,
        2 => SkipReason::Forbidden,
        3 => SkipReason::Unsupported,
        // Unknown reasons from a newer writer are still a skipped key.
        _ => SkipReason::Error,
    }
}

// ------------------------------------------------------------------ encoding

/// Little-endian payload builder.
#[derive(Default)]
pub(crate) struct Enc(pub Vec<u8>);

impl Enc {
    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn i64(&mut self, v: i64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn f64(&mut self, v: f64) {
        self.0.extend_from_slice(&v.to_bits().to_le_bytes());
    }
    fn bstr(&mut self, b: &[u8]) {
        self.u64(b.len() as u64);
        self.0.extend_from_slice(b);
    }
    /// TLV field: u16 tag, u64 len, bytes.
    fn field(&mut self, tag: u16, b: &[u8]) {
        self.0.extend_from_slice(&tag.to_le_bytes());
        self.bstr(b);
    }
    fn field_u64(&mut self, tag: u16, v: u64) {
        self.field(tag, &v.to_le_bytes());
    }
    fn field_i64(&mut self, tag: u16, v: i64) {
        self.field(tag, &v.to_le_bytes());
    }
    fn element(&mut self, e: &Element) {
        match e {
            Element::Bytes(b) => self.0.extend_from_slice(b),
            Element::List(b) | Element::Set(b) => self.bstr(b),
            Element::Hash {
                field,
                value,
                expiry_ms,
            } => {
                self.bstr(field);
                self.bstr(value);
                self.i64(expiry_ms.unwrap_or(NO_EXPIRY));
            }
            Element::Zset { member, score } => {
                self.bstr(member);
                self.f64(*score);
            }
            Element::Stream { id, fields } => {
                self.u64(id.ms);
                self.u64(id.seq);
                self.u64(fields.len() as u64);
                for (f, v) in fields {
                    self.bstr(f);
                    self.bstr(v);
                }
            }
        }
    }
}

/// Bounded little-endian payload reader: every read checks what is left.
pub(crate) struct Dec<'a> {
    b: &'a [u8],
    pos: usize,
}

impl<'a> Dec<'a> {
    pub(crate) fn new(b: &'a [u8]) -> Self {
        Dec { b, pos: 0 }
    }
    fn left(&self) -> usize {
        self.b.len() - self.pos
    }
    fn take(&mut self, n: u64) -> FormatResult<&'a [u8]> {
        if n > self.left() as u64 {
            return Err(damaged(format!(
                "a length field ({n}) is larger than the {} bytes left in its record",
                self.left()
            )));
        }
        let s = &self.b[self.pos..self.pos + n as usize];
        self.pos += n as usize;
        Ok(s)
    }
    fn u8(&mut self) -> FormatResult<u8> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> FormatResult<u16> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().unwrap()))
    }
    fn u64(&mut self) -> FormatResult<u64> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
    fn i64(&mut self) -> FormatResult<i64> {
        Ok(i64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
    fn f64(&mut self) -> FormatResult<f64> {
        Ok(f64::from_bits(self.u64()?))
    }
    fn bstr(&mut self) -> FormatResult<&'a [u8]> {
        let n = self.u64()?;
        self.take(n)
    }
    fn done(&self) -> bool {
        self.left() == 0
    }
    /// A count of elements that each need at least `min` bytes must fit in what is left.
    fn count(&mut self, min: u64) -> FormatResult<u64> {
        let n = self.u64()?;
        if min > 0 && n > self.left() as u64 / min {
            return Err(damaged(format!("an element count ({n}) does not fit in its record")));
        }
        Ok(n)
    }
}

/// TLV fields of a record; unknown tags are ignored (newer minor versions).
pub(crate) struct Fields<'a>(Vec<(u16, &'a [u8])>);

impl<'a> Fields<'a> {
    fn parse(payload: &'a [u8]) -> FormatResult<Self> {
        Self::parse_max(payload, MAX_RECORD_FIELDS)
    }
    fn parse_max(payload: &'a [u8], max: usize) -> FormatResult<Self> {
        let mut d = Dec::new(payload);
        let mut out = vec![];
        while !d.done() {
            if out.len() >= max {
                return Err(damaged(format!("a record has more than {max} fields")));
            }
            let tag = d.u16()?;
            let v = d.bstr()?;
            out.push((tag, v));
        }
        Ok(Fields(out))
    }
    fn get(&self, tag: u16) -> Option<&'a [u8]> {
        self.0.iter().find(|(t, _)| *t == tag).map(|(_, v)| *v)
    }
    fn all(&self, tag: u16) -> impl Iterator<Item = &'a [u8]> + '_ {
        self.0.iter().filter(move |(t, _)| *t == tag).map(|(_, v)| *v)
    }
    fn str(&self, tag: u16) -> FormatResult<Option<String>> {
        self.get(tag)
            .map(|v| String::from_utf8(v.to_vec()).map_err(|_| damaged(format!("field {tag} is not UTF-8"))))
            .transpose()
    }
    fn u64(&self, tag: u16) -> FormatResult<Option<u64>> {
        self.get(tag)
            .map(|v| {
                v.try_into()
                    .map(u64::from_le_bytes)
                    .map_err(|_| damaged(format!("field {tag} is not 8 bytes")))
            })
            .transpose()
    }
    fn i64(&self, tag: u16) -> FormatResult<Option<i64>> {
        Ok(self.u64(tag)?.map(|v| v as i64))
    }
}

mod tag {
    // HEADER
    pub const H_ID: u16 = 1;
    pub const H_JSON: u16 = 2;
    pub const H_PATTERN: u16 = 3;
    pub const H_KEY: u16 = 4;
    // SUMMARY
    pub const S_JSON: u16 = 1;
    // KEY
    pub const K_KEY: u16 = 1;
    pub const K_TYPE: u16 = 2;
    pub const K_RECORD: u16 = 3;
    pub const K_EXPIRY: u16 = 4;
    pub const K_PTTL: u16 = 5;
    pub const K_MODULE: u16 = 6;
    pub const K_MODULE_VERSION: u16 = 7;
    pub const K_SOURCE_VERSION: u16 = 8;
    // KEY_END
    pub const E_ELEMENTS: u16 = 1;
    pub const E_BYTES: u16 = 2;
    pub const E_FLAGS: u16 = 3;
    // STREAM_META
    pub const M_LENGTH: u16 = 1;
    pub const M_LAST_MS: u16 = 2;
    pub const M_LAST_SEQ: u16 = 3;
    pub const M_MAXDEL_MS: u16 = 4;
    pub const M_MAXDEL_SEQ: u16 = 5;
    pub const M_ENTRIES_ADDED: u16 = 6;
    pub const M_GROUP: u16 = 7;
    // group (nested TLV inside M_GROUP)
    pub const G_NAME: u16 = 1;
    pub const G_LAST_MS: u16 = 2;
    pub const G_LAST_SEQ: u16 = 3;
    pub const G_ENTRIES_READ: u16 = 4;
    pub const G_PENDING: u16 = 5;
    pub const G_CONSUMERS: u16 = 6;
}

pub(crate) fn encode_header(h: &FileHeader) -> Vec<u8> {
    let mut e = Enc::default();
    e.field(tag::H_ID, h.snapshot_id.as_bytes());
    e.field(tag::H_JSON, &serde_json::to_vec(h).expect("header serializes"));
    if let Some(p) = &h.scope_pattern {
        e.field(tag::H_PATTERN, p);
    }
    if let Some(k) = &h.scope_key {
        e.field(tag::H_KEY, k);
    }
    e.0
}

pub(crate) fn decode_header(payload: &[u8]) -> FormatResult<FileHeader> {
    let f = Fields::parse(payload)?;
    let json = f.get(tag::H_JSON).ok_or_else(|| damaged("header has no metadata"))?;
    let mut h: FileHeader =
        serde_json::from_slice(json).map_err(|e| damaged(format!("header metadata is not valid: {e}")))?;
    if let Some(id) = f.str(tag::H_ID)? {
        h.snapshot_id = id;
    }
    h.scope_pattern = f.get(tag::H_PATTERN).map(<[u8]>::to_vec);
    h.scope_key = f.get(tag::H_KEY).map(<[u8]>::to_vec);
    Ok(h)
}

pub(crate) fn encode_summary(s: &FileSummary) -> Vec<u8> {
    let mut e = Enc::default();
    e.field(tag::S_JSON, &serde_json::to_vec(s).expect("summary serializes"));
    e.0
}

pub(crate) fn decode_summary(payload: &[u8]) -> FormatResult<FileSummary> {
    let f = Fields::parse(payload)?;
    let json = f.get(tag::S_JSON).ok_or_else(|| damaged("summary has no metadata"))?;
    serde_json::from_slice(json).map_err(|e| damaged(format!("summary is not valid: {e}")))
}

pub(crate) fn encode_key_head(k: &KeyHead) -> Vec<u8> {
    let mut e = Enc::default();
    e.field(tag::K_KEY, &k.key);
    e.field(tag::K_TYPE, k.key_type.as_bytes());
    e.field(tag::K_RECORD, &[record_code(k.record)]);
    if let Some(x) = k.expiry_ms {
        e.field_i64(tag::K_EXPIRY, x);
    }
    e.field_i64(tag::K_PTTL, k.pttl_ms);
    for (t, v) in [
        (tag::K_MODULE, &k.module),
        (tag::K_MODULE_VERSION, &k.module_version),
        (tag::K_SOURCE_VERSION, &k.source_version),
    ] {
        if let Some(v) = v {
            e.field(t, v.as_bytes());
        }
    }
    e.0
}

pub(crate) fn decode_key_head(payload: &[u8]) -> FormatResult<KeyHead> {
    let f = Fields::parse(payload)?;
    Ok(KeyHead {
        key: f
            .get(tag::K_KEY)
            .ok_or_else(|| damaged("key record without key"))?
            .to_vec(),
        key_type: f.str(tag::K_TYPE)?.unwrap_or_default(),
        record: record_from(f.get(tag::K_RECORD).and_then(|v| v.first().copied()).unwrap_or(0))?,
        expiry_ms: f.i64(tag::K_EXPIRY)?,
        pttl_ms: f.i64(tag::K_PTTL)?.unwrap_or(-1),
        module: f.str(tag::K_MODULE)?,
        module_version: f.str(tag::K_MODULE_VERSION)?,
        source_version: f.str(tag::K_SOURCE_VERSION)?,
    })
}

pub(crate) fn encode_key_end(k: &KeyEnd) -> Vec<u8> {
    let mut e = Enc::default();
    e.field_u64(tag::E_ELEMENTS, k.elements);
    e.field_u64(tag::E_BYTES, k.value_bytes);
    e.field_u64(tag::E_FLAGS, k.flags);
    e.0
}

pub(crate) fn decode_key_end(payload: &[u8]) -> FormatResult<KeyEnd> {
    let f = Fields::parse(payload)?;
    Ok(KeyEnd {
        elements: f.u64(tag::E_ELEMENTS)?.unwrap_or(0),
        value_bytes: f.u64(tag::E_BYTES)?.unwrap_or(0),
        flags: f.u64(tag::E_FLAGS)?.unwrap_or(0),
    })
}

pub(crate) fn encode_stream_meta(m: &StreamMeta) -> Vec<u8> {
    let mut e = Enc::default();
    e.field_u64(tag::M_LENGTH, m.length);
    e.field_u64(tag::M_LAST_MS, m.last_id.ms);
    e.field_u64(tag::M_LAST_SEQ, m.last_id.seq);
    if let Some(id) = m.max_deleted_id {
        e.field_u64(tag::M_MAXDEL_MS, id.ms);
        e.field_u64(tag::M_MAXDEL_SEQ, id.seq);
    }
    if let Some(n) = m.entries_added {
        e.field_u64(tag::M_ENTRIES_ADDED, n);
    }
    for g in &m.groups {
        let mut ge = Enc::default();
        ge.field(tag::G_NAME, &g.name);
        ge.field_u64(tag::G_LAST_MS, g.last_delivered.ms);
        ge.field_u64(tag::G_LAST_SEQ, g.last_delivered.seq);
        if let Some(n) = g.entries_read {
            ge.field_u64(tag::G_ENTRIES_READ, n);
        }
        ge.field_u64(tag::G_PENDING, g.pending);
        ge.field_u64(tag::G_CONSUMERS, g.consumers);
        e.field(tag::M_GROUP, &ge.0);
    }
    e.0
}

pub(crate) fn decode_stream_meta(payload: &[u8]) -> FormatResult<StreamMeta> {
    let f = Fields::parse_max(payload, MAX_STREAM_GROUPS + MAX_RECORD_FIELDS)?;
    if f.all(tag::M_GROUP).count() > MAX_STREAM_GROUPS {
        return Err(damaged(format!(
            "a stream has more than {MAX_STREAM_GROUPS} consumer groups"
        )));
    }
    let id = |ms, seq| -> FormatResult<Option<StreamId>> {
        Ok(match (f.u64(ms)?, f.u64(seq)?) {
            (Some(ms), Some(seq)) => Some(StreamId { ms, seq }),
            _ => None,
        })
    };
    let mut groups = vec![];
    for g in f.all(tag::M_GROUP) {
        let gf = Fields::parse(g)?;
        groups.push(StreamGroup {
            name: gf.get(tag::G_NAME).unwrap_or_default().to_vec(),
            last_delivered: StreamId {
                ms: gf.u64(tag::G_LAST_MS)?.unwrap_or(0),
                seq: gf.u64(tag::G_LAST_SEQ)?.unwrap_or(0),
            },
            entries_read: gf.u64(tag::G_ENTRIES_READ)?,
            pending: gf.u64(tag::G_PENDING)?.unwrap_or(0),
            consumers: gf.u64(tag::G_CONSUMERS)?.unwrap_or(0),
        });
    }
    Ok(StreamMeta {
        length: f.u64(tag::M_LENGTH)?.unwrap_or(0),
        last_id: id(tag::M_LAST_MS, tag::M_LAST_SEQ)?.unwrap_or_default(),
        max_deleted_id: id(tag::M_MAXDEL_MS, tag::M_MAXDEL_SEQ)?,
        entries_added: f.u64(tag::M_ENTRIES_ADDED)?,
        groups,
    })
}

/// A decoded CHUNK: element kind and the raw payload after the header.
pub struct Chunk<'a> {
    pub elem_kind: u8,
    /// Elements (bytes for BYTES / DUMP fragments).
    pub count: u64,
    body: &'a [u8],
}

/// Reads only the chunk header (kind + count).
pub fn chunk_header(payload: &[u8]) -> FormatResult<Chunk<'_>> {
    let mut d = Dec::new(payload);
    let elem_kind = d.u8()?;
    let count = d.u64()?;
    Ok(Chunk {
        elem_kind,
        count,
        body: &payload[d.pos..],
    })
}

impl<'a> Chunk<'a> {
    /// Fragment bytes (BYTES / DUMP chunks).
    pub fn bytes(&self) -> FormatResult<&'a [u8]> {
        if self.count != self.body.len() as u64 {
            return Err(damaged("byte chunk length does not match its count"));
        }
        Ok(self.body)
    }

    /// Decodes elements `[skip, skip + take)` (the others are only checked).
    pub fn elements(&self, skip: u64, take: u64) -> FormatResult<Vec<Element>> {
        if matches!(self.elem_kind, elem::BYTES | elem::DUMP) {
            let b = self.bytes()?;
            let s = (skip as usize).min(b.len());
            let e = s.saturating_add(take as usize).min(b.len());
            return Ok(vec![Element::Bytes(b[s..e].to_vec())]);
        }
        let mut out = vec![];
        self.visit(skip, take, |e| out.push(e.to_owned()))?;
        Ok(out)
    }

    /// Checks every element of a non-byte chunk and passes elements
    /// `[skip, skip + take)` to `f`, borrowed from the payload (nothing is
    /// copied, so a caller can keep just a prefix of each one).
    pub fn visit(&self, skip: u64, take: u64, mut f: impl FnMut(ElementRef<'a>)) -> FormatResult<()> {
        let mut d = Dec::new(self.body);
        let min = match self.elem_kind {
            elem::HASH => 24,
            elem::LIST | elem::SET => 8,
            elem::ZSET => 16,
            elem::STREAM => 24,
            elem::BYTES | elem::DUMP => return Err(damaged("byte chunk read as elements")),
            k => return Err(damaged(format!("unknown element kind {k}"))),
        };
        if self.count > self.body.len() as u64 / min {
            return Err(damaged("chunk element count does not fit in the chunk"));
        }
        if self.count > MAX_CHUNK_ELEMENTS {
            return Err(damaged(format!(
                "a chunk holds {} elements (at most {MAX_CHUNK_ELEMENTS})",
                self.count
            )));
        }
        let mut kept = 0u64;
        let mut stream_fields = 0u64;
        for i in 0..self.count {
            let keep = i >= skip && kept < take;
            let e = match self.elem_kind {
                elem::HASH => {
                    let field = d.bstr()?;
                    let value = d.bstr()?;
                    let x = d.i64()?;
                    ElementRef::Hash {
                        field,
                        value,
                        expiry_ms: (x != NO_EXPIRY).then_some(x),
                    }
                }
                elem::LIST => ElementRef::List(d.bstr()?),
                elem::SET => ElementRef::Set(d.bstr()?),
                elem::ZSET => {
                    let member = d.bstr()?;
                    ElementRef::Zset {
                        member,
                        score: d.f64()?,
                    }
                }
                _ => {
                    let ms = d.u64()?;
                    let seq = d.u64()?;
                    let n = d.count(16)?;
                    stream_fields += n;
                    if stream_fields > MAX_CHUNK_STREAM_FIELDS {
                        return Err(damaged(format!(
                            "a chunk holds more than {MAX_CHUNK_STREAM_FIELDS} stream fields"
                        )));
                    }
                    let mut fields = Vec::with_capacity(if keep { n as usize } else { 0 });
                    for _ in 0..n {
                        let fv = (d.bstr()?, d.bstr()?);
                        if keep {
                            fields.push(fv);
                        }
                    }
                    ElementRef::Stream {
                        id: StreamId { ms, seq },
                        fields,
                    }
                }
            };
            if keep {
                kept += 1;
                f(e);
            }
        }
        if !d.done() {
            return Err(damaged("chunk has trailing bytes"));
        }
        Ok(())
    }
}

/// An element borrowed from a chunk payload (see `Chunk::visit`).
#[derive(Debug, Clone, PartialEq)]
pub enum ElementRef<'a> {
    Hash {
        field: &'a [u8],
        value: &'a [u8],
        expiry_ms: Option<i64>,
    },
    List(&'a [u8]),
    Set(&'a [u8]),
    Zset {
        member: &'a [u8],
        score: f64,
    },
    Stream {
        id: StreamId,
        fields: Vec<(&'a [u8], &'a [u8])>,
    },
}

impl ElementRef<'_> {
    pub fn to_owned(&self) -> Element {
        match self {
            ElementRef::Hash {
                field,
                value,
                expiry_ms,
            } => Element::Hash {
                field: field.to_vec(),
                value: value.to_vec(),
                expiry_ms: *expiry_ms,
            },
            ElementRef::List(v) => Element::List(v.to_vec()),
            ElementRef::Set(v) => Element::Set(v.to_vec()),
            ElementRef::Zset { member, score } => Element::Zset {
                member: member.to_vec(),
                score: *score,
            },
            ElementRef::Stream { id, fields } => Element::Stream {
                id: *id,
                fields: fields.iter().map(|(f, v)| (f.to_vec(), v.to_vec())).collect(),
            },
        }
    }
}

pub(crate) fn encode_index(entries: &[IndexEntry]) -> Vec<u8> {
    let mut e = Enc::default();
    e.u64(entries.len() as u64);
    for x in entries {
        let mut b = Enc::default();
        b.bstr(&x.key);
        b.u64(x.offset);
        b.u8(record_code(x.record));
        b.bstr(x.key_type.as_bytes());
        b.i64(x.expiry_ms.unwrap_or(NO_EXPIRY));
        b.i64(x.pttl_ms);
        b.u64(x.value_bytes);
        b.u64(x.elements);
        b.u64(x.flags);
        b.bstr(x.module.as_deref().unwrap_or("").as_bytes());
        e.bstr(&b.0); // length-prefixed: newer writers may append fields
    }
    e.0
}

pub(crate) fn decode_index(payload: &[u8], out: &mut Vec<IndexEntry>) -> FormatResult<()> {
    let mut d = Dec::new(payload);
    let n = d.count(81)?; // smallest entry
    for _ in 0..n {
        let mut b = Dec::new(d.bstr()?);
        let key = b.bstr()?.to_vec();
        let offset = b.u64()?;
        let record = record_from(b.u8()?)?;
        let key_type = String::from_utf8(b.bstr()?.to_vec()).map_err(|_| damaged("index type is not UTF-8"))?;
        let expiry = b.i64()?;
        let pttl_ms = b.i64()?;
        let value_bytes = b.u64()?;
        let elements = b.u64()?;
        let flags = b.u64()?;
        let module = String::from_utf8(b.bstr()?.to_vec()).map_err(|_| damaged("index module is not UTF-8"))?;
        out.push(IndexEntry {
            key,
            offset,
            record,
            key_type,
            expiry_ms: (expiry != NO_EXPIRY).then_some(expiry),
            pttl_ms,
            value_bytes,
            elements,
            flags,
            module: (!module.is_empty()).then_some(module),
        });
    }
    if !d.done() {
        return Err(damaged("index record has trailing bytes"));
    }
    Ok(())
}

pub(crate) fn encode_skipped(entries: &[SkippedEntry]) -> Vec<u8> {
    let mut e = Enc::default();
    e.u64(entries.len() as u64);
    for x in entries {
        let mut b = Enc::default();
        b.bstr(&x.key);
        b.u8(reason_code(x.reason));
        b.bstr(x.detail.as_bytes());
        b.i64(x.size.map_or(-1, |s| s as i64));
        e.bstr(&b.0);
    }
    e.0
}

pub(crate) fn decode_skipped(payload: &[u8], out: &mut Vec<SkippedEntry>) -> FormatResult<()> {
    let mut d = Dec::new(payload);
    let n = d.count(33)?; // smallest entry
    for _ in 0..n {
        let mut b = Dec::new(d.bstr()?);
        let key = b.bstr()?.to_vec();
        let reason = reason_from(b.u8()?);
        let detail = String::from_utf8_lossy(b.bstr()?).into_owned();
        let size = b.i64()?;
        out.push(SkippedEntry {
            key,
            reason,
            detail,
            size: (size >= 0).then_some(size as u64),
        });
    }
    Ok(())
}

/// Trailer fields before the hash (48 bytes in 1.0; a newer minor may append
/// fields here, before the hash).
fn encode_trailer_fields(t: &Trailer) -> Vec<u8> {
    let mut e = Enc::default();
    e.u64(t.index_offset);
    e.u64(t.index_frames);
    e.u64(t.skipped_offset);
    e.u64(t.key_count);
    e.u64(t.skipped_count);
    e.u64(t.summary_offset);
    e.0
}

/// The trailer hash: SHA-256 over every byte before the trailer frame,
/// followed by the trailer's own fields (so they are covered too).
fn trailer_hash(data: &Sha256, fields: &[u8]) -> [u8; 32] {
    let mut h = data.clone();
    h.update(fields);
    h.finalize().into()
}

/// `(trailer, fields)`: the hash is the last 32 bytes of the payload.
fn decode_trailer(payload: &[u8]) -> FormatResult<(Trailer, &[u8])> {
    if payload.len() < 48 + 32 {
        return Err(damaged("trailer too short"));
    }
    let (fields, sha) = payload.split_at(payload.len() - 32);
    let mut d = Dec::new(fields);
    Ok((
        Trailer {
            index_offset: d.u64()?,
            index_frames: d.u64()?,
            skipped_offset: d.u64()?,
            key_count: d.u64()?,
            skipped_count: d.u64()?,
            summary_offset: d.u64()?,
            sha256: sha.try_into().unwrap(),
        },
        fields,
    ))
}

fn preamble() -> [u8; 16] {
    let mut p = [0u8; 16];
    p[..8].copy_from_slice(&MAGIC);
    p[8..10].copy_from_slice(&FORMAT_MAJOR.to_le_bytes());
    p[10..12].copy_from_slice(&FORMAT_MINOR.to_le_bytes());
    p[12..16].copy_from_slice(&KNOWN_FEATURES.to_le_bytes());
    p
}

/// `(major, minor)` after checking magic, major version and required features.
pub fn check_preamble(p: &[u8]) -> FormatResult<(u16, u16)> {
    if p.len() < PREAMBLE_LEN as usize || p[..8] != MAGIC {
        return Err(FormatError::NotSnapshot);
    }
    let major = u16::from_le_bytes([p[8], p[9]]);
    let minor = u16::from_le_bytes([p[10], p[11]]);
    let features = u32::from_le_bytes(p[12..16].try_into().unwrap());
    if major > FORMAT_MAJOR || features & !KNOWN_FEATURES != 0 {
        return Err(FormatError::NewerMajor { major, minor });
    }
    if major == 0 {
        return Err(FormatError::NotSnapshot);
    }
    Ok((major, minor))
}

// ------------------------------------------------------------------ writer

/// Output the writer can roll back (drop a key that turned out too large).
pub trait SnapSink: Write + Seek {
    fn truncate_to(&mut self, len: u64) -> io::Result<()>;
}

impl SnapSink for std::fs::File {
    fn truncate_to(&mut self, len: u64) -> io::Result<()> {
        self.set_len(len)?;
        self.seek(SeekFrom::Start(len)).map(|_| ())
    }
}

impl SnapSink for io::Cursor<Vec<u8>> {
    fn truncate_to(&mut self, len: u64) -> io::Result<()> {
        self.get_mut().truncate(len as usize);
        self.seek(SeekFrom::Start(len)).map(|_| ())
    }
}

/// Saved position to roll a key back.
pub struct KeyMark {
    offset: u64,
    hasher: Sha256,
}

/// Result of `SnapWriter::finish`.
#[derive(Debug, Clone)]
pub struct Finished {
    pub size: u64,
    /// SHA-256 of the whole file (hex).
    pub file_hash: String,
    pub key_count: u64,
}

/// Streaming writer: header first, then keys, then the index, skipped list,
/// summary and trailer. A file without the trailer is refused as incomplete.
pub struct SnapWriter<W: SnapSink> {
    out: io::BufWriter<W>,
    pos: u64,
    hasher: Sha256,
    index: Vec<IndexEntry>,
    skipped: Vec<SkippedEntry>,
    // current key
    cur: Option<(KeyHead, u64)>,
    chunk: Enc,
    chunk_kind: u8,
    chunk_count: u64,
    chunk_stream_fields: u64,
    elements: u64,
    value_bytes: u64,
}

impl<W: SnapSink> SnapWriter<W> {
    pub fn new(out: W, header: &FileHeader) -> io::Result<Self> {
        let mut w = SnapWriter {
            out: io::BufWriter::with_capacity(1 << 20, out),
            pos: 0,
            hasher: Sha256::new(),
            index: vec![],
            skipped: vec![],
            cur: None,
            chunk: Enc::default(),
            chunk_kind: 0,
            chunk_count: 0,
            chunk_stream_fields: 0,
            elements: 0,
            value_bytes: 0,
        };
        w.raw(&preamble())?;
        w.frame(kind::HEADER, &encode_header(header))?;
        Ok(w)
    }

    /// Bytes written so far.
    pub fn position(&self) -> u64 {
        self.pos
    }

    /// Bytes of the current key's value written so far.
    pub fn key_value_bytes(&self) -> u64 {
        self.value_bytes + self.chunk.0.len() as u64
    }

    fn raw(&mut self, b: &[u8]) -> io::Result<()> {
        self.out.write_all(b)?;
        self.hasher.update(b);
        self.pos += b.len() as u64;
        Ok(())
    }

    fn frame(&mut self, k: u8, payload: &[u8]) -> io::Result<()> {
        let mut h = [0u8; 9];
        h[0] = k;
        h[1..].copy_from_slice(&(payload.len() as u64).to_le_bytes());
        self.raw(&h)?;
        self.raw(payload)
    }

    /// Starts a key. Returns a mark for `rollback`.
    pub fn begin_key(&mut self, head: KeyHead) -> io::Result<KeyMark> {
        debug_assert!(self.cur.is_none(), "begin_key inside a key");
        let mark = KeyMark {
            offset: self.pos,
            hasher: self.hasher.clone(),
        };
        self.frame(kind::KEY, &encode_key_head(&head))?;
        self.cur = Some((head, mark.offset));
        self.elements = 0;
        self.value_bytes = 0;
        Ok(mark)
    }

    fn flush_chunk(&mut self) -> io::Result<()> {
        if self.chunk_count == 0 {
            return Ok(());
        }
        let mut p = Enc::default();
        p.u8(self.chunk_kind);
        p.u64(self.chunk_count);
        p.0.extend_from_slice(&self.chunk.0);
        self.chunk = Enc::default();
        self.chunk_count = 0;
        self.chunk_stream_fields = 0;
        self.frame(kind::CHUNK, &p.0)
    }

    /// Adds one element to the current key (chunks are cut at ~1 MiB).
    pub fn push(&mut self, e: &Element) -> io::Result<()> {
        let k = e.kind();
        if self.chunk_count > 0 && self.chunk_kind != k {
            self.flush_chunk()?;
        }
        if let Element::Stream { fields, .. } = e {
            if let Some(why) = stream_entry_over_limit(fields.len()) {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, why));
            }
            let n = fields.len() as u64;
            if self.chunk_stream_fields + n > MAX_CHUNK_STREAM_FIELDS {
                self.flush_chunk()?;
            }
            self.chunk_stream_fields += n;
        }
        self.chunk_kind = k;
        self.elements += 1;
        self.value_bytes += e.value_bytes();
        self.chunk.element(e);
        self.chunk_count += 1;
        if self.chunk.0.len() >= CHUNK_TARGET_BYTES || self.chunk_count >= MAX_CHUNK_ELEMENTS {
            self.flush_chunk()?;
        }
        Ok(())
    }

    /// Adds string or DUMP bytes, split into chunks; `dump` selects the element kind.
    pub fn push_bytes(&mut self, bytes: &[u8], dump: bool) -> io::Result<()> {
        let k = if dump { elem::DUMP } else { elem::BYTES };
        self.flush_chunk()?;
        for part in bytes.chunks(CHUNK_TARGET_BYTES) {
            let mut p = Enc::default();
            p.u8(k);
            p.u64(part.len() as u64);
            p.0.extend_from_slice(part);
            self.frame(kind::CHUNK, &p.0)?;
        }
        self.value_bytes += bytes.len() as u64;
        self.elements += bytes.len() as u64;
        Ok(())
    }

    pub fn stream_meta(&mut self, m: &StreamMeta) -> io::Result<()> {
        if let Some(why) = stream_groups_over_limit(m.groups.len()) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, why));
        }
        self.flush_chunk()?;
        self.frame(kind::STREAM_META, &encode_stream_meta(m))
    }

    /// Ends the current key; `flags` are the FLAG_* bits.
    pub fn end_key(&mut self, flags: u64) -> io::Result<()> {
        self.flush_chunk()?;
        let (head, offset) = self.cur.take().expect("end_key without begin_key");
        let end = KeyEnd {
            elements: self.elements,
            value_bytes: self.value_bytes,
            flags,
        };
        self.frame(kind::KEY_END, &encode_key_end(&end))?;
        self.index.push(IndexEntry {
            key: head.key,
            offset,
            record: head.record,
            key_type: head.key_type,
            expiry_ms: head.expiry_ms,
            pttl_ms: head.pttl_ms,
            value_bytes: end.value_bytes,
            elements: end.elements,
            flags,
            module: head.module,
        });
        Ok(())
    }

    /// Drops the current (or last ended) key back to `mark`.
    pub fn rollback(&mut self, mark: KeyMark) -> io::Result<()> {
        self.out.flush()?;
        self.out.get_mut().truncate_to(mark.offset)?;
        self.pos = mark.offset;
        self.hasher = mark.hasher;
        self.chunk = Enc::default();
        self.chunk_count = 0;
        self.chunk_stream_fields = 0;
        if self.cur.take().is_none() {
            // The key was already ended: drop its index entry too.
            if self.index.last().is_some_and(|e| e.offset == mark.offset) {
                self.index.pop();
            }
        }
        Ok(())
    }

    pub fn skip(&mut self, s: SkippedEntry) {
        self.skipped.push(s);
    }

    pub fn key_count(&self) -> u64 {
        self.index.len() as u64
    }

    /// Value bytes of every key written so far.
    pub fn total_value_bytes(&self) -> u64 {
        self.index.iter().map(|e| e.value_bytes).sum()
    }

    /// Writes skipped list, index (sorted by key bytes), summary and trailer.
    pub fn finish(mut self, summary: &FileSummary) -> io::Result<(W, Finished)> {
        assert!(self.cur.is_none(), "finish inside a key");
        let skipped_offset = self.pos;
        let mut skipped = std::mem::take(&mut self.skipped);
        skipped.sort_by(|a, b| a.key.cmp(&b.key));
        for part in skipped.chunks(INDEX_ENTRIES_PER_FRAME) {
            self.frame(kind::SKIPPED, &encode_skipped(part))?;
        }
        let index_offset = self.pos;
        let mut index = std::mem::take(&mut self.index);
        index.sort_by(|a, b| a.key.cmp(&b.key));
        let mut index_frames = 0;
        for part in index.chunks(INDEX_ENTRIES_PER_FRAME) {
            self.frame(kind::INDEX, &encode_index(part))?;
            index_frames += 1;
        }
        let summary_offset = self.pos;
        self.frame(kind::SUMMARY, &encode_summary(summary))?;
        let trailer_offset = self.pos;
        let mut t = Trailer {
            index_offset,
            index_frames,
            skipped_offset,
            key_count: index.len() as u64,
            skipped_count: skipped.len() as u64,
            summary_offset,
            sha256: [0; 32],
        };
        let mut payload = encode_trailer_fields(&t);
        t.sha256 = trailer_hash(&self.hasher, &payload);
        payload.extend_from_slice(&t.sha256);
        self.frame(kind::TRAILER, &payload)?;
        self.raw(&trailer_offset.to_le_bytes())?;
        self.raw(&END_MAGIC)?;
        self.out.flush()?;
        let file_hash = hex::encode(self.hasher.clone().finalize());
        let size = self.pos;
        let out = self.out.into_inner().map_err(|e| e.into_error())?;
        Ok((
            out,
            Finished {
                size,
                file_hash,
                key_count: index.len() as u64,
            },
        ))
    }
}

// ------------------------------------------------------------------ reader

/// Random-access reader for library use (viewer, export). Checks preamble,
/// tail and trailer on open; the SHA-256 is checked by `validate` (import).
pub struct SnapReader<R: Read + Seek> {
    r: R,
    file_len: u64,
    pub minor: u16,
    pub trailer: Trailer,
    trailer_offset: u64,
}

pub struct Frame {
    pub kind: u8,
    pub offset: u64,
    pub payload: Vec<u8>,
}

/// Key record read back: head, end, stream meta (if any) and the offsets of its chunks.
pub struct KeyRecord {
    pub head: KeyHead,
    pub end: KeyEnd,
    pub stream_meta: Option<StreamMeta>,
    /// `(frame offset, payload len)` of each CHUNK.
    pub chunks: Vec<(u64, u64)>,
}

impl<R: Read + Seek> SnapReader<R> {
    pub fn open(mut r: R) -> FormatResult<Self> {
        let file_len = r.seek(SeekFrom::End(0))?;
        r.seek(SeekFrom::Start(0))?;
        let mut p = [0u8; 16];
        if file_len < PREAMBLE_LEN {
            let mut b = vec![];
            r.read_to_end(&mut b)?;
            check_preamble(&b)?;
            return Err(FormatError::Incomplete);
        }
        r.read_exact(&mut p)?;
        let (_, minor) = check_preamble(&p)?;
        let trailer_offset = read_tail(&mut r, file_len)?;
        r.seek(SeekFrom::Start(trailer_offset))?;
        let (k, payload) = read_frame_bounded(&mut r, file_len - TAIL_LEN - trailer_offset)?;
        if k != kind::TRAILER {
            return Err(FormatError::Integrity);
        }
        let (trailer, _) = decode_trailer(&payload).map_err(|_| FormatError::Integrity)?;
        Ok(SnapReader {
            r,
            file_len,
            minor,
            trailer,
            trailer_offset,
        })
    }

    pub fn file_len(&self) -> u64 {
        self.file_len
    }

    /// Reads the frame at `offset` (bounded by the data area).
    pub fn frame_at(&mut self, offset: u64) -> FormatResult<Frame> {
        if offset < PREAMBLE_LEN || offset >= self.trailer_offset {
            return Err(damaged(format!("offset {offset} is outside the data area")));
        }
        self.r.seek(SeekFrom::Start(offset))?;
        let (kind, payload) = read_frame_bounded(&mut self.r, self.trailer_offset - offset)?;
        Ok(Frame { kind, offset, payload })
    }

    /// Frame kind and payload length at `offset`, without reading the payload.
    fn frame_head_at(&mut self, offset: u64) -> FormatResult<(u8, u64)> {
        if offset < PREAMBLE_LEN || offset + FRAME_HEADER_LEN > self.trailer_offset {
            return Err(damaged(format!("offset {offset} is outside the data area")));
        }
        self.r.seek(SeekFrom::Start(offset))?;
        let mut h = [0u8; 9];
        self.r.read_exact(&mut h)?;
        let len = u64::from_le_bytes(h[1..].try_into().unwrap());
        if len > self.trailer_offset - offset - FRAME_HEADER_LEN || len > frame_limit(h[0]) {
            return Err(damaged(format!(
                "record length {len} at offset {offset} is out of bounds"
            )));
        }
        Ok((h[0], len))
    }

    pub fn header(&mut self) -> FormatResult<FileHeader> {
        let f = self.frame_at(PREAMBLE_LEN)?;
        if f.kind != kind::HEADER {
            return Err(damaged("the first record is not the header"));
        }
        decode_header(&f.payload)
    }

    pub fn summary(&mut self) -> FormatResult<FileSummary> {
        let f = self.frame_at(self.trailer.summary_offset)?;
        if f.kind != kind::SUMMARY {
            return Err(damaged("summary record not found"));
        }
        decode_summary(&f.payload)
    }

    pub fn index(&mut self) -> FormatResult<Vec<IndexEntry>> {
        let mut out = Vec::with_capacity(self.trailer.key_count.min(HARD_INDEX_PREALLOC) as usize);
        let mut off = self.trailer.index_offset;
        for _ in 0..self.trailer.index_frames {
            let f = self.frame_at(off)?;
            if f.kind != kind::INDEX {
                return Err(damaged("index record not found"));
            }
            decode_index(&f.payload, &mut out)?;
            off += FRAME_HEADER_LEN + f.payload.len() as u64;
        }
        if out.len() as u64 != self.trailer.key_count {
            return Err(damaged("the index does not list every key"));
        }
        Ok(out)
    }

    pub fn skipped(&mut self) -> FormatResult<Vec<SkippedEntry>> {
        let mut out = vec![];
        let mut off = self.trailer.skipped_offset;
        while off < self.trailer.index_offset && (out.len() as u64) < self.trailer.skipped_count {
            let f = self.frame_at(off)?;
            if f.kind == kind::SKIPPED {
                decode_skipped(&f.payload, &mut out)?;
            }
            off += FRAME_HEADER_LEN + f.payload.len() as u64;
        }
        Ok(out)
    }

    /// Reads the key starting at `offset` (KEY frame) up to its KEY_END; chunk
    /// payloads are not loaded, only located.
    pub fn key_at(&mut self, offset: u64) -> FormatResult<KeyRecord> {
        let f = self.frame_at(offset)?;
        if f.kind != kind::KEY {
            return Err(damaged(format!("no key record at offset {offset}")));
        }
        let head = decode_key_head(&f.payload)?;
        let mut off = offset + FRAME_HEADER_LEN + f.payload.len() as u64;
        let mut chunks = vec![];
        let mut stream_meta = None;
        loop {
            let (k, len) = self.frame_head_at(off)?;
            match k {
                kind::CHUNK => chunks.push((off, len)),
                kind::STREAM_META => stream_meta = Some(decode_stream_meta(&self.frame_at(off)?.payload)?),
                kind::KEY_END => {
                    let end = decode_key_end(&self.frame_at(off)?.payload)?;
                    return Ok(KeyRecord {
                        head,
                        end,
                        stream_meta,
                        chunks,
                    });
                }
                kind::KEY | kind::SKIPPED | kind::INDEX | kind::SUMMARY | kind::HEADER => {
                    return Err(damaged("key record has no end"));
                }
                _ => {} // unknown kind inside a key (newer minor): skipped
            }
            off += FRAME_HEADER_LEN + len;
        }
    }

    /// Payload of a chunk located by `key_at`.
    pub fn chunk_payload(&mut self, at: (u64, u64)) -> FormatResult<Vec<u8>> {
        Ok(self.frame_at(at.0)?.payload)
    }

    /// Reads only the chunk header (element kind + count) of a located chunk.
    pub fn chunk_count(&mut self, at: (u64, u64)) -> FormatResult<(u8, u64)> {
        if at.1 < 9 {
            return Err(damaged("chunk too short"));
        }
        self.r.seek(SeekFrom::Start(at.0 + FRAME_HEADER_LEN))?;
        let mut h = [0u8; 9];
        self.r.read_exact(&mut h)?;
        Ok((h[0], u64::from_le_bytes(h[1..].try_into().unwrap())))
    }
}

const HARD_INDEX_PREALLOC: u64 = 1 << 16;

/// Reads the tail; returns the trailer offset.
fn read_tail<R: Read + Seek>(r: &mut R, file_len: u64) -> FormatResult<u64> {
    if file_len < PREAMBLE_LEN + FRAME_HEADER_LEN + TAIL_LEN {
        return Err(FormatError::Incomplete);
    }
    r.seek(SeekFrom::Start(file_len - TAIL_LEN))?;
    let mut tail = [0u8; 16];
    r.read_exact(&mut tail)?;
    if tail[8..] != END_MAGIC {
        // One or two flipped bytes in the end marker is damage, not truncation.
        let diff = tail[8..].iter().zip(END_MAGIC.iter()).filter(|(a, b)| a != b).count();
        return Err(if diff <= 2 {
            FormatError::Integrity
        } else {
            FormatError::Incomplete
        });
    }
    let off = u64::from_le_bytes(tail[..8].try_into().unwrap());
    if off < PREAMBLE_LEN
        || off
            .checked_add(FRAME_HEADER_LEN)
            .is_none_or(|e| e > file_len - TAIL_LEN)
    {
        return Err(FormatError::Integrity);
    }
    Ok(off)
}

/// Reads one frame; the payload must fit in `limit` bytes (what is left).
fn read_frame_bounded<R: Read>(r: &mut R, limit: u64) -> FormatResult<(u8, Vec<u8>)> {
    let mut h = [0u8; 9];
    r.read_exact(&mut h).map_err(|e| match e.kind() {
        io::ErrorKind::UnexpectedEof => damaged("a record header is cut off"),
        _ => FormatError::Io(e),
    })?;
    let len = u64::from_le_bytes(h[1..].try_into().unwrap());
    if len > limit.saturating_sub(FRAME_HEADER_LEN) || len > frame_limit(h[0]) {
        return Err(damaged(format!(
            "record length {len} exceeds the {} bytes left (or the {}-byte limit for its kind)",
            limit.saturating_sub(FRAME_HEADER_LEN),
            frame_limit(h[0])
        )));
    }
    let mut payload = vec![0u8; len as usize];
    r.read_exact(&mut payload)?;
    Ok((h[0], payload))
}

// ------------------------------------------------------------------ validation

/// What a full check of a file found.
#[derive(Debug, Clone)]
pub struct Validated {
    pub minor: u16,
    pub header: FileHeader,
    pub summary: FileSummary,
    pub trailer: Trailer,
    pub key_records: u64,
    /// Records of kinds this build doesn't know (skipped and counted).
    pub unknown_record_kinds: u64,
    /// SHA-256 (hex) of the whole file.
    pub file_hash: String,
    pub size: u64,
}

/// Reader that hashes every byte it passes on.
struct Hashing<R> {
    r: R,
    h: Sha256,
    pos: u64,
}

impl<R: Read> Read for Hashing<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.r.read(buf)?;
        self.h.update(&buf[..n]);
        self.pos += n as u64;
        Ok(n)
    }
}

/// Full check before import: magic, version, tail, SHA-256, then
/// every record's structure with bounded lengths. `progress(bytes)` is called
/// as the file is read; returning `false` stops the check.
pub fn validate<R: Read + Seek>(mut r: R, mut progress: impl FnMut(u64) -> bool) -> FormatResult<Validated> {
    let file_len = r.seek(SeekFrom::End(0))?;
    r.seek(SeekFrom::Start(0))?;
    let mut pre = vec![0u8; PREAMBLE_LEN.min(file_len) as usize];
    r.read_exact(&mut pre)?;
    let (_, minor) = check_preamble(&pre)?;
    let trailer_offset = read_tail(&mut r, file_len)?;
    r.seek(SeekFrom::Start(0))?;
    let mut hr = Hashing {
        r: io::BufReader::with_capacity(1 << 20, r),
        h: Sha256::new(),
        pos: 0,
    };
    let mut skip = [0u8; 16];
    hr.read_exact(&mut skip)?;

    // Structure pass while hashing; a structural error is reported only if
    // the hash matches (otherwise it is an integrity failure).
    let structure = walk(&mut hr, trailer_offset, &mut progress);
    if matches!(structure, Err(FormatError::Cancelled)) {
        return Err(FormatError::Cancelled);
    }
    // Hash whatever the walk didn't read up to the trailer.
    let mut buf = vec![0u8; 1 << 20];
    while hr.pos < trailer_offset {
        let want = ((trailer_offset - hr.pos) as usize).min(buf.len());
        hr.read_exact(&mut buf[..want])?;
        if !progress(hr.pos) {
            return Err(FormatError::Cancelled);
        }
    }
    let data_hasher = hr.h.clone();
    // The trailer frame + tail is small; a file claiming more is refused
    // before anything is read into memory.
    if file_len - trailer_offset > MAX_TRAILER_BYTES {
        return Err(FormatError::Integrity);
    }
    let mut rest = vec![];
    (&mut hr).take(MAX_TRAILER_BYTES).read_to_end(&mut rest)?;
    let file_hash = hex::encode(hr.h.finalize());
    let tlen = rest.len() as u64;
    if tlen < FRAME_HEADER_LEN + TAIL_LEN || rest[0] != kind::TRAILER {
        return Err(FormatError::Integrity);
    }
    let plen = u64::from_le_bytes(rest[1..9].try_into().unwrap());
    if plen != tlen - FRAME_HEADER_LEN - TAIL_LEN {
        return Err(FormatError::Integrity);
    }
    let (trailer, fields) = decode_trailer(&rest[9..9 + plen as usize]).map_err(|_| FormatError::Integrity)?;
    if trailer.sha256 != trailer_hash(&data_hasher, fields) {
        return Err(FormatError::Integrity);
    }
    let w = structure?;
    if w.keys != trailer.key_count || w.index_entries != trailer.key_count {
        return Err(damaged("the trailer's key count does not match the records"));
    }
    if w.summary_offset != Some(trailer.summary_offset) || w.index_offset != Some(trailer.index_offset) {
        return Err(damaged("the trailer points to the wrong records"));
    }
    Ok(Validated {
        minor,
        header: w.header.ok_or_else(|| damaged("no header"))?,
        summary: w.summary.ok_or_else(|| damaged("no summary"))?,
        trailer,
        key_records: w.keys,
        unknown_record_kinds: w.unknown,
        file_hash,
        size: file_len,
    })
}

/// The trailer frame plus the tail, at most (refused above, before reading).
const MAX_TRAILER_BYTES: u64 = FRAME_HEADER_LEN + (64 << 10) + TAIL_LEN;

/// The only chunk element kind a key record may hold (`None`: no chunks).
fn chunk_kind_for(key_type: &str, record: RecordKind) -> Option<u8> {
    match record {
        RecordKind::Dump => Some(elem::DUMP),
        RecordKind::TtlOnly | RecordKind::Absent => None,
        RecordKind::Value => match key_type {
            "string" => Some(elem::BYTES),
            "hash" => Some(elem::HASH),
            "list" => Some(elem::LIST),
            "set" => Some(elem::SET),
            "zset" => Some(elem::ZSET),
            "stream" => Some(elem::STREAM),
            _ => None,
        },
    }
}

#[derive(Default)]
struct Walk {
    header: Option<FileHeader>,
    summary: Option<FileSummary>,
    summary_offset: Option<u64>,
    index_offset: Option<u64>,
    keys: u64,
    index_entries: u64,
    unknown: u64,
}

/// What an index entry must repeat from its KEY record.
fn head_digest(key: &[u8], ty: &str, record: RecordKind, expiry: Option<i64>, pttl: i64) -> [u8; 16] {
    let mut e = Enc::default();
    e.bstr(key);
    e.bstr(ty.as_bytes());
    e.u8(record_code(record));
    e.u8(expiry.is_some() as u8);
    e.i64(expiry.unwrap_or(0));
    e.i64(pttl);
    Sha256::digest(&e.0)[..16].try_into().unwrap()
}

fn walk<R: Read>(hr: &mut Hashing<R>, end: u64, progress: &mut impl FnMut(u64) -> bool) -> FormatResult<Walk> {
    let mut w = Walk::default();
    let mut in_key = false;
    let mut idx = vec![];
    // KEY frame offset -> its head, to check every index entry against the
    // record it points to (the viewer, compare and restore trust the index).
    // Kept as a digest, so many tiny records don't grow to many times their size.
    let mut heads: HashMap<u64, [u8; 16]> = HashMap::new();
    let mut cur: Option<(String, RecordKind)> = None;
    let mut prev_key: Option<Vec<u8>> = None;
    let mut n = 0u64;
    while hr.pos < end {
        let offset = hr.pos;
        if end - offset < FRAME_HEADER_LEN {
            return Err(damaged("a record header is cut off"));
        }
        let (k, payload) = read_frame_bounded(hr, end - offset)?;
        n += 1;
        if n.is_multiple_of(64) && !progress(hr.pos) {
            return Err(FormatError::Cancelled);
        }
        if w.header.is_none() && k != kind::HEADER {
            return Err(damaged("the first record is not the header"));
        }
        match k {
            kind::HEADER => {
                if w.header.is_some() {
                    return Err(damaged("two headers"));
                }
                w.header = Some(decode_header(&payload)?);
            }
            kind::KEY => {
                if in_key {
                    return Err(damaged("a key record has no end"));
                }
                let head = decode_key_head(&payload)?;
                cur = Some((head.key_type.clone(), head.record));
                heads.insert(
                    offset,
                    head_digest(&head.key, &head.key_type, head.record, head.expiry_ms, head.pttl_ms),
                );
                in_key = true;
            }
            kind::CHUNK => {
                if !in_key {
                    return Err(damaged("value data outside a key"));
                }
                let c = chunk_header(&payload)?;
                let (ty, record) = cur
                    .as_ref()
                    .map(|(t, r)| (t.as_str(), *r))
                    .unwrap_or(("", RecordKind::Value));
                if chunk_kind_for(ty, record) != Some(c.elem_kind) {
                    return Err(damaged(format!(
                        "value data of kind {} in a {ty} key record",
                        c.elem_kind
                    )));
                }
                c.elements(u64::MAX, 0)?; // structure only, nothing kept
            }
            kind::STREAM_META => {
                if !in_key
                    || cur
                        .as_ref()
                        .is_none_or(|(t, r)| t != "stream" || *r != RecordKind::Value)
                {
                    return Err(damaged("stream metadata outside a stream key"));
                }
                decode_stream_meta(&payload)?;
            }
            kind::KEY_END => {
                if !in_key {
                    return Err(damaged("key end without a key"));
                }
                decode_key_end(&payload)?;
                in_key = false;
                cur = None;
                w.keys += 1;
            }
            kind::SKIPPED => {
                let mut v = vec![];
                decode_skipped(&payload, &mut v)?;
            }
            kind::INDEX => {
                w.index_offset.get_or_insert(offset);
                idx.clear();
                decode_index(&payload, &mut idx)?;
                w.index_entries += idx.len() as u64;
                for e in &idx {
                    // Strictly increasing key bytes (readers binary-search the index)…
                    if prev_key.as_ref().is_some_and(|p| p.as_slice() >= e.key.as_slice()) {
                        return Err(damaged("the index is not sorted or names a key twice"));
                    }
                    // …and each entry describes the key record it points to.
                    let want = head_digest(&e.key, &e.key_type, e.record, e.expiry_ms, e.pttl_ms);
                    let ok = heads.get(&e.offset) == Some(&want);
                    if !ok {
                        return Err(damaged("an index entry does not match its key record"));
                    }
                    prev_key = Some(e.key.clone());
                }
            }
            kind::SUMMARY => {
                w.summary_offset = Some(offset);
                w.summary = Some(decode_summary(&payload)?);
            }
            kind::TRAILER => return Err(damaged("a trailer before the end")),
            _ => w.unknown += 1,
        }
    }
    if in_key {
        return Err(damaged("the last key record has no end"));
    }
    if w.index_offset.is_none() && w.keys == 0 {
        // An empty snapshot has no index frames; the trailer points past the skipped list.
        w.index_offset = w.summary_offset;
    }
    Ok(w)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::snapshot::types::{Completeness, SnapshotKind};

    pub(crate) fn sample_header() -> FileHeader {
        FileHeader {
            snapshot_id: "00000000-0000-4000-8000-000000000001".into(),
            writer: "KeyHarbor test".into(),
            created_ms: 1_764_000_000_000,
            name: "golden".into(),
            kind: SnapshotKind::Manual,
            db: 2,
            scope_kind: crate::snapshot::types::ScopeKind::Pattern,
            scope_pattern: Some(b"user:\\[x\\]*".to_vec()),
            ..Default::default()
        }
    }

    pub(crate) fn sample_file() -> Vec<u8> {
        let mut w = SnapWriter::new(io::Cursor::new(vec![]), &sample_header()).unwrap();
        w.begin_key(KeyHead {
            key: vec![0x00, 0xff, b'\r', b'\n'],
            key_type: "string".into(),
            pttl_ms: -1,
            ..Default::default()
        })
        .unwrap();
        w.push_bytes(b"\x00binary\xff", false).unwrap();
        w.end_key(0).unwrap();
        w.begin_key(KeyHead {
            key: b"h".to_vec(),
            key_type: "hash".into(),
            expiry_ms: Some(1_764_000_360_000),
            pttl_ms: 360_000,
            ..Default::default()
        })
        .unwrap();
        w.push(&Element::Hash {
            field: b"f".to_vec(),
            value: b"v".to_vec(),
            expiry_ms: Some(1_764_000_100_000),
        })
        .unwrap();
        w.push(&Element::Hash {
            field: b"g".to_vec(),
            value: vec![],
            expiry_ms: None,
        })
        .unwrap();
        w.end_key(FLAG_FIELD_TTLS).unwrap();
        w.begin_key(KeyHead {
            key: b"z".to_vec(),
            key_type: "zset".into(),
            pttl_ms: -1,
            ..Default::default()
        })
        .unwrap();
        for s in [f64::INFINITY, f64::NEG_INFINITY, -0.0, 0.1, 1e-300, 9007199254740993.0] {
            w.push(&Element::Zset {
                member: format!("{s:?}").into_bytes(),
                score: s,
            })
            .unwrap();
        }
        w.end_key(0).unwrap();
        w.begin_key(KeyHead {
            key: b"x".to_vec(),
            key_type: "stream".into(),
            pttl_ms: -1,
            ..Default::default()
        })
        .unwrap();
        w.push(&Element::Stream {
            id: StreamId { ms: 1, seq: 0 },
            fields: vec![(b"a".to_vec(), b"1".to_vec()), (b"a".to_vec(), b"2".to_vec())],
        })
        .unwrap();
        w.stream_meta(&StreamMeta {
            length: 1,
            last_id: StreamId { ms: 5, seq: 0 },
            max_deleted_id: Some(StreamId { ms: 4, seq: 0 }),
            entries_added: Some(5),
            groups: vec![StreamGroup {
                name: b"g1".to_vec(),
                last_delivered: StreamId { ms: 1, seq: 0 },
                entries_read: Some(1),
                pending: 1,
                consumers: 1,
            }],
        })
        .unwrap();
        w.end_key(0).unwrap();
        w.begin_key(KeyHead {
            key: b"gone".to_vec(),
            key_type: "none".into(),
            record: RecordKind::Absent,
            pttl_ms: -2,
            ..Default::default()
        })
        .unwrap();
        w.end_key(0).unwrap();
        w.skip(SkippedEntry {
            key: b"big".to_vec(),
            reason: SkipReason::TooLarge,
            detail: String::new(),
            size: Some(70 << 20),
        });
        let summary = FileSummary {
            duration_ms: 12.5,
            completeness: Completeness {
                key_list_complete: true,
                planned_keys: 6.0,
                captured: 5.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let (out, fin) = w.finish(&summary).unwrap();
        assert_eq!(fin.key_count, 5);
        out.into_inner()
    }

    #[test]
    fn round_trip_every_record_kind() {
        let bytes = sample_file();
        let v = validate(io::Cursor::new(&bytes), |_| true).unwrap();
        assert_eq!((v.key_records, v.unknown_record_kinds), (5, 0));
        assert_eq!(v.header.scope_pattern.as_deref(), Some(&b"user:\\[x\\]*"[..]));
        assert_eq!(v.file_hash, hex::encode(Sha256::digest(&bytes)));

        let mut r = SnapReader::open(io::Cursor::new(&bytes)).unwrap();
        let idx = r.index().unwrap();
        let keys: Vec<&[u8]> = idx.iter().map(|e| e.key.as_slice()).collect();
        assert_eq!(
            keys,
            [&b"\x00\xff\r\n"[..], b"gone", b"h", b"x", b"z"],
            "sorted by bytes"
        );
        assert_eq!(r.skipped().unwrap()[0].size, Some(70 << 20));
        assert_eq!(r.summary().unwrap().duration_ms, 12.5);

        let z = idx.iter().find(|e| e.key == b"z").unwrap();
        let rec = r.key_at(z.offset).unwrap();
        let p = r.chunk_payload(rec.chunks[0]).unwrap();
        let els = chunk_header(&p).unwrap().elements(0, u64::MAX).unwrap();
        let scores: Vec<u64> = els
            .iter()
            .map(|e| match e {
                Element::Zset { score, .. } => score.to_bits(),
                _ => panic!(),
            })
            .collect();
        let want: Vec<u64> = [f64::INFINITY, f64::NEG_INFINITY, -0.0, 0.1, 1e-300, 9007199254740993.0]
            .iter()
            .map(|s| s.to_bits())
            .collect();
        assert_eq!(scores, want, "scores are bit-exact");

        let x = idx.iter().find(|e| e.key == b"x").unwrap();
        let rec = r.key_at(x.offset).unwrap();
        let meta = rec.stream_meta.unwrap();
        assert_eq!(meta.groups[0].name, b"g1");
        assert_eq!(meta.max_deleted_id, Some(StreamId { ms: 4, seq: 0 }));
        let p = r.chunk_payload(rec.chunks[0]).unwrap();
        match &chunk_header(&p).unwrap().elements(0, 1).unwrap()[0] {
            Element::Stream { fields, .. } => assert_eq!(fields.len(), 2, "repeated field names kept"),
            _ => panic!(),
        }
        let gone = idx.iter().find(|e| e.key == b"gone").unwrap();
        assert_eq!(gone.record, RecordKind::Absent);
    }

    #[test]
    fn a_flipped_byte_fails_the_integrity_check() {
        let bytes = sample_file();
        // Every byte of the data area and the trailer: never accepted.
        for i in (16..bytes.len() - 16).chain([bytes.len() - 16, bytes.len() - 12]) {
            let mut b = bytes.clone();
            b[i] ^= 0x01;
            let e = validate(io::Cursor::new(&b), |_| true).unwrap_err();
            assert!(matches!(e, FormatError::Integrity), "byte {i}: {e}");
        }
        let mut b = bytes.clone();
        let n = b.len();
        b[n - 1] ^= 0x20; // inside the end marker
        assert!(matches!(
            validate(io::Cursor::new(&b), |_| true),
            Err(FormatError::Integrity)
        ));
    }

    #[test]
    fn truncation_is_reported_as_incomplete() {
        let bytes = sample_file();
        for cut in [1usize, 16, 200, bytes.len() - 20] {
            let b = &bytes[..bytes.len() - cut];
            let e = validate(io::Cursor::new(b), |_| true).unwrap_err();
            assert!(matches!(e, FormatError::Incomplete), "cut {cut}: {e}");
            assert!(e.to_string().contains("file is incomplete"));
        }
    }

    #[test]
    fn newer_major_is_refused_newer_minor_is_read() {
        let mut bytes = sample_file();
        bytes[8] = 2;
        let e = validate(io::Cursor::new(&bytes), |_| true).unwrap_err();
        assert!(matches!(e, FormatError::NewerMajor { major: 2, minor: 0 }));
        assert!(e.to_string().contains("made by a newer KeyHarbor (format 2.0)"));

        // Required feature bits this build doesn't know: refused the same way.
        let mut bytes = sample_file();
        bytes[12] = 1;
        assert!(matches!(
            validate(io::Cursor::new(&bytes), |_| true),
            Err(FormatError::NewerMajor { .. })
        ));
        assert!(matches!(
            validate(io::Cursor::new(b"PK\x03\x04 not a snapshot".to_vec()), |_| true),
            Err(FormatError::NotSnapshot)
        ));
    }

    /// Rewrites a file's tail so its SHA-256 matches again (simulates a crafted file).
    pub(crate) fn reseal(bytes: &mut [u8]) {
        let n = bytes.len();
        let toff = u64::from_le_bytes(bytes[n - 16..n - 8].try_into().unwrap()) as usize;
        let sha_at = n - TAIL_LEN as usize - 32;
        let mut h = Sha256::new();
        h.update(&bytes[..toff]);
        h.update(&bytes[toff + FRAME_HEADER_LEN as usize..sha_at]);
        let sha: [u8; 32] = h.finalize().into();
        bytes[sha_at..sha_at + 32].copy_from_slice(&sha);
    }

    #[test]
    fn newer_minor_with_unknown_fields_and_records_is_read() {
        // A 1.1 writer: an extra header field (tag 99), an extra record kind
        // (0x55) between keys, and an extra field in KEY_END.
        let bytes = sample_file();
        // Inserted after the last key record (before the skipped list / index /
        // summary), so the key offsets the index holds stay valid.
        let n0 = bytes.len();
        let toff0 = u64::from_le_bytes(bytes[n0 - 16..n0 - 8].try_into().unwrap()) as usize;
        let tp0 = toff0 + FRAME_HEADER_LEN as usize;
        let first_key = [0usize, 2, 5]
            .iter()
            .map(|f| u64::from_le_bytes(bytes[tp0 + f * 8..tp0 + f * 8 + 8].try_into().unwrap()) as usize)
            .min()
            .unwrap();
        let mut out = bytes[..first_key].to_vec();
        out[10] = 1; // minor 1
        let mut extra = vec![0x55u8];
        extra.extend_from_slice(&5u64.to_le_bytes());
        extra.extend_from_slice(b"hello");
        out.extend_from_slice(&extra);
        // Offsets after the insertion move by extra.len(); rebuild with a writer
        // instead of patching: simplest is to check the reader on a stream
        // that inserts the frame *after* all offsets are known: validate()
        // counts unknown kinds; index offsets are only used by SnapReader.
        out.extend_from_slice(&bytes[first_key..]);
        let shift = extra.len() as u64;
        // Patch the trailer offsets and the tail.
        let n = out.len();
        let toff = u64::from_le_bytes(out[n - 16..n - 8].try_into().unwrap()) + shift;
        out[n - 16..n - 8].copy_from_slice(&toff.to_le_bytes());
        let tp = toff as usize + FRAME_HEADER_LEN as usize;
        for f in 0..6 {
            if f == 1 || f == 3 || f == 4 {
                continue; // counts, not offsets
            }
            let at = tp + f * 8;
            let v = u64::from_le_bytes(out[at..at + 8].try_into().unwrap()) + shift;
            out[at..at + 8].copy_from_slice(&v.to_le_bytes());
        }
        reseal(&mut out);
        let v = validate(io::Cursor::new(&out), |_| true).unwrap();
        assert_eq!(v.minor, 1);
        assert_eq!(v.unknown_record_kinds, 1);
        // And the reader still finds every key through the index.
        let mut r = SnapReader::open(io::Cursor::new(&out)).unwrap();
        for e in r.index().unwrap() {
            assert_eq!(r.key_at(e.offset).unwrap().head.key, e.key);
        }

        // Unknown TLV fields are ignored by the decoders.
        let mut e = Enc::default();
        e.field(tag::E_ELEMENTS, &3u64.to_le_bytes());
        e.field(999, b"future");
        assert_eq!(decode_key_end(&e.0).unwrap().elements, 3);
        let mut h = Enc(encode_header(&sample_header()));
        h.field(99, b"future");
        assert_eq!(decode_header(&h.0).unwrap().name, "golden");
        let json_extra = br#"{"name":"x","future_field":[1,2]}"#;
        let mut h = Enc::default();
        h.field(tag::H_JSON, json_extra);
        assert_eq!(decode_header(&h.0).unwrap().name, "x");
    }

    /// Byte position of `needle` at or after `from`.
    fn find(bytes: &[u8], needle: &[u8], from: usize) -> usize {
        from + bytes[from..].windows(needle.len()).position(|w| w == needle).unwrap()
    }

    /// A resealed file whose index disagrees with its records is refused
    /// on import, so the viewer, compare and restore never act on it (an
    /// unsorted index made a mirror restore delete a key the snapshot holds).
    #[test]
    fn an_index_that_disagrees_with_the_records_is_refused() {
        let bytes = sample_file();
        let mut r = SnapReader::open(io::Cursor::new(&bytes)).unwrap();
        let idx = r.index().unwrap();
        let h = idx.iter().find(|e| e.key == b"h").unwrap().offset;
        let last_key = idx.iter().map(|e| e.offset).max().unwrap() as usize;
        // The index entry of `h`: bstr(key) = len 1 + "h", then its offset.
        let mut entry = 1u64.to_le_bytes().to_vec();
        entry.extend_from_slice(b"h");
        entry.extend_from_slice(&h.to_le_bytes());
        let at = find(&bytes, &entry, last_key) + 8;
        let z = idx.iter().find(|e| e.key == b"z").unwrap().offset;
        // `h` renamed `y`: sorted, but the record it points to is `h`.
        let mut b = bytes.clone();
        b[at] = b'y';
        reseal(&mut b);
        let e = validate(io::Cursor::new(&b), |_| true).unwrap_err();
        assert!(e.to_string().contains("does not match"), "{e}");
        // Every entry correct but out of order (`z` before `h`): same length, swapped in place.
        let old = encode_index(&idx);
        let mut swapped = idx.clone();
        swapped.swap(1, 2);
        let new = encode_index(&swapped);
        assert_eq!(old.len(), new.len());
        let mut b = bytes.clone();
        let pos = find(&b, &old, last_key);
        b[pos..pos + new.len()].copy_from_slice(&new);
        reseal(&mut b);
        let e = validate(io::Cursor::new(&b), |_| true).unwrap_err();
        assert!(e.to_string().contains("not sorted"), "{e}");
        // An entry pointing at another key's record.
        let mut b = bytes.clone();
        b[at + 1..at + 9].copy_from_slice(&z.to_le_bytes());
        reseal(&mut b);
        let e = validate(io::Cursor::new(&b), |_| true).unwrap_err();
        assert!(e.to_string().contains("does not match"), "{e}");
    }

    /// Value data of the wrong kind for the key's type (a crafted `set`
    /// holding zset chunks would restore scores as members) is refused.
    #[test]
    fn value_data_of_the_wrong_kind_is_refused() {
        let bytes = sample_file();
        let mut r = SnapReader::open(io::Cursor::new(&bytes)).unwrap();
        let h = r.index().unwrap().iter().find(|e| e.key == b"h").unwrap().offset as usize;
        let mut b = bytes.clone();
        let at = find(&b, b"hash", h);
        b[at..at + 4].copy_from_slice(b"list");
        reseal(&mut b);
        let e = validate(io::Cursor::new(&b), |_| true).unwrap_err();
        assert!(e.to_string().contains("value data of kind"), "{e}");
    }

    /// A tail offset near u64::MAX is refused (it overflowed before: a
    /// panic in debug builds, a wrapped bound check in release).
    #[test]
    fn a_tail_offset_near_the_u64_limit_is_refused() {
        let mut b = sample_file();
        let n = b.len();
        b[n - 16..n - 8].copy_from_slice(&(u64::MAX - 7).to_le_bytes());
        assert!(matches!(
            validate(io::Cursor::new(&b), |_| true),
            Err(FormatError::Integrity)
        ));
        assert!(SnapReader::open(io::Cursor::new(&b)).is_err());
    }

    /// Files of tiny items must not decode to many times their size.
    #[test]
    fn decoding_caps_refuse_amplifying_records() {
        // A chunk of empty list elements: at the cap it is read, one more is refused.
        let chunk = |n: u64| {
            let mut c = Enc::default();
            c.u8(elem::LIST);
            c.u64(n);
            for _ in 0..n {
                c.bstr(b"");
            }
            c.0
        };
        let ok = chunk(MAX_CHUNK_ELEMENTS);
        assert_eq!(chunk_header(&ok).unwrap().elements(0, 3).unwrap().len(), 3);
        let e = chunk_header(&chunk(MAX_CHUNK_ELEMENTS + 1))
            .unwrap()
            .elements(0, 1)
            .unwrap_err();
        assert!(e.to_string().contains("elements (at most"), "{e}");

        // Stream entries whose field pairs add up past the cap.
        let mut c = Enc::default();
        c.u8(elem::STREAM);
        c.u64(2);
        for _ in 0..2 {
            c.u64(1);
            c.u64(0);
            c.u64(MAX_CHUNK_STREAM_FIELDS / 2 + 1);
            for _ in 0..MAX_CHUNK_STREAM_FIELDS / 2 + 1 {
                c.bstr(b"");
                c.bstr(b"");
            }
        }
        let e = chunk_header(&c.0).unwrap().visit(0, 0, |_| {}).unwrap_err();
        assert!(e.to_string().contains("stream fields"), "{e}");

        // A key record of hundreds of empty TLV fields.
        let mut k = Enc::default();
        k.field(tag::K_KEY, b"k");
        for _ in 0..MAX_RECORD_FIELDS {
            k.field(999, b"");
        }
        assert!(decode_key_head(&k.0).unwrap_err().to_string().contains("fields"));

        // Stream metadata with more consumer groups than the cap: the reader
        // refuses it, and the writer errors instead of dropping groups.
        let mut m = StreamMeta {
            groups: vec![StreamGroup::default(); MAX_STREAM_GROUPS + 1],
            ..Default::default()
        };
        let e = decode_stream_meta(&encode_stream_meta(&m)).unwrap_err();
        assert!(e.to_string().contains("consumer groups"), "{e}");
        let mut w = SnapWriter::new(io::Cursor::new(vec![]), &sample_header()).unwrap();
        let head = KeyHead {
            key: b"s".to_vec(),
            key_type: "stream".into(),
            pttl_ms: -1,
            ..Default::default()
        };
        w.begin_key(head).unwrap();
        assert!(w.stream_meta(&m).is_err());
        // An entry too wide for a chunk errors; entries that only add up past
        // the cap go to separate chunks, and the file validates.
        let entry = |ms: u64, n: u64| Element::Stream {
            id: StreamId { ms, seq: 0 },
            fields: vec![(vec![], vec![]); n as usize],
        };
        assert!(w.push(&entry(1, MAX_CHUNK_STREAM_FIELDS + 1)).is_err());
        w.push(&entry(1, 10)).unwrap();
        w.push(&entry(2, MAX_CHUNK_STREAM_FIELDS)).unwrap();
        m.groups.truncate(MAX_STREAM_GROUPS);
        w.stream_meta(&m).unwrap();
        w.end_key(0).unwrap();
        let (out, _) = w.finish(&FileSummary::default()).unwrap();
        validate(out, |_| true).unwrap();
        m.groups.truncate(2);
        assert_eq!(decode_stream_meta(&encode_stream_meta(&m)).unwrap(), m);

        // A KEY_END or SUMMARY frame larger than their small limit.
        for k in [kind::KEY_END, kind::SUMMARY] {
            let mut f = vec![k];
            f.extend_from_slice(&(MAX_SMALL_FRAME_BYTES + 1).to_le_bytes());
            f.resize(f.len() + MAX_SMALL_FRAME_BYTES as usize + 1, 0);
            let e = read_frame_bounded(&mut io::Cursor::new(&f), f.len() as u64).unwrap_err();
            assert!(e.to_string().contains("limit for its kind"), "{e}");
        }
    }

    #[test]
    fn visit_borrows_the_selected_elements() {
        let mut c = Enc::default();
        c.u8(elem::ZSET);
        c.u64(3);
        for (m, s) in [(&b"a"[..], 1.0), (b"bb", 2.5), (b"ccc", -1.0)] {
            c.bstr(m);
            c.f64(s);
        }
        let ch = chunk_header(&c.0).unwrap();
        let mut got = vec![];
        ch.visit(1, 1, |e| got.push(e)).unwrap();
        assert_eq!(
            got,
            vec![ElementRef::Zset {
                member: b"bb",
                score: 2.5
            }]
        );
        assert_eq!(
            got[0].to_owned(),
            Element::Zset {
                member: b"bb".to_vec(),
                score: 2.5
            }
        );
        assert_eq!(ch.elements(0, u64::MAX).unwrap().len(), 3);
    }

    #[test]
    fn a_huge_length_field_is_refused_without_allocating() {
        let bytes = sample_file();
        // The header frame's length field (offset 17..25) set to 2^62, resealed.
        let mut b = bytes.clone();
        b[17..25].copy_from_slice(&(1u64 << 62).to_le_bytes());
        reseal(&mut b);
        let e = validate(io::Cursor::new(&b), |_| true).unwrap_err();
        assert!(matches!(e, FormatError::Damaged(_)), "{e}");
        assert!(e.to_string().contains("exceeds"), "{e}");
        // A length inside a payload (TLV field) set to 2^62.
        let payload = {
            let mut e = Enc::default();
            e.0.extend_from_slice(&tag::K_KEY.to_le_bytes());
            e.u64(1 << 62);
            e.0
        };
        assert!(matches!(decode_key_head(&payload), Err(FormatError::Damaged(_))));
        // An element count of 2^62 in a chunk.
        let mut c = Enc::default();
        c.u8(elem::LIST);
        c.u64(1 << 62);
        assert!(chunk_header(&c.0).unwrap().elements(0, 1).is_err());
        let mut idx = Enc::default();
        idx.u64(1 << 62);
        assert!(decode_index(&idx.0, &mut vec![]).is_err());
    }

    #[test]
    fn rollback_drops_a_key_and_keeps_the_hash_right() {
        let mut w = SnapWriter::new(io::Cursor::new(vec![]), &sample_header()).unwrap();
        let mark = w
            .begin_key(KeyHead {
                key: b"big".to_vec(),
                key_type: "list".into(),
                ..Default::default()
            })
            .unwrap();
        for i in 0..50_000u32 {
            w.push(&Element::List(i.to_le_bytes().repeat(8))).unwrap();
        }
        w.rollback(mark).unwrap();
        w.begin_key(KeyHead {
            key: b"small".to_vec(),
            key_type: "set".into(),
            ..Default::default()
        })
        .unwrap();
        w.push(&Element::Set(b"m".to_vec())).unwrap();
        w.end_key(0).unwrap();
        let (out, fin) = w.finish(&FileSummary::default()).unwrap();
        let bytes = out.into_inner();
        assert_eq!(fin.size, bytes.len() as u64);
        let v = validate(io::Cursor::new(&bytes), |_| true).unwrap();
        assert_eq!(v.key_records, 1);
        assert_eq!(v.file_hash, fin.file_hash);
    }

    #[test]
    fn large_strings_are_chunked() {
        let mut w = SnapWriter::new(io::Cursor::new(vec![]), &sample_header()).unwrap();
        w.begin_key(KeyHead {
            key: b"s".to_vec(),
            key_type: "string".into(),
            ..Default::default()
        })
        .unwrap();
        let big = vec![7u8; 3 * CHUNK_TARGET_BYTES + 5];
        w.push_bytes(&big, false).unwrap();
        w.end_key(0).unwrap();
        let (out, _) = w.finish(&FileSummary::default()).unwrap();
        let bytes = out.into_inner();
        let mut r = SnapReader::open(io::Cursor::new(&bytes)).unwrap();
        let idx = r.index().unwrap();
        let rec = r.key_at(idx[0].offset).unwrap();
        assert_eq!(rec.chunks.len(), 4);
        assert_eq!(rec.end.value_bytes, big.len() as u64);
    }

    /// The committed golden file (format 1.0). `KH_WRITE_GOLDEN=1` rewrites it.
    #[test]
    fn golden_file_reads_and_the_writer_still_produces_it() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/snapshot-v1.0.khsnap");
        let fresh = sample_file();
        if std::env::var("KH_WRITE_GOLDEN").is_ok() {
            std::fs::write(&path, &fresh).unwrap();
        }
        let golden = std::fs::read(&path).expect("golden file missing (KH_WRITE_GOLDEN=1 writes it)");
        let v = validate(io::Cursor::new(&golden), |_| true).unwrap();
        assert_eq!((v.minor, v.key_records), (0, 5));
        assert_eq!(v.header.snapshot_id, "00000000-0000-4000-8000-000000000001");
        assert_eq!(v.summary.completeness.planned_keys, 6.0);
        let mut r = SnapReader::open(io::Cursor::new(&golden)).unwrap();
        let idx = r.index().unwrap();
        assert_eq!(idx[0].key, b"\x00\xff\r\n");
        let h = idx.iter().find(|e| e.key == b"h").unwrap();
        assert_eq!(h.expiry_ms, Some(1_764_000_360_000));
        let rec = r.key_at(h.offset).unwrap();
        let p = r.chunk_payload(rec.chunks[0]).unwrap();
        assert_eq!(
            chunk_header(&p).unwrap().elements(0, 1).unwrap()[0],
            Element::Hash {
                field: b"f".to_vec(),
                value: b"v".to_vec(),
                expiry_ms: Some(1_764_000_100_000)
            }
        );
        assert_eq!(golden, fresh, "the 1.0 writer must keep producing the golden bytes");
        assert_eq!(
            &golden[..16],
            &[0x89, b'K', b'H', b'S', b'N', b'A', b'P', b'\n', 1, 0, 0, 0, 0, 0, 0, 0]
        );
    }

    #[test]
    fn empty_snapshot_round_trips() {
        let w = SnapWriter::new(io::Cursor::new(vec![]), &sample_header()).unwrap();
        let (out, fin) = w.finish(&FileSummary::default()).unwrap();
        let bytes = out.into_inner();
        let v = validate(io::Cursor::new(&bytes), |_| true).unwrap();
        assert_eq!((v.key_records, fin.key_count), (0, 0));
        let mut r = SnapReader::open(io::Cursor::new(&bytes)).unwrap();
        assert!(r.index().unwrap().is_empty());
    }
}
