//! Writes across a Sentinel failover (own test binary): a write KeyHarbor
//! reports as done is still there on the new master, for single commands, the
//! console, pipelines and restores; a restored key is never half of its value.
mod common_topology;
use common_topology::*;
use std::time::{Duration, Instant};

use kh_engine::manager::{PipelineItem, PipelineRequest};
use kh_engine::snapshot::*;
use kh_engine::topology::{NodeTarget, TopologyInfo};
use kh_engine::value::{Arg, RValue};
use kh_engine::Engine;

const LISTS: usize = 150;
const LEN: usize = 4000;

fn t(s: &str) -> Arg {
    Arg::Text { text: s.into() }
}

fn int(v: &RValue) -> i64 {
    match v {
        RValue::Int { v } => v.parse().unwrap(),
        v => panic!("{v:?}"),
    }
}

async fn master(e: &Engine, c: &str) -> Option<String> {
    match e.topology(c).await {
        Ok(TopologyInfo::Sentinel { master_address, .. }) => master_address,
        _ => None,
    }
}

async fn wait_for_replica(e: &Engine, c: &str) {
    let t0 = Instant::now();
    loop {
        if let Ok(r) = run(e, c, NodeTarget::Auto, &["WAIT", "1", "1000"]).await {
            if int(&r.value) >= 1 {
                return;
            }
        }
        assert!(t0.elapsed() < Duration::from_secs(90), "no replica in sync");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn acknowledged_writes_survive_a_failover() {
    let Some(nodes) = env_list("KH_TEST_SENTINELS") else {
        return;
    };
    let name = std::env::var("KH_TEST_SENTINEL_MASTER").unwrap();
    let e = Engine::new();
    let profile = || {
        let mut p = sentinel_profile(&nodes, &name);
        p.timeouts.command_ms = 10_000;
        p
    };
    let watch = connect(&e, profile()).await;
    let c = connect(&e, profile()).await;
    let p = format!("kh:test:senwr:{}:", rid());
    let src = format!("{p}list:");
    let seed = format!(
        "for i=1,{LISTS} do for j=1,{} do redis.call('RPUSH', KEYS[1]..i, 'a'..j, 'b'..j) end end",
        LEN / 2
    );
    let dir = std::env::temp_dir().join(format!("kh-senwr-{}", rid()));
    std::fs::create_dir_all(&dir).unwrap();
    run(&e, &c, NodeTarget::Auto, &["EVAL", &seed, "1", &src])
        .await
        .unwrap();
    let snap = e
        .snapshot_capture(
            CaptureRequest {
                request_id: rid(),
                connection_id: c.clone(),
                db: Some(0),
                scope: CaptureScope::Pattern {
                    pattern: t(&format!("{src}*")),
                    type_filter: None,
                },
                name: "w".into(),
                note: None,
                limits: None,
            },
            &dir,
        )
        .await
        .unwrap();
    assert_eq!(snap.key_count, LISTS as f64);
    let del = format!("for i=1,{LISTS} do redis.call('UNLINK', KEYS[1]..i) end");
    run(&e, &c, NodeTarget::Auto, &["EVAL", &del, "1", &src]).await.unwrap();
    let plan = e
        .restore_plan(
            RestorePlanRequest {
                request_id: rid(),
                snapshot_id: snap.id.clone(),
                connection_id: c.clone(),
                db: Some(0),
                conflict: ConflictPolicy::MissingOnly,
                ttl: TtlPolicy::Original,
                mirror: false,
                field_ttl_fallback: FieldTtlFallback::Skip,
                try_dump: false,
                undo_of: None,
                only: None,
            },
            &dir.join(&snap.file_name),
        )
        .await
        .unwrap();
    let console = e.console_open(&c, None, None).await.unwrap().console_id;
    wait_for_replica(&e, &watch).await;
    let before = master(&e, &watch).await;
    let t0 = Instant::now();
    while let Err(err) = e.sentinel_failover(&watch).await {
        assert!(t0.elapsed() < Duration::from_secs(60), "{err:?}");
        tokio::time::sleep(Duration::from_secs(1)).await;
    }

    let t0 = Instant::now();
    let stop = || t0.elapsed() > Duration::from_secs(16);
    let singles = async {
        let (mut ok, mut refused) = (vec![], 0);
        for i in 0.. {
            if stop() {
                break;
            }
            let k = format!("{p}s{i}");
            match run(&e, &c, NodeTarget::Auto, &["SET", &k, "v"]).await {
                Ok(_) => ok.push(k),
                Err(_) => refused += 1,
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        (ok, refused)
    };
    let pipes = async {
        let mut ok = vec![];
        for i in 0.. {
            if stop() {
                break;
            }
            let ks: Vec<String> = (0..5).map(|j| format!("{p}p{i}-{j}")).collect();
            let r = e
                .pipeline(PipelineRequest {
                    request_id: rid(),
                    connection_id: c.clone(),
                    db: None,
                    commands: ks.iter().map(|k| vec![t("SET"), t(k), t("v")]).collect(),
                    timeout_ms: None,
                })
                .await;
            if let Ok(r) = r {
                for (k, x) in ks.into_iter().zip(r.items) {
                    if matches!(x, PipelineItem::Ok { .. }) {
                        ok.push(k);
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
        ok
    };
    let consoles = async {
        let mut ok = vec![];
        for i in 0.. {
            if stop() {
                break;
            }
            let k = format!("{p}c{i}");
            if e.console_exec(
                &console,
                &rid(),
                vec![b"SET".to_vec(), k.clone().into_bytes(), b"v".to_vec()],
                None,
            )
            .await
            .0
            .is_ok()
            {
                ok.push(k);
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
        ok
    };
    // Reads race the writes: they must not bring the old connection back.
    let reads = async {
        while !stop() {
            let _ = run(&e, &c, NodeTarget::Auto, &["DBSIZE"]).await;
            tokio::time::sleep(Duration::from_millis(7)).await;
        }
    };
    let restore = async {
        e.restore_run(RestoreRunRequest {
            request_id: rid(),
            connection_id: c.clone(),
            plan_id: plan.plan_id.clone(),
            undo_snapshot_id: None,
            accept_unavailable: false,
            confirmed_keys: None,
            confirmed_deletes: None,
            batch_size: Some(5),
        })
        .await
    };
    let ((singles, refused), pipes, consoles, _, report) = tokio::join!(singles, pipes, consoles, reads, restore);
    eprintln!(
        "restore: {:?}",
        report.as_ref().map(|r| (
            r.created,
            r.not_attempted,
            r.aborted.as_ref().map(|x| x.message.clone())
        ))
    );

    // Settled: the old master is a replica of the new one.
    wait_for_replica(&e, &watch).await;
    assert_ne!(master(&e, &watch).await, before, "the master moved");
    let check = connect(&e, profile()).await;
    let mut lost = vec![];
    let acked: Vec<&String> = singles.iter().chain(&pipes).chain(&consoles).collect();
    for k in &acked {
        if int(&run(&e, &check, NodeTarget::Auto, &["EXISTS", k]).await.unwrap().value) == 0 {
            lost.push(k.to_string());
        }
    }
    let (mut whole, mut partial) = (0, vec![]);
    for i in 1..=LISTS {
        let k = format!("{src}{i}");
        match int(&run(&e, &check, NodeTarget::Auto, &["LLEN", &k]).await.unwrap().value) {
            0 => {}
            n if n == LEN as i64 => whole += 1,
            n => partial.push((i, n)),
        }
    }
    let created = report.as_ref().map(|r| r.created).unwrap_or(0.0);
    eprintln!(
        "acked {} ({} single, {} pipelined, {} console), {refused} refused; lost {}; restore created {created}, whole {whole}, partial {}",
        acked.len(), singles.len(), pipes.len(), consoles.len(), lost.len(), partial.len()
    );
    let clean = format!("local c='0' repeat local r=redis.call('SCAN', c, 'MATCH', '{p}*', 'COUNT', 1000) c=r[1] for _,k in ipairs(r[2]) do redis.call('UNLINK', k) end until c=='0'");
    run(&e, &check, NodeTarget::Auto, &["EVAL", &clean, "1", &p])
        .await
        .unwrap();
    std::fs::remove_dir_all(dir).ok();
    assert!(
        lost.is_empty(),
        "{} acknowledged writes lost, e.g. {:?}",
        lost.len(),
        &lost[..lost.len().min(5)]
    );
    assert!(partial.is_empty(), "half-restored keys: {partial:?}");
    assert!(whole as f64 >= created, "restore reported {created}, {whole} are there");
    assert!(!singles.is_empty() && !pipes.is_empty() && !consoles.is_empty());
}
