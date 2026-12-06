//! Snapshots against the Docker fixtures: compare, restore, undo copies,
//! and comparing an exported RESP file after replay.
//! Run with: scripts/dev.sh cargo test -p kh-engine --test restore
//!
//! Databases used here (and nowhere else): S82 db 7 (sources, per-test key
//! prefixes), db 9 (targets, per-test prefixes), db 10 (only the connection
//! kill test: it kills every client on db 10); A74 db 10 (prefixes); R62 db
//! 11, 12, 13, 14, 15 (flushed by their test). Cluster keys use a unique prefix and
//! are deleted at the end. Temporary ACL users are removed by their test.

mod common_topology;

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use base64::Engine as _;
use kh_engine::bulk::{BulkAction, BulkPlanRequest, BulkRunRequest};
use kh_engine::manager::ExecRequest;
use kh_engine::profile::{ConnectionProfile, Secrets};
use kh_engine::snapshot::restore::staging_name;
use kh_engine::snapshot::*;
use kh_engine::value::{Arg, RValue};
use kh_engine::{Engine, ErrorKind};

const SCRIPT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../scripts/seed-snapshots.sh");
const SRC: u32 = 7;
const DST: u32 = 9;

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

fn prefix(tag: &str) -> String {
    format!("kh:rs:{tag}:{}:", &rid()[..8])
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
    let d = std::env::temp_dir().join(format!("kh-restore-{}", rid()));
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

async fn connect(e: &Engine, url: &str, db: u32, read_only: bool) -> String {
    let (mut p, pw) = ConnectionProfile::from_uri("restore", url).unwrap();
    p.read_only = read_only;
    p.db = db;
    p.timeouts.command_ms = 60_000;
    // Tests run in parallel and one of them blocks the server for seconds
    // (a 120 MiB string built in Lua): give the handshake time.
    p.timeouts.connect_ms = 30_000;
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

async fn cmd(e: &Engine, c: &str, db: u32, args: &[&str]) -> RValue {
    run(e, c, Some(db), &args.iter().map(|a| t(a)).collect::<Vec<_>>())
        .await
        .unwrap_or_else(|err| panic!("{args:?}: {err:?}"))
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
        RValue::Verbatim { text, .. } => text.clone(),
        RValue::Nil => String::new(),
        other => panic!("not text: {other:?}"),
    }
}

/// Every key matching a glob in a db (SCAN, every primary on Cluster).
async fn keys(e: &Engine, c: &str, db: u32, pattern: &str) -> HashSet<Vec<u8>> {
    let mut out = HashSet::new();
    let mut cursor = "0".to_string();
    loop {
        let p = e
            .scan_page(kh_engine::keyspace::ScanRequest {
                request_id: rid(),
                connection_id: c.into(),
                db: Some(db),
                cursor: cursor.clone(),
                pattern: Some(t(pattern)),
                count: 1000,
                type_filter: None,
            })
            .await
            .unwrap();
        for k in p.keys {
            out.insert(Arg::Bytes { b64: k.key.b64 }.into_bytes().unwrap());
        }
        cursor = p.cursor;
        if p.complete {
            return out;
        }
    }
}

/// Deletes every key matching a glob (bulk plan + run, as the app does).
async fn wipe(e: &Engine, c: &str, db: u32, pattern: &str) {
    let pl = e
        .bulk_plan(BulkPlanRequest {
            request_id: rid(),
            connection_id: c.into(),
            db: Some(db),
            pattern: t(pattern),
            type_filter: None,
            max_keys: Some(1_000_000),
        })
        .await
        .unwrap();
    e.bulk_run(BulkRunRequest {
        confirmed_keys: None,
        request_id: rid(),
        connection_id: c.into(),
        plan_id: pl.plan_id,
        action: BulkAction::Delete,
        batch_size: None,
    })
    .await
    .unwrap();
}

async fn capture(
    e: &Engine,
    c: &str,
    db: u32,
    pattern: &str,
    limits: Option<SnapshotLimits>,
    dir: &Path,
) -> SnapshotSummary {
    e.snapshot_capture(
        CaptureRequest {
            request_id: rid(),
            connection_id: c.into(),
            db: Some(db),
            scope: CaptureScope::Pattern {
                pattern: t(pattern),
                type_filter: None,
            },
            name: "test".into(),
            note: None,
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

async fn compare(e: &Engine, c: &str, db: u32, dir: &Path, s: &SnapshotSummary) -> CompareSummary {
    e.snapshot_compare(
        CompareRequest {
            request_id: rid(),
            snapshot_id: s.id.clone(),
            connection_id: c.into(),
            db: Some(db),
        },
        &path_of(dir, s),
    )
    .await
    .unwrap()
}

async fn compare_rows(e: &Engine, cs: &CompareSummary, cats: &[CompareCategory]) -> Vec<CompareRow> {
    e.compare_keys(&CompareKeysRequest {
        compare_id: cs.compare_id.clone(),
        categories: cats.to_vec(),
        search: None,
        type_filter: None,
        offset: 0,
        limit: 5000,
    })
    .unwrap()
    .rows
}

fn row_keys(rows: &[CompareRow]) -> Vec<String> {
    let mut v: Vec<String> = rows
        .iter()
        .map(|r| String::from_utf8_lossy(&Arg::Bytes { b64: r.key.b64.clone() }.into_bytes().unwrap()).into_owned())
        .collect();
    v.sort();
    v
}

fn assert_identical(cs: &CompareSummary) {
    assert_eq!(cs.counts.differences(), 0.0, "{:?}", cs.counts);
    assert_eq!(cs.failed, 0.0, "{:?}", cs.failures);
    assert!(!cs.stopped);
}

struct Policy {
    conflict: ConflictPolicy,
    ttl: TtlPolicy,
    mirror: bool,
    fallback: FieldTtlFallback,
    undo: bool,
}

impl Default for Policy {
    fn default() -> Self {
        Policy {
            conflict: ConflictPolicy::MissingOnly,
            ttl: TtlPolicy::Original,
            mirror: false,
            fallback: FieldTtlFallback::Skip,
            undo: false,
        }
    }
}

async fn plan_with(
    e: &Engine,
    c: &str,
    db: u32,
    path: &Path,
    s: &SnapshotSummary,
    p: Policy,
) -> Result<RestorePlan, kh_engine::EngineError> {
    e.restore_plan(
        RestorePlanRequest {
            request_id: rid(),
            snapshot_id: s.id.clone(),
            connection_id: c.into(),
            db: Some(db),
            conflict: p.conflict,
            ttl: p.ttl,
            mirror: p.mirror,
            field_ttl_fallback: p.fallback,
            try_dump: false,
            undo_of: p.undo.then(|| s.id.clone()),
            only: None,
        },
        path,
    )
    .await
}

async fn plan(e: &Engine, c: &str, db: u32, dir: &Path, s: &SnapshotSummary, p: Policy) -> RestorePlan {
    plan_with(e, c, db, &path_of(dir, s), s, p).await.unwrap()
}

async fn exec_plan(
    e: &Engine,
    c: &str,
    p: &RestorePlan,
    undo: Option<String>,
    accept: bool,
    batch: Option<u32>,
) -> RestoreReport {
    let r = e
        .restore_run(RestoreRunRequest {
            confirmed_keys: None,
            confirmed_deletes: Some(p.counts.delete.selected),
            request_id: rid(),
            connection_id: c.into(),
            plan_id: p.plan_id.clone(),
            undo_snapshot_id: undo,
            accept_unavailable: accept,
            batch_size: batch,
        })
        .await
        .unwrap();
    // The report sums to the plan in every test.
    assert_eq!(r.accounted(), r.planned, "{r:?}");
    assert_eq!(r.planned, p.counts.planned);
    r
}

fn settings() -> AutoSnapshotSettings {
    AutoSnapshotSettings::default()
}

fn acl_as(url: &str, user: &str, pw: &str) -> String {
    let host = url.rsplit('@').next().unwrap();
    format!("redis://{user}:{pw}@{host}")
}

/// SEED-A (lite) under one prefix in S82 db 7, once per run; read only afterwards.
fn shared_seed() -> Option<(String, String)> {
    static DONE: OnceLock<(String, String)> = OnceLock::new();
    let url = env_url("KH_TEST_REDIS_URL")?;
    Some(
        DONE.get_or_init(|| {
            let p = prefix("seed");
            seed(&url, SRC, &["--lite", "--prefix", &p]);
            // ttl:0 expires 2 s after seeding: drop it so captures are stable.
            let o = std::process::Command::new("redis-cli")
                .args([
                    "--no-auth-warning",
                    "-u",
                    &url,
                    "-n",
                    &SRC.to_string(),
                    "DEL",
                    &format!("{p}ttl:0"),
                ])
                .output()
                .unwrap();
            assert!(o.status.success());
            (url.clone(), p)
        })
        .clone(),
    )
}

/// MONITOR on its own socket for the duration of a test step (test only).
/// The fixture's standalone server needs no AUTH.
struct Monitor {
    stream: std::net::TcpStream,
    lines: Arc<std::sync::Mutex<Vec<String>>>,
    reader: std::thread::JoinHandle<()>,
}

impl Monitor {
    fn start(url: &str) -> Monitor {
        use std::io::{BufRead, Write};
        let addr = url
            .trim_start_matches("redis://")
            .rsplit('@')
            .next()
            .unwrap()
            .to_string();
        let mut stream = std::net::TcpStream::connect(addr).unwrap();
        stream.write_all(b"MONITOR\r\n").unwrap();
        let lines = Arc::new(std::sync::Mutex::new(vec![]));
        let (r, l) = (stream.try_clone().unwrap(), lines.clone());
        let reader = std::thread::spawn(move || {
            for line in std::io::BufReader::new(r).lines() {
                let Ok(line) = line else { break };
                l.lock().unwrap().push(line);
            }
        });
        // Wait for +OK so nothing sent afterwards is missed.
        for _ in 0..200 {
            if !lines.lock().unwrap().is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        Monitor { stream, lines, reader }
    }

    /// Commands seen (lines) that mention `needle`.
    fn stop(self, needle: &str) -> Vec<String> {
        std::thread::sleep(Duration::from_millis(300));
        self.stream.shutdown(std::net::Shutdown::Both).ok();
        self.reader.join().ok();
        let lines = self.lines.lock().unwrap();
        lines.iter().filter(|l| l.contains(needle)).cloned().collect()
    }
}

/// The command name of a MONITOR line (`… [9 1.2.3.4:5] "SET" "k" …`).
fn monitor_cmd(line: &str) -> String {
    line.split("] \"")
        .nth(1)
        .and_then(|r| r.split('"').next())
        .unwrap_or("")
        .to_ascii_uppercase()
}

// ------------------------------------------------------------------ compare

#[tokio::test]
async fn compare_reports_exact_categories_and_element_diffs() {
    let Some(url) = env_url("KH_TEST_REDIS_URL") else {
        return;
    };
    let p = prefix("cmp");
    seed(&url, SRC, &["--lite", "--prefix", &p]);
    let e = Engine::new();
    let c = connect(&e, &url, SRC, false).await;
    cmd(&e, &c, SRC, &["DEL", &format!("{p}ttl:0")]).await;
    let dir = tmpdir();
    let s = capture(&e, &c, SRC, &format!("{p}*"), None, &dir).await;
    assert_eq!(s.state, SnapshotState::Complete);

    // Unchanged: everything identical, DUMP records included.
    let cs = compare(&e, &c, SRC, &dir, &s).await;
    assert_identical(&cs);
    assert_eq!(cs.counts.identical, s.key_count);
    assert!(cs.only_live_available);

    // 1 hash field, 2 deleted, 3 added, 1 TTL, 1 type.
    cmd(&e, &c, SRC, &["HSET", &format!("{p}h:small"), "f1", "changed"]).await;
    cmd(&e, &c, SRC, &["DEL", &format!("{p}str:text"), &format!("{p}l:dups")]).await;
    for i in 1..=3 {
        cmd(&e, &c, SRC, &["SET", &format!("{p}new:{i}"), "x"]).await;
    }
    cmd(&e, &c, SRC, &["PEXPIRE", &format!("{p}ttl:500"), "99999999"]).await;
    cmd(&e, &c, SRC, &["DEL", &format!("{p}str:empty")]).await;
    cmd(&e, &c, SRC, &["RPUSH", &format!("{p}str:empty"), "now a list"]).await;
    let cs = compare(&e, &c, SRC, &dir, &s).await;
    let n = &cs.counts;
    assert_eq!(
        (
            n.value_differs,
            n.only_in_snapshot,
            n.only_live,
            n.ttl_differs,
            n.type_differs
        ),
        (1.0, 2.0, 3.0, 1.0, 1.0),
        "{n:?}"
    );
    assert_eq!(n.identical, s.key_count - 5.0);
    assert_eq!(cs.compared, s.key_count);
    let v = compare_rows(&e, &cs, &[CompareCategory::ValueDiffers]).await;
    assert_eq!(row_keys(&v), [format!("{p}h:small")]);
    assert_eq!(
        (v[0].change.changed, v[0].change.added, v[0].change.removed),
        (1.0, 0.0, 0.0)
    );
    let only = compare_rows(&e, &cs, &[CompareCategory::OnlyInSnapshot]).await;
    assert_eq!(row_keys(&only), [format!("{p}l:dups"), format!("{p}str:text")]);
    let live = compare_rows(&e, &cs, &[CompareCategory::OnlyLive]).await;
    assert_eq!(live.len(), 3);
    assert!(live
        .iter()
        .all(|r| r.live_type.as_deref() == Some("string") && r.snap_type.is_none()));
    let ty = compare_rows(&e, &cs, &[CompareCategory::TypeDiffers]).await;
    assert_eq!(
        (ty[0].snap_type.as_deref(), ty[0].live_type.as_deref()),
        (Some("string"), Some("list"))
    );
    let ttl = compare_rows(&e, &cs, &[CompareCategory::TtlDiffers]).await;
    assert_eq!(row_keys(&ttl), [format!("{p}ttl:500")]);
    // Search / type filters apply engine side.
    let page = e
        .compare_keys(&CompareKeysRequest {
            compare_id: cs.compare_id.clone(),
            categories: vec![],
            search: Some(format!("{p}new:*")),
            type_filter: Some("string".into()),
            offset: 0,
            limit: 10,
        })
        .unwrap();
    assert_eq!(page.matching, 3.0);
    let modules = e
        .compare_keys(&CompareKeysRequest {
            compare_id: cs.compare_id.clone(),
            categories: vec![CompareCategory::Identical],
            search: None,
            type_filter: Some("module".into()),
            offset: 0,
            limit: 10,
        })
        .unwrap();
    assert_eq!(modules.matching, 3.0, "DUMP records compared by serialized form");
    assert!(modules.rows.iter().all(|r| r.change.serialized));

    // compare_key: the first element differences with values.
    let d = e.compare_key(&cs.compare_id, t(&format!("{p}h:small"))).await.unwrap();
    assert_eq!(d.category, CompareCategory::ValueDiffers);
    assert_eq!(d.elements.len(), 1);
    let el = &d.elements[0];
    let dec = |b: &kh_engine::value::Blob| {
        String::from_utf8(Arg::Bytes { b64: b.b64.clone() }.into_bytes().unwrap()).unwrap()
    };
    assert_eq!(el.change, ElementChange::Changed);
    assert_eq!(
        (
            dec(&el.name),
            dec(el.snapshot.as_ref().unwrap()),
            dec(el.live.as_ref().unwrap())
        ),
        ("f1".into(), "v1".into(), "changed".into())
    );
    let d = e.compare_key(&cs.compare_id, t(&format!("{p}x:groups"))).await.unwrap();
    assert_eq!(d.category, CompareCategory::Identical);
    let st = d.stream.unwrap();
    assert_eq!((st.snap_entries, st.live_entries), (997.0, 997.0));
    let d = e.compare_key(&cs.compare_id, t(&format!("{p}new:1"))).await.unwrap();
    assert_eq!(d.category, CompareCategory::OnlyLive);
    assert!(e.compare_discard(&cs.compare_id));
    assert!(e
        .compare_keys(&CompareKeysRequest {
            compare_id: cs.compare_id.clone(),
            categories: vec![],
            search: None,
            type_filter: None,
            offset: 0,
            limit: 1
        })
        .is_err());
    wipe(&e, &c, SRC, &format!("{p}*")).await;
    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test]
async fn compare_stops_between_batches_with_partial_results() {
    let Some(url) = env_url("KH_TEST_REDIS_URL") else {
        return;
    };
    let p = prefix("cmpstop");
    let e = Arc::new(Engine::new());
    let c = connect(&e, &url, DST, false).await;
    cmd(
        &e,
        &c,
        DST,
        &[
            "EVAL",
            "for i=1,ARGV[2] do redis.call('SET', ARGV[1]..i, 'v') end",
            "0",
            &p,
            "30000",
        ],
    )
    .await;
    let dir = tmpdir();
    let s = capture(&e, &c, DST, &format!("{p}*"), None, &dir).await;
    let req_id = rid();
    let (e2, c2, path, sid, r2) = (e.clone(), c.clone(), path_of(&dir, &s), s.id.clone(), req_id.clone());
    let job = tokio::spawn(async move {
        e2.snapshot_compare(
            CompareRequest {
                request_id: r2,
                snapshot_id: sid,
                connection_id: c2,
                db: Some(DST),
            },
            &path,
        )
        .await
    });
    // Progress, then Stop.
    let mut seen = None;
    for _ in 0..2000 {
        if let Some(p) = e.snapshot_progress(&req_id) {
            if p.phase == JobPhase::Comparing && p.count > 0.0 {
                seen = Some(p);
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    assert!(seen.is_some(), "progress was reported");
    assert!(e.cancel(&req_id));
    let cs = job.await.unwrap().unwrap();
    assert!(cs.stopped);
    assert!(cs.compared < cs.total, "{} of {}", cs.compared, cs.total);
    assert_eq!(cs.counts.identical, cs.compared, "counts cover the compared keys only");
    assert!(!cs.only_live_available);
    wipe(&e, &c, DST, &format!("{p}*")).await;
    std::fs::remove_dir_all(dir).ok();
}

// ------------------------------------------------------------------ restore policies

/// 100 snapshot keys; the target has 10 of them, 4 identical.
async fn prepare_target(e: &Engine, c: &str, p: &str) {
    wipe(e, c, DST, &format!("{p}*")).await;
    for i in 0..10 {
        let v = if i < 4 { format!("v{i}") } else { "different".into() };
        cmd(e, c, DST, &["SET", &format!("{p}k{i:03}"), &v]).await;
    }
}

#[tokio::test]
async fn missing_only_and_overwrite_different_follow_snap_18() {
    let Some(url) = env_url("KH_TEST_REDIS_URL") else {
        return;
    };
    let p = prefix("pol");
    let e = Engine::new();
    let c = connect(&e, &url, SRC, false).await;
    for i in 0..100 {
        cmd(&e, &c, SRC, &["SET", &format!("{p}k{i:03}"), &format!("v{i}")]).await;
    }
    let dir = tmpdir();
    let s = capture(&e, &c, SRC, &format!("{p}*"), None, &dir).await;

    prepare_target(&e, &c, &p).await;
    let pl = plan(&e, &c, DST, &dir, &s, Policy::default()).await;
    assert_eq!((pl.counts.create.total, pl.counts.skip.total), (90.0, 10.0));
    assert!(!pl.mirror_allowed, "another db: {:?}", pl.mirror_reason);
    assert!(pl
        .mirror_reason
        .as_deref()
        .unwrap()
        .contains("own connection and database"));
    let r = exec_plan(&e, &c, &pl, None, false, None).await;
    assert_eq!((r.created, r.skipped, r.overwritten), (90.0, 10.0, 0.0));
    assert_eq!(
        text(&cmd(&e, &c, DST, &["GET", &format!("{p}k005")]).await),
        "different",
        "missing only never overwrites"
    );
    // A plan runs once.
    let again = e
        .restore_run(RestoreRunRequest {
            confirmed_keys: None,
            confirmed_deletes: None,
            request_id: rid(),
            connection_id: c.clone(),
            plan_id: pl.plan_id.clone(),
            undo_snapshot_id: None,
            accept_unavailable: false,
            batch_size: None,
        })
        .await;
    assert_eq!(again.unwrap_err().kind, ErrorKind::InvalidInput);

    prepare_target(&e, &c, &p).await;
    let pl = plan(
        &e,
        &c,
        DST,
        &dir,
        &s,
        Policy {
            conflict: ConflictPolicy::OverwriteDifferent,
            ..Default::default()
        },
    )
    .await;
    assert_eq!(
        (
            pl.counts.create.total,
            pl.counts.overwrite.total,
            pl.counts.identical.total
        ),
        (90.0, 6.0, 4.0)
    );
    // Overwrites change existing keys: an undo copy or an explicit "without undo" is required.
    let refused = e
        .restore_run(RestoreRunRequest {
            confirmed_keys: None,
            confirmed_deletes: None,
            request_id: rid(),
            connection_id: c.clone(),
            plan_id: pl.plan_id.clone(),
            undo_snapshot_id: None,
            accept_unavailable: false,
            batch_size: None,
        })
        .await
        .unwrap_err();
    assert_eq!(refused.code.as_deref(), Some("UNDO_REQUIRED"));
    let r = exec_plan(&e, &c, &pl, None, true, Some(7)).await;
    assert_eq!((r.created, r.overwritten, r.identical), (90.0, 6.0, 4.0));
    assert_identical(&compare(&e, &c, DST, &dir, &s).await);
    assert!(
        keys(&e, &c, DST, &format!("{p}*~kh-stage~*")).await.is_empty(),
        "no staging keys left"
    );
    wipe(&e, &c, SRC, &format!("{p}*")).await;
    wipe(&e, &c, DST, &format!("{p}*")).await;
    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test]
async fn partial_restore_writes_only_the_selected_keys() {
    let Some(url) = env_url("KH_TEST_REDIS_URL") else {
        return;
    };
    let p = prefix("part");
    let e = Engine::new();
    let c = connect(&e, &url, SRC, false).await;
    cmd(
        &e,
        &c,
        SRC,
        &[
            "EVAL",
            "for i=1,1000 do redis.call('HSET', ARGV[1]..i, 'f', i) end",
            "0",
            &p,
        ],
    )
    .await;
    let dir = tmpdir();
    let s = capture(&e, &c, SRC, &format!("{p}*"), None, &dir).await;
    assert_eq!(s.key_count, 1000.0);
    let pl = plan(&e, &c, DST, &dir, &s, Policy::default()).await;
    // Category checkbox off, then three rows on.
    let counts = e
        .restore_select(&RestoreSelectRequest {
            plan_id: pl.plan_id.clone(),
            op: SelectOp::Deselect,
            filter: RestoreSelectFilter {
                categories: Some(vec![PlanCategory::Create]),
                ..Default::default()
            },
        })
        .unwrap();
    assert_eq!(
        (counts.create.total, counts.create.selected, counts.planned),
        (1000.0, 0.0, 0.0)
    );
    let chosen = [format!("{p}7"), format!("{p}42"), format!("{p}999")];
    let counts = e
        .restore_select(&RestoreSelectRequest {
            plan_id: pl.plan_id.clone(),
            op: SelectOp::Select,
            filter: RestoreSelectFilter {
                keys: Some(chosen.iter().map(|k| t(k)).collect()),
                ..Default::default()
            },
        })
        .unwrap();
    assert_eq!((counts.selected, counts.planned), (3.0, 3.0));
    let page = e
        .restore_plan_keys(&RestorePlanKeysRequest {
            plan_id: pl.plan_id.clone(),
            categories: Some(vec![PlanCategory::Create]),
            search: Some(format!("{p}4*")),
            type_filter: Some("hash".into()),
            offset: 0,
            limit: 500,
        })
        .unwrap();
    assert_eq!(page.matching, 111.0, "{p}4, {p}40…49, {p}400…499");
    assert_eq!(page.rows.iter().filter(|r| r.selected).count(), 1);
    let mut pl = pl;
    pl.counts = counts;
    let mon = Monitor::start(&url);
    let r = exec_plan(&e, &c, &pl, None, false, None).await;
    let lines = mon.stop(&p);
    assert_eq!((r.planned, r.created), (3.0, 3.0));
    let got = keys(&e, &c, DST, &format!("{p}*")).await;
    let want: HashSet<Vec<u8>> = chosen.iter().map(|k| k.as_bytes().to_vec()).collect();
    assert_eq!(got, want);
    // MONITOR: writes only for those three keys (and their staging names).
    let writes: Vec<&String> = lines
        .iter()
        .filter(|l| {
            !matches!(
                monitor_cmd(l).as_str(),
                "TYPE" | "PTTL" | "PEXPIRETIME" | "EXISTS" | "SCAN" | "HLEN" | "HGETALL" | "HPEXPIRETIME" | "MEMORY"
            )
        })
        .collect();
    assert!(!writes.is_empty());
    for l in &writes {
        assert!(
            chosen
                .iter()
                .any(|k| l.contains(&format!("\"{k}\"")) || l.contains(&format!("\"{k}~kh-stage~"))),
            "write outside the selection: {l}"
        );
    }
    wipe(&e, &c, SRC, &format!("{p}*")).await;
    wipe(&e, &c, DST, &format!("{p}*")).await;
    std::fs::remove_dir_all(dir).ok();
}

// ------------------------------------------------------------------ atomic writes

#[tokio::test]
async fn a_key_created_after_the_preview_is_left_alone() {
    let Some(url) = env_url("KH_TEST_REDIS_URL") else {
        return;
    };
    let p = prefix("late");
    let e = Engine::new();
    let c = connect(&e, &url, SRC, false).await;
    for k in ["a", "b", "k"] {
        cmd(&e, &c, SRC, &["RPUSH", &format!("{p}{k}"), "1", "2", "3"]).await;
    }
    let dir = tmpdir();
    let s = capture(&e, &c, SRC, &format!("{p}*"), None, &dir).await;
    let pl = plan(&e, &c, DST, &dir, &s, Policy::default()).await;
    assert_eq!(pl.counts.create.total, 3.0);
    // Another client creates K between preview and run.
    let other = Engine::new();
    let oc = connect(&other, &url, DST, false).await;
    cmd(&other, &oc, DST, &["SET", &format!("{p}k"), "theirs"]).await;
    let r = exec_plan(&e, &c, &pl, None, false, None).await;
    assert_eq!((r.created, r.skipped_created_after_preview), (2.0, 1.0));
    assert_eq!(text(&cmd(&e, &c, DST, &["GET", &format!("{p}k")]).await), "theirs");
    assert!(
        keys(&e, &c, DST, &format!("{p}*~kh-stage~*")).await.is_empty(),
        "the staging key is gone"
    );
    wipe(&e, &c, SRC, &format!("{p}*")).await;
    wipe(&e, &c, DST, &format!("{p}*")).await;
    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test]
async fn connection_killed_mid_build_leaves_the_real_key_unchanged() {
    let Some(url) = env_url("KH_TEST_REDIS_URL") else {
        return;
    };
    const KILL_DB: u32 = 10;
    let p = prefix("kill");
    let e = Arc::new(Engine::new());
    let c = connect(&e, &url, SRC, false).await;
    // A 120 MiB string: built with SET + APPEND over ~15 pipelines.
    cmd(
        &e,
        &c,
        SRC,
        &[
            "EVAL",
            "redis.call('SET', KEYS[1], string.rep('x', 125829120))",
            "1",
            &format!("{p}big"),
        ],
    )
    .await;
    for i in 1..=3 {
        cmd(&e, &c, SRC, &["SET", &format!("{p}z{i}"), "small"]).await;
    }
    let dir = tmpdir();
    let limits = SnapshotLimits {
        max_value_bytes: 128 << 20,
        ..Default::default()
    };
    let s = capture(&e, &c, SRC, &format!("{p}*"), Some(limits), &dir).await;
    cmd(&e, &c, SRC, &["DEL", &format!("{p}big")]).await;
    assert_eq!(s.key_count, 4.0);
    cmd(&e, &c, KILL_DB, &["SET", &format!("{p}big"), "original"]).await;
    let pl = plan(
        &e,
        &c,
        KILL_DB,
        &dir,
        &s,
        Policy {
            conflict: ConflictPolicy::OverwriteDifferent,
            ..Default::default()
        },
    )
    .await;
    assert_eq!((pl.counts.overwrite.total, pl.counts.create.total), (1.0, 3.0));
    let killer = Engine::new();
    let kc = connect(&killer, &url, 0, false).await;
    let (e2, c2, plan_id) = (e.clone(), c.clone(), pl.plan_id.clone());
    let job = tokio::spawn(async move {
        e2.restore_run(RestoreRunRequest {
            confirmed_keys: None,
            confirmed_deletes: None,
            request_id: rid(),
            connection_id: c2,
            plan_id,
            undo_snapshot_id: None,
            accept_unavailable: true,
            batch_size: None,
        })
        .await
    });
    // Kill every client on db 10 once one of them is appending (mid-build).
    let mut killed = false;
    for _ in 0..3000 {
        let list = text(&cmd(&killer, &kc, 0, &["CLIENT", "LIST"]).await);
        let ids: Vec<String> = list
            .lines()
            .filter(|l| l.contains(&format!(" db={KILL_DB} ")) && l.contains("cmd=append"))
            .filter_map(|l| {
                l.split_whitespace()
                    .find_map(|f| f.strip_prefix("id="))
                    .map(str::to_owned)
            })
            .collect();
        if !ids.is_empty() {
            for id in ids {
                let _ = run(&killer, &kc, Some(0), &[t("CLIENT"), t("KILL"), t("ID"), t(&id)]).await;
            }
            killed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(killed, "the build was seen in CLIENT LIST");
    let r = job.await.unwrap().unwrap();
    assert_eq!(r.accounted(), r.planned, "{r:?}");
    assert_eq!(
        (r.outcome_unknown, r.not_attempted, r.overwritten, r.created),
        (1.0, 3.0, 0.0, 0.0),
        "{r:?}"
    );
    assert_eq!(r.aborted.as_ref().map(|a| a.kind), Some(ErrorKind::OutcomeUnknown));
    // The real key is unchanged; the staging key expires by itself (≤ 10 min).
    assert_eq!(
        text(&cmd(&e, &c, KILL_DB, &["GET", &format!("{p}big")]).await),
        "original"
    );
    let staging = staging_name(format!("{p}big").as_bytes(), "x");
    assert!(staging.starts_with(format!("{p}big~kh-stage~").as_bytes()));
    let left = keys(&e, &c, KILL_DB, &format!("{p}big~kh-stage~*")).await;
    assert_eq!(left.len(), 1, "the partial staging key");
    for k in &left {
        let ttl = int(&run(&e, &c, Some(KILL_DB), &[t("PTTL"), b(k)]).await.unwrap());
        assert!(ttl > 0 && ttl <= 600_000, "safety expiry {ttl}");
    }
    wipe(&e, &c, KILL_DB, &format!("{p}*")).await;
    wipe(&e, &c, SRC, &format!("{p}*")).await;
    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test]
async fn acl_user_limited_to_a_prefix_restores_its_keys() {
    let Some(url) = env_url("KH_TEST_REDIS_ACL_URL") else {
        return;
    };
    const DB: u32 = 10;
    let p = format!("app:{}:", &rid()[..8]);
    let e = Engine::new();
    let admin = connect(&e, &url, DB, false).await;
    for args in [
        vec!["SET", "s", "v"],
        vec!["HSET", "h", "f", "v", "g", "w"],
        vec!["RPUSH", "l", "a", "b"],
        vec!["SADD", "set", "m"],
        vec!["ZADD", "z", "1.5", "m"],
        vec!["XADD", "x", "1-1", "f", "v"],
    ] {
        let mut a: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        a[1] = format!("{p}{}", a[1]);
        let refs: Vec<&str> = a.iter().map(String::as_str).collect();
        cmd(&e, &admin, DB, &refs).await;
    }
    cmd(
        &e,
        &admin,
        DB,
        &["HPEXPIRE", &format!("{p}h"), "3600000", "FIELDS", "1", "f"],
    )
    .await;
    cmd(&e, &admin, DB, &["XGROUP", "CREATE", &format!("{p}x"), "g", "0"]).await;
    let dir = tmpdir();
    let s = capture(&e, &admin, DB, &format!("{p}*"), None, &dir).await;
    assert_eq!(s.key_count, 6.0);
    wipe(&e, &admin, DB, &format!("{p}*")).await;
    let user = format!("kh-app-{}", &rid()[..8]);
    cmd(
        &e,
        &admin,
        DB,
        &["ACL", "SETUSER", &user, "on", ">app-pw", "~app:*", "+@all"],
    )
    .await;
    let app = connect(&e, &acl_as(&url, &user, "app-pw"), DB, false).await;
    let pl = plan(&e, &app, DB, &dir, &s, Policy::default()).await;
    let r = exec_plan(&e, &app, &pl, None, false, None).await;
    cmd(&e, &admin, DB, &["ACL", "DELUSER", &user]).await;
    // The staging names keep the prefix, so `~app:*` allows them.
    assert_eq!((r.created, r.failed), (6.0, 0.0), "{:?}", r.failures);
    assert_identical(&compare(&e, &admin, DB, &dir, &s).await);
    wipe(&e, &admin, DB, &format!("{p}*")).await;
    std::fs::remove_dir_all(dir).ok();
}

// ------------------------------------------------------------------ mirror, TTL policy, gates

#[tokio::test]
async fn mirror_makes_the_scope_match_and_is_gated() {
    let Some(url) = env_url("KH_TEST_REDIS_URL") else {
        return;
    };
    let p = prefix("mir");
    let e = Engine::new();
    let c = connect(&e, &url, SRC, false).await;
    for i in 0..20 {
        cmd(&e, &c, SRC, &["SET", &format!("{p}cart:{i}"), &format!("v{i}")]).await;
    }
    let dir = tmpdir();
    let s = capture(&e, &c, SRC, &format!("{p}cart:*"), None, &dir).await;
    assert_eq!(s.state, SnapshotState::Complete);
    // 5 added, 2 changed → mirror + overwrite: deleted 5, overwritten 2.
    for i in 0..5 {
        cmd(&e, &c, SRC, &["SET", &format!("{p}cart:new{i}"), "x"]).await;
    }
    cmd(&e, &c, SRC, &["SET", &format!("{p}cart:3"), "changed"]).await;
    cmd(&e, &c, SRC, &["SET", &format!("{p}cart:4"), "changed"]).await;
    cmd(&e, &c, SRC, &["SET", &format!("{p}other"), "out of scope"]).await;
    let mirror = Policy {
        conflict: ConflictPolicy::OverwriteDifferent,
        mirror: true,
        ..Default::default()
    };
    let pl = plan(&e, &c, SRC, &dir, &s, mirror).await;
    assert!(pl.mirror_allowed);
    assert_eq!(
        (
            pl.counts.delete.total,
            pl.counts.overwrite.total,
            pl.counts.identical.total
        ),
        (5.0, 2.0, 18.0)
    );
    let dels = e
        .restore_plan_keys(&RestorePlanKeysRequest {
            plan_id: pl.plan_id.clone(),
            categories: Some(vec![PlanCategory::Delete]),
            search: None,
            type_filter: None,
            offset: 0,
            limit: 100,
        })
        .unwrap();
    assert_eq!(dels.rows.len(), 5);
    assert!(dels
        .rows
        .iter()
        .all(|r| r.key_type == "string" && r.selected && r.ttl_after_ms.is_none()));
    let r = exec_plan(&e, &c, &pl, None, true, None).await;
    assert_eq!((r.deleted, r.overwritten, r.identical), (5.0, 2.0, 18.0));
    assert_identical(&compare(&e, &c, SRC, &dir, &s).await);
    assert_eq!(
        text(&cmd(&e, &c, SRC, &["GET", &format!("{p}other")]).await),
        "out of scope"
    );

    // Not for truncated snapshots, key lists, or another target.
    let small = SnapshotLimits {
        max_keys: 3,
        ..Default::default()
    };
    let tr = capture(&e, &c, SRC, &format!("{p}cart:*"), Some(small), &dir).await;
    assert_eq!(tr.state, SnapshotState::Truncated);
    let pl = plan(&e, &c, SRC, &dir, &tr, Policy::default()).await;
    assert_eq!(pl.mirror_reason.as_deref(), Some("Not for truncated snapshots."));
    let err = plan_with(
        &e,
        &c,
        SRC,
        &path_of(&dir, &tr),
        &tr,
        Policy {
            mirror: true,
            ..Default::default()
        },
    )
    .await
    .unwrap_err();
    assert_eq!(err.kind, ErrorKind::InvalidInput);
    let key = e
        .snapshot_capture(
            CaptureRequest {
                request_id: rid(),
                connection_id: c.clone(),
                db: Some(SRC),
                scope: CaptureScope::Key {
                    key: t(&format!("{p}cart:1")),
                },
                name: "one".into(),
                note: None,
                limits: None,
            },
            &dir,
        )
        .await
        .unwrap();
    let pl = plan(&e, &c, SRC, &dir, &key, Policy::default()).await;
    assert_eq!(
        pl.mirror_reason.as_deref(),
        Some("Only for whole-database or pattern snapshots.")
    );
    let pl = plan(&e, &c, DST, &dir, &s, Policy::default()).await;
    assert!(pl.mirror_reason.unwrap().contains("own connection and database"));
    wipe(&e, &c, SRC, &format!("{p}*")).await;
    wipe(&e, &c, DST, &format!("{p}*")).await;
    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test]
async fn ttl_policies_original_and_remaining() {
    let Some(url) = env_url("KH_TEST_REDIS_URL") else {
        return;
    };
    let p = prefix("ttl");
    let e = Engine::new();
    let c = connect(&e, &url, SRC, false).await;
    cmd(&e, &c, SRC, &["SET", &format!("{p}short"), "v", "PX", "2000"]).await;
    cmd(&e, &c, SRC, &["SET", &format!("{p}none"), "v"]).await;
    cmd(&e, &c, SRC, &["SET", &format!("{p}long"), "v", "PX", "3600000"]).await;
    let dir = tmpdir();
    let s = capture(&e, &c, SRC, &format!("{p}*"), None, &dir).await;
    let started = Instant::now();
    tokio::time::sleep(Duration::from_millis(5000)).await;
    // Original expiry → expired since capture.
    let pl = plan(&e, &c, DST, &dir, &s, Policy::default()).await;
    assert_eq!((pl.counts.expired.total, pl.counts.create.total), (1.0, 2.0));
    assert!(pl
        .warnings
        .iter()
        .any(|w| matches!(w, RestoreWarning::Expired { keys } if *keys == 1.0)));
    let rows = e
        .restore_plan_keys(&RestorePlanKeysRequest {
            plan_id: pl.plan_id.clone(),
            categories: Some(vec![PlanCategory::Create]),
            search: Some("long".into()),
            type_filter: None,
            offset: 0,
            limit: 10,
        })
        .unwrap();
    let after = rows.rows[0].ttl_after_ms.unwrap();
    assert!(after > 3_500_000.0 && after < 3_600_000.0, "{after}");
    let r = exec_plan(&e, &c, &pl, None, false, None).await;
    assert_eq!((r.created, r.expired), (2.0, 1.0));
    let expiry = int(&cmd(&e, &c, DST, &["PEXPIRETIME", &format!("{p}long")]).await);
    let src_expiry = int(&cmd(&e, &c, SRC, &["PEXPIRETIME", &format!("{p}long")]).await);
    assert_eq!(expiry, src_expiry, "original expiry time, exact");
    assert_eq!(int(&cmd(&e, &c, DST, &["PTTL", &format!("{p}none")]).await), -1);
    wipe(&e, &c, DST, &format!("{p}*")).await;
    // Remaining TTL: the clock restarts (PTTL ≈ 2000).
    let pl = plan(
        &e,
        &c,
        DST,
        &dir,
        &s,
        Policy {
            ttl: TtlPolicy::Remaining,
            ..Default::default()
        },
    )
    .await;
    assert_eq!(pl.counts.create.total, 3.0);
    exec_plan(&e, &c, &pl, None, false, None).await;
    let pttl = int(&cmd(&e, &c, DST, &["PTTL", &format!("{p}short")]).await);
    assert!(pttl > 1500 && pttl <= 2000, "{pttl}");
    assert!(started.elapsed() > Duration::from_secs(5));
    wipe(&e, &c, DST, &format!("{p}*")).await;
    // No expiry.
    let pl = plan(
        &e,
        &c,
        DST,
        &dir,
        &s,
        Policy {
            ttl: TtlPolicy::None,
            ..Default::default()
        },
    )
    .await;
    exec_plan(&e, &c, &pl, None, false, None).await;
    assert_eq!(int(&cmd(&e, &c, DST, &["PTTL", &format!("{p}long")]).await), -1);
    wipe(&e, &c, SRC, &format!("{p}*")).await;
    wipe(&e, &c, DST, &format!("{p}*")).await;
    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test]
async fn read_only_target_is_refused_before_anything_is_sent() {
    let Some(url) = env_url("KH_TEST_REDIS_URL") else {
        return;
    };
    let p = prefix("ro");
    let e = Engine::new();
    let c = connect(&e, &url, SRC, false).await;
    cmd(&e, &c, SRC, &["SET", &format!("{p}a"), "1"]).await;
    let dir = tmpdir();
    let s = capture(&e, &c, SRC, &format!("{p}*"), None, &dir).await;
    let ro = connect(&e, &url, DST, true).await;
    let err = plan_with(&e, &ro, DST, &path_of(&dir, &s), &s, Policy::default())
        .await
        .unwrap_err();
    assert_eq!(err.kind, ErrorKind::ReadOnlyMode);
    // A forced run is refused too, before any plan lookup or command.
    let err = e
        .restore_run(RestoreRunRequest {
            confirmed_keys: None,
            confirmed_deletes: None,
            request_id: rid(),
            connection_id: ro.clone(),
            plan_id: "forged".into(),
            undo_snapshot_id: None,
            accept_unavailable: true,
            batch_size: None,
        })
        .await
        .unwrap_err();
    assert_eq!(err.kind, ErrorKind::ReadOnlyMode);
    for a in e.activity.since(0.0, Some(&ro), 5000) {
        for w in ["SET", "RENAME", "RENAMENX", "UNLINK", "PEXPIREAT"] {
            assert!(!a.command.split_whitespace().any(|x| x == w), "{}", a.command);
        }
    }
    assert!(keys(&e, &c, DST, &format!("{p}*")).await.is_empty());
    wipe(&e, &c, SRC, &format!("{p}*")).await;
    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test]
async fn noperm_target_aborts_at_the_first_batch() {
    let Some(url) = env_url("KH_TEST_REDIS_ACL_URL") else {
        return;
    };
    const DB: u32 = 10;
    let p = prefix("noperm");
    let e = Engine::new();
    let admin = connect(&e, &url, DB, false).await;
    cmd(
        &e,
        &admin,
        DB,
        &["EVAL", "for i=1,250 do redis.call('SET', ARGV[1]..i, i) end", "0", &p],
    )
    .await;
    let dir = tmpdir();
    let s = capture(&e, &admin, DB, &format!("{p}*"), None, &dir).await;
    wipe(&e, &admin, DB, &format!("{p}*")).await;
    let reader = connect(&e, &acl_as(&url, "reader", "reader-secret"), DB, false).await;
    let pl = plan(&e, &reader, DB, &dir, &s, Policy::default()).await;
    assert_eq!(pl.counts.create.total, 250.0);
    let r = exec_plan(&e, &reader, &pl, None, false, Some(100)).await;
    // Aborted with NOPERM, the rest not attempted, nothing written.
    assert_eq!(r.aborted.as_ref().map(|a| a.kind), Some(ErrorKind::Permission), "{r:?}");
    assert_eq!((r.failed, r.not_attempted, r.created), (100.0, 150.0, 0.0));
    assert!(keys(&e, &admin, DB, &format!("{p}*")).await.is_empty());
    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test]
async fn stop_between_batches_leaves_the_rest_not_attempted() {
    let Some(url) = env_url("KH_TEST_REDIS_URL") else {
        return;
    };
    let p = prefix("stop");
    let e = Arc::new(Engine::new());
    let c = connect(&e, &url, SRC, false).await;
    cmd(
        &e,
        &c,
        SRC,
        &["EVAL", "for i=1,5000 do redis.call('SET', ARGV[1]..i, i) end", "0", &p],
    )
    .await;
    let dir = tmpdir();
    let s = capture(&e, &c, SRC, &format!("{p}*"), None, &dir).await;
    let pl = plan(&e, &c, DST, &dir, &s, Policy::default()).await;
    let req_id = rid();
    let (e2, c2, id, r2) = (e.clone(), c.clone(), pl.plan_id.clone(), req_id.clone());
    let job = tokio::spawn(async move {
        e2.restore_run(RestoreRunRequest {
            confirmed_keys: None,
            confirmed_deletes: None,
            request_id: r2,
            connection_id: c2,
            plan_id: id,
            undo_snapshot_id: None,
            accept_unavailable: false,
            batch_size: Some(10),
        })
        .await
    });
    for _ in 0..5000 {
        if e.snapshot_progress(&req_id)
            .is_some_and(|p| p.phase == JobPhase::Writing && p.count > 0.0)
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    assert!(e.cancel(&req_id));
    let r = job.await.unwrap().unwrap();
    // Stopped mid-run: the rest is not attempted.
    assert!(r.stopped);
    assert!(r.not_attempted > 0.0 && r.created > 0.0, "{r:?}");
    assert_eq!(r.accounted(), r.planned);
    assert_eq!(keys(&e, &c, DST, &format!("{p}*")).await.len() as f64, r.created);
    wipe(&e, &c, SRC, &format!("{p}*")).await;
    wipe(&e, &c, DST, &format!("{p}*")).await;
    std::fs::remove_dir_all(dir).ok();
}

// ------------------------------------------------------------------ cross-version

#[tokio::test]
async fn seed_a_restores_identical_on_the_same_server() {
    let Some((url, p)) = shared_seed() else { return };
    let Some(url6) = env_url("KH_TEST_REDIS6_URL") else {
        return;
    };
    let e = Engine::new();
    let c = connect(&e, &url, SRC, false).await;
    let dir = tmpdir();
    // On S82: SEED-A (modules included) into another db → identical.
    let s = capture(&e, &c, SRC, &format!("{p}*"), None, &dir).await;
    let pl = plan(&e, &c, DST, &dir, &s, Policy::default()).await;
    assert_eq!(pl.counts.create.total, s.key_count, "{:?}", pl.counts);
    let r = exec_plan(&e, &c, &pl, None, false, None).await;
    assert_eq!((r.created, r.failed), (s.key_count, 0.0), "{:?}", r.failures);
    assert_identical(&compare(&e, &c, DST, &dir, &s).await);
    // ZSCORE text identical; HPEXPIRETIME identical.
    let z = format!("{p}z:scores");
    for m in ["pinf", "ninf", "zero", "negzero", "tiny", "big", "tenth"] {
        let a = text(&cmd(&e, &c, SRC, &["ZSCORE", &z, m]).await);
        let b2 = text(&cmd(&e, &c, DST, &["ZSCORE", &z, m]).await);
        assert_eq!(a, b2, "{m}");
    }
    let h = format!("{p}h:fttl");
    let fx = |v: RValue| match v {
        RValue::Array { items, .. } => items.iter().map(int).collect::<Vec<_>>(),
        other => panic!("{other:?}"),
    };
    let args = ["HPEXPIRETIME", h.as_str(), "FIELDS", "5", "a", "b", "c", "d", "e"];
    assert_eq!(fx(cmd(&e, &c, SRC, &args).await), fx(cmd(&e, &c, DST, &args).await));
    wipe(&e, &c, DST, &format!("{p}*")).await;
    // On R62: SEED-A from db 14 into db 15.
    const FROM: u32 = 14;
    const TO: u32 = 15;
    let q = prefix("r62same");
    seed(&url6, FROM, &["--flush", "--lite", "--prefix", &q]);
    let c6 = connect(&e, &url6, FROM, false).await;
    cmd(&e, &c6, FROM, &["DEL", &format!("{q}ttl:0")]).await;
    cmd(&e, &c6, TO, &["FLUSHDB"]).await;
    let s6 = capture(&e, &c6, FROM, &format!("{q}*"), None, &dir).await;
    let pl = plan(&e, &c6, TO, &dir, &s6, Policy::default()).await;
    let r = exec_plan(&e, &c6, &pl, None, false, None).await;
    assert_eq!((r.created, r.failed), (s6.key_count, 0.0), "{:?}", r.failures);
    assert_identical(&compare(&e, &c6, TO, &dir, &s6).await);
    cmd(&e, &c6, FROM, &["FLUSHDB"]).await;
    cmd(&e, &c6, TO, &["FLUSHDB"]).await;
    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test]
async fn seed_a_from_82_to_62_restores_every_core_key() {
    let Some((url, p)) = shared_seed() else { return };
    let Some(url6) = env_url("KH_TEST_REDIS6_URL") else {
        return;
    };
    const DB6: u32 = 11;
    let e = Engine::new();
    let c = connect(&e, &url, SRC, false).await;
    let dir = tmpdir();
    let s = capture(&e, &c, SRC, &format!("{p}*"), None, &dir).await;
    assert_eq!(s.state, SnapshotState::Complete);
    let c6 = connect(&e, &url6, DB6, false).await;
    cmd(&e, &c6, DB6, &["FLUSHDB"]).await;
    let pl = plan(&e, &c6, DB6, &dir, &s, Policy::default()).await;
    // h:fttl skipped by default, module keys not restorable here.
    assert_eq!(pl.counts.not_restorable.total, 4.0, "{:?}", pl.counts);
    let nr = e
        .restore_plan_keys(&RestorePlanKeysRequest {
            plan_id: pl.plan_id.clone(),
            categories: Some(vec![PlanCategory::NotRestorable]),
            search: None,
            type_filter: None,
            offset: 0,
            limit: 10,
        })
        .unwrap();
    let reason = |k: &str| {
        nr.rows
            .iter()
            .find(|r| Arg::Bytes { b64: r.key.b64.clone() }.into_bytes().unwrap() == format!("{p}{k}").as_bytes())
            .and_then(|r| match &r.note {
                Some(PlanNote::NotRestorable { reason }) => Some(reason.clone()),
                _ => None,
            })
            .unwrap_or_else(|| panic!("{k} not listed"))
    };
    assert!(
        reason("h:fttl").contains("field TTLs need Redis 7.4"),
        "{}",
        reason("h:fttl")
    );
    let j = reason("j:doc");
    assert!(
        j.contains("server 6.2 is older than 8.2") && j.contains("module ReJSON not loaded"),
        "{j}"
    );
    assert!(pl
        .warnings
        .iter()
        .any(|w| matches!(w, RestoreWarning::FieldTtlsUnsupported { keys, .. } if *keys == 1.0)));
    assert!(pl
        .warnings
        .iter()
        .any(|w| matches!(w, RestoreWarning::StreamMetaDropped { keys } if *keys == 1.0)));
    assert!(pl
        .warnings
        .iter()
        .any(|w| matches!(w, RestoreWarning::StreamPending { pending, consumers, .. } if *pending == 10.0 && *consumers == 2.0)));
    let r = exec_plan(&e, &c6, &pl, None, false, None).await;
    assert_eq!((r.failed, r.not_restorable), (0.0, 4.0), "{:?}", r.failures);
    assert_eq!(r.dropped.stream_meta, 1.0);
    assert_eq!(r.dropped.pending_groups, 1.0);
    let cs = compare(&e, &c6, DB6, &dir, &s).await;
    assert_eq!(cs.counts.identical, s.key_count - 4.0, "{:?}", cs.counts);
    let only = compare_rows(&e, &cs, &[CompareCategory::OnlyInSnapshot]).await;
    let mut want: Vec<String> = ["bf:filter", "h:fttl", "j:doc", "ts:series"]
        .iter()
        .map(|k| format!("{p}{k}"))
        .collect();
    want.sort();
    assert_eq!(row_keys(&only), want);
    // "Restore without field TTLs" puts h:fttl back without them.
    let pl = plan(
        &e,
        &c6,
        DB6,
        &dir,
        &s,
        Policy {
            fallback: FieldTtlFallback::DropFieldTtls,
            ..Default::default()
        },
    )
    .await;
    assert_eq!((pl.counts.create.total, pl.counts.not_restorable.total), (1.0, 3.0));
    let r = exec_plan(&e, &c6, &pl, None, false, None).await;
    assert_eq!((r.created, r.dropped.field_ttls), (1.0, 1.0));
    assert_eq!(int(&cmd(&e, &c6, DB6, &["HLEN", &format!("{p}h:fttl")]).await), 5);
    cmd(&e, &c6, DB6, &["FLUSHDB"]).await;
    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test]
async fn seed_a_from_62_to_82_is_identical() {
    let Some(url) = env_url("KH_TEST_REDIS_URL") else {
        return;
    };
    let Some(url6) = env_url("KH_TEST_REDIS6_URL") else {
        return;
    };
    const DB6: u32 = 12;
    let p = prefix("r62");
    seed(&url6, DB6, &["--flush", "--lite", "--prefix", &p]);
    let e = Engine::new();
    let c6 = connect(&e, &url6, DB6, false).await;
    cmd(&e, &c6, DB6, &["DEL", &format!("{p}ttl:0")]).await;
    let dir = tmpdir();
    let s = capture(&e, &c6, DB6, &format!("{p}*"), None, &dir).await;
    let c = connect(&e, &url, DST, false).await;
    let pl = plan(&e, &c, DST, &dir, &s, Policy::default()).await;
    assert_eq!(pl.counts.create.total, s.key_count);
    let r = exec_plan(&e, &c, &pl, None, false, None).await;
    assert_eq!(r.created, s.key_count, "{:?}", r.failures);
    // The restored copy is identical.
    assert_identical(&compare(&e, &c, DST, &dir, &s).await);
    wipe(&e, &c, DST, &format!("{p}*")).await;
    cmd(&e, &c6, DB6, &["FLUSHDB"]).await;
    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test]
async fn resp_export_piped_into_62_differs_only_by_the_listed_omissions() {
    let Some((url, p)) = shared_seed() else { return };
    let Some(url6) = env_url("KH_TEST_REDIS6_URL") else {
        return;
    };
    const DB6: u32 = 13;
    let e = Engine::new();
    let c = connect(&e, &url, SRC, false).await;
    let dir = tmpdir();
    let s = capture(&e, &c, SRC, &format!("{p}*"), None, &dir).await;
    let out = dir.join("seed.resp");
    let rep = e
        .library
        .snapshot_export(
            &rid(),
            path_of(&dir, &s),
            out.clone(),
            ExportFormat::Resp,
            Some(RespLevel::R62),
            None,
        )
        .await
        .unwrap();
    let c6 = connect(&e, &url6, DB6, false).await;
    cmd(&e, &c6, DB6, &["FLUSHDB"]).await;
    let o = std::process::Command::new("bash")
        .arg("-c")
        .arg(format!(
            "redis-cli --no-auth-warning -u '{url6}' -n {DB6} --pipe < '{}'",
            out.display()
        ))
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr);
    assert!(said.contains("errors: 0"), "{said}");
    // Differences only for the omissions the export listed.
    let cs = compare(&e, &c6, DB6, &dir, &s).await;
    let mut omitted: Vec<String> = rep
        .omitted
        .iter()
        .filter(|o| o.reason.left_out())
        .map(|o| String::from_utf8_lossy(&Arg::Bytes { b64: o.key.b64.clone() }.into_bytes().unwrap()).into_owned())
        .collect();
    omitted.sort();
    assert_eq!(
        row_keys(&compare_rows(&e, &cs, &[CompareCategory::OnlyInSnapshot]).await),
        omitted
    );
    let fttl: Vec<String> = rep
        .omitted
        .iter()
        .filter(|o| o.reason == OmitReason::FieldTtlsDropped)
        .map(|o| String::from_utf8_lossy(&Arg::Bytes { b64: o.key.b64.clone() }.into_bytes().unwrap()).into_owned())
        .collect();
    let value = compare_rows(&e, &cs, &[CompareCategory::ValueDiffers]).await;
    assert_eq!(row_keys(&value), fttl, "only the field TTLs differ");
    assert_eq!(value[0].change.field_ttls, 3.0);
    let n = &cs.counts;
    assert_eq!((n.type_differs, n.ttl_differs, n.only_live), (0.0, 0.0, 0.0), "{n:?}");
    cmd(&e, &c6, DB6, &["FLUSHDB"]).await;
    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test]
async fn cluster_and_standalone_restore_both_ways() {
    let Some((url, sp)) = shared_seed() else { return };
    let Some(seeds) = common_topology::env_list("KH_TEST_CLUSTER_SEEDS") else {
        return;
    };
    let e = Engine::new();
    let cl = common_topology::connect(&e, common_topology::cluster_profile(&seeds)).await;
    let p = prefix("cl");
    seed(
        &format!("redis://{}", seeds[0]),
        0,
        &["--cluster", "--lite", "--no-modules", "--prefix", &p],
    );
    let c = connect(&e, &url, DST, false).await;
    run(&e, &cl, None, &[t("DEL"), t(&format!("{p}ttl:0"))]).await.unwrap();
    let dir = tmpdir();
    // Cluster snapshot → S82 → identical.
    let s = capture(&e, &cl, 0, &format!("{p}*"), None, &dir).await;
    assert_eq!(s.state, SnapshotState::Complete);
    let pl = plan(&e, &c, DST, &dir, &s, Policy::default()).await;
    assert!(!pl.target.cluster_db0);
    let r = exec_plan(&e, &c, &pl, None, false, None).await;
    assert_eq!((r.created, r.failed), (s.key_count, 0.0), "{:?}", r.failures);
    assert_identical(&compare(&e, &c, DST, &dir, &s).await);
    // S82 snapshot (SEED-A lite with modules) → Cluster (db 0): routed by slot.
    let s2 = capture(&e, &c, SRC, &format!("{sp}*"), None, &dir).await;
    let dir2 = dir.clone();
    let pl = plan(&e, &cl, 5, &dir2, &s2, Policy::default()).await;
    assert!(pl.target.cluster_db0 && pl.target.db == 0);
    assert!(pl.warnings.iter().any(|w| matches!(w, RestoreWarning::ClusterTarget)));
    let r = exec_plan(&e, &cl, &pl, None, false, None).await;
    assert_eq!(r.failed, 0.0, "{:?}", r.failures);
    let cs = compare(&e, &cl, 0, &dir2, &s2).await;
    assert_eq!(
        cs.counts.identical + cs.counts.only_in_snapshot,
        s2.key_count,
        "{:?}",
        cs.counts
    );
    assert_eq!(
        cs.counts.only_in_snapshot, r.not_restorable,
        "only keys not restorable here are missing"
    );
    assert_eq!(cs.counts.differences(), cs.counts.only_in_snapshot);
    // Cleanup.
    wipe(&e, &cl, 0, &format!("{p}*")).await;
    wipe(&e, &cl, 0, &format!("{sp}*")).await;
    wipe(&e, &c, DST, &format!("{p}*")).await;
    std::fs::remove_dir_all(dir).ok();
}

// ------------------------------------------------------------------ undo

#[tokio::test]
async fn bulk_delete_then_undo_brings_every_key_back() {
    let Some(url) = env_url("KH_TEST_REDIS_URL") else {
        return;
    };
    let p = prefix("undodel");
    let e = Engine::new();
    let c = connect(&e, &url, DST, false).await;
    cmd(&e, &c, DST, &["EVAL", "for i=1,1000 do redis.call('HSET', ARGV[1]..'user:'..i, 'n', i) if i % 3 == 0 then redis.call('PEXPIRE', ARGV[1]..'user:'..i, 3600000 + i) end end", "0", &p]).await;
    let dir = tmpdir();
    let before = capture(&e, &c, DST, &format!("{p}*"), None, &dir).await;
    let bp = e
        .bulk_plan(BulkPlanRequest {
            request_id: rid(),
            connection_id: c.clone(),
            db: Some(DST),
            pattern: t(&format!("{p}user:*")),
            type_filter: None,
            max_keys: None,
        })
        .await
        .unwrap();
    assert_eq!(bp.total, 1000.0);
    let label = format!("bulk delete of `{p}user:*` — 1,000 keys");
    let u = e
        .undo_capture(
            UndoCaptureRequest {
                request_id: rid(),
                connection_id: c.clone(),
                db: None,
                source: UndoSource::BulkPlan {
                    plan_id: bp.plan_id.clone(),
                    action: BulkAction::Delete,
                },
                operation_label: label.clone(),
            },
            &settings(),
            &dir,
        )
        .await
        .unwrap();
    let undo = u.snapshot.expect("undo copy");
    assert!(u.unavailable.is_none());
    assert_eq!(
        (undo.kind, undo.scope.kind, undo.key_count),
        (SnapshotKind::Automatic, ScopeKind::KeyList, 1000.0)
    );
    assert_eq!(undo.operation.as_ref().unwrap().kind, OperationKind::BulkDelete);
    assert_eq!(undo.name, format!("Before {label}"));
    let rep = e
        .bulk_run(BulkRunRequest {
            confirmed_keys: None,
            request_id: rid(),
            connection_id: c.clone(),
            plan_id: bp.plan_id,
            action: BulkAction::Delete,
            batch_size: None,
        })
        .await
        .unwrap();
    assert_eq!(rep.done, 1000.0);
    // Undo: the automatic snapshot restored in undo mode (overwrite different + original expiry).
    let pl = plan(
        &e,
        &c,
        DST,
        &dir,
        &undo,
        Policy {
            conflict: ConflictPolicy::OverwriteDifferent,
            undo: true,
            ..Default::default()
        },
    )
    .await;
    assert!(pl.undo && !pl.mirror_allowed);
    assert_eq!(pl.counts.create.total, 1000.0);
    let r = exec_plan(&e, &c, &pl, None, false, None).await;
    assert_eq!(r.created, 1000.0);
    // Compare with the automatic snapshot and the state before = identical, TTLs ±1 s.
    assert_identical(&compare(&e, &c, DST, &dir, &undo).await);
    assert_identical(&compare(&e, &c, DST, &dir, &before).await);
    wipe(&e, &c, DST, &format!("{p}*")).await;
    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test]
async fn bulk_set_ttl_then_undo_restores_ttls_without_value_writes() {
    let Some(url) = env_url("KH_TEST_REDIS_URL") else {
        return;
    };
    let p = prefix("undottl");
    let e = Engine::new();
    let c = connect(&e, &url, DST, false).await;
    cmd(&e, &c, DST, &["EVAL", "for i=1,500 do redis.call('SET', ARGV[1]..i, i) if i % 2 == 0 then redis.call('PEXPIRE', ARGV[1]..i, 7200000 + i) end end", "0", &p]).await;
    let dir = tmpdir();
    let original: Vec<(String, i64)> = {
        let mut v = vec![];
        for i in [1, 2, 3, 250, 499, 500] {
            let k = format!("{p}{i}");
            v.push((k.clone(), int(&cmd(&e, &c, DST, &["PEXPIRETIME", &k]).await)));
        }
        v
    };
    let bp = e
        .bulk_plan(BulkPlanRequest {
            request_id: rid(),
            connection_id: c.clone(),
            db: Some(DST),
            pattern: t(&format!("{p}*")),
            type_filter: None,
            max_keys: None,
        })
        .await
        .unwrap();
    let action = BulkAction::Expire { ttl_ms: 60_000.0 };
    let u = e
        .undo_capture(
            UndoCaptureRequest {
                request_id: rid(),
                connection_id: c.clone(),
                db: None,
                source: UndoSource::BulkPlan {
                    plan_id: bp.plan_id.clone(),
                    action,
                },
                operation_label: "bulk Set TTL 60 s".into(),
            },
            &settings(),
            &dir,
        )
        .await
        .unwrap();
    let undo = u.snapshot.unwrap();
    assert_eq!(undo.operation.as_ref().unwrap().kind, OperationKind::BulkExpire);
    e.bulk_run(BulkRunRequest {
        confirmed_keys: None,
        request_id: rid(),
        connection_id: c.clone(),
        plan_id: bp.plan_id,
        action,
        batch_size: None,
    })
    .await
    .unwrap();
    assert!(int(&cmd(&e, &c, DST, &["PTTL", &format!("{p}1")]).await) <= 60_000);
    let pl = plan(
        &e,
        &c,
        DST,
        &dir,
        &undo,
        Policy {
            conflict: ConflictPolicy::OverwriteDifferent,
            undo: true,
            ..Default::default()
        },
    )
    .await;
    // Only TTL-only rows: the TTLs changed, the values didn't.
    assert_eq!(
        (pl.counts.ttl_only.total, pl.counts.total),
        (500.0, 500.0),
        "{:?}",
        pl.counts
    );
    let mon = Monitor::start(&url);
    let r = exec_plan(&e, &c, &pl, None, true, None).await;
    let lines = mon.stop(&p);
    assert_eq!(r.ttl_updated, 500.0);
    // PTTL back to the originals (-1 where there was none); no value writes.
    for (k, x) in original {
        let now = int(&cmd(&e, &c, DST, &["PEXPIRETIME", &k]).await);
        if x < 0 {
            assert_eq!(int(&cmd(&e, &c, DST, &["PTTL", &k]).await), -1, "{k}");
        } else {
            assert!((now - x).abs() <= 1000, "{k}: {now} vs {x}");
        }
    }
    let writes: HashSet<String> = lines
        .iter()
        .map(|l| monitor_cmd(l))
        .filter(|c| !matches!(c.as_str(), "TYPE" | "PTTL" | "PEXPIRETIME" | "EXISTS" | "SCAN"))
        .collect();
    let allowed: HashSet<String> = ["PEXPIREAT", "PERSIST"].iter().map(|s| s.to_string()).collect();
    assert!(writes.is_subset(&allowed) && !writes.is_empty(), "{writes:?}");
    wipe(&e, &c, DST, &format!("{p}*")).await;
    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test]
async fn overwrite_restore_then_undo_returns_to_the_state_before() {
    let Some(url) = env_url("KH_TEST_REDIS_URL") else {
        return;
    };
    let p = prefix("undores");
    let e = Engine::new();
    let c = connect(&e, &url, SRC, false).await;
    // The snapshot: a, b (different from the target), c, d (missing on the target).
    for (k, v) in [("a", "snap-a"), ("b", "snap-b"), ("c", "snap-c"), ("d", "snap-d")] {
        cmd(&e, &c, SRC, &["SET", &format!("{p}{k}"), v]).await;
    }
    cmd(&e, &c, SRC, &["HSET", &format!("{p}h"), "f", "snap"]).await;
    let dir = tmpdir();
    let s = capture(&e, &c, SRC, &format!("{p}*"), None, &dir).await;
    // The target before: a, b with other values and TTLs, h the same, x only there.
    cmd(&e, &c, DST, &["SET", &format!("{p}a"), "live-a", "PX", "3600000"]).await;
    cmd(&e, &c, DST, &["RPUSH", &format!("{p}b"), "live-b"]).await;
    cmd(&e, &c, DST, &["HSET", &format!("{p}h"), "f", "snap"]).await;
    cmd(&e, &c, DST, &["SET", &format!("{p}x"), "only live"]).await;
    let before = capture(&e, &c, DST, &format!("{p}*"), None, &dir).await;
    let pl = plan(
        &e,
        &c,
        DST,
        &dir,
        &s,
        Policy {
            conflict: ConflictPolicy::OverwriteDifferent,
            ..Default::default()
        },
    )
    .await;
    assert_eq!(
        (
            pl.counts.create.total,
            pl.counts.overwrite.total,
            pl.counts.identical.total
        ),
        (2.0, 2.0, 1.0)
    );
    let u = e
        .undo_capture(
            UndoCaptureRequest {
                request_id: rid(),
                connection_id: c.clone(),
                db: None,
                source: UndoSource::RestorePlan {
                    plan_id: pl.plan_id.clone(),
                },
                operation_label: "restore of test".into(),
            },
            &settings(),
            &dir,
        )
        .await
        .unwrap();
    let undo = u.snapshot.unwrap();
    assert_eq!(undo.key_count, 4.0, "2 overwritten + 2 absent markers");
    // The undo copy belongs to this plan and selection.
    let wrong = e
        .restore_run(RestoreRunRequest {
            confirmed_keys: None,
            confirmed_deletes: None,
            request_id: rid(),
            connection_id: c.clone(),
            plan_id: pl.plan_id.clone(),
            undo_snapshot_id: Some("someone-else".into()),
            accept_unavailable: false,
            batch_size: None,
        })
        .await
        .unwrap_err();
    assert_eq!(wrong.kind, ErrorKind::InvalidInput);
    let r = exec_plan(&e, &c, &pl, Some(undo.id.clone()), false, None).await;
    assert_eq!((r.created, r.overwritten), (2.0, 2.0));
    assert_eq!(r.undo_snapshot_id.as_deref(), Some(undo.id.as_str()));
    // Undo → the target is as before, created keys deleted (absent markers).
    let pl = plan(
        &e,
        &c,
        DST,
        &dir,
        &undo,
        Policy {
            conflict: ConflictPolicy::OverwriteDifferent,
            undo: true,
            ..Default::default()
        },
    )
    .await;
    assert_eq!(
        (pl.counts.overwrite.total, pl.counts.delete.total),
        (2.0, 2.0),
        "{:?}",
        pl.counts
    );
    exec_plan(&e, &c, &pl, None, true, None).await;
    assert_identical(&compare(&e, &c, DST, &dir, &before).await);
    // Without undo mode, absent markers are not restorable (only Undo uses them).
    let pl = plan(&e, &c, DST, &dir, &undo, Policy::default()).await;
    assert_eq!(pl.counts.not_restorable.total, 2.0);
    wipe(&e, &c, SRC, &format!("{p}*")).await;
    wipe(&e, &c, DST, &format!("{p}*")).await;
    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test]
async fn undo_copy_limits_and_incomplete_copies_are_unavailable() {
    let Some(url) = env_url("KH_TEST_REDIS_URL") else {
        return;
    };
    let p = prefix("undolim");
    let e = Engine::new();
    let c = connect(&e, &url, DST, false).await;
    cmd(
        &e,
        &c,
        DST,
        &["EVAL", "for i=1,20 do redis.call('SET', ARGV[1]..i, i) end", "0", &p],
    )
    .await;
    cmd(
        &e,
        &c,
        DST,
        &[
            "EVAL",
            "redis.call('SET', KEYS[1], string.rep('x', 2097152))",
            "1",
            &format!("{p}big"),
        ],
    )
    .await;
    let dir = tmpdir();
    let keys_src = |n: usize| UndoSource::Keys {
        keys: (1..=n).map(|i| t(&format!("{p}{i}"))).collect(),
    };
    let req = |source| UndoCaptureRequest {
        request_id: rid(),
        connection_id: c.clone(),
        db: Some(DST),
        source,
        operation_label: "key delete".into(),
    };
    // More keys than the limit.
    let s = AutoSnapshotSettings {
        max_keys: 10,
        ..settings()
    };
    let u = e.undo_capture(req(keys_src(20)), &s, &dir).await.unwrap();
    let un = u.unavailable.unwrap();
    assert!(u.snapshot.is_none());
    assert_eq!(
        (un.reason, un.keys, un.limit_keys),
        (UndoUnavailableReason::TooManyKeys, 20.0, 10.0)
    );
    // Larger than the byte limit (1 MiB): a 2 MiB string.
    let s = AutoSnapshotSettings {
        max_bytes: (1u64 << 20) as f64,
        ..settings()
    };
    let u = e
        .undo_capture(
            req(UndoSource::Keys {
                keys: vec![t(&format!("{p}big"))],
            }),
            &s,
            &dir,
        )
        .await
        .unwrap();
    assert_eq!(u.unavailable.unwrap().reason, UndoUnavailableReason::TooLarge);
    // Off in Settings.
    let s = AutoSnapshotSettings {
        enabled: false,
        ..settings()
    };
    let u = e.undo_capture(req(keys_src(1)), &s, &dir).await.unwrap();
    assert_eq!(u.unavailable.unwrap().reason, UndoUnavailableReason::Disabled);
    // Within the limits: a single-key delete copy.
    let u = e.undo_capture(req(keys_src(1)), &settings(), &dir).await.unwrap();
    let one = u.snapshot.unwrap();
    assert_eq!(
        (one.key_count, one.operation.unwrap().kind),
        (1.0, OperationKind::KeyDelete)
    );
    // Nothing is kept for unavailable copies: only the one saved copy is in the folder.
    let files: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().collect();
    assert_eq!(files.len(), 1, "{files:?}");
    wipe(&e, &c, DST, &format!("{p}*")).await;
    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test]
async fn undo_copy_with_forbidden_keys_is_unavailable() {
    let Some(url) = env_url("KH_TEST_REDIS_ACL_URL") else {
        return;
    };
    const DB: u32 = 10;
    let p = prefix("undoacl");
    let e = Engine::new();
    let admin = connect(&e, &url, DB, false).await;
    cmd(&e, &admin, DB, &["SET", &format!("{p}secret"), "v"]).await;
    let user = format!("kh-app-{}", &rid()[..8]);
    cmd(
        &e,
        &admin,
        DB,
        &["ACL", "SETUSER", &user, "on", ">pw", "~app:*", "+@all"],
    )
    .await;
    let app = connect(&e, &acl_as(&url, &user, "pw"), DB, false).await;
    let dir = tmpdir();
    let u = e
        .undo_capture(
            UndoCaptureRequest {
                request_id: rid(),
                connection_id: app.clone(),
                db: Some(DB),
                source: UndoSource::Keys {
                    keys: vec![t(&format!("{p}secret"))],
                },
                operation_label: "key delete".into(),
            },
            &settings(),
            &dir,
        )
        .await
        .unwrap();
    cmd(&e, &admin, DB, &["ACL", "DELUSER", &user]).await;
    let un = u.unavailable.unwrap();
    assert_eq!(
        (un.reason, un.skipped.forbidden),
        (UndoUnavailableReason::Incomplete, 1.0),
        "{}",
        un.message
    );
    assert!(
        std::fs::read_dir(&dir).unwrap().next().is_none(),
        "the partial copy is discarded"
    );
    cmd(&e, &admin, DB, &["DEL", &format!("{p}secret")]).await;
    std::fs::remove_dir_all(dir).ok();
}

// ------------------------------------------------------------------ performance (ignored)

/// Compare (45 s) and restore (60 s) of 100,000 small keys.
#[tokio::test]
#[ignore]
async fn perf_compare_and_restore_of_100k_small_keys() {
    let Some(url) = env_url("KH_TEST_REDIS_URL") else {
        return;
    };
    let p = prefix("perf");
    let e = Engine::new();
    let c = connect(&e, &url, SRC, false).await;
    cmd(
        &e,
        &c,
        SRC,
        &[
            "EVAL",
            "for i=1,100000 do redis.call('SET', ARGV[1]..'bulk:'..i, string.rep('x', 64)..i) end",
            "0",
            &p,
        ],
    )
    .await;
    let dir = tmpdir();
    let s = capture(&e, &c, SRC, &format!("{p}*"), None, &dir).await;
    assert_eq!(s.key_count, 100_000.0);
    let t0 = Instant::now();
    let cs = compare(&e, &c, SRC, &dir, &s).await;
    let compare_s = t0.elapsed().as_secs_f64();
    assert_identical(&cs);
    let t0 = Instant::now();
    let pl = plan(&e, &c, DST, &dir, &s, Policy::default()).await;
    let r = exec_plan(&e, &c, &pl, None, false, None).await;
    let restore_s = t0.elapsed().as_secs_f64();
    assert_eq!(r.created, 100_000.0);
    eprintln!("PERF compare 100k: {compare_s:.2} s; restore 100k (plan + run): {restore_s:.2} s");
    assert!(compare_s < 45.0 && restore_s < 60.0);
    wipe(&e, &c, SRC, &format!("{p}*")).await;
    wipe(&e, &c, DST, &format!("{p}*")).await;
    std::fs::remove_dir_all(dir).ok();
}

/// The final TTL and the rename are one script, so a lost
/// connection can't leave a staging key without its safety expiry. A refused
/// RENAMENX (key created after the preview) removes the staging key in the
/// same step.
#[tokio::test]
async fn final_step_is_one_atomic_script() {
    let Some(url) = env_url("KH_TEST_REDIS_URL") else {
        return;
    };
    let p = prefix("atomic");
    let e = Engine::new();
    let c = connect(&e, &url, SRC, false).await;
    for (k, ttl) in [("a", None), ("b", Some("3600000")), ("late", None)] {
        cmd(&e, &c, SRC, &["SET", &format!("{p}{k}"), "v"]).await;
        if let Some(ms) = ttl {
            cmd(&e, &c, SRC, &["PEXPIRE", &format!("{p}{k}"), ms]).await;
        }
    }
    let dir = tmpdir();
    let s = capture(&e, &c, SRC, &format!("{p}*"), None, &dir).await;
    wipe(&e, &c, DST, &format!("{p}*")).await;
    let pl = plan(&e, &c, DST, &dir, &s, Policy::default()).await;
    assert_eq!(pl.counts.create.total, 3.0);
    // Created by someone else after the preview: RENAMENX is refused.
    cmd(&e, &c, DST, &["SET", &format!("{p}late"), "theirs"]).await;
    let mon = Monitor::start(&url);
    let r = exec_plan(&e, &c, &pl, None, false, None).await;
    let lines = mon.stop(&p);
    assert_eq!((r.created, r.skipped_created_after_preview), (2.0, 1.0), "{r:?}");
    // No PERSIST / PEXPIREAT / RENAME on a staging key outside a script.
    for l in &lines {
        let outside = !l.contains(" lua]");
        let cmd = monitor_cmd(l);
        if outside && l.contains("~kh-stage~") {
            assert!(
                !matches!(cmd.as_str(), "PERSIST" | "PEXPIREAT" | "RENAME" | "RENAMENX"),
                "final step not atomic: {l}"
            );
        }
    }
    assert!(
        lines.iter().any(|l| monitor_cmd(l) == "EVAL" && l.contains("RENAMENX")),
        "{lines:?}"
    );
    assert!(keys(&e, &c, DST, &format!("{p}*~kh-stage~*")).await.is_empty());
    assert_eq!(int(&cmd(&e, &c, DST, &["PTTL", &format!("{p}a")]).await), -1);
    assert!(int(&cmd(&e, &c, DST, &["PTTL", &format!("{p}b")]).await) > 3_000_000);
    let theirs = cmd(&e, &c, DST, &["GET", &format!("{p}late")]).await;
    assert!(
        format!("{theirs:?}").contains("theirs") || format!("{theirs:?}").contains("dGhlaXJz"),
        "{theirs:?}"
    );
    wipe(&e, &c, SRC, &format!("{p}*")).await;
    wipe(&e, &c, DST, &format!("{p}*")).await;
    std::fs::remove_dir_all(dir).ok();
}

// ------------------------------------------------------------------ data safety

/// Mirror deletes exactly the previewed (and still
/// selected) keys. A key added to the scope after the preview, a deselected
/// deletion and a key changed after the preview (planned "identical") are
/// never touched.
#[tokio::test]
async fn mirror_deletes_exactly_the_previewed_keys() {
    let Some(url) = env_url("KH_TEST_REDIS_URL") else {
        return;
    };
    let p = prefix("mirx");
    let e = Engine::new();
    let c = connect(&e, &url, SRC, false).await;
    for i in 0..10 {
        cmd(&e, &c, SRC, &["SET", &format!("{p}cart:{i}"), &format!("v{i}")]).await;
    }
    let dir = tmpdir();
    let s = capture(&e, &c, SRC, &format!("{p}cart:*"), None, &dir).await;
    assert_eq!(s.state, SnapshotState::Complete);
    for i in 0..3 {
        cmd(&e, &c, SRC, &["SET", &format!("{p}cart:new{i}"), "x"]).await;
    }
    let pl = plan(
        &e,
        &c,
        SRC,
        &dir,
        &s,
        Policy {
            conflict: ConflictPolicy::OverwriteDifferent,
            mirror: true,
            ..Default::default()
        },
    )
    .await;
    assert_eq!((pl.counts.delete.total, pl.counts.identical.total), (3.0, 10.0));
    // The user unticks one deletion.
    let counts = e
        .restore_select(&RestoreSelectRequest {
            plan_id: pl.plan_id.clone(),
            op: SelectOp::Deselect,
            filter: RestoreSelectFilter {
                keys: Some(vec![t(&format!("{p}cart:new1"))]),
                ..Default::default()
            },
        })
        .unwrap();
    assert_eq!(counts.delete.selected, 2.0);
    // After the preview: a new key in the scope, and a planned-identical key changes.
    cmd(&e, &c, SRC, &["SET", &format!("{p}cart:late"), "after the preview"]).await;
    cmd(
        &e,
        &c,
        SRC,
        &["SET", &format!("{p}cart:0"), "changed after the preview"],
    )
    .await;
    let mut pl = pl;
    pl.counts = counts;
    let r = exec_plan(&e, &c, &pl, None, true, None).await;
    assert_eq!((r.deleted, r.overwritten, r.created), (2.0, 0.0, 0.0), "{r:?}");
    for (k, v) in [
        ("cart:new1", "x"),
        ("cart:late", "after the preview"),
        ("cart:0", "changed after the preview"),
    ] {
        assert_eq!(text(&cmd(&e, &c, SRC, &["GET", &format!("{p}{k}")]).await), v, "{k}");
    }
    for k in ["cart:new0", "cart:new2"] {
        assert_eq!(int(&cmd(&e, &c, SRC, &["EXISTS", &format!("{p}{k}")]).await), 0, "{k}");
    }
    assert!(keys(&e, &c, SRC, &format!("{p}*~kh-stage~*")).await.is_empty());
    wipe(&e, &c, SRC, &format!("{p}*")).await;
    std::fs::remove_dir_all(dir).ok();
}

/// XINFO GROUPS → (name, last-delivered-id, entries-read) per group.
fn groups(v: &RValue) -> Vec<(String, String, String)> {
    let RValue::Array { items, .. } = v else {
        panic!("{v:?}")
    };
    items
        .iter()
        .map(|g| {
            let get = |name: &str| -> String {
                let pairs: Vec<(&RValue, &RValue)> = match g {
                    RValue::Map { entries, .. } => entries.iter().map(|(a, b)| (a, b)).collect(),
                    RValue::Array { items, .. } => items.chunks(2).map(|c| (&c[0], &c[1])).collect(),
                    other => panic!("{other:?}"),
                };
                pairs
                    .iter()
                    .find(|(k, _)| text(k) == name)
                    .map(|(_, v)| text(v))
                    .unwrap_or_default()
            };
            (get("name"), get("last-delivered-id"), get("entries-read"))
        })
        .collect()
}

async fn zscores(e: &Engine, c: &str, z: &str) -> Vec<String> {
    let mut v = vec![];
    for m in ["pinf", "ninf", "zero", "negzero", "tiny", "big", "tenth"] {
        v.push(text(&cmd(e, c, DST, &["ZSCORE", z, m]).await));
    }
    v
}

/// Single-key Delete → Undo end to end, as the key browser does it:
/// undo copy of one key, UNLINK, then Undo. Binary name and value, TTLs in
/// ms, hash-field TTLs, exact zset scores, a stream with groups and pending
/// entries, a list with duplicates and empty elements, a set with binary members.
#[tokio::test]
async fn key_delete_then_undo_restores_each_key_exactly() {
    let Some(url) = env_url("KH_TEST_REDIS_URL") else {
        return;
    };
    let p = prefix("undokey");
    let e = Engine::new();
    let c = connect(&e, &url, DST, false).await;
    let key = |s: &[u8]| [p.as_bytes(), s].concat();
    let bin_key = key(&[0x00, 0xff, b'\r', b'\n']);
    let bin_val: Vec<u8> = (0..=255u8).collect();
    let q = |args: Vec<Arg>| {
        let e = &e;
        let c = c.clone();
        async move { run(e, &c, Some(DST), &args).await.unwrap() }
    };
    q(vec![t("SET"), b(&bin_key), b(&bin_val), t("PX"), t("3600123")]).await;
    let h = format!("{p}h");
    cmd(
        &e,
        &c,
        DST,
        &["HSET", &h, "a", "1", "b", "2", "c", "3", "d", "4", "e", ""],
    )
    .await;
    cmd(&e, &c, DST, &["HPEXPIRE", &h, "3600000", "FIELDS", "1", "a"]).await;
    cmd(&e, &c, DST, &["HPEXPIRE", &h, "86400123", "FIELDS", "2", "b", "c"]).await;
    let z = format!("{p}z");
    cmd(
        &e,
        &c,
        DST,
        &[
            "ZADD",
            &z,
            "inf",
            "pinf",
            "-inf",
            "ninf",
            "0",
            "zero",
            "-0",
            "negzero",
            "1e-300",
            "tiny",
            "9007199254740993",
            "big",
            "0.1",
            "tenth",
        ],
    )
    .await;
    let x = format!("{p}x");
    cmd(
        &e,
        &c,
        DST,
        &[
            "EVAL",
            "for i=1,50 do redis.call('XADD', KEYS[1], i..'-1', 'f', i, 'f', 'dup') end",
            "1",
            &x,
        ],
    )
    .await;
    cmd(&e, &c, DST, &["XDEL", &x, "50-1", "7-1"]).await;
    cmd(&e, &c, DST, &["XGROUP", "CREATE", &x, "g1", "0"]).await;
    cmd(&e, &c, DST, &["XGROUP", "CREATE", &x, "g2", "20-1"]).await;
    cmd(
        &e,
        &c,
        DST,
        &["XREADGROUP", "GROUP", "g1", "c1", "COUNT", "5", "STREAMS", &x, ">"],
    )
    .await;
    let l = format!("{p}l");
    cmd(&e, &c, DST, &["RPUSH", &l, "a", "a", "", "b", "", "a"]).await;
    cmd(&e, &c, DST, &["PEXPIRE", &l, "7200000"]).await;
    let set = key(b"s");
    q(vec![
        t("SADD"),
        b(&set),
        b(&[0x00, 0x01]),
        b(&[0xff, 0xfe]),
        t("plain"),
        t(""),
    ])
    .await;
    let dir = tmpdir();
    let before = capture(&e, &c, DST, &format!("{p}*"), None, &dir).await;
    assert_eq!((before.state, before.key_count), (SnapshotState::Complete, 6.0));
    let z_before = zscores(&e, &c, &z).await;
    let fttl_args = ["HPEXPIRETIME", h.as_str(), "FIELDS", "5", "a", "b", "c", "d", "e"];
    let fttl_before = format!("{:?}", cmd(&e, &c, DST, &fttl_args).await);
    let groups_before = groups(&cmd(&e, &c, DST, &["XINFO", "GROUPS", &x]).await);
    let bin_exp_before = int(&q(vec![t("PEXPIRETIME"), b(&bin_key)]).await);

    let all: Vec<Vec<u8>> = vec![
        bin_key.clone(),
        h.clone().into_bytes(),
        z.clone().into_bytes(),
        x.clone().into_bytes(),
        l.clone().into_bytes(),
        set.clone(),
    ];
    let mut copies = vec![];
    for k in &all {
        let u = e
            .undo_capture(
                UndoCaptureRequest {
                    request_id: rid(),
                    connection_id: c.clone(),
                    db: Some(DST),
                    source: UndoSource::Keys { keys: vec![b(k)] },
                    operation_label: "delete of key".into(),
                },
                &settings(),
                &dir,
            )
            .await
            .unwrap();
        let s = u.snapshot.expect("undo copy");
        assert_eq!(
            (s.key_count, s.operation.as_ref().unwrap().kind),
            (1.0, OperationKind::KeyDelete)
        );
        assert_eq!(int(&q(vec![t("UNLINK"), b(k)]).await), 1);
        copies.push(s);
    }
    assert!(keys(&e, &c, DST, &format!("{p}*")).await.is_empty());
    for s in &copies {
        let pl = plan(
            &e,
            &c,
            DST,
            &dir,
            s,
            Policy {
                conflict: ConflictPolicy::OverwriteDifferent,
                undo: true,
                ..Default::default()
            },
        )
        .await;
        assert_eq!(pl.counts.create.total, 1.0, "{:?}", pl.counts);
        let r = exec_plan(&e, &c, &pl, None, false, None).await;
        assert_eq!((r.created, r.failed), (1.0, 0.0), "{:?}", r.failures);
    }
    assert_identical(&compare(&e, &c, DST, &dir, &before).await);
    assert_eq!(zscores(&e, &c, &z).await, z_before, "ZSCORE text identical");
    assert_eq!(format!("{:?}", cmd(&e, &c, DST, &fttl_args).await), fttl_before);
    // Groups come back with last-delivered ID and entries-read; pending entries are not restorable.
    let groups_after = groups(&cmd(&e, &c, DST, &["XINFO", "GROUPS", &x]).await);
    assert_eq!(groups_after, groups_before);
    assert_eq!(
        groups_before
            .iter()
            .map(|g| (g.0.as_str(), g.1.as_str()))
            .collect::<Vec<_>>(),
        [("g1", "5-1"), ("g2", "20-1")]
    );
    assert_eq!(int(&q(vec![t("PEXPIRETIME"), b(&bin_key)]).await), bin_exp_before);
    let got = q(vec![t("GET"), b(&bin_key)]).await;
    match got {
        RValue::Bulk { v } => assert_eq!(Arg::Bytes { b64: v.b64 }.into_bytes().unwrap(), bin_val),
        other => panic!("{other:?}"),
    }
    assert!(keys(&e, &c, DST, &format!("{p}*~kh-stage~*")).await.is_empty());
    wipe(&e, &c, DST, &format!("{p}*")).await;
    std::fs::remove_dir_all(dir).ok();
}

/// A NOPERM in the build phase ends the run and must not leave
/// the staging keys of the batch's other keys behind: here the user may SET
/// but not RPUSH, so `a` (string) is built under its staging name before
/// `b` (list) is refused.
#[tokio::test]
async fn noperm_during_the_build_leaves_no_staging_keys() {
    let Some(url) = env_url("KH_TEST_REDIS_ACL_URL") else {
        return;
    };
    const DB: u32 = 10;
    let p = prefix("nopermb");
    let e = Engine::new();
    let admin = connect(&e, &url, DB, false).await;
    cmd(&e, &admin, DB, &["SET", &format!("{p}a"), "v"]).await;
    cmd(&e, &admin, DB, &["RPUSH", &format!("{p}b"), "1", "2"]).await;
    let dir = tmpdir();
    let s = capture(&e, &admin, DB, &format!("{p}*"), None, &dir).await;
    assert_eq!(s.key_count, 2.0);
    wipe(&e, &admin, DB, &format!("{p}*")).await;
    let user = format!("kh-norpush-{}", &rid()[..8]);
    cmd(
        &e,
        &admin,
        DB,
        &["ACL", "SETUSER", &user, "on", ">pw", "~*", "+@all", "-rpush"],
    )
    .await;
    let u = connect(&e, &acl_as(&url, &user, "pw"), DB, false).await;
    let pl = plan(&e, &u, DB, &dir, &s, Policy::default()).await;
    assert_eq!(pl.counts.create.total, 2.0);
    let r = exec_plan(&e, &u, &pl, None, false, None).await;
    cmd(&e, &admin, DB, &["ACL", "DELUSER", &user]).await;
    assert_eq!(r.aborted.as_ref().map(|a| a.kind), Some(ErrorKind::Permission), "{r:?}");
    assert_eq!(r.created, 0.0, "{r:?}");
    let left = keys(&e, &admin, DB, &format!("{p}*")).await;
    let names: Vec<String> = left.iter().map(|k| String::from_utf8_lossy(k).into_owned()).collect();
    assert!(left.is_empty(), "keys left behind: {names:?}");
    std::fs::remove_dir_all(dir).ok();
}

/// On Cluster: the staging name hashes to the key's slot as the
/// server computes it (CLUSTER KEYSLOT), for hash tags, empty / unclosed
/// braces and binary names, and a restore of such keys onto the Cluster
/// works (the final EVAL names both keys, so a wrong slot would be CROSSSLOT).
#[tokio::test]
async fn cluster_staging_names_share_the_key_slot_on_the_server() {
    let Some(seeds) = common_topology::env_list("KH_TEST_CLUSTER_SEEDS") else {
        return;
    };
    let e = Engine::new();
    let cl = common_topology::connect(&e, common_topology::cluster_profile(&seeds)).await;
    let p = prefix("clslot");
    let names: Vec<Vec<u8>> = vec![
        b"plain".to_vec(),
        b"{tag}a".to_vec(),
        b"{tag}b".to_vec(),
        b"a{}b".to_vec(),
        b"foo{bar".to_vec(),
        b"}{".to_vec(),
        b"x{{y}".to_vec(),
        b"{}".to_vec(),
        b"{".to_vec(),
        vec![0x00, 0xff, b'\r', b'\n'],
        vec![b'{', 0xff, b'}', 0x00],
    ];
    let ks: Vec<Vec<u8>> = names.iter().map(|n| [p.as_bytes(), n].concat()).collect();
    let slot = |k: Vec<u8>| {
        let (e, cl) = (&e, cl.clone());
        async move {
            // A keyless command for the Cluster: ask every primary, all must agree.
            let r = e
                .exec(ExecRequest {
                    request_id: rid(),
                    connection_id: cl,
                    db: None,
                    args: vec![t("CLUSTER"), t("KEYSLOT"), b(&k)],
                    timeout_ms: None,
                    target: Some(kh_engine::topology::NodeTarget::AllPrimaries),
                })
                .await
                .unwrap()
                .value;
            let RValue::Map { entries, .. } = r else {
                panic!("{r:?}")
            };
            let slots: HashSet<i64> = entries.iter().map(|(_, v)| int(v)).collect();
            assert_eq!(slots.len(), 1, "{slots:?}");
            slots.into_iter().next().unwrap()
        }
    };
    for k in &ks {
        let s = staging_name(k, "qa1");
        assert_eq!(
            slot(s.clone()).await,
            slot(k.clone()).await,
            "{}",
            String::from_utf8_lossy(&s)
        );
    }
    for (i, k) in ks.iter().enumerate() {
        let args = match i % 3 {
            0 => vec![t("SET"), b(k), b(&[0x00, 0xff, i as u8])],
            1 => vec![t("RPUSH"), b(k), t("a"), t("")],
            _ => vec![t("HSET"), b(k), t("f"), b(&[0xfe])],
        };
        run(&e, &cl, None, &args).await.unwrap();
        run(&e, &cl, None, &[t("PEXPIRE"), b(k), t("3600000")]).await.unwrap();
    }
    let dir = tmpdir();
    let s = capture(&e, &cl, 0, &format!("{p}*"), None, &dir).await;
    assert_eq!((s.state, s.key_count), (SnapshotState::Complete, ks.len() as f64));
    wipe(&e, &cl, 0, &format!("{p}*")).await;
    let pl = plan(&e, &cl, 0, &dir, &s, Policy::default()).await;
    assert_eq!(pl.counts.create.total, ks.len() as f64);
    let r = exec_plan(&e, &cl, &pl, None, false, None).await;
    assert_eq!((r.created, r.failed), (ks.len() as f64, 0.0), "{:?}", r.failures);
    assert_identical(&compare(&e, &cl, 0, &dir, &s).await);
    assert!(keys(&e, &cl, 0, &format!("{p}*~kh-stage~*")).await.is_empty());
    wipe(&e, &cl, 0, &format!("{p}*")).await;
    std::fs::remove_dir_all(dir).ok();
}

/// Undo restores onto where the change happened: an undo plan for
/// another database (or connection) is refused, so its "delete created keys"
/// step can never run against unrelated keys of the same names.
#[tokio::test]
async fn undo_is_refused_on_another_database() {
    let Some(url) = env_url("KH_TEST_REDIS_URL") else {
        return;
    };
    let p = prefix("undowhere");
    let e = Engine::new();
    let c = connect(&e, &url, DST, false).await;
    cmd(&e, &c, DST, &["SET", &format!("{p}k"), "v"]).await;
    let dir = tmpdir();
    let u = e
        .undo_capture(
            UndoCaptureRequest {
                request_id: rid(),
                connection_id: c.clone(),
                db: Some(DST),
                source: UndoSource::Keys {
                    keys: vec![t(&format!("{p}k"))],
                },
                operation_label: "delete of key".into(),
            },
            &settings(),
            &dir,
        )
        .await
        .unwrap();
    let s = u.snapshot.unwrap();
    let undo = || Policy {
        conflict: ConflictPolicy::OverwriteDifferent,
        undo: true,
        ..Default::default()
    };
    let err = plan_with(&e, &c, SRC, &path_of(&dir, &s), &s, undo())
        .await
        .unwrap_err();
    assert_eq!(err.kind, ErrorKind::InvalidInput, "{err:?}");
    assert!(err.message.contains("where the change happened"), "{}", err.message);
    // Its own database is fine.
    let pl = plan(&e, &c, DST, &dir, &s, undo()).await;
    assert_eq!(pl.counts.identical.total, 1.0);
    wipe(&e, &c, DST, &format!("{p}*")).await;
    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test]
async fn undo_of_a_ttl_change_deletes_keys_whose_original_expiry_has_passed() {
    let Some(url) = env_url("KH_TEST_REDIS_URL") else {
        return;
    };
    let p = prefix("undoexp");
    let e = Engine::new();
    let c = connect(&e, &url, DST, false).await;
    cmd(&e, &c, DST, &["SET", &format!("{p}short"), "v", "PX", "1500"]).await;
    cmd(&e, &c, DST, &["SET", &format!("{p}long"), "v", "PX", "3600000"]).await;
    cmd(&e, &c, DST, &["SET", &format!("{p}none"), "v"]).await;
    let dir = tmpdir();
    let bp = e
        .bulk_plan(BulkPlanRequest {
            request_id: rid(),
            connection_id: c.clone(),
            db: Some(DST),
            pattern: t(&format!("{p}*")),
            type_filter: None,
            max_keys: None,
        })
        .await
        .unwrap();
    let action = BulkAction::Persist;
    let u = e
        .undo_capture(
            UndoCaptureRequest {
                request_id: rid(),
                connection_id: c.clone(),
                db: None,
                source: UndoSource::BulkPlan {
                    plan_id: bp.plan_id.clone(),
                    action,
                },
                operation_label: "bulk Remove TTL".into(),
            },
            &settings(),
            &dir,
        )
        .await
        .unwrap();
    let undo = u.snapshot.unwrap();
    e.bulk_run(BulkRunRequest {
        confirmed_keys: None,
        request_id: rid(),
        connection_id: c.clone(),
        plan_id: bp.plan_id,
        action,
        batch_size: None,
    })
    .await
    .unwrap();
    // The short key's original expiry passes after the change.
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert_eq!(int(&cmd(&e, &c, DST, &["EXISTS", &format!("{p}short")]).await), 1);
    let pl = plan(
        &e,
        &c,
        DST,
        &dir,
        &undo,
        Policy {
            conflict: ConflictPolicy::OverwriteDifferent,
            undo: true,
            ..Default::default()
        },
    )
    .await;
    // Without the change "short" would be gone: Undo deletes it (not "expired, skipped").
    assert_eq!(
        (
            pl.counts.delete.total,
            pl.counts.ttl_only.total,
            pl.counts.expired.total
        ),
        (1.0, 1.0, 0.0),
        "{:?}",
        pl.counts
    );
    assert!(pl
        .warnings
        .iter()
        .any(|w| matches!(w, RestoreWarning::UndoExpired { keys } if *keys == 1.0)));
    let rows = e
        .restore_plan_keys(&RestorePlanKeysRequest {
            plan_id: pl.plan_id.clone(),
            categories: Some(vec![PlanCategory::Delete]),
            search: None,
            type_filter: None,
            offset: 0,
            limit: 10,
        })
        .unwrap();
    assert!(matches!(rows.rows[0].note, Some(PlanNote::ExpiredSinceChange)));
    let r = exec_plan(&e, &c, &pl, None, true, None).await;
    assert_eq!((r.deleted, r.ttl_updated), (1.0, 1.0), "{r:?}");
    assert_eq!(int(&cmd(&e, &c, DST, &["EXISTS", &format!("{p}short")]).await), 0);
    assert!(int(&cmd(&e, &c, DST, &["PTTL", &format!("{p}long")]).await) > 3_000_000);
    assert_eq!(int(&cmd(&e, &c, DST, &["PTTL", &format!("{p}none")]).await), -1);
    wipe(&e, &c, DST, &format!("{p}*")).await;
    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test]
async fn a_library_file_changed_on_disk_is_refused() {
    let Some(url) = env_url("KH_TEST_REDIS_URL") else {
        return;
    };
    let p = prefix("changed");
    let e = Engine::new();
    let c = connect(&e, &url, SRC, false).await;
    cmd(&e, &c, SRC, &["SET", &format!("{p}a"), "1"]).await;
    let dir = tmpdir();
    let s = capture(&e, &c, SRC, &format!("{p}*"), None, &dir).await;
    let path = path_of(&dir, &s);
    // The recorded hash verifies (twice: the second from the size + mtime cache).
    e.library.snapshot_verify(&rid(), &path, &s.file_hash).await.unwrap();
    e.library.snapshot_verify(&rid(), &path, &s.file_hash).await.unwrap();
    let wrong = "0".repeat(64);
    let err = e.library.snapshot_verify(&rid(), &path, &wrong).await.unwrap_err();
    assert_eq!(err.code.as_deref(), Some("SNAP_FILE_CHANGED"));

    // A file changed after the compare: no more key diffs from it.
    let cs = compare(&e, &c, SRC, &dir, &s).await;
    e.compare_key(&cs.compare_id, t(&format!("{p}a"))).await.unwrap();
    // A file changed between the preview and the run: the run refuses it.
    let pl = plan(&e, &c, DST, &dir, &s, Policy::default()).await;
    let mut bytes = std::fs::read(&path).unwrap();
    let last = bytes.len() - 20;
    bytes[last] ^= 0xFF;
    std::fs::write(&path, &bytes).unwrap();
    let f = std::fs::File::options().write(true).open(&path).unwrap();
    f.set_modified(std::time::SystemTime::now() + Duration::from_secs(5))
        .unwrap();
    drop(f);
    let err = e
        .restore_run(RestoreRunRequest {
            confirmed_keys: None,
            confirmed_deletes: None,
            request_id: rid(),
            connection_id: c.clone(),
            plan_id: pl.plan_id.clone(),
            undo_snapshot_id: None,
            accept_unavailable: true,
            batch_size: None,
        })
        .await
        .unwrap_err();
    assert_eq!(err.code.as_deref(), Some("SNAP_FILE_CHANGED"), "{err:?}");
    assert_eq!(int(&cmd(&e, &c, DST, &["EXISTS", &format!("{p}a")]).await), 0);
    let err = e.compare_key(&cs.compare_id, t(&format!("{p}a"))).await.unwrap_err();
    assert_eq!(err.code.as_deref(), Some("SNAP_FILE_CHANGED"), "{err:?}");
    // …and the next check of the changed file fails too.
    let err = e
        .library
        .snapshot_verify(&rid(), &path, &s.file_hash)
        .await
        .unwrap_err();
    assert_eq!(err.code.as_deref(), Some("SNAP_FILE_CHANGED"));
    wipe(&e, &c, SRC, &format!("{p}*")).await;
    std::fs::remove_dir_all(dir).ok();
}

/// The typed counts are checked by the engine, not only by the dialog; a
/// refused run keeps its preview and writes nothing.
#[tokio::test]
async fn production_and_mirror_runs_need_the_typed_count() {
    let Some(url) = env_url("KH_TEST_REDIS_URL") else {
        return;
    };
    let p = prefix("typed");
    let e = Engine::new();
    let dev = connect(&e, &url, SRC, false).await;
    let (mut prof, pw) = ConnectionProfile::from_uri("prod", &url).unwrap();
    prof.db = DST;
    prof.environment = kh_engine::profile::Environment::Production;
    let secrets = Secrets {
        password: pw,
        ..Default::default()
    };
    let prod = e.connect(prof, secrets).await.unwrap().connection_id;
    for k in ["a", "b"] {
        cmd(&e, &dev, SRC, &["SET", &format!("{p}{k}"), "v"]).await;
    }
    let dir = tmpdir();
    let s = capture(&e, &dev, SRC, &format!("{p}*"), None, &dir).await;
    let req = |c: &str, pl: &RestorePlan, keys: Option<f64>, deletes: Option<f64>| RestoreRunRequest {
        request_id: rid(),
        connection_id: c.into(),
        plan_id: pl.plan_id.clone(),
        undo_snapshot_id: None,
        accept_unavailable: true,
        confirmed_keys: keys,
        confirmed_deletes: deletes,
        batch_size: None,
    };
    let pl = plan(&e, &prod, DST, &dir, &s, Policy::default()).await;
    for wrong in [None, Some(1.0), Some(3.0), Some(f64::NAN)] {
        let err = e.restore_run(req(&prod, &pl, wrong, None)).await.unwrap_err();
        assert_eq!(err.code.as_deref(), Some("CONFIRM_REQUIRED"), "{err:?}");
    }
    assert!(keys(&e, &prod, DST, &format!("{p}*")).await.is_empty());
    assert_eq!(
        e.restore_run(req(&prod, &pl, Some(2.0), None)).await.unwrap().created,
        2.0
    );

    // Mirror deletions: on every environment.
    cmd(&e, &dev, SRC, &["SET", &format!("{p}extra"), "v"]).await;
    let policy = Policy {
        conflict: ConflictPolicy::OverwriteDifferent,
        mirror: true,
        ..Default::default()
    };
    let pl = plan(&e, &dev, SRC, &dir, &s, policy).await;
    assert_eq!(pl.counts.delete.selected, 1.0);
    let err = e.restore_run(req(&dev, &pl, Some(1.0), None)).await.unwrap_err();
    assert_eq!(err.code.as_deref(), Some("CONFIRM_REQUIRED"));
    assert_eq!(
        e.restore_run(req(&dev, &pl, None, Some(1.0))).await.unwrap().deleted,
        1.0
    );

    // Bulk on production.
    let bp = e
        .bulk_plan(BulkPlanRequest {
            request_id: rid(),
            connection_id: prod.clone(),
            db: Some(DST),
            pattern: t(&format!("{p}*")),
            type_filter: None,
            max_keys: None,
        })
        .await
        .unwrap();
    let bulk = |n: Option<f64>| BulkRunRequest {
        request_id: rid(),
        connection_id: prod.clone(),
        plan_id: bp.plan_id.clone(),
        action: BulkAction::Delete,
        confirmed_keys: n,
        batch_size: None,
    };
    let err = e.bulk_run(bulk(None)).await.unwrap_err();
    assert_eq!(err.code.as_deref(), Some("CONFIRM_REQUIRED"));
    assert_eq!(keys(&e, &prod, DST, &format!("{p}*")).await.len(), 2);
    assert_eq!(e.bulk_run(bulk(Some(2.0))).await.unwrap().done, 2.0);
    wipe(&e, &dev, SRC, &format!("{p}*")).await;
    std::fs::remove_dir_all(dir).ok();
}

/// The big SEED-A keys (200k-field hash, 100k-element list, 50 MiB string)
/// come back exactly.
#[tokio::test]
async fn very_large_keys_restore_exactly() {
    let Some(url) = env_url("KH_TEST_REDIS_URL") else {
        return;
    };
    let p = prefix("large");
    let e = Engine::new();
    let c = connect(&e, &url, SRC, false).await;
    for lua in [
        "for i=1,200000 do redis.call('HSET', KEYS[1]..'h', 'f'..i, 'v'..i) end",
        "for i=1,100000 do redis.call('RPUSH', KEYS[1]..'l', 'e'..i) end",
        "redis.call('SET', KEYS[1]..'s', string.rep('0123456789abcdef', 3276800))",
    ] {
        cmd(&e, &c, SRC, &["EVAL", lua, "1", &p]).await;
    }
    let dir = tmpdir();
    let s = capture(&e, &c, SRC, &format!("{p}*"), None, &dir).await;
    assert_eq!(s.key_count, 3.0);
    let pl = plan(&e, &c, DST, &dir, &s, Policy::default()).await;
    let r = exec_plan(&e, &c, &pl, None, false, None).await;
    assert_eq!(r.created, 3.0, "{r:?}");
    assert_identical(&compare(&e, &c, DST, &dir, &s).await);
    assert_eq!(int(&cmd(&e, &c, DST, &["HLEN", &format!("{p}h")]).await), 200_000);
    assert_eq!(int(&cmd(&e, &c, DST, &["LLEN", &format!("{p}l")]).await), 100_000);
    assert_eq!(int(&cmd(&e, &c, DST, &["STRLEN", &format!("{p}s")]).await), 50 << 20);
    wipe(&e, &c, SRC, &format!("{p}*")).await;
    wipe(&e, &c, DST, &format!("{p}*")).await;
    std::fs::remove_dir_all(dir).ok();
}
