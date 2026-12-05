//! Captures while a Sentinel failover runs (own test binary).
mod common_topology;
use common_topology::*;
use std::time::{Duration, Instant};

use kh_engine::snapshot::{read_file_info, CaptureRequest, CaptureScope, SnapshotWarning};
use kh_engine::topology::{NodeTarget, TopologyInfo};
use kh_engine::value::Arg;
use kh_engine::Engine;

async fn master(e: &Engine, c: &str) -> Option<String> {
    match e.topology(c).await {
        Ok(TopologyInfo::Sentinel { master_address, .. }) => master_address.map(|a| format!("{a:?}")),
        _ => None,
    }
}

#[tokio::test]
async fn capture_during_a_failover_ends_and_is_reported() {
    let Some(nodes) = env_list("KH_TEST_SENTINELS") else {
        return;
    };
    let name = std::env::var("KH_TEST_SENTINEL_MASTER").unwrap();
    let e = Engine::new();
    let c = connect(&e, sentinel_profile(&nodes, &name)).await;
    let watch = connect(&e, sentinel_profile(&nodes, &name)).await;
    let p = format!("kh:test:snapfo:{}:", rid());
    let seed = "for i=1,50000 do redis.call('SET', KEYS[1]..i, i) end";
    run(&e, &c, NodeTarget::Auto, &["EVAL", seed, "1", &p]).await.unwrap();
    // The replica must hold the seed before it is promoted: after another
    // test's failover it attaches only some seconds later, and a failover to
    // a replica out of sync loses the keys (Redis replication, not capture).
    let t0 = Instant::now();
    loop {
        let r = run(&e, &c, NodeTarget::Auto, &["WAIT", "1", "1000"]).await.unwrap();
        if format!("{:?}", r.value).contains("\"1\"") {
            break;
        }
        eprintln!("no replica in sync after {:?}", t0.elapsed());
        assert!(t0.elapsed() < Duration::from_secs(60), "no replica in sync");
    }
    let count = run(
        &e,
        &c,
        NodeTarget::Auto,
        &["EXISTS", &format!("{p}1"), &format!("{p}50000")],
    )
    .await
    .unwrap();
    assert!(
        format!("{:?}", count.value).contains("\"2\""),
        "seed lost before the failover: {:?}",
        count.value
    );
    let before = master(&e, &watch).await;
    assert!(before.is_some());
    // An earlier failover (other test binary) may still be cooling down.
    let t0 = Instant::now();
    while let Err(err) = e.sentinel_failover(&watch).await {
        assert!(t0.elapsed() < Duration::from_secs(60), "{err:?}");
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    let dir = std::env::temp_dir().join(format!("kh-snapfo-{}", rid()));
    std::fs::create_dir_all(&dir).unwrap();
    let cap = || {
        tokio::time::timeout(
            Duration::from_secs(60),
            e.snapshot_capture(
                CaptureRequest {
                    request_id: rid(),
                    connection_id: c.clone(),
                    db: Some(0),
                    scope: CaptureScope::Pattern {
                        pattern: Arg::Text { text: format!("{p}*") },
                        type_filter: None,
                    },
                    name: "failover".into(),
                    note: None,
                    limits: None,
                },
                &dir,
            ),
        )
    };
    // Back-to-back captures until the master moved: each one ends, with an
    // error or with a valid file (validation refuses a key listed twice).
    let (mut errors, mut reported, mut done) = (0, 0, 0);
    let t0 = Instant::now();
    let mut moved = false;
    while !moved {
        assert!(t0.elapsed() < Duration::from_secs(60), "no new master");
        match cap().await.expect("the capture ended") {
            Err(err) => {
                eprintln!("capture stopped: {:?} {}", err.kind, err.message);
                errors += 1;
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            Ok(s) => {
                let path = dir.join(&s.file_name);
                let f = std::fs::File::open(&path).unwrap();
                kh_engine::snapshot::format::validate(f, |_| true).unwrap();
                if read_file_info(&path)
                    .unwrap()
                    .summary
                    .warnings
                    .contains(&SnapshotWarning::Failover)
                {
                    reported += 1;
                }
                done += 1;
            }
        }
        let now = master(&e, &watch).await;
        moved = now.is_some() && now != before;
    }
    // Some capture met the switch: it stopped, or its file says so.
    assert!(
        reported + errors > 0,
        "{done} captures finished, none reports the failover"
    );
    eprintln!("captures: {done} finished, {reported} report the failover, {errors} stopped");
    let leftover = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .filter(|f| f.path().extension().is_some_and(|x| x == "part"))
        .count();
    assert_eq!(leftover, 0, "a stopped capture leaves no part file");
    // The same connection captures completely from the new master.
    let t0 = Instant::now();
    let s = loop {
        match cap().await.expect("the capture ended") {
            Ok(s) if s.key_count == 50_000.0 => {
                let w = read_file_info(&dir.join(&s.file_name)).unwrap().summary.warnings;
                assert!(!w.contains(&SnapshotWarning::Failover), "starts on the new master");
                break s;
            }
            r => assert!(t0.elapsed() < Duration::from_secs(30), "{:?}", r.map(|s| s.key_count)),
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    };
    assert_eq!(s.key_count, 50_000.0);
    let del = "for i=1,50000 do redis.call('UNLINK', KEYS[1]..i) end";
    run(&e, &c, NodeTarget::Auto, &["EVAL", del, "1", &p]).await.unwrap();
    std::fs::remove_dir_all(dir).ok();
}
