//! Snapshot DTOs shared by the engine, storage and the desktop layer.
//!
//! The file header/summary structs (`FileHeader`, `FileSummary`) are stored as
//! JSON inside the binary file. Every field has
//! a serde default, so a newer minor format version can add fields that this
//! build ignores, and an older file without a newer field still reads.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::value::{Arg, Blob};

/// Defaults and hard limits of one capture.
pub const DEFAULT_MAX_KEYS: u32 = 100_000;
pub const HARD_MAX_KEYS: u32 = 1_000_000;
pub const DEFAULT_MAX_VALUE_BYTES: u32 = 64 << 20;
pub const HARD_MAX_VALUE_BYTES: u32 = 512 << 20;
pub const DEFAULT_PAGE_ELEMENTS: u32 = 10_000;
pub const MIN_PAGE_ELEMENTS: u32 = 1_000;
pub const MAX_PAGE_ELEMENTS: u32 = 100_000;
/// Elements per command when a collection is read in pages.
pub const PAGE_SIZE: u32 = 1_000;
/// Capture stops when the snapshot folder has less free space than this.
pub const MIN_FREE_BYTES: u64 = 512 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct SnapshotLimits {
    /// Keys per snapshot (1 … 1,000,000). More matching keys → `truncated`.
    pub max_keys: u32,
    /// Bytes of one key's value (1 MiB … 512 MiB). Larger keys are skipped (`too_large`).
    pub max_value_bytes: u32,
    /// Collections up to this many elements are read with one command; larger
    /// ones in pages of 1,000 (`read_in_pages`). 1,000 … 100,000.
    pub page_elements: u32,
}

impl Default for SnapshotLimits {
    fn default() -> Self {
        SnapshotLimits {
            max_keys: DEFAULT_MAX_KEYS,
            max_value_bytes: DEFAULT_MAX_VALUE_BYTES,
            page_elements: DEFAULT_PAGE_ELEMENTS,
        }
    }
}

impl SnapshotLimits {
    /// Checks the hard limits; returns the reason when one is out of range.
    pub fn validate(&self) -> Result<(), String> {
        if !(1..=HARD_MAX_KEYS).contains(&self.max_keys) {
            return Err(format!("keys per snapshot must be 1 … {HARD_MAX_KEYS}"));
        }
        if !((1 << 20)..=HARD_MAX_VALUE_BYTES).contains(&self.max_value_bytes) {
            return Err("largest value per key must be 1 … 512 MiB".into());
        }
        if !(MIN_PAGE_ELEMENTS..=MAX_PAGE_ELEMENTS).contains(&self.page_elements) {
            return Err(format!(
                "elements per read command must be {MIN_PAGE_ELEMENTS} … {MAX_PAGE_ELEMENTS}"
            ));
        }
        Ok(())
    }
}

/// What a capture reads (UI scopes). The exact-key-list scope used by
/// automatic snapshots is engine-only (`CaptureSource::Keys`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[ts(export)]
pub enum CaptureScope {
    /// Every key of the database (every primary on Cluster).
    Db,
    /// SCAN MATCH glob (already escaped by the UI for folders) + optional SCAN TYPE.
    Pattern { pattern: Arg, type_filter: Option<String> },
    /// One key, exact bytes.
    Key { key: Arg },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS, Default)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum ScopeKind {
    #[default]
    Db,
    Pattern,
    Key,
    /// Exact key list (automatic snapshots before a change).
    KeyList,
}

/// Scope as stored in a snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS, Default)]
#[ts(export)]
pub struct SnapshotScope {
    pub kind: ScopeKind,
    /// `pattern` scope: the glob bytes.
    pub pattern: Option<Blob>,
    pub type_filter: Option<String>,
    /// `key` scope: the key bytes.
    pub key: Option<Blob>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS, Default)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum SnapshotKind {
    #[default]
    Manual,
    /// Saved automatically before a destructive operation (undo copy).
    Automatic,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum OperationKind {
    BulkDelete,
    BulkExpire,
    BulkPersist,
    KeyDelete,
    Restore,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct SnapshotOperation {
    pub kind: OperationKind,
    /// Human label, e.g. "bulk delete of `user:*` — 1,204 keys".
    pub label: String,
}

/// One state badge with this precedence: stopped > truncated > incomplete > complete.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS, Default)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum SnapshotState {
    #[default]
    Complete,
    Incomplete,
    Stopped,
    Truncated,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS, Default)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum ClockBasis {
    /// Absolute expiry read with PEXPIRETIME (Redis 7.0+).
    #[default]
    Pexpiretime,
    /// Redis < 7.0: server TIME at the start + elapsed + PTTL (±RTT).
    Approximate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum SnapshotWarning {
    /// Cluster primaries appeared or disappeared while the key list was collected.
    TopologyChanged,
    /// Sentinel reported a different master during the capture.
    Failover,
    /// Reads followed the connection's read-from-replicas setting: may lag.
    FromReplica,
    /// TIME was refused: approximate expiries use the local clock.
    LocalClock,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, TS, Default)]
#[serde(default)]
#[ts(export)]
pub struct SkippedCounts {
    pub too_large: f64,
    /// NOPERM (ACL).
    pub forbidden: f64,
    /// No typed form and DUMP was refused.
    pub unsupported: f64,
    pub error: f64,
}

impl SkippedCounts {
    pub fn total(&self) -> f64 {
        self.too_large + self.forbidden + self.unsupported + self.error
    }
}

/// Every key is accounted for.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, TS, Default)]
#[serde(default)]
#[ts(export)]
pub struct Completeness {
    /// The key list scan reached the end on every primary.
    pub key_list_complete: bool,
    /// More keys matched than `max_keys`.
    pub truncated: bool,
    /// Stopped by the user (between batches).
    pub stopped: bool,
    /// Keys in the key list.
    pub planned_keys: f64,
    /// Records written (value, DUMP, TTL-only and absent records).
    pub captured: f64,
    /// Listed, but gone before the value was read.
    pub vanished: f64,
    pub skipped: SkippedCounts,
    pub read_in_pages: f64,
    pub changed_while_reading: f64,
    /// Planned keys not read because the capture was stopped.
    pub not_read: f64,
}

impl Completeness {
    pub fn state(&self) -> SnapshotState {
        if self.stopped {
            SnapshotState::Stopped
        } else if self.truncated {
            SnapshotState::Truncated
        } else if !self.key_list_complete || self.skipped.total() > 0.0 {
            SnapshotState::Incomplete
        } else {
            SnapshotState::Complete
        }
    }
}

/// Where the data came from (no secrets: no passwords, no TLS key paths).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS, Default)]
#[serde(default)]
#[ts(export)]
pub struct SnapshotSource {
    pub profile_id: String,
    pub name: String,
    /// `host:port` the profile points to.
    pub address: String,
    /// `standalone`, `cluster` or `sentinel`.
    pub topology: String,
    pub server_name: Option<String>,
    /// `None` when INFO was refused.
    pub server_version: Option<String>,
    pub server_mode: Option<String>,
    /// `name@version`, from INFO modules.
    pub modules: Vec<String>,
}

/// JSON part of the HEADER record. Binary scope fields travel as raw TLV fields.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct FileHeader {
    pub snapshot_id: String,
    /// "KeyHarbor 0.5.0".
    pub writer: String,
    pub created_ms: i64,
    pub name: String,
    pub note: Option<String>,
    pub kind: SnapshotKind,
    pub operation: Option<SnapshotOperation>,
    pub source: SnapshotSource,
    pub db: u32,
    pub scope_kind: ScopeKind,
    pub type_filter: Option<String>,
    pub clock_basis: ClockBasis,
    /// Server `TIME` at the start (ms), when read.
    pub server_time_ms: Option<i64>,
    pub limits: SnapshotLimits,
    /// Hash-field TTLs were captured (server supports HPEXPIRETIME).
    pub field_ttls: bool,
    /// Scope bytes (not in JSON).
    #[serde(skip)]
    pub scope_pattern: Option<Vec<u8>>,
    #[serde(skip)]
    pub scope_key: Option<Vec<u8>>,
}

impl FileHeader {
    pub fn scope(&self) -> SnapshotScope {
        SnapshotScope {
            kind: self.scope_kind,
            pattern: self.scope_pattern.as_deref().map(|p| Blob::from_bytes(p, usize::MAX)),
            type_filter: self.type_filter.clone(),
            key: self.scope_key.as_deref().map(|k| Blob::from_bytes(k, usize::MAX)),
        }
    }
}

/// JSON part of the SUMMARY record, written when the capture ends.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct FileSummary {
    pub duration_ms: f64,
    pub completeness: Completeness,
    pub warnings: Vec<SnapshotWarning>,
    /// Cluster: keys listed per primary.
    pub nodes: Vec<(String, u64)>,
    /// Sum of captured value bytes.
    pub value_bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS, Default)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum FileStatus {
    #[default]
    Ok,
    Missing,
}

/// One library entry. Stored as JSON in the SQLite index (v4).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(default)]
#[ts(export)]
pub struct SnapshotSummary {
    pub id: String,
    pub name: String,
    pub note: Option<String>,
    pub kind: SnapshotKind,
    /// Added through Import.
    pub imported: bool,
    pub operation: Option<SnapshotOperation>,
    pub source_profile_id: String,
    pub source_name: String,
    /// The source profile still exists on this machine (filled when listing).
    pub source_profile_exists: bool,
    pub address: String,
    pub server_version: Option<String>,
    pub topology: String,
    pub db: u32,
    pub scope: SnapshotScope,
    pub created_ms: f64,
    pub duration_ms: f64,
    /// Records in the snapshot.
    pub key_count: f64,
    pub planned_keys: f64,
    /// File size in bytes.
    pub size_bytes: f64,
    pub state: SnapshotState,
    /// Filled when listing.
    pub file_status: FileStatus,
    /// SHA-256 (hex) of the whole file, as `sha256sum` prints it.
    pub file_hash: String,
    /// File name inside the snapshot folder (never a path).
    pub file_name: String,
}

impl Default for SnapshotSummary {
    fn default() -> Self {
        SnapshotSummary {
            id: String::new(),
            name: String::new(),
            note: None,
            kind: SnapshotKind::Manual,
            imported: false,
            operation: None,
            source_profile_id: String::new(),
            source_name: String::new(),
            source_profile_exists: false,
            address: String::new(),
            server_version: None,
            topology: String::new(),
            db: 0,
            scope: SnapshotScope::default(),
            created_ms: 0.0,
            duration_ms: 0.0,
            key_count: 0.0,
            planned_keys: 0.0,
            size_bytes: 0.0,
            state: SnapshotState::Complete,
            file_status: FileStatus::Ok,
            file_hash: String::new(),
            file_name: String::new(),
        }
    }
}

/// `snapshot_open`: summary plus everything the detail header shows.
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct SnapshotHeader {
    pub summary: SnapshotSummary,
    pub writer_version: String,
    /// "1.0".
    pub format_version: String,
    pub server_name: Option<String>,
    pub server_mode: Option<String>,
    pub modules: Vec<String>,
    /// Cluster: `[address, keys listed]`.
    pub nodes: Vec<(String, f64)>,
    pub clock_basis: ClockBasis,
    pub limits: SnapshotLimits,
    pub completeness: Completeness,
    pub warnings: Vec<SnapshotWarning>,
    pub field_ttls: bool,
    /// Records of kinds this build doesn't know (newer minor format), skipped.
    pub unknown_record_kinds: f64,
    /// Display string of the file location (shown, never sent back).
    pub file_display: String,
}

/// Value form of one key record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS, Default)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum RecordKind {
    /// Typed value (string, hash, list, set, zset, stream).
    #[default]
    Value,
    /// DUMP payload (module / unknown types).
    Dump,
    /// Only the key's TTL (undo of bulk Set TTL / Remove TTL).
    TtlOnly,
    /// The key did not exist before the change (undo deletes it).
    Absent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum SkipReason {
    TooLarge,
    Forbidden,
    Unsupported,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS, Default)]
#[ts(export)]
pub struct KeyFlags {
    pub read_in_pages: bool,
    pub changed_while_reading: bool,
    pub field_ttls: bool,
}

#[derive(Debug, Clone, Deserialize, TS)]
#[ts(export)]
pub struct SnapshotKeysRequest {
    pub snapshot_id: String,
    /// Plain text = "contains"; text with `* ? [ ]` = glob (same rule as the key browser).
    pub search: Option<String>,
    /// Core type name, or `module` for DUMP records.
    pub type_filter: Option<String>,
    /// List the skipped keys instead of the captured ones.
    pub skipped: bool,
    pub offset: u32,
    pub limit: u32,
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct SnapshotKeyRow {
    pub key: Blob,
    /// Redis type name (`hash`, …, or the module type such as `ReJSON-RL`; `none` for absent markers).
    pub key_type: String,
    pub module: Option<String>,
    pub record: RecordKind,
    /// Absolute expiry in the source server's clock (ms); `None` = no expiry.
    pub expiry_ms: Option<f64>,
    /// PTTL at read time: -1 = no expiry.
    pub ttl_ms_at_read: f64,
    pub ttl_approximate: bool,
    pub size_bytes: f64,
    /// Elements (bytes for strings).
    pub len: Option<f64>,
    pub flags: KeyFlags,
    /// Skipped view: reason code (`too_large`, `forbidden`, `unsupported`, `error`).
    pub skipped_reason: Option<SkipReason>,
    /// Skipped view: detail (size for too_large, the server error for error).
    pub skipped_detail: Option<String>,
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct SnapshotKeysPage {
    /// Captured records (or skipped keys in the skipped view).
    pub total: f64,
    /// Rows matching search and type filter.
    pub matching: f64,
    pub rows: Vec<SnapshotKeyRow>,
}

#[derive(Debug, Clone, Deserialize, TS)]
#[ts(export)]
pub struct SnapshotValueRequest {
    pub snapshot_id: String,
    pub key: Arg,
    /// Element offset from a previous page (`next`); `None` = first page.
    pub cursor: Option<String>,
    pub limit: u32,
    /// Bytes per element / of a string value.
    pub max_bytes: u32,
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct StreamGroupInfo {
    pub name: Blob,
    pub last_delivered: String,
    /// 7.0+; `None` when the source didn't report it.
    pub entries_read: Option<f64>,
    pub pending: f64,
    pub consumers: f64,
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct StreamMetaInfo {
    pub last_id: String,
    pub max_deleted_id: Option<String>,
    pub entries_added: Option<f64>,
    pub groups: Vec<StreamGroupInfo>,
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct DumpInfo {
    pub type_name: String,
    pub module: Option<String>,
    pub module_version: Option<String>,
    pub source_version: Option<String>,
    /// Payload bytes.
    pub len: f64,
}

/// `snapshot_value`: the key browser's `KeyDetails` (same paging and limits)
/// plus what only a snapshot has. Streams are listed in ID order (oldest first).
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct SnapshotKeyDetails {
    pub details: crate::keyspace::KeyDetails,
    pub record: RecordKind,
    pub expiry_ms: Option<f64>,
    /// Hash fields of this page that have a TTL: `[field, absolute expiry ms]`.
    pub field_expiries: Option<Vec<(Blob, f64)>>,
    pub stream_meta: Option<StreamMetaInfo>,
    pub dump: Option<DumpInfo>,
    pub flags: KeyFlags,
}

/// Phase of a long-running snapshot job (shared by capture, compare, restore,
/// undo, export and import; polled with `snapshot_progress`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum JobPhase {
    Listing,
    Reading,
    Comparing,
    ScanningLive,
    Planning,
    SavingUndo,
    Writing,
    Exporting,
    Validating,
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct JobProgress {
    pub phase: JobPhase,
    pub count: f64,
    pub total: f64,
    pub bytes: f64,
    pub bytes_total: f64,
}

#[derive(Debug, Clone, Deserialize, TS)]
#[ts(export)]
pub struct CaptureRequest {
    pub request_id: String,
    pub connection_id: String,
    pub db: Option<u32>,
    pub scope: CaptureScope,
    pub name: String,
    pub note: Option<String>,
    /// `None` = default limits.
    pub limits: Option<SnapshotLimits>,
}

/// Export target level for the RESP command file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum RespLevel {
    /// Redis 7.4+: field TTLs included (default).
    R74,
    /// Redis 7.0 – 7.2: no hash-field TTLs.
    R70,
    /// Redis 6.2: no field TTLs, streams without ENTRIESREAD / ENTRIESADDED / MAXDELETEDID.
    R62,
    /// Same version as the source: also module keys as RESTORE … REPLACE ABSTTL.
    Same,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum ExportFormat {
    Khsnap,
    Resp,
    Ndjson,
}

#[derive(Debug, Clone, Deserialize, TS)]
#[ts(export)]
pub struct ExportRequest {
    pub request_id: String,
    pub snapshot_id: String,
    pub format: ExportFormat,
    /// RESP only (default `r74`).
    pub resp_level: Option<RespLevel>,
    /// P1, not implemented yet: must be false.
    #[serde(default)]
    pub strip_source: bool,
}

/// Why a key was left out of an export (or exported without some metadata).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum OmitReason {
    /// DUMP record; needs the same version (RESP levels other than `same`).
    ModuleKey,
    /// Expiry passed since the capture (left out).
    Expired,
    /// Exported without its hash-field TTLs (target < 7.4).
    FieldTtlsDropped,
    /// Stream exported without ENTRIESREAD / ENTRIESADDED / MAXDELETEDID (target 6.2).
    StreamMetaDropped,
    /// TTL-only or absent record (undo copies hold no value to write).
    NoValue,
}

impl OmitReason {
    /// The key is not in the file at all (vs. exported with less metadata).
    pub fn left_out(self) -> bool {
        matches!(self, OmitReason::ModuleKey | OmitReason::Expired | OmitReason::NoValue)
    }
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct ExportOmission {
    pub key: Blob,
    pub reason: OmitReason,
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct ExportReport {
    /// File name only (the full path never goes to the webview).
    pub file_name: String,
    pub size_bytes: f64,
    /// Keys written to the file.
    pub keys: f64,
    /// `.khsnap`: the copy's SHA-256 equals the library file's.
    pub sha256_matches: Option<bool>,
    /// First 1,000 omissions.
    pub omitted: Vec<ExportOmission>,
    /// All omissions, counted per reason.
    pub counts_by_reason: Vec<(OmitReason, f64)>,
    pub duration_ms: f64,
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct ImportStart {
    pub request_id: String,
    pub file_name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum ImportRefusalCode {
    Integrity,
    Incomplete,
    NewerMajor,
    NotSnapshot,
    Damaged,
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct ImportRefusal {
    pub code: ImportRefusalCode,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum ImportResult {
    Added(Box<SnapshotHeader>),
    DuplicateOf(Box<SnapshotSummary>),
    Refused(ImportRefusal),
}

/// Automatic undo copies (Settings). Byte limits are in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct AutoSnapshotSettings {
    pub enabled: bool,
    /// Largest undo copy in keys (1 … 1,000,000).
    pub max_keys: u32,
    /// Largest undo copy in bytes (1 MiB … 4,096 MiB).
    pub max_bytes: f64,
    /// Newest undo copies kept (1 … 1,000).
    pub keep_count: u32,
    /// Total bytes of undo copies kept (1 GiB … 100 GiB).
    pub keep_bytes: f64,
}

impl Default for AutoSnapshotSettings {
    fn default() -> Self {
        AutoSnapshotSettings {
            enabled: true,
            max_keys: 100_000,
            max_bytes: (512u64 << 20) as f64,
            keep_count: 50,
            keep_bytes: (2u64 << 30) as f64,
        }
    }
}

impl AutoSnapshotSettings {
    pub fn validate(&self) -> Result<(), String> {
        const MIB: f64 = (1u64 << 20) as f64;
        const GIB: f64 = (1u64 << 30) as f64;
        if !(1..=HARD_MAX_KEYS).contains(&self.max_keys) {
            return Err("largest undo copy must be 1 … 1,000,000 keys".into());
        }
        if !(self.max_bytes.is_finite() && (MIB..=4096.0 * MIB).contains(&self.max_bytes)) {
            return Err("largest undo copy must be 1 … 4,096 MiB".into());
        }
        if !(1..=1000).contains(&self.keep_count) {
            return Err("undo copies kept must be 1 … 1,000".into());
        }
        if !(self.keep_bytes.is_finite() && (GIB..=100.0 * GIB).contains(&self.keep_bytes)) {
            return Err("total size of undo copies must be 1 … 100 GiB".into());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, TS, Default)]
#[ts(export)]
pub struct SnapshotUsage {
    pub count: f64,
    pub bytes: f64,
    pub auto_count: f64,
    pub auto_bytes: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct SnapshotSettings {
    pub auto: AutoSnapshotSettings,
    /// Read-only display of the snapshot folder (ignored by `snapshot_settings_set`).
    #[serde(default)]
    pub folder_display: String,
    #[serde(default)]
    pub usage: SnapshotUsage,
}

#[derive(Debug, Clone, Deserialize, TS)]
#[ts(export)]
pub struct SnapshotListFilter {
    /// Only snapshots taken from this profile (`None` = all connections).
    pub profile_id: Option<String>,
    pub kind: Option<SnapshotKind>,
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct RebuildReport {
    pub snapshots: f64,
    /// Files that could not be read (damaged or incomplete).
    pub skipped_files: f64,
}

// ------------------------------------------------------------------ compare

/// Where a compare or restore reads / writes.
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct TargetInfo {
    pub connection_id: String,
    pub profile_id: String,
    pub db: u32,
    /// `standalone`, `cluster` or `sentinel`.
    pub topology: String,
    /// `None` when INFO was refused.
    pub server_version: Option<String>,
    /// Cluster: database 0 is used whatever was asked for.
    pub cluster_db0: bool,
    pub read_only: bool,
}

#[derive(Debug, Clone, Deserialize, TS)]
#[ts(export)]
pub struct CompareRequest {
    pub request_id: String,
    pub snapshot_id: String,
    pub connection_id: String,
    /// `None` = the connection's database. Cluster: always 0.
    pub db: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum CompareCategory {
    Identical,
    ValueDiffers,
    TypeDiffers,
    /// Only presence or an absolute expiry more than 1 s apart.
    TtlDiffers,
    /// Deleted since the snapshot.
    OnlyInSnapshot,
    /// Added since the snapshot (pattern / whole-db scopes, found by a scan of
    /// the same scope; also: a key an undo copy marks absent exists now).
    OnlyLive,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, TS, Default)]
#[ts(export)]
pub struct CompareCounts {
    pub identical: f64,
    pub value_differs: f64,
    pub type_differs: f64,
    pub ttl_differs: f64,
    pub only_in_snapshot: f64,
    pub only_live: f64,
}

impl CompareCounts {
    pub fn add(&mut self, c: CompareCategory) {
        match c {
            CompareCategory::Identical => self.identical += 1.0,
            CompareCategory::ValueDiffers => self.value_differs += 1.0,
            CompareCategory::TypeDiffers => self.type_differs += 1.0,
            CompareCategory::TtlDiffers => self.ttl_differs += 1.0,
            CompareCategory::OnlyInSnapshot => self.only_in_snapshot += 1.0,
            CompareCategory::OnlyLive => self.only_live += 1.0,
        }
    }

    pub fn differences(&self) -> f64 {
        self.value_differs + self.type_differs + self.ttl_differs + self.only_in_snapshot + self.only_live
    }
}

/// What differs in one key (counts for the key list's "Change" column).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, TS, Default)]
#[ts(export)]
pub struct ChangeSummary {
    /// Elements (fields, members, entries, list tail) only live.
    pub added: f64,
    /// Elements only in the snapshot.
    pub removed: f64,
    /// Elements in both with a different value (hash value, zset score, list
    /// element at the same index, stream entry fields).
    pub changed: f64,
    /// Hash fields with the same value whose field TTL differs (presence or > 1 s).
    pub field_ttls: f64,
    /// Lists: first differing index. Strings: first differing byte.
    pub first_diff_index: Option<f64>,
    /// Elements (bytes for strings and DUMP payloads) on each side.
    pub snap_len: Option<f64>,
    pub live_len: Option<f64>,
    /// DUMP records: compared by serialized form (payload bytes).
    pub serialized: bool,
    /// Streams: last ID, entries-added, max-deleted ID or a group differs.
    pub stream_meta: bool,
    /// The key TTL differs as well (presence or > 1 s).
    pub ttl_differs: bool,
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct CompareSummary {
    pub compare_id: String,
    pub snapshot_id: String,
    pub target: TargetInfo,
    /// Always the totals of the compare (independent of any search).
    pub counts: CompareCounts,
    /// Snapshot records compared (all of them unless stopped).
    pub compared: f64,
    /// Snapshot records.
    pub total: f64,
    pub stopped: bool,
    /// "Only live" was looked for (pattern / whole-db snapshot, not truncated).
    pub only_live_available: bool,
    /// Why not, when not.
    pub only_live_reason: Option<String>,
    /// More than 1,000,000 keys only live: the rest were not listed.
    pub only_live_truncated: bool,
    /// Keys the target refused to read (e.g. NOPERM); not in any category.
    pub failed: f64,
    pub failures: Vec<crate::bulk::BulkFailure>,
    pub duration_ms: f64,
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct CompareRow {
    pub key: Blob,
    pub category: CompareCategory,
    /// Snapshot type (`None` for only-live keys and absent markers).
    pub snap_type: Option<String>,
    /// Live type (`None` when missing live).
    pub live_type: Option<String>,
    /// Absolute expiries (ms); `None` = no expiry (or missing).
    pub snap_expiry_ms: Option<f64>,
    pub live_expiry_ms: Option<f64>,
    pub change: ChangeSummary,
}

#[derive(Debug, Clone, Deserialize, TS)]
#[ts(export)]
pub struct CompareKeysRequest {
    pub compare_id: String,
    /// Empty = every category.
    pub categories: Vec<CompareCategory>,
    /// Plain text = "contains"; with `* ? [ ]` = glob.
    pub search: Option<String>,
    /// Snapshot type (live type for only-live keys); `module` = DUMP records.
    pub type_filter: Option<String>,
    pub offset: u32,
    pub limit: u32,
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct CompareKeysPage {
    pub matching: f64,
    pub rows: Vec<CompareRow>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum ElementChange {
    /// Only live.
    Added,
    /// Only in the snapshot.
    Removed,
    Changed,
    /// Hash field: same value, field TTL differs (values are the expiries in ms, or `none`).
    TtlChanged,
}

/// One element difference (`compare_key`).
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct ElementDiff {
    pub change: ElementChange,
    /// Field, member, list index (decimal), stream entry ID or group name.
    pub name: Blob,
    pub snapshot: Option<Blob>,
    pub live: Option<Blob>,
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct ListWindow {
    /// Index of the first element shown (the first difference).
    pub start: f64,
    pub snapshot: Vec<Blob>,
    pub live: Vec<Blob>,
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct StreamDiff {
    pub snap_entries: f64,
    pub live_entries: f64,
    pub snapshot: StreamMetaInfo,
    pub live: StreamMetaInfo,
}

/// `compare_key`: one key read again from both sides, with the first 100
/// element differences.
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct KeyDiff {
    pub key: Blob,
    pub category: CompareCategory,
    pub snap_type: Option<String>,
    pub live_type: Option<String>,
    pub snap_expiry_ms: Option<f64>,
    pub live_expiry_ms: Option<f64>,
    pub change: ChangeSummary,
    pub elements: Vec<ElementDiff>,
    /// More than the listed differences exist.
    pub elements_truncated: bool,
    /// Lists: up to 20 elements from both sides, from the first difference.
    pub list_window: Option<ListWindow>,
    pub stream: Option<StreamDiff>,
    /// When the live side was read (Unix ms, local clock).
    pub read_ms: f64,
}

// ------------------------------------------------------------------ restore

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS, Default)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum ConflictPolicy {
    /// Existing keys are left alone; a key created after the preview too (RENAMENX).
    #[default]
    MissingOnly,
    /// Existing keys that differ are replaced in full; identical ones are never written.
    OverwriteDifferent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS, Default)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum TtlPolicy {
    /// The absolute expiry of the snapshot; keys whose expiry passed are not restored.
    #[default]
    Original,
    /// The TTL each key had at capture, counted from the write.
    Remaining,
    /// Restored keys (and hash fields) never expire.
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS, Default)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum FieldTtlFallback {
    /// Hashes with field TTLs are not restored on a target < 7.4.
    #[default]
    Skip,
    /// They are restored without their field TTLs.
    DropFieldTtls,
}

/// "Restore these N…" from a compare: restricts the plan to those keys.
#[derive(Debug, Clone, Deserialize, TS)]
#[ts(export)]
pub struct CompareRestriction {
    pub compare_id: String,
    /// Empty = every category except only-live.
    pub categories: Vec<CompareCategory>,
    pub search: Option<String>,
    pub type_filter: Option<String>,
}

#[derive(Debug, Clone, Deserialize, TS)]
#[ts(export)]
pub struct RestorePlanRequest {
    pub request_id: String,
    pub snapshot_id: String,
    pub connection_id: String,
    /// `None` = the connection's database. Cluster: always 0.
    pub db: Option<u32>,
    pub conflict: ConflictPolicy,
    pub ttl: TtlPolicy,
    /// Also delete keys in the scope that aren't in the snapshot.
    pub mirror: bool,
    pub field_ttl_fallback: FieldTtlFallback,
    /// DUMP records on an older server / without the module: plan them anyway.
    pub try_dump: bool,
    /// Undo mode: the id of the automatic snapshot being restored (= `snapshot_id`).
    /// Absent markers then become deletions of the keys the operation created.
    pub undo_of: Option<String>,
    pub only: Option<CompareRestriction>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum PlanCategory {
    /// Missing on the target.
    Create,
    /// Exists and differs (overwrite different).
    Overwrite,
    /// Value identical, TTL differs: PEXPIREAT / PERSIST only.
    TtlOnly,
    /// Mirror: in scope live but not in the snapshot. Undo: created by the operation.
    Delete,
    /// Never written.
    Identical,
    /// Exists (missing only).
    Skip,
    /// The original expiry has passed.
    Expired,
    NotRestorable,
}

impl PlanCategory {
    pub fn writes(self) -> bool {
        matches!(
            self,
            PlanCategory::Create | PlanCategory::Overwrite | PlanCategory::TtlOnly | PlanCategory::Delete
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, TS, Default)]
#[ts(export)]
pub struct CategoryCount {
    pub total: f64,
    /// Selected for the run (write categories only; 0 for the others).
    pub selected: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, TS, Default)]
#[ts(export)]
pub struct RestoreCounts {
    pub create: CategoryCount,
    pub overwrite: CategoryCount,
    pub ttl_only: CategoryCount,
    pub delete: CategoryCount,
    pub identical: CategoryCount,
    pub skip: CategoryCount,
    pub expired: CategoryCount,
    pub not_restorable: CategoryCount,
    /// Keys in the plan (every category).
    pub total: f64,
    /// Selected writes (create + overwrite + ttl only + delete).
    pub selected: f64,
    /// What a run reports as planned: selected writes + the info categories.
    pub planned: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[ts(export)]
pub enum PlanNote {
    /// Restored without its hash-field TTLs (target < 7.4, "Restore without field TTLs").
    FieldTtlsDropped,
    /// ENTRIESREAD / ENTRIESADDED / MAXDELETEDID left out (target < 7.0).
    StreamMetaDropped,
    /// DUMP record planned with "Try anyway" (or the target version is unknown).
    DumpMayFail,
    /// Undo of a TTL change: the key's original expiry has passed since,
    /// so without the change it would be gone; Undo deletes it.
    ExpiredSinceChange,
    NotRestorable {
        reason: String,
    },
}

#[derive(Debug, Clone, Serialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[ts(export)]
pub enum RestoreWarning {
    /// Hashes with field TTLs on a target < 7.4 (see `field_ttl_fallback`).
    FieldTtlsUnsupported {
        keys: f64,
        target_version: Option<String>,
    },
    /// Streams whose ENTRIESREAD / ENTRIESADDED / MAXDELETEDID are dropped (target < 7.0).
    StreamMetaDropped {
        keys: f64,
    },
    /// Pending entries and consumers are never restored (counts only).
    StreamPending {
        key: Blob,
        pending: f64,
        consumers: f64,
    },
    /// DUMP records that can't be restored here, with the engine's reason.
    DumpNotRestorable {
        keys: f64,
        reason: String,
    },
    /// DUMP records planned with "Try anyway" (or unknown target version).
    DumpMayFail {
        keys: f64,
    },
    /// RESTORE is forbidden for this user by ACL (command catalog).
    RestoreForbidden {
        keys: f64,
    },
    ClusterTarget,
    /// The snapshot is not complete; only captured keys are in the plan.
    SnapshotNotComplete {
        state: SnapshotState,
    },
    /// Keys whose original expiry has passed.
    Expired {
        keys: f64,
    },
    /// Undo: keys whose TTL the change altered and whose original expiry has
    /// passed since; Undo deletes them (see `PlanNote::ExpiredSinceChange`).
    UndoExpired {
        keys: f64,
    },
    /// Keys the target refused to read while planning (in "not restorable here").
    ReadFailed {
        keys: f64,
        message: String,
    },
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct RestorePlan {
    pub plan_id: String,
    pub snapshot_id: String,
    pub target: TargetInfo,
    pub conflict: ConflictPolicy,
    pub ttl: TtlPolicy,
    pub mirror: bool,
    pub undo: bool,
    pub counts: RestoreCounts,
    pub warnings: Vec<RestoreWarning>,
    pub mirror_allowed: bool,
    pub mirror_reason: Option<String>,
    /// The plan was restricted to the keys of a compare.
    pub restricted_to: Option<f64>,
    pub duration_ms: f64,
}

#[derive(Debug, Clone, Deserialize, TS)]
#[ts(export)]
pub struct RestorePlanKeysRequest {
    pub plan_id: String,
    /// `None` or empty = every category.
    pub categories: Option<Vec<PlanCategory>>,
    pub search: Option<String>,
    pub type_filter: Option<String>,
    pub offset: u32,
    pub limit: u32,
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct PlanRow {
    pub key: Blob,
    pub category: PlanCategory,
    /// Snapshot type (live type for deletions); `none` for absent markers.
    pub key_type: String,
    /// Write categories: the TTL the key gets under the policy, from now (ms);
    /// `None` = no expiry. Always `None` for deletions and info rows.
    pub ttl_after_ms: Option<f64>,
    pub selected: bool,
    pub note: Option<PlanNote>,
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct RestorePlanKeysPage {
    pub matching: f64,
    pub rows: Vec<PlanRow>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum SelectOp {
    Select,
    Deselect,
}

#[derive(Debug, Clone, Deserialize, TS, Default)]
#[ts(export)]
pub struct RestoreSelectFilter {
    #[serde(default)]
    pub categories: Option<Vec<PlanCategory>>,
    #[serde(default)]
    pub search: Option<String>,
    #[serde(default)]
    pub type_filter: Option<String>,
    /// Exact keys (rows' checkboxes).
    #[serde(default)]
    pub keys: Option<Vec<Arg>>,
}

#[derive(Debug, Clone, Deserialize, TS)]
#[ts(export)]
pub struct RestoreSelectRequest {
    pub plan_id: String,
    pub op: SelectOp,
    pub filter: RestoreSelectFilter,
}

#[derive(Debug, Clone, Deserialize, TS)]
#[ts(export)]
pub struct RestoreRunRequest {
    pub request_id: String,
    pub connection_id: String,
    pub plan_id: String,
    /// The undo copy saved for this plan by `undo_capture` (source `restore_plan`).
    pub undo_snapshot_id: Option<String>,
    /// Required when the selection changes existing keys (overwrite, TTL only,
    /// delete) and no undo copy is passed: "Continue without undo" or undo off.
    #[serde(default)]
    pub accept_unavailable: bool,
    /// Production target: the typed number of selected keys (writes + deletes).
    #[serde(default)]
    pub confirmed_keys: Option<f64>,
    /// Mirror with deletions: the typed number of keys it deletes (any environment).
    #[serde(default)]
    pub confirmed_deletes: Option<f64>,
    /// Keys per batch (default 100, 1 … 1,000).
    pub batch_size: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, TS, Default)]
#[ts(export)]
pub struct DroppedCounts {
    /// Keys restored without their field TTLs.
    pub field_ttls: f64,
    /// Streams restored without ENTRIESREAD / ENTRIESADDED / MAXDELETEDID.
    pub stream_meta: f64,
    /// Stream groups that had pending entries (not restored).
    pub pending_groups: f64,
}

/// Every planned key is counted once; the numbers sum to `planned`.
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct RestoreReport {
    pub planned: f64,
    pub created: f64,
    pub overwritten: f64,
    pub ttl_updated: f64,
    pub deleted: f64,
    /// TTL-only or delete keys that were already gone at the run.
    pub already_gone: f64,
    pub identical: f64,
    /// Existed at the preview (missing only).
    pub skipped: f64,
    /// Created by someone else between preview and run (RENAMENX refused).
    pub skipped_created_after_preview: f64,
    /// Expired since capture (at the preview, or by the time of the write).
    pub expired: f64,
    pub not_restorable: f64,
    pub failed: f64,
    /// Lost after sending (connection, timeout): may or may not have changed.
    pub outcome_unknown: f64,
    pub not_attempted: f64,
    /// First 50 failures with the server's error.
    pub failures: Vec<crate::bulk::BulkFailure>,
    pub stopped: bool,
    /// The run ended early (NOPERM, connection lost, …).
    pub aborted: Option<crate::error::EngineError>,
    pub dropped: DroppedCounts,
    pub undo_snapshot_id: Option<String>,
    pub duration_ms: f64,
}

impl RestoreReport {
    pub fn accounted(&self) -> f64 {
        self.created
            + self.overwritten
            + self.ttl_updated
            + self.deleted
            + self.already_gone
            + self.identical
            + self.skipped
            + self.skipped_created_after_preview
            + self.expired
            + self.not_restorable
            + self.failed
            + self.outcome_unknown
            + self.not_attempted
    }
}

// ------------------------------------------------------------------ undo

#[derive(Debug, Clone, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[ts(export)]
pub enum UndoSource {
    /// Before `bulk_run`: the plan's exact key list (TTL-only records for Set / Remove TTL).
    BulkPlan {
        plan_id: String,
        action: crate::bulk::BulkAction,
    },
    /// Before `restore_run`: the selected overwrite / TTL-only / delete keys,
    /// plus absent markers for the keys it creates.
    RestorePlan { plan_id: String },
    /// Before a single-key delete.
    Keys { keys: Vec<Arg> },
}

#[derive(Debug, Clone, Deserialize, TS)]
#[ts(export)]
pub struct UndoCaptureRequest {
    pub request_id: String,
    pub connection_id: String,
    /// `keys` source only (plans carry their own database).
    pub db: Option<u32>,
    pub source: UndoSource,
    /// e.g. "bulk delete of `user:*` — 1,204 keys"; the snapshot is named "Before <label>".
    pub operation_label: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum UndoUnavailableReason {
    /// Automatic undo copies are off (Settings).
    Disabled,
    TooManyKeys,
    TooLarge,
    /// Some keys could not be saved (e.g. NOPERM).
    Incomplete,
    WriteFailed,
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct UndoUnavailable {
    pub reason: UndoUnavailableReason,
    /// Keys the copy would hold.
    pub keys: f64,
    pub limit_keys: f64,
    pub limit_bytes: f64,
    /// `incomplete`: keys not saved, by reason.
    pub skipped: SkippedCounts,
    pub message: String,
}

/// Either the saved undo copy or why there is none (nothing is kept then).
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct UndoCaptureResult {
    pub snapshot: Option<SnapshotSummary>,
    pub unavailable: Option<UndoUnavailable>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_precedence_follows_g8() {
        let mut c = Completeness {
            key_list_complete: true,
            ..Default::default()
        };
        assert_eq!(c.state(), SnapshotState::Complete);
        c.skipped.forbidden = 1.0;
        assert_eq!(c.state(), SnapshotState::Incomplete);
        c.truncated = true;
        assert_eq!(c.state(), SnapshotState::Truncated);
        c.stopped = true;
        assert_eq!(c.state(), SnapshotState::Stopped);
        let c = Completeness::default();
        assert_eq!(c.state(), SnapshotState::Incomplete, "key list not complete");
    }

    #[test]
    fn limits_and_settings_are_bounded() {
        assert!(SnapshotLimits::default().validate().is_ok());
        let bad = SnapshotLimits {
            max_keys: HARD_MAX_KEYS + 1,
            ..Default::default()
        };
        assert!(bad.validate().is_err());
        let bad = SnapshotLimits {
            page_elements: 999,
            ..Default::default()
        };
        assert!(bad.validate().is_err());
        assert!(AutoSnapshotSettings::default().validate().is_ok());
        let bad = AutoSnapshotSettings {
            keep_bytes: 0.5 * (1u64 << 30) as f64,
            ..Default::default()
        };
        assert!(bad.validate().is_err());
        let bad = AutoSnapshotSettings {
            max_bytes: f64::NAN,
            ..Default::default()
        };
        assert!(bad.validate().is_err());
    }
}
