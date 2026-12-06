//! Snapshots against the Docker fixtures: capture, the viewer and files.
//! Run with: scripts/dev.sh cargo test -p kh-engine --test snapshots
//!
//! Databases used here (and nowhere else): S82 db 8 (SEED-A, read only after
//! seeding), 11, 12, 13, 14, 15; A74 db 9; R62 db 9, 10. Cluster keys use a
//! unique prefix and are deleted at the end.

mod common_topology;

use std::collections::HashMap;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use base64::Engine as _;
use kh_engine::manager::{ExecRequest, PipelineRequest};
use kh_engine::profile::{ConnectionProfile, Secrets};
use kh_engine::snapshot::capture::{CaptureJob, CaptureMode, CaptureSource};
use kh_engine::snapshot::format::{self, chunk_header, Element, IndexEntry, KeyRecord, SnapReader, StreamId};
use kh_engine::snapshot::*;
use kh_engine::topology::NodeTarget;
use kh_engine::value::{Arg, Blob, RValue};
use kh_engine::{Engine, ErrorKind};

const SCRIPT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../scripts/seed-snapshots.sh");

fn env_url(var: &str) -> Option<String> {
    match std::env::var(var) {
        Ok(v) if !v.is_empty() => Some(v),
        _ => {
            assert!(
                std::env::var("KH_REQUIRE_INTEGRATION").is_err(),
                "{var} must be set when KH_REQUIRE_INTEGRATION=1"
            );
            eprintln!("skipping: {var} not set (run via scripts/dev.sh)");
            None
        }
    }
}

fn rid() -> String {
    uuid::Uuid::new_v4().to_string()
}

fn t(s: &str) -> Arg {
    Arg::Text { text: s.into() }
}

fn b(bytes: &[u8]) -> Arg {
    Arg::Bytes {
        b64: base64::engine::general_purpose::STANDARD.encode(bytes),
    }
}

fn tmpdir() -> PathBuf {
    let d = std::env::temp_dir().join(format!("kh-snap-{}", rid()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// Runs scripts/seed-snapshots.sh (SEED-A) against `url`/`db`.
fn seed(url: &str, db: u32, extra: &[&str]) {
    let out = std::process::Command::new("bash")
        .arg(SCRIPT)
        .args(["-u", url, "-n", &db.to_string()])
        .args(extra)
        .output()
        .expect("bash");
    assert!(
        out.status.success(),
        "seed failed: {}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

/// SEED-A (full) in S82 db 8, once per test run; tests only read it afterwards.
fn seeded_s82() -> Option<String> {
    static DONE: OnceLock<String> = OnceLock::new();
    let url = env_url("KH_TEST_REDIS_URL")?;
    Some(
        DONE.get_or_init(|| {
            seed(&url, 8, &["--flush"]);
            url.clone()
        })
        .clone(),
    )
}

async fn connect(e: &Engine, url: &str, db: u32, read_only: bool) -> String {
    let (mut p, pw) = ConnectionProfile::from_uri("snap", url).unwrap();
    p.read_only = read_only;
    p.db = db;
    p.timeouts.command_ms = 60_000;
    e.connect(
        p,
        Secrets {
            password: pw,
            ..Default::default()
        },
    )
    .await
    .unwrap()
    .connection_id
}

async fn run(e: &Engine, c: &str, db: Option<u32>, args: &[Arg]) -> Result<RValue, kh_engine::EngineError> {
    e.exec(ExecRequest {
        request_id: rid(),
        connection_id: c.into(),
        db,
        args: args.to_vec(),
        timeout_ms: None,
        target: None,
    })
    .await
    .map(|r| r.value)
}

async fn cmd(e: &Engine, c: &str, args: &[&str]) -> RValue {
    run(e, c, None, &args.iter().map(|a| t(a)).collect::<Vec<_>>())
        .await
        .unwrap()
}

fn int(v: &RValue) -> i64 {
    match v {
        RValue::Int { v } => v.parse().unwrap(),
        other => panic!("not an int: {other:?}"),
    }
}

fn text(v: &RValue) -> String {
    match v {
        RValue::Bulk { v } => String::from_utf8(Arg::Bytes { b64: v.b64.clone() }.into_bytes().unwrap()).unwrap(),
        RValue::Simple { v } | RValue::Double { v } => v.clone(),
        RValue::Int { v } => v.clone(),
        other => panic!("not text: {other:?}"),
    }
}

fn list(v: &RValue) -> Vec<RValue> {
    match v {
        RValue::Array { items, .. } | RValue::Set { items, .. } => items.clone(),
        RValue::Map { entries, .. } => entries.iter().flat_map(|(k, v)| [k.clone(), v.clone()]).collect(),
        other => panic!("not a list: {other:?}"),
    }
}

async fn capture(
    e: &Engine,
    c: &str,
    db: u32,
    scope: CaptureScope,
    limits: Option<SnapshotLimits>,
    dir: &Path,
) -> SnapshotSummary {
    e.snapshot_capture(
        CaptureRequest {
            request_id: rid(),
            connection_id: c.into(),
            db: Some(db),
            scope,
            name: "test".into(),
            note: Some("from a test".into()),
            limits,
        },
        dir,
    )
    .await
    .unwrap()
}

fn path_of(dir: &Path, s: &SnapshotSummary) -> PathBuf {
    dir.join(&s.file_name)
}

fn reader(p: &Path) -> SnapReader<Cursor<Vec<u8>>> {
    SnapReader::open(Cursor::new(std::fs::read(p).unwrap())).unwrap()
}

fn index(p: &Path) -> Vec<IndexEntry> {
    reader(p).index().unwrap()
}

fn entry<'a>(idx: &'a [IndexEntry], key: &[u8]) -> &'a IndexEntry {
    idx.iter()
        .find(|e| e.key == key)
        .unwrap_or_else(|| panic!("{} not in snapshot", String::from_utf8_lossy(key)))
}

/// Every element of one key.
fn elements(p: &Path, key: &[u8]) -> (KeyRecord, Vec<Element>) {
    let mut r = reader(p);
    let idx = r.index().unwrap();
    let rec = r.key_at(entry(&idx, key).offset).unwrap();
    let mut out = vec![];
    for &c in &rec.chunks {
        let pl = r.chunk_payload(c).unwrap();
        out.extend(chunk_header(&pl).unwrap().elements(0, u64::MAX).unwrap());
    }
    (rec, out)
}

fn bytes_of(els: &[Element]) -> Vec<u8> {
    els.iter()
        .flat_map(|e| match e {
            Element::Bytes(b) => b.clone(),
            _ => panic!("not bytes"),
        })
        .collect()
}

fn no_errors_except(e: &Engine, c: &str, allowed: &[ErrorKind]) {
    for a in e.activity.since(0.0, Some(c), 5000) {
        if let Some(k) = a.error_kind {
            assert!(
                allowed.contains(&k),
                "unexpected error in the activity log: {} → {:?}",
                a.command,
                a.error
            );
        }
    }
}

// ------------------------------------------------------------------ S82

#[tokio::test]
async fn seed_a_whole_db_capture_is_complete_and_exact() {
    let Some(url) = seeded_s82() else { return };
    let e = Engine::new();
    let c = connect(&e, &url, 8, false).await;
    let dir = tmpdir();
    // SEED-A's `ttl:0` lives 2 s after seeding: let it expire first, or it can
    // vanish between DBSIZE and the capture on a slow machine.
    for _ in 0..40 {
        if int(&cmd(&e, &c, &["EXISTS", "ttl:0"]).await) == 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    let dbsize = int(&cmd(&e, &c, &["DBSIZE"]).await);
    let s = capture(&e, &c, 8, CaptureScope::Db, None, &dir).await;
    let p = path_of(&dir, &s);

    // Every key, nothing skipped.
    assert_eq!(s.key_count, dbsize as f64, "{s:?}");
    assert_eq!(s.state, SnapshotState::Complete);
    assert_eq!(s.scope.kind, ScopeKind::Db);
    let info = read_file_info(&p).unwrap();
    assert!(info.summary.completeness.key_list_complete);
    assert_eq!(info.summary.completeness.skipped.total(), 0.0);
    assert_eq!(info.header.clock_basis, ClockBasis::Pexpiretime);
    assert!(info.header.field_ttls);
    assert_eq!(
        info.header.source.server_version.as_deref().map(|v| &v[..3]),
        Some("8.2")
    );

    // The file: valid, user-only, hash as sha256sum prints it.
    let v = format::validate(std::fs::File::open(&p).unwrap(), |_| true).unwrap();
    assert_eq!(v.file_hash, s.file_hash);
    assert_eq!(file_sha256(&p).unwrap(), s.file_hash);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o700);
    }
    let idx = index(&p);

    // Binary key name, byte-identical; binary value.
    let (_, els) = elements(&p, b"\x00\xff\r\n");
    assert_eq!(bytes_of(&els), b"binary name");
    let (_, els) = elements(&p, b"str:bin");
    assert_eq!(bytes_of(&els), (0u8..=255).collect::<Vec<_>>());
    let (_, els) = elements(&p, b"str:empty");
    assert!(bytes_of(&els).is_empty());
    assert_eq!(entry(&idx, b"str:50mib").value_bytes, 50 << 20);

    // Zset scores exact: bits equal what ZSCORE returns.
    let (_, els) = elements(&p, b"z:scores");
    assert_eq!(els.len(), 7);
    for el in &els {
        let Element::Zset { member, score } = el else { panic!() };
        let live = text(
            &run(&e, &c, None, &[t("ZSCORE"), t("z:scores"), b(member)])
                .await
                .unwrap(),
        );
        assert_eq!(score.to_bits(), live.parse::<f64>().unwrap().to_bits(), "{live}");
    }

    // Hash-field TTLs: 3 of 5 fields, equal to HPEXPIRETIME.
    let (_, els) = elements(&p, b"h:fttl");
    let with: Vec<(Vec<u8>, i64)> = els
        .iter()
        .filter_map(|x| match x {
            Element::Hash { field, expiry_ms, .. } => expiry_ms.map(|t| (field.clone(), t)),
            _ => None,
        })
        .collect();
    assert_eq!(with.len(), 3);
    for (f, ms) in with {
        let live = list(
            &run(
                &e,
                &c,
                None,
                &[t("HPEXPIRETIME"), t("h:fttl"), t("FIELDS"), t("1"), b(&f)],
            )
            .await
            .unwrap(),
        );
        assert_eq!(int(&live[0]), ms);
    }
    assert!(entry(&idx, b"h:fttl").flags & format::FLAG_FIELD_TTLS != 0);

    // Paged reads for the 200k-field hash and the 100k list.
    for k in [&b"h:200k"[..], b"l:100k"] {
        let x = entry(&idx, k);
        assert!(
            x.flags & format::FLAG_READ_IN_PAGES != 0,
            "{}",
            String::from_utf8_lossy(k)
        );
        assert_eq!(x.flags & format::FLAG_CHANGED_WHILE_READING, 0);
    }
    assert_eq!(entry(&idx, b"h:200k").elements, 200_000);
    let (_, els) = elements(&p, b"l:100k");
    assert_eq!(els.len(), 100_000);
    assert_eq!(els[99_999], Element::List(b"e100000".to_vec()), "order kept");
    let (_, els) = elements(&p, b"l:dups");
    let got: Vec<&[u8]> = els
        .iter()
        .map(|x| match x {
            Element::List(v) => v.as_slice(),
            _ => panic!(),
        })
        .collect();
    assert_eq!(got, [&b"a"[..], b"a", b"", b"b", b"", b"a"]);

    // Stream with groups metadata: entries in ID order, repeated fields kept.
    let (rec, els) = elements(&p, b"x:groups");
    assert_eq!(els.len(), 997);
    let Element::Stream { id, fields } = &els[0] else {
        panic!()
    };
    assert_eq!(*id, StreamId { ms: 1, seq: 1 });
    assert_eq!(fields.len(), 2);
    let m = rec.stream_meta.unwrap();
    assert_eq!(m.last_id, StreamId { ms: 1000, seq: 1 });
    assert_eq!(m.max_deleted_id, Some(StreamId { ms: 1000, seq: 1 }));
    assert_eq!(m.entries_added, Some(1000));
    assert_eq!(m.groups.len(), 3);
    let g1 = m.groups.iter().find(|g| g.name == b"g1").unwrap();
    // Redis reports entries-read as nil while deleted entries make the counter unknown.
    assert_eq!((g1.pending, g1.consumers, g1.entries_read), (10, 2, None));
    let g2 = m.groups.iter().find(|g| g.name == b"g2").unwrap();
    assert_eq!(g2.last_delivered, StreamId { ms: 1000, seq: 1 });

    // TTL: absolute expiry = PEXPIRETIME; no TTL stays none.
    for i in [300, 500, 999] {
        let k = format!("ttl:{i}");
        let x = entry(&idx, k.as_bytes());
        let live = int(&cmd(&e, &c, &["PEXPIRETIME", &k]).await);
        assert_eq!(x.expiry_ms, Some(live), "{k}");
        assert!(x.pttl_ms > 0);
    }
    let x = entry(&idx, b"ttl:none:7");
    assert_eq!((x.expiry_ms, x.pttl_ms), (None, -1));

    // Module types as DUMP records.
    for (k, ty, module) in [
        (&b"j:doc"[..], "ReJSON-RL", "ReJSON"),
        (b"bf:filter", "MBbloom--", "bf"),
        (b"ts:series", "TSDB-TYPE", "timeseries"),
    ] {
        let (rec, els) = elements(&p, k);
        assert_eq!(rec.head.record, RecordKind::Dump);
        assert_eq!(rec.head.key_type, ty);
        assert_eq!(rec.head.module.as_deref(), Some(module));
        assert!(rec.head.module_version.is_some());
        assert!(rec.head.source_version.as_deref().unwrap().starts_with("8.2"));
        let payload = bytes_of(&els);
        let live = run(&e, &c, None, &[t("DUMP"), b(k)]).await.unwrap();
        let RValue::Bulk { v } = live else { panic!() };
        assert_eq!(payload.len(), v.len, "DUMP payload length");
    }
    no_errors_except(&e, &c, &[]);
    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test]
async fn pattern_and_key_scopes_escape_globs_and_keep_bytes() {
    let Some(url) = seeded_s82() else { return };
    let e = Engine::new();
    let c = connect(&e, &url, 8, false).await;
    let dir = tmpdir();
    let pat = |p: &str, tf: Option<&str>| CaptureScope::Pattern {
        pattern: t(p),
        type_filter: tf.map(str::to_owned),
    };
    // Folder user: → user:*; the escaped names match only themselves.
    let s = capture(&e, &c, 8, pat("user:*", None), None, &dir).await;
    assert_eq!(s.key_count, 10_002.0);
    let idx = index(&path_of(&dir, &s));
    entry(&idx, b"user:[x]");
    entry(&idx, b"user:a*b");
    let s = capture(&e, &c, 8, pat("user:\\[x\\]", None), None, &dir).await;
    assert_eq!(
        index(&path_of(&dir, &s))
            .iter()
            .map(|x| x.key.clone())
            .collect::<Vec<_>>(),
        [b"user:[x]".to_vec()]
    );
    let s = capture(&e, &c, 8, pat("user:a\\*b", None), None, &dir).await;
    assert_eq!(s.key_count, 1.0);
    assert_eq!(s.scope.pattern.as_ref().unwrap().len, 9);
    // Type filter.
    let s = capture(&e, &c, 8, pat("user:*", Some("hash")), None, &dir).await;
    assert_eq!(s.key_count, 2000.0);
    assert!(index(&path_of(&dir, &s)).iter().all(|x| x.key_type == "hash"));
    // Single binary key.
    let s = capture(
        &e,
        &c,
        8,
        CaptureScope::Key {
            key: b(b"\x00\xff\r\n"),
        },
        None,
        &dir,
    )
    .await;
    assert_eq!((s.key_count, s.state), (1.0, SnapshotState::Complete));
    assert_eq!(
        s.scope.key.as_ref().unwrap().b64,
        Blob::from_bytes(b"\x00\xff\r\n", 99).b64
    );
    assert_eq!(index(&path_of(&dir, &s))[0].key, b"\x00\xff\r\n");
    // A single key that doesn't exist: an empty, complete snapshot with it counted as vanished.
    let s = capture(&e, &c, 8, CaptureScope::Key { key: t("no:such:key") }, None, &dir).await;
    assert_eq!(s.key_count, 0.0);
    let info = read_file_info(&path_of(&dir, &s)).unwrap();
    assert_eq!(info.summary.completeness.vanished, 1.0);
    // Empty pattern and empty name are refused.
    let err = e
        .snapshot_capture(
            CaptureRequest {
                request_id: rid(),
                connection_id: c.clone(),
                db: Some(8),
                scope: pat("", None),
                name: "x".into(),
                note: None,
                limits: None,
            },
            &dir,
        )
        .await
        .unwrap_err();
    assert_eq!(err.kind, ErrorKind::InvalidInput);
    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test]
async fn viewer_lists_searches_and_pages_values() {
    let Some(url) = seeded_s82() else { return };
    let e = Engine::new();
    let c = connect(&e, &url, 8, false).await;
    let dir = tmpdir();
    let s = capture(&e, &c, 8, CaptureScope::Db, None, &dir).await;
    let p = path_of(&dir, &s);
    let keys = |search: Option<&str>, tf: Option<&str>, offset: u32, limit: u32| SnapshotKeysRequest {
        snapshot_id: s.id.clone(),
        search: search.map(str::to_owned),
        type_filter: tf.map(str::to_owned),
        skipped: false,
        offset,
        limit,
    };
    let page = e.library.snapshot_keys(&p, &keys(None, None, 0, 500)).unwrap();
    assert_eq!(
        (page.total, page.matching, page.rows.len()),
        (s.key_count, s.key_count, 500)
    );
    assert_eq!(
        page.rows[0].key.b64,
        Blob::from_bytes(b"\x00\xff\r\n", 9).b64,
        "sorted by bytes"
    );
    // Contains vs glob, as the key browser.
    let page = e
        .library
        .snapshot_keys(&p, &keys(Some("ttl:none:99"), None, 0, 100))
        .unwrap();
    assert_eq!(page.matching, 11.0); // 99, 990 … 999
    let page = e
        .library
        .snapshot_keys(&p, &keys(Some("user:\\[x\\]"), None, 0, 100))
        .unwrap();
    assert_eq!(page.matching, 1.0);
    let page = e
        .library
        .snapshot_keys(&p, &keys(None, Some("module"), 0, 100))
        .unwrap();
    assert_eq!(page.matching, 3.0);
    assert!(page
        .rows
        .iter()
        .all(|r| r.record == RecordKind::Dump && r.module.is_some()));
    let page = e
        .library
        .snapshot_keys(&p, &keys(Some("ttl:1*"), Some("string"), 50, 50))
        .unwrap();
    assert_eq!((page.matching, page.rows.len()), (111.0, 50)); // ttl:1, ttl:10…19, ttl:100…199
    let row = &e
        .library
        .snapshot_keys(&p, &keys(Some("h:200k"), None, 0, 1))
        .unwrap()
        .rows[0];
    assert!(row.flags.read_in_pages && !row.flags.field_ttls);
    assert_eq!(row.len, Some(200_000.0));

    // Values in pages, with the key browser's limits.
    let val = |key: &[u8], cursor: Option<String>, limit: u32, max: u32| SnapshotValueRequest {
        snapshot_id: s.id.clone(),
        key: b(key),
        cursor,
        limit,
        max_bytes: max,
    };
    let v = e.library.snapshot_value(&p, &val(b"h:200k", None, 200, 1024)).unwrap();
    let kh_engine::keyspace::KeyValue::Hash { entries, next } = &v.details.value else {
        panic!()
    };
    assert_eq!(entries.len(), 200);
    assert_eq!(next.as_deref(), Some("200"));
    let v2 = e
        .library
        .snapshot_value(&p, &val(b"h:200k", Some("199900".into()), 200, 1024))
        .unwrap();
    let kh_engine::keyspace::KeyValue::Hash { entries, next } = &v2.details.value else {
        panic!()
    };
    assert_eq!((entries.len(), next.clone()), (100, None));
    let v = e.library.snapshot_value(&p, &val(b"str:1mib", None, 1, 1000)).unwrap();
    let kh_engine::keyspace::KeyValue::String { value } = &v.details.value else {
        panic!()
    };
    assert!(value.truncated && value.len == 1 << 20);
    let v = e.library.snapshot_value(&p, &val(b"z:scores", None, 100, 100)).unwrap();
    let kh_engine::keyspace::KeyValue::Zset { members, .. } = &v.details.value else {
        panic!()
    };
    let scores: HashMap<String, String> = members
        .iter()
        .map(|(m, s)| {
            (
                String::from_utf8(Arg::Bytes { b64: m.b64.clone() }.into_bytes().unwrap()).unwrap(),
                s.clone(),
            )
        })
        .collect();
    assert_eq!(scores["pinf"], "inf");
    assert_eq!(scores["big"], "9007199254740992");
    assert_eq!(scores["tenth"], "0.1");
    let v = e.library.snapshot_value(&p, &val(b"h:fttl", None, 10, 100)).unwrap();
    assert_eq!(v.field_expiries.as_ref().unwrap().len(), 3);
    let v = e.library.snapshot_value(&p, &val(b"x:groups", None, 10, 100)).unwrap();
    let meta = v.stream_meta.unwrap();
    assert_eq!((meta.groups.len(), meta.max_deleted_id.as_deref()), (3, Some("1000-1")));
    let v = e.library.snapshot_value(&p, &val(b"j:doc", None, 10, 100)).unwrap();
    assert_eq!(v.dump.as_ref().unwrap().module.as_deref(), Some("ReJSON"));
    assert!(e.library.snapshot_value(&p, &val(b"nope", None, 10, 100)).is_err());
    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test]
async fn exports_resp_ndjson_khsnap_and_import_validation() {
    let Some(url) = seeded_s82() else { return };
    let Some(url6) = env_url("KH_TEST_REDIS6_URL") else {
        return;
    };
    let e = Engine::new();
    let c = connect(&e, &url, 8, false).await;
    let dir = tmpdir();
    let s = capture(&e, &c, 8, CaptureScope::Db, None, &dir).await;
    let src = path_of(&dir, &s);
    let out = tmpdir();

    // .khsnap: an exact copy.
    let r = e
        .library
        .snapshot_export(
            &rid(),
            src.clone(),
            out.join("copy.khsnap"),
            ExportFormat::Khsnap,
            None,
            Some(s.file_hash.clone()),
        )
        .await
        .unwrap();
    assert_eq!(r.sha256_matches, Some(true));
    assert_eq!(file_sha256(&out.join("copy.khsnap")).unwrap(), s.file_hash);
    assert_eq!(r.file_name, "copy.khsnap");

    // RESP for 6.2 → redis-cli --pipe into R62 db 10: 0 errors.
    let r = e
        .library
        .snapshot_export(
            &rid(),
            src.clone(),
            out.join("seed.resp"),
            ExportFormat::Resp,
            Some(RespLevel::R62),
            None,
        )
        .await
        .unwrap();
    let reasons: HashMap<OmitReason, f64> = r.counts_by_reason.iter().cloned().collect();
    assert_eq!(reasons.get(&OmitReason::ModuleKey), Some(&3.0));
    assert_eq!(reasons.get(&OmitReason::FieldTtlsDropped), Some(&1.0));
    assert_eq!(reasons.get(&OmitReason::StreamMetaDropped), Some(&1.0));
    assert_eq!(
        r.keys,
        s.key_count - 3.0 - reasons.get(&OmitReason::Expired).copied().unwrap_or(0.0)
    );
    let r6 = Engine::new();
    let c6 = connect(&r6, &url6, 10, false).await;
    cmd(&r6, &c6, &["FLUSHDB"]).await;
    let pipe = |u: &str, db: &str, file: &Path| {
        let o = std::process::Command::new("bash")
            .arg("-c")
            .arg(format!(
                "redis-cli --no-auth-warning -u '{u}' -n {db} --pipe < '{}'",
                file.display()
            ))
            .output()
            .unwrap();
        String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr)
    };
    let said = pipe(&url6, "10", &out.join("seed.resp"));
    assert!(said.contains("errors: 0"), "{said}");
    for k in ["h:small", "l:dups", "s:bin", "str:bin", "h:fttl"] {
        let a = run(&e, &c, None, &[t("DUMP"), t(k)]).await.unwrap();
        let ty = text(&cmd(&r6, &c6, &["TYPE", k]).await);
        assert_ne!(ty, "none", "{k} restored on 6.2");
        drop(a);
    }
    let hs = |x: &RValue| {
        let mut v: Vec<String> = list(x).iter().map(text).collect();
        v.sort();
        v
    };
    assert_eq!(
        hs(&cmd(&r6, &c6, &["HGETALL", "h:small"]).await),
        hs(&cmd(&e, &c, &["HGETALL", "h:small"]).await)
    );
    assert_eq!(
        list(&cmd(&r6, &c6, &["LRANGE", "l:dups", "0", "-1"]).await)
            .iter()
            .map(text)
            .collect::<Vec<_>>(),
        ["a", "a", "", "b", "", "a"]
    );
    for m in ["pinf", "ninf", "zero", "negzero", "tiny", "big", "tenth"] {
        let a = text(&cmd(&e, &c, &["ZSCORE", "z:scores", m]).await);
        let z = text(&cmd(&r6, &c6, &["ZSCORE", "z:scores", m]).await);
        assert_eq!(
            a.parse::<f64>().unwrap().to_bits(),
            z.parse::<f64>().unwrap().to_bits(),
            "{m}: {a} vs {z}"
        );
    }
    assert_eq!(int(&cmd(&r6, &c6, &["XLEN", "x:groups"]).await), 997);
    assert_eq!(list(&cmd(&r6, &c6, &["XINFO", "GROUPS", "x:groups"]).await).len(), 3);
    let bin = run(&r6, &c6, None, &[t("GET"), b(b"\x00\xff\r\n")]).await.unwrap();
    assert_eq!(text(&bin), "binary name");
    let ttl = int(&cmd(&r6, &c6, &["PTTL", "ttl:999"]).await);
    assert!(ttl > 2_000_000_000, "PEXPIREAT kept the absolute expiry: {ttl}");
    cmd(&r6, &c6, &["FLUSHDB"]).await;

    // RESP "same version" → S82 db 11: field TTLs, stream metadata and module keys too.
    let r = e
        .library
        .snapshot_export(
            &rid(),
            src.clone(),
            out.join("same.resp"),
            ExportFormat::Resp,
            Some(RespLevel::Same),
            None,
        )
        .await
        .unwrap();
    assert!(!r.counts_by_reason.iter().any(|(k, _)| *k == OmitReason::ModuleKey));
    let c11 = connect(&e, &url, 11, false).await;
    cmd(&e, &c11, &["FLUSHDB"]).await;
    let said = pipe(&url, "11", &out.join("same.resp"));
    assert!(said.contains("errors: 0"), "{said}");
    for f in ["a", "b", "c", "d"] {
        let a = list(&cmd(&e, &c, &["HPEXPIRETIME", "h:fttl", "FIELDS", "1", f]).await);
        let z = list(&cmd(&e, &c11, &["HPEXPIRETIME", "h:fttl", "FIELDS", "1", f]).await);
        assert_eq!(int(&a[0]), int(&z[0]), "field {f}");
    }
    assert_eq!(
        text(&cmd(&e, &c11, &["JSON.GET", "j:doc"]).await),
        text(&cmd(&e, &c, &["JSON.GET", "j:doc"]).await)
    );
    let info = list(&cmd(&e, &c11, &["XINFO", "STREAM", "x:groups"]).await);
    let get = |name: &str| {
        let i = info
            .iter()
            .position(|x| matches!(x, RValue::Bulk { .. } | RValue::Simple { .. }) && text(x) == name)
            .unwrap();
        info[i + 1].clone()
    };
    assert_eq!(int(&get("entries-added")), 1000);
    assert_eq!(text(&get("max-deleted-entry-id")), "1000-1");
    assert_eq!(int(&cmd(&e, &c11, &["DBSIZE"]).await) as f64, r.keys);
    cmd(&e, &c11, &["FLUSHDB"]).await;

    // NDJSON: every line parses; binary as $b64; trailer hash.
    let r = e
        .library
        .snapshot_export(
            &rid(),
            src.clone(),
            out.join("seed.ndjson"),
            ExportFormat::Ndjson,
            None,
            None,
        )
        .await
        .unwrap();
    let raw = std::fs::read(out.join("seed.ndjson")).unwrap();
    let lines: Vec<&[u8]> = raw.split(|&c| c == b'\n').filter(|l| !l.is_empty()).collect();
    assert_eq!(lines.len() as f64, r.keys + 2.0);
    let mut found_bin = false;
    for l in &lines {
        let v: serde_json::Value =
            serde_json::from_slice(l).unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(l)));
        if let Some(b) = v["key"]["$b64"].as_str() {
            if base64::engine::general_purpose::STANDARD.decode(b).unwrap() == b"\x00\xff\r\n" {
                found_bin = true;
            }
        }
    }
    assert!(found_bin);
    let head: serde_json::Value = serde_json::from_slice(lines[0]).unwrap();
    assert_eq!(head["format"], "keyharbor.snapshot.ndjson");
    let trailer: serde_json::Value = serde_json::from_slice(lines.last().unwrap()).unwrap();
    let before = raw.len() - lines.last().unwrap().len() - 1;
    use sha2::Digest;
    assert_eq!(
        trailer["trailer"]["sha256"],
        hex::encode(sha2::Sha256::digest(&raw[..before]))
    );
    let zline = lines
        .iter()
        .map(|l| serde_json::from_slice::<serde_json::Value>(l).unwrap())
        .find(|v| v["key"] == "z:scores")
        .unwrap();
    assert!(zline["value"]
        .as_array()
        .unwrap()
        .iter()
        .any(|p| p[0] == "tenth" && p[1] == "0.1"));
    assert!(zline["value"]
        .as_array()
        .unwrap()
        .iter()
        .any(|p| p[0] == "pinf" && p[1] == "inf"));

    // Import validation: flipped byte, truncation, newer major.
    let good = std::fs::read(&src).unwrap();
    let check = |name: &str, bytes: Vec<u8>| {
        let f = out.join(name);
        std::fs::write(&f, bytes).unwrap();
        f
    };
    let v = e.library.snapshot_validate(&rid(), src.clone()).await.unwrap();
    assert_eq!(
        (v.file_hash.clone(), v.key_records as f64),
        (s.file_hash.clone(), s.key_count)
    );
    let mut flipped = good.clone();
    flipped[good.len() / 2] ^= 0x10;
    let err = e
        .library
        .snapshot_validate(&rid(), check("flip.khsnap", flipped))
        .await
        .unwrap_err();
    assert_eq!(err.code.as_deref(), Some("SNAP_INTEGRITY"));
    assert!(err.message.to_lowercase().contains("integrity check failed"));
    assert_eq!(
        kh_engine::snapshot::export::refusal_of(&err).unwrap().code,
        ImportRefusalCode::Integrity
    );
    let err = e
        .library
        .snapshot_validate(&rid(), check("cut.khsnap", good[..good.len() - 1024].to_vec()))
        .await
        .unwrap_err();
    assert_eq!(err.code.as_deref(), Some("SNAP_INCOMPLETE"));
    assert!(err.message.contains("file is incomplete"));
    let mut newer = good.clone();
    newer[8] = 2;
    newer[10] = 1;
    let err = e
        .library
        .snapshot_validate(&rid(), check("new.khsnap", newer))
        .await
        .unwrap_err();
    assert_eq!(err.code.as_deref(), Some("SNAP_NEWER_MAJOR"));
    assert!(
        err.message.contains("made by a newer KeyHarbor (format 2.1)"),
        "{}",
        err.message
    );
    std::fs::remove_dir_all(dir).ok();
    std::fs::remove_dir_all(out).ok();
}

#[tokio::test]
async fn read_only_connection_captures_and_disk_check_cleans_up() {
    let Some(url) = seeded_s82() else { return };
    let e = Engine::new();
    let ro = connect(&e, &url, 8, true).await;
    let dir = tmpdir();
    let s = capture(&e, &ro, 8, CaptureScope::Db, None, &dir).await;
    assert_eq!(s.state, SnapshotState::Complete);
    no_errors_except(&e, &ro, &[]);

    // Not enough free space: refused, nothing left behind.
    e.set_snapshot_min_free_bytes(u64::MAX);
    let dir2 = tmpdir();
    let err = e
        .snapshot_capture(
            CaptureRequest {
                request_id: rid(),
                connection_id: ro.clone(),
                db: Some(8),
                scope: CaptureScope::Db,
                name: "x".into(),
                note: None,
                limits: None,
            },
            &dir2,
        )
        .await
        .unwrap_err();
    assert_eq!(err.code.as_deref(), Some("SNAP_DISK_FULL"));
    assert!(err.message.contains("Not enough free disk space"), "{}", err.message);
    assert_eq!(std::fs::read_dir(&dir2).unwrap().count(), 0);
    std::fs::remove_dir_all(dir).ok();
    std::fs::remove_dir_all(dir2).ok();
}

#[tokio::test]
async fn acl_user_without_dump_lists_module_keys_as_forbidden() {
    let Some(url) = seeded_s82() else { return };
    let e = Engine::new();
    let admin = connect(&e, &url, 8, false).await;
    let user = format!("kh-nodump-{}", &rid()[..8]);
    cmd(
        &e,
        &admin,
        &[
            "ACL",
            "SETUSER",
            &user,
            "on",
            ">nodump-pw",
            "~*",
            "&*",
            "+@all",
            "-dump",
        ],
    )
    .await;
    let host = url.trim_start_matches("redis://");
    let c = connect(&e, &format!("redis://{user}:nodump-pw@{host}"), 8, false).await;
    let dir = tmpdir();
    let s = capture(&e, &c, 8, CaptureScope::Db, None, &dir).await;
    cmd(&e, &admin, &["ACL", "DELUSER", &user]).await;
    assert_eq!(s.state, SnapshotState::Incomplete);
    let info = read_file_info(&path_of(&dir, &s)).unwrap();
    assert_eq!(
        info.summary.completeness.skipped.forbidden, 3.0,
        "{:?}",
        info.summary.completeness
    );
    let page = e
        .library
        .snapshot_keys(
            &path_of(&dir, &s),
            &SnapshotKeysRequest {
                snapshot_id: s.id.clone(),
                search: None,
                type_filter: None,
                skipped: true,
                offset: 0,
                limit: 10,
            },
        )
        .unwrap();
    let names: Vec<String> = page
        .rows
        .iter()
        .map(|r| String::from_utf8(Arg::Bytes { b64: r.key.b64.clone() }.into_bytes().unwrap()).unwrap())
        .collect();
    assert_eq!(names, ["bf:filter", "j:doc", "ts:series"]);
    assert!(page
        .rows
        .iter()
        .all(|r| r.skipped_reason == Some(SkipReason::Forbidden)));
    let idx = index(&path_of(&dir, &s));
    entry(&idx, b"h:200k");
    std::fs::remove_dir_all(dir).ok();
}

/// Keys deleted during the value phase are `vanished`, not errors.
#[tokio::test]
async fn keys_deleted_while_values_are_read_are_vanished() {
    let Some(url) = env_url("KH_TEST_REDIS_URL") else {
        return;
    };
    let e = Arc::new(Engine::new());
    let c = connect(&e, &url, 12, false).await;
    cmd(&e, &c, &["FLUSHDB"]).await;
    for chunk in (0..50_000).collect::<Vec<_>>().chunks(2000) {
        e.pipeline(PipelineRequest {
            request_id: rid(),
            connection_id: c.clone(),
            db: None,
            commands: chunk
                .iter()
                .map(|i| vec![t("SET"), t(&format!("v:{i}")), t("x")])
                .collect(),
            timeout_ms: None,
        })
        .await
        .unwrap();
    }
    let dir = tmpdir();
    let id = rid();
    let job = {
        let (e, c, dir, id) = (e.clone(), c.clone(), dir.clone(), id.clone());
        tokio::spawn(async move {
            e.snapshot_capture(
                CaptureRequest {
                    request_id: id,
                    connection_id: c,
                    db: Some(12),
                    scope: CaptureScope::Db,
                    name: "vanish".into(),
                    note: None,
                    limits: None,
                },
                &dir,
            )
            .await
        })
    };
    let other = connect(&e, &url, 12, false).await;
    let mut deleted = false;
    for _ in 0..20_000 {
        if e.snapshot_progress(&id).is_some_and(|p| p.phase == JobPhase::Reading) {
            let mut args = vec![t("DEL")];
            args.extend((0..100).map(|i| t(&format!("v:{}", i * 499))));
            assert_eq!(int(&run(&e, &other, None, &args).await.unwrap()), 100);
            deleted = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    assert!(deleted, "never saw the value phase");
    let s = job.await.unwrap().unwrap();
    let info = read_file_info(&path_of(&dir, &s)).unwrap();
    let comp = info.summary.completeness;
    assert_eq!(comp.captured + comp.vanished, 50_000.0, "{comp:?}");
    assert!(comp.vanished >= 50.0 && comp.vanished <= 100.0, "{comp:?}");
    assert_eq!(
        s.state,
        SnapshotState::Complete,
        "vanished keys don't make it incomplete"
    );
    cmd(&e, &c, &["FLUSHDB"]).await;
    std::fs::remove_dir_all(dir).ok();
}

/// Stop between batches keeps a Stopped snapshot; Stop while the
/// key list is collected saves nothing.
#[tokio::test]
async fn stop_keeps_what_was_read_and_stop_while_listing_saves_nothing() {
    let Some(url) = env_url("KH_TEST_REDIS_URL") else {
        return;
    };
    let e = Arc::new(Engine::new());
    let c = connect(&e, &url, 13, false).await;
    cmd(&e, &c, &["FLUSHDB"]).await;
    for chunk in (0..60_000).collect::<Vec<_>>().chunks(2000) {
        e.pipeline(PipelineRequest {
            request_id: rid(),
            connection_id: c.clone(),
            db: None,
            commands: chunk
                .iter()
                .map(|i| vec![t("HSET"), t(&format!("s:{i}")), t("f"), t("v"), t("g"), t("w")])
                .collect(),
            timeout_ms: None,
        })
        .await
        .unwrap();
    }
    let dir = tmpdir();
    let start = |phase: JobPhase| {
        let (e, c, dir) = (e.clone(), c.clone(), dir.clone());
        let id = rid();
        let job = {
            let id = id.clone();
            tokio::spawn(async move {
                e.snapshot_capture(
                    CaptureRequest {
                        request_id: id,
                        connection_id: c,
                        db: Some(13),
                        scope: CaptureScope::Db,
                        name: "stop".into(),
                        note: None,
                        limits: None,
                    },
                    &dir,
                )
                .await
            })
        };
        (id, job, phase)
    };
    // During reading.
    let (id, job, phase) = start(JobPhase::Reading);
    let mut stopped = false;
    for _ in 0..30_000 {
        if e.snapshot_progress(&id)
            .is_some_and(|p| p.phase == phase && p.count > 0.0)
        {
            assert!(e.cancel(&id));
            stopped = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    assert!(stopped);
    let s = job.await.unwrap().unwrap();
    assert_eq!(s.state, SnapshotState::Stopped);
    assert!(s.key_count > 0.0 && s.key_count < 60_000.0, "{s:?}");
    assert_eq!(s.planned_keys, 60_000.0);
    let info = read_file_info(&path_of(&dir, &s)).unwrap();
    assert!(info.summary.completeness.stopped);
    assert_eq!(
        info.summary.completeness.captured + info.summary.completeness.not_read,
        60_000.0
    );
    format::validate(std::fs::File::open(path_of(&dir, &s)).unwrap(), |_| true).unwrap();
    assert!(e.snapshot_progress(&id).is_none(), "progress cleared");

    // During listing.
    let before = std::fs::read_dir(&dir).unwrap().count();
    let (id, job, phase) = start(JobPhase::Listing);
    let mut stopped = false;
    for _ in 0..30_000 {
        if e.snapshot_progress(&id).is_some_and(|p| p.phase == phase) {
            assert!(e.cancel(&id));
            stopped = true;
            break;
        }
        tokio::time::sleep(Duration::from_micros(200)).await;
    }
    assert!(stopped);
    let err = job.await.unwrap().unwrap_err();
    assert_eq!(err.kind, ErrorKind::Cancelled);
    assert!(err.message.contains("Nothing was saved"), "{}", err.message);
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), before, "no file added");
    cmd(&e, &c, &["FLUSHDB"]).await;
    std::fs::remove_dir_all(dir).ok();
}

/// Too large → skipped; more keys than the limit → truncated; a list
/// pushed to while it is paged → changed_while_reading.
#[tokio::test]
async fn limits_skip_large_values_truncate_and_flag_changes() {
    let Some(url) = env_url("KH_TEST_REDIS_URL") else {
        return;
    };
    let e = Arc::new(Engine::new());
    let c = connect(&e, &url, 14, false).await;
    cmd(&e, &c, &["FLUSHDB"]).await;
    cmd(
        &e,
        &c,
        &[
            "EVAL",
            "redis.call('SET', KEYS[1], string.rep('x', 73400320))",
            "1",
            "big:70mib",
        ],
    )
    .await;
    for i in 0..300 {
        cmd(&e, &c, &["SET", &format!("small:{i}"), "v"]).await;
    }
    let dir = tmpdir();
    let s = capture(&e, &c, 14, CaptureScope::Db, None, &dir).await;
    assert_eq!(s.state, SnapshotState::Incomplete);
    assert_eq!(s.key_count, 300.0);
    let page = e
        .library
        .snapshot_keys(
            &path_of(&dir, &s),
            &SnapshotKeysRequest {
                snapshot_id: s.id.clone(),
                search: None,
                type_filter: None,
                skipped: true,
                offset: 0,
                limit: 10,
            },
        )
        .unwrap();
    assert_eq!(page.total, 1.0);
    assert_eq!(page.rows[0].skipped_reason, Some(SkipReason::TooLarge));
    assert_eq!(page.rows[0].skipped_detail.as_deref(), Some("70.0 MiB"));
    assert_eq!(page.rows[0].size_bytes, 73_400_320.0);

    // Truncated at the key limit (at a smaller scale).
    let lim = SnapshotLimits {
        max_keys: 100,
        ..Default::default()
    };
    let pat = CaptureScope::Pattern {
        pattern: t("small:*"),
        type_filter: None,
    };
    let s = capture(&e, &c, 14, pat, Some(lim), &dir).await;
    assert_eq!((s.state, s.key_count), (SnapshotState::Truncated, 100.0));

    // Changed while reading in pages.
    let mut args = vec![t("RPUSH"), t("grow")];
    args.extend((0..30_000).map(|i| t(&i.to_string())));
    run(&e, &c, None, &args).await.unwrap();
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let pusher = {
        let (e, c, stop) = (e.clone(), c.clone(), stop.clone());
        tokio::spawn(async move {
            let mut n = 0;
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                cmd(&e, &c, &["RPUSH", "grow", "more"]).await;
                n += 1;
                tokio::time::sleep(Duration::from_micros(300)).await;
            }
            n
        })
    };
    let lim = SnapshotLimits {
        page_elements: 1000,
        ..Default::default()
    };
    let s = capture(&e, &c, 14, CaptureScope::Key { key: t("grow") }, Some(lim), &dir).await;
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    assert!(pusher.await.unwrap() > 0);
    let x = &index(&path_of(&dir, &s))[0];
    assert!(x.flags & format::FLAG_READ_IN_PAGES != 0);
    assert!(x.flags & format::FLAG_CHANGED_WHILE_READING != 0, "{x:?}");
    assert!(x.elements >= 30_000);
    let info = read_file_info(&path_of(&dir, &s)).unwrap();
    assert_eq!(info.summary.completeness.changed_while_reading, 1.0);
    assert_eq!(s.state, SnapshotState::Complete);
    cmd(&e, &c, &["FLUSHDB"]).await;
    std::fs::remove_dir_all(dir).ok();
}

/// Undo copies (dev #2 builds on this): exact key list, TTL-only records and absent markers.
#[tokio::test]
async fn key_list_capture_with_ttl_only_and_absent_records() {
    let Some(url) = env_url("KH_TEST_REDIS_URL") else {
        return;
    };
    let e = Engine::new();
    let c = connect(&e, &url, 15, false).await;
    cmd(&e, &c, &["FLUSHDB"]).await;
    cmd(&e, &c, &["SET", "a", "1", "PX", "600000"]).await;
    cmd(&e, &c, &["HSET", "b", "f", "v"]).await;
    let dir = tmpdir();
    let job = |mode| CaptureJob {
        request_id: rid(),
        connection_id: c.clone(),
        db: Some(15),
        source: CaptureSource::Keys(vec![
            (b"a".to_vec(), None),
            (b"b".to_vec(), None),
            (b"c".to_vec(), None),
            (b"a".to_vec(), None),
        ]),
        mode,
        absent: vec![b"d".to_vec()],
        name: "Before bulk Set TTL".into(),
        note: None,
        kind: SnapshotKind::Automatic,
        operation: Some(SnapshotOperation {
            kind: OperationKind::BulkExpire,
            label: "bulk Set TTL 1h on `*` — 3 keys".into(),
        }),
        limits: SnapshotLimits::default(),
        read_phase: JobPhase::SavingUndo,
    };
    let s = e.snapshot_capture_job(job(CaptureMode::TtlOnly), &dir).await.unwrap();
    assert_eq!(
        (s.kind, s.scope.kind, s.key_count),
        (SnapshotKind::Automatic, ScopeKind::KeyList, 3.0)
    );
    assert_eq!(s.operation.as_ref().unwrap().kind, OperationKind::BulkExpire);
    let idx = index(&path_of(&dir, &s));
    let a = entry(&idx, b"a");
    assert_eq!((a.record, a.key_type.as_str()), (RecordKind::TtlOnly, "string"));
    assert!(a.expiry_ms.is_some() && a.value_bytes == 0);
    let b_ = entry(&idx, b"b");
    assert_eq!((b_.record, b_.expiry_ms), (RecordKind::TtlOnly, None));
    assert_eq!(entry(&idx, b"d").record, RecordKind::Absent);
    let info = read_file_info(&path_of(&dir, &s)).unwrap();
    assert_eq!(info.summary.completeness.vanished, 1.0, "c did not exist");
    let s = e.snapshot_capture_job(job(CaptureMode::Values), &dir).await.unwrap();
    let (_, els) = elements(&path_of(&dir, &s), b"b");
    assert_eq!(els.len(), 1);
    cmd(&e, &c, &["FLUSHDB"]).await;
    std::fs::remove_dir_all(dir).ok();
}

// ------------------------------------------------------------------ A74 (ACL)

fn acl_as(url: &str, user: &str, pw: &str) -> String {
    let host = url.rsplit('@').next().unwrap();
    format!("redis://{user}:{pw}@{host}")
}

#[tokio::test]
async fn acl_reader_without_info_and_key_pattern_user() {
    let Some(url) = env_url("KH_TEST_REDIS_ACL_URL") else {
        return;
    };
    seed(&url, 9, &["--flush", "--lite"]);
    let e = Engine::new();
    // `reader` can't run INFO → version unknown; capture works,
    // field-TTL support found by trying HPEXPIRETIME once.
    let reader = connect(&e, &acl_as(&url, "reader", "reader-secret"), 9, false).await;
    let dir = tmpdir();
    let s = capture(&e, &reader, 9, CaptureScope::Db, None, &dir).await;
    assert_eq!(s.server_version, None);
    assert_eq!(s.state, SnapshotState::Complete, "{s:?}");
    let info = read_file_info(&path_of(&dir, &s)).unwrap();
    assert!(info.header.field_ttls);
    assert_eq!(info.header.clock_basis, ClockBasis::Pexpiretime);
    let (_, els) = elements(&path_of(&dir, &s), b"h:fttl");
    assert_eq!(
        els.iter()
            .filter(|x| matches!(x, Element::Hash { expiry_ms: Some(_), .. }))
            .count(),
        3
    );

    // A user limited to ~app:* : other keys are `forbidden` (NOPERM), app:* captured.
    let admin = connect(&e, &url, 9, false).await;
    let user = format!("kh-app-{}", &rid()[..8]);
    cmd(
        &e,
        &admin,
        &[
            "ACL",
            "SETUSER",
            &user,
            "on",
            ">app-pw",
            "~app:*",
            "+@read",
            "+@connection",
        ],
    )
    .await;
    let app = connect(&e, &acl_as(&url, &user, "app-pw"), 9, false).await;
    let s = capture(&e, &app, 9, CaptureScope::Db, None, &dir).await;
    cmd(&e, &admin, &["ACL", "DELUSER", &user]).await;
    let info = read_file_info(&path_of(&dir, &s)).unwrap();
    let dbsize = int(&cmd(&e, &admin, &["DBSIZE"]).await) as f64;
    assert_eq!(s.key_count, 1000.0);
    assert_eq!(info.summary.completeness.skipped.forbidden, dbsize - 1000.0);
    assert_eq!(s.state, SnapshotState::Incomplete);
    std::fs::remove_dir_all(dir).ok();
}

// ------------------------------------------------------------------ R62

#[tokio::test]
async fn redis62_expiry_is_approximate_and_no_newer_commands_are_sent() {
    let Some(url) = env_url("KH_TEST_REDIS6_URL") else {
        return;
    };
    seed(&url, 9, &["--flush", "--lite"]);
    let e = Engine::new();
    let c = connect(&e, &url, 9, false).await;
    let dir = tmpdir();
    let s = capture(&e, &c, 9, CaptureScope::Db, None, &dir).await;
    assert_eq!(s.state, SnapshotState::Complete);
    let info = read_file_info(&path_of(&dir, &s)).unwrap();
    assert_eq!(info.header.clock_basis, ClockBasis::Approximate);
    assert!(!info.header.field_ttls);
    assert!(info.header.server_time_ms.is_some());
    // No PEXPIRETIME / HPEXPIRETIME, so no "unknown command".
    no_errors_except(&e, &c, &[]);
    for a in e.activity.since(0.0, Some(&c), 5000) {
        assert!(!a.command.contains("EXPIRETIME"), "{}", a.command);
    }
    // On 6.2: within ±50 ms of TIME + PTTL.
    let idx = index(&path_of(&dir, &s));
    for k in ["ttl:400", "ttl:999"] {
        let time = list(&cmd(&e, &c, &["TIME"]).await);
        let now = text(&time[0]).parse::<i64>().unwrap() * 1000 + text(&time[1]).parse::<i64>().unwrap() / 1000;
        let pttl = int(&cmd(&e, &c, &["PTTL", k]).await);
        let got = entry(&idx, k.as_bytes()).expiry_ms.unwrap();
        assert!((got - (now + pttl)).abs() <= 50, "{k}: {got} vs {}", now + pttl);
    }
    let (rec, _) = elements(&path_of(&dir, &s), b"x:groups");
    let m = rec.stream_meta.unwrap();
    assert_eq!((m.entries_added, m.groups.len()), (None, 3), "6.2 has no entries-added");
    std::fs::remove_dir_all(dir).ok();
}

// ------------------------------------------------------------------ Cluster, Sentinel, TLS, SSH

#[tokio::test]
async fn cluster_capture_lists_every_primary_with_per_node_counts() {
    let Some(seeds) = common_topology::env_list("KH_TEST_CLUSTER_SEEDS") else {
        return;
    };
    let e = Engine::new();
    let c = common_topology::connect(&e, common_topology::cluster_profile(&seeds)).await;
    let prefix = format!("kh:snap:{}:", &rid()[..8]);
    seed(
        &format!("redis://{}", seeds[0]),
        0,
        &["--cluster", "--lite", "--no-modules", "--prefix", &prefix],
    );
    let dir = tmpdir();
    let s = capture(&e, &c, 0, CaptureScope::Db, None, &dir).await;
    let info = read_file_info(&path_of(&dir, &s)).unwrap();
    let per = common_topology::run(&e, &c, NodeTarget::AllPrimaries, &["DBSIZE"])
        .await
        .unwrap()
        .value;
    let RValue::Map { entries, .. } = per else {
        panic!("{per:?}")
    };
    let live: HashMap<String, u64> = entries.iter().map(|(k, v)| (text(k), int(v) as u64)).collect();
    assert_eq!(info.summary.nodes.len(), 3, "{:?}", info.summary.nodes);
    for (node, n) in &info.summary.nodes {
        assert_eq!(live.get(node), Some(n), "{node}: {live:?}");
    }
    assert_eq!(s.topology, "cluster");
    assert_eq!(s.state, SnapshotState::Complete, "{:?}", info.summary.completeness);
    let total: u64 = live.values().sum();
    assert_eq!(s.key_count as u64, total);
    let idx = index(&path_of(&dir, &s));
    entry(&idx, format!("{prefix}{{tag}}a").as_bytes());
    let (_, els) = elements(&path_of(&dir, &s), format!("{prefix}x:groups").as_bytes());
    assert_eq!(els.len(), 997);
    // Key-list capture routed by slot (no node known).
    let keys: Vec<(Vec<u8>, Option<String>)> = (0..50)
        .map(|i| (format!("{prefix}slot:{i}").into_bytes(), None))
        .collect();
    let k = e
        .snapshot_capture_job(
            CaptureJob {
                request_id: rid(),
                connection_id: c.clone(),
                db: None,
                source: CaptureSource::Keys(keys),
                mode: CaptureMode::Values,
                absent: vec![],
                name: "keys".into(),
                note: None,
                kind: SnapshotKind::Automatic,
                operation: None,
                limits: SnapshotLimits::default(),
                read_phase: JobPhase::SavingUndo,
            },
            &dir,
        )
        .await
        .unwrap();
    assert_eq!((k.key_count, k.state), (50.0, SnapshotState::Complete));
    // cleanup
    let pl = e
        .bulk_plan(kh_engine::bulk::BulkPlanRequest {
            request_id: rid(),
            connection_id: c.clone(),
            db: None,
            pattern: t(&format!("{prefix}*")),
            type_filter: None,
            max_keys: None,
        })
        .await
        .unwrap();
    e.bulk_run(kh_engine::bulk::BulkRunRequest {
        confirmed_keys: None,
        request_id: rid(),
        connection_id: c.clone(),
        plan_id: pl.plan_id,
        action: kh_engine::bulk::BulkAction::Delete,
        batch_size: None,
    })
    .await
    .unwrap();
    std::fs::remove_dir_all(dir).ok();
}

async fn seed_small(e: &Engine, c: &str, db: Option<u32>, p: &str) {
    for args in [
        vec![t("SET"), t(&format!("{p}s")), b(b"\x00bin\xff")],
        vec![t("HSET"), t(&format!("{p}h")), t("f"), t("v")],
        vec![t("RPUSH"), t(&format!("{p}l")), t("a"), t("b")],
        vec![t("SADD"), t(&format!("{p}set")), t("m")],
        vec![t("ZADD"), t(&format!("{p}z")), t("1.5"), t("m")],
        vec![t("XADD"), t(&format!("{p}x")), t("1-1"), t("f"), t("v")],
        vec![t("SET"), t(&format!("{p}ttl")), t("v"), t("PX"), t("600000")],
    ] {
        run(e, c, db, &args).await.unwrap();
    }
}

/// Key, type, elements, value bytes, expiry.
type Shape = (Vec<u8>, String, u64, u64, Option<i64>);

/// What two captures of the same data must agree on.
fn shape(p: &Path) -> Vec<Shape> {
    index(p)
        .into_iter()
        .map(|e| (e.key, e.key_type, e.elements, e.value_bytes, e.expiry_ms))
        .collect()
}

#[tokio::test]
async fn sentinel_capture_goes_to_the_master() {
    let Some(nodes) = common_topology::env_list("KH_TEST_SENTINELS") else {
        return;
    };
    let master = std::env::var("KH_TEST_SENTINEL_MASTER").unwrap();
    let e = Engine::new();
    let c = common_topology::connect(&e, common_topology::sentinel_profile(&nodes, &master)).await;
    let p = format!("kh:snap:{}:", &rid()[..8]);
    seed_small(&e, &c, Some(3), &p).await;
    let dir = tmpdir();
    let s = capture(
        &e,
        &c,
        3,
        CaptureScope::Pattern {
            pattern: t(&format!("{p}*")),
            type_filter: None,
        },
        None,
        &dir,
    )
    .await;
    assert_eq!(
        (s.key_count, s.state, s.topology.as_str()),
        (7.0, SnapshotState::Complete, "sentinel")
    );
    let info = read_file_info(&path_of(&dir, &s)).unwrap();
    assert!(!info.summary.warnings.contains(&SnapshotWarning::Failover));
    let mut del = vec![t("DEL")];
    del.extend(
        ["s", "h", "l", "set", "z", "x", "ttl"]
            .iter()
            .map(|k| t(&format!("{p}{k}"))),
    );
    run(&e, &c, Some(3), &del).await.unwrap();
    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test]
async fn mtls_capture_reads_the_same_data() {
    let (Ok(host), Ok(tls_dir)) = (std::env::var("KH_TEST_TLS_HOST"), std::env::var("KH_TEST_TLS_DIR")) else {
        assert!(
            std::env::var("KH_REQUIRE_INTEGRATION").is_err(),
            "TLS fixture env missing"
        );
        return;
    };
    let mut prof = ConnectionProfile::new_tcp("mtls", &host, 6380);
    prof.tls.enabled = true;
    prof.tls.verify = true;
    prof.tls.server_name = Some("redis-tls.test".into());
    prof.tls.ca_cert_path = Some(format!("{tls_dir}/ca.crt"));
    prof.tls.client_cert_path = Some(format!("{tls_dir}/client.crt"));
    prof.tls.client_key_path = Some(format!("{tls_dir}/client.key"));
    let e = Engine::new();
    let c = e.connect(prof, Secrets::default()).await.unwrap().connection_id;
    let p = format!("kh:snap:{}:", &rid()[..8]);
    seed_small(&e, &c, Some(4), &p).await;
    let dir = tmpdir();
    let scope = || CaptureScope::Pattern {
        pattern: t(&format!("{p}*")),
        type_filter: None,
    };
    let a = capture(&e, &c, 4, scope(), None, &dir).await;
    let b_ = capture(&e, &c, 4, scope(), None, &dir).await;
    assert_eq!(a.key_count, 7.0);
    assert_eq!(shape(&path_of(&dir, &a)), shape(&path_of(&dir, &b_)));
    let (_, els) = elements(&path_of(&dir, &a), format!("{p}s").as_bytes());
    assert_eq!(bytes_of(&els), b"\x00bin\xff");
    let mut del = vec![t("DEL")];
    del.extend(
        ["s", "h", "l", "set", "z", "x", "ttl"]
            .iter()
            .map(|k| t(&format!("{p}{k}"))),
    );
    run(&e, &c, Some(4), &del).await.unwrap();
    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test]
async fn ssh_capture_matches_a_direct_capture() {
    let Some(url) = seeded_s82() else { return };
    let (Ok(host), Ok(keys), Ok(target)) = (
        std::env::var("KH_TEST_SSH_HOST"),
        std::env::var("KH_TEST_SSH_KEYS"),
        std::env::var("KH_TEST_SSH_TARGET"),
    ) else {
        assert!(
            std::env::var("KH_REQUIRE_INTEGRATION").is_err(),
            "SSH fixture env missing"
        );
        return;
    };
    let port = std::env::var("KH_TEST_SSH_PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(22);
    let e = Engine::new();
    e.set_known_hosts_file(std::env::temp_dir().join(format!("kh-known-{}", rid())));
    let mut prof = ConnectionProfile::new_tcp("via-ssh", &target, 6379);
    prof.ssh.enabled = true;
    prof.ssh.host = host;
    prof.ssh.port = port;
    prof.ssh.username = "kh".into();
    prof.ssh.auth = kh_engine::profile::SshAuth::Key;
    prof.ssh.key_path = Some(format!("{keys}/id_plain"));
    prof.timeouts.connect_ms = 5000;
    prof.db = 8;
    let secrets = |accept: Option<String>| Secrets {
        ssh_secret: Some(String::new()),
        ssh_accept_host_key: accept,
        ..Default::default()
    };
    let fp = match e.connect(prof.clone(), secrets(None)).await {
        Err(err) => err
            .message
            .split_whitespace()
            .find(|w| w.starts_with("SHA256:"))
            .map(|w| w.trim_end_matches('.').to_string()),
        Ok(_) => None,
    };
    let via = e.connect(prof, secrets(fp)).await.unwrap().connection_id;
    let direct = connect(&e, &url, 8, false).await;
    let dir = tmpdir();
    let scope = || CaptureScope::Pattern {
        pattern: t("user:1*"),
        type_filter: None,
    };
    let a = capture(&e, &via, 8, scope(), None, &dir).await;
    let b_ = capture(&e, &direct, 8, scope(), None, &dir).await;
    assert_eq!(a.key_count, 1112.0);
    assert_eq!(shape(&path_of(&dir, &a)), shape(&path_of(&dir, &b_)));
    std::fs::remove_dir_all(dir).ok();
}

// ------------------------------------------------------------------ performance (release build)

/// 100,000 small keys captured in ≤ 30 s. Run with
/// `cargo test --release -p kh-engine --test snapshots -- --ignored perf`.
#[tokio::test]
#[ignore]
async fn perf_capture_of_100k_small_keys() {
    let Some(url) = env_url("KH_TEST_REDIS_URL") else {
        return;
    };
    let e = Engine::new();
    let c = connect(&e, &url, 12, false).await;
    cmd(&e, &c, &["FLUSHDB"]).await;
    cmd(
        &e,
        &c,
        &[
            "EVAL",
            "for i=1,100000 do redis.call('SET', 'bulk:'..i, string.rep('x', 64)..i) end",
            "0",
        ],
    )
    .await;
    let dir = tmpdir();
    let started = Instant::now();
    let s = capture(&e, &c, 12, CaptureScope::Db, None, &dir).await;
    let took = started.elapsed();
    eprintln!("captured {} keys in {took:?}", s.key_count);
    assert_eq!(s.key_count, 100_000.0);
    assert!(took < Duration::from_secs(30), "{took:?}");
    cmd(&e, &c, &["FLUSHDB"]).await;
    std::fs::remove_dir_all(dir).ok();
}

/// The first page of a 1,000,000-key snapshot in under 2 s.
#[test]
#[ignore]
fn perf_first_page_of_a_million_key_snapshot() {
    use kh_engine::snapshot::format::{KeyHead, SnapWriter};
    let dir = tmpdir();
    let path = dir.join("big.khsnap");
    let f = std::fs::File::create(&path).unwrap();
    let mut w = SnapWriter::new(f, &FileHeader::default()).unwrap();
    for i in 0..1_000_000u32 {
        w.begin_key(KeyHead {
            key: format!("user:{i:08}").into_bytes(),
            key_type: "string".into(),
            pttl_ms: -1,
            ..Default::default()
        })
        .unwrap();
        w.push_bytes(b"v", false).unwrap();
        w.end_key(0).unwrap();
    }
    w.finish(&FileSummary::default()).unwrap();
    let e = Engine::new();
    let started = Instant::now();
    let page = e
        .library
        .snapshot_keys(
            &path,
            &SnapshotKeysRequest {
                snapshot_id: "x".into(),
                search: None,
                type_filter: None,
                skipped: false,
                offset: 0,
                limit: 500,
            },
        )
        .unwrap();
    let took = started.elapsed();
    eprintln!("first page of {} keys in {took:?}", page.total);
    assert_eq!(page.total, 1_000_000.0);
    assert!(took < Duration::from_secs(2), "{took:?}");
    std::fs::remove_dir_all(dir).ok();
}

/// More consumer groups than a snapshot holds: the key is listed as skipped
/// with the reason (one-shot and paged reads); no group is dropped silently.
#[tokio::test]
async fn a_stream_with_too_many_groups_is_skipped_and_reported() {
    let Some(url) = env_url("KH_TEST_REDIS_URL") else {
        return;
    };
    let e = Engine::new();
    let c = connect(&e, &url, 5, false).await;
    let p = format!("groups-{}:", rid());
    for (k, entries) in [("small", "1"), ("paged", "12000")] {
        cmd(
            &e,
            &c,
            &[
                "EVAL",
                "for i=1,tonumber(ARGV[1]) do redis.call('XADD', KEYS[1], i..'-0', 'f', 'v') end for i=1,65537 do redis.call('XGROUP', 'CREATE', KEYS[1], 'g'..i, '$') end",
                "1",
                &format!("{p}{k}"),
                entries,
            ],
        )
        .await;
    }
    cmd(&e, &c, &["SET", &format!("{p}ok"), "v"]).await;
    let dir = tmpdir();
    let scope = CaptureScope::Pattern {
        pattern: t(&format!("{p}*")),
        type_filter: None,
    };
    let s = capture(&e, &c, 5, scope, None, &dir).await;
    assert_eq!((s.state, s.key_count), (SnapshotState::Incomplete, 1.0));
    let page = e
        .library
        .snapshot_keys(
            &path_of(&dir, &s),
            &SnapshotKeysRequest {
                snapshot_id: s.id.clone(),
                search: None,
                type_filter: None,
                skipped: true,
                offset: 0,
                limit: 10,
            },
        )
        .unwrap();
    assert_eq!(page.rows.len(), 2);
    for r in &page.rows {
        assert_eq!(r.skipped_reason, Some(SkipReason::Unsupported));
        let d = r.skipped_detail.as_deref().unwrap_or("");
        assert!(d.contains("65537 consumer groups"), "{d}");
    }
    cmd(
        &e,
        &c,
        &["DEL", &format!("{p}small"), &format!("{p}paged"), &format!("{p}ok")],
    )
    .await;
    std::fs::remove_dir_all(dir).ok();
}

/// Import: the copy is what is checked and kept, refusals and
/// dropped imports leave nothing behind, and stale copies are swept.
#[tokio::test]
async fn import_checks_its_own_copy_and_cleans_up() {
    let golden = Path::new(env!("CARGO_MANIFEST_DIR")).join("../domain/tests/data/snapshot-v1.0.khsnap");
    let good = std::fs::read(&golden).unwrap();
    let (src_dir, lib) = (tmpdir(), tmpdir());
    let src = src_dir.join("picked.khsnap");
    let e = Engine::new();
    let files = || std::fs::read_dir(&lib).unwrap().count();

    // Not a snapshot: refused before copying. Damaged: refused, copy removed.
    std::fs::write(&src, b"not a snapshot at all, just text").unwrap();
    let err = e
        .library
        .snapshot_import_copy(&rid(), src.clone(), &lib)
        .await
        .unwrap_err();
    assert_eq!(err.code.as_deref(), Some("SNAP_NOT_SNAPSHOT"));
    let mut bad = good.clone();
    bad[40] ^= 1;
    std::fs::write(&src, &bad).unwrap();
    let err = e
        .library
        .snapshot_import_copy(&rid(), src.clone(), &lib)
        .await
        .unwrap_err();
    assert_eq!(err.code.as_deref(), Some("SNAP_INTEGRITY"));
    assert_eq!(files(), 0);

    // Good, then the picked file changes: the stored file is what was checked.
    std::fs::write(&src, &good).unwrap();
    let copy = e.library.snapshot_import_copy(&rid(), src.clone(), &lib).await.unwrap();
    std::fs::write(&src, &bad).unwrap();
    let dest = lib.join("stored.khsnap");
    copy.commit(&dest).unwrap();
    let hash = copy.validated.file_hash.clone();
    drop(copy);
    assert_eq!(std::fs::read(&dest).unwrap(), good);
    e.library.snapshot_verify(&rid(), &dest, &hash).await.unwrap();
    assert_eq!(files(), 1);

    // Dropped without commit (a duplicate, an index error): removed.
    std::fs::write(&src, &good).unwrap();
    drop(e.library.snapshot_import_copy(&rid(), src.clone(), &lib).await.unwrap());
    assert_eq!(files(), 1);

    // Sweep: only old import copies.
    let part = |age: u64| {
        let p = lib.join(format!(".import-{}.khsnap.part", rid()));
        let f = std::fs::File::create(&p).unwrap();
        f.set_modified(std::time::SystemTime::now() - Duration::from_secs(age))
            .unwrap();
        p
    };
    let (old, fresh) = (part(2 * 86_400), part(60));
    let other = lib.join(".import-notes.khsnap.part");
    std::fs::write(&other, b"x").unwrap();
    let f = std::fs::File::options().write(true).open(&other).unwrap();
    f.set_modified(std::time::SystemTime::now() - Duration::from_secs(2 * 86_400))
        .unwrap();
    assert_eq!(export::remove_stale_import_parts(&lib, Duration::from_secs(86_400)), 1);
    assert!(!old.exists() && fresh.exists() && other.exists() && dest.exists());
    std::fs::remove_dir_all(src_dir).ok();
    std::fs::remove_dir_all(lib).ok();
}
