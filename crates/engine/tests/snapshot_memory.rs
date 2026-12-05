//! Peak memory while capturing / restoring 1 GiB (own binary, so
//! nothing else adds to the process). Linux only; run with `--ignored`.
#![cfg(target_os = "linux")]
use kh_engine::manager::ExecRequest;
use kh_engine::profile::{ConnectionProfile, Secrets};
use kh_engine::snapshot::*;
use kh_engine::value::Arg;
use kh_engine::Engine;

const FROM: u32 = 6;
const TO: u32 = 4;
const LIMIT_MIB: u64 = 512;

fn rid() -> String {
    uuid::Uuid::new_v4().to_string()
}

fn status_kib(field: &str) -> u64 {
    let s = std::fs::read_to_string("/proc/self/status").unwrap();
    let l = s.lines().find(|l| l.starts_with(field)).unwrap();
    l.split_whitespace().nth(1).unwrap().parse().unwrap()
}

/// Resets the peak; returns the resident size now (KiB).
fn reset_peak() -> u64 {
    std::fs::write("/proc/self/clear_refs", "5").unwrap();
    status_kib("VmRSS")
}

fn growth_mib(base: u64) -> u64 {
    status_kib("VmHWM").saturating_sub(base) / 1024
}

async fn cmd(e: &Engine, c: &str, db: u32, args: &[&str]) {
    e.exec(ExecRequest {
        request_id: rid(),
        connection_id: c.into(),
        db: Some(db),
        args: args.iter().map(|a| Arg::Text { text: (*a).into() }).collect(),
        timeout_ms: Some(60_000),
        target: None,
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore]
async fn one_gib_capture_and_restore_stay_under_512_mib() {
    let Ok(url) = std::env::var("KH_TEST_REDIS_URL") else {
        return;
    };
    let e = Engine::new();
    let (mut p, pw) = ConnectionProfile::from_uri("mem", &url).unwrap();
    p.timeouts.command_ms = 60_000;
    let secrets = Secrets {
        password: pw,
        ..Default::default()
    };
    let c = e.connect(p, secrets).await.unwrap().connection_id;
    let k = format!("kh:mem:{}:", rid());
    // 4,096 strings of 256 KiB.
    let seed = "for i=1,4096 do redis.call('SET', KEYS[1]..i, string.rep('0123456789abcdef', 16384)) end";
    let del = "for i=1,4096 do redis.call('UNLINK', KEYS[1]..i) end";
    cmd(&e, &c, FROM, &["EVAL", seed, "1", &k]).await;
    let dir = std::env::temp_dir().join(format!("kh-mem-{}", rid()));
    std::fs::create_dir_all(&dir).unwrap();
    let base = reset_peak();
    let s = e
        .snapshot_capture(
            CaptureRequest {
                request_id: rid(),
                connection_id: c.clone(),
                db: Some(FROM),
                scope: CaptureScope::Pattern {
                    pattern: Arg::Text { text: format!("{k}*") },
                    type_filter: None,
                },
                name: "mem".into(),
                note: None,
                limits: None,
            },
            &dir,
        )
        .await;
    let capture = growth_mib(base);
    // The source goes before the restore, so Redis holds 1 GiB at a time.
    cmd(&e, &c, FROM, &["EVAL", del, "1", &k]).await;
    let s = s.unwrap();
    assert_eq!(s.key_count, 4096.0);
    let path = dir.join(&s.file_name);
    // Peak from here on, measured against the size before the capture.
    reset_peak();
    let plan = e
        .restore_plan(
            RestorePlanRequest {
                request_id: rid(),
                snapshot_id: s.id.clone(),
                connection_id: c.clone(),
                db: Some(TO),
                conflict: ConflictPolicy::MissingOnly,
                ttl: TtlPolicy::Original,
                mirror: false,
                field_ttl_fallback: FieldTtlFallback::Skip,
                try_dump: false,
                undo_of: None,
                only: None,
            },
            &path,
        )
        .await
        .unwrap();
    let r = e
        .restore_run(RestoreRunRequest {
            request_id: rid(),
            connection_id: c.clone(),
            plan_id: plan.plan_id,
            undo_snapshot_id: None,
            accept_unavailable: false,
            confirmed_keys: None,
            confirmed_deletes: None,
            batch_size: None,
        })
        .await;
    let restore = growth_mib(base);
    cmd(&e, &c, TO, &["EVAL", del, "1", &k]).await;
    std::fs::remove_dir_all(dir).ok();
    assert_eq!(r.unwrap().created, 4096.0);
    eprintln!("PEAK capture +{capture} MiB, restore +{restore} MiB (limit {LIMIT_MIB})");
    assert!(capture < LIMIT_MIB && restore < LIMIT_MIB);
}
