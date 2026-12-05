//! Bulk operations against Redis 8.2 (standalone).
//! Run with: scripts/dev.sh cargo test -p kh-engine --test bulk

use std::sync::Arc;
use std::time::Duration;

use kh_engine::bulk::{BulkAction, BulkPlan, BulkPlanRequest, BulkRunRequest};
use kh_engine::manager::{ExecRequest, PipelineRequest};
use kh_engine::profile::{ConnectionProfile, Secrets};
use kh_engine::value::{Arg, RValue};
use kh_engine::{Engine, ErrorKind};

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

async fn connect(e: &Engine, url: &str, read_only: bool) -> String {
    let (mut p, pw) = ConnectionProfile::from_uri("bulk", url).unwrap();
    p.read_only = read_only;
    p.db = 5; // keep away from other tests' data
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

async fn run(e: &Engine, c: &str, args: &[&str]) -> RValue {
    e.exec(ExecRequest {
        request_id: rid(),
        connection_id: c.into(),
        db: None,
        args: args.iter().map(|a| t(a)).collect(),
        timeout_ms: None,
        target: None,
    })
    .await
    .unwrap()
    .value
}

async fn int(e: &Engine, c: &str, args: &[&str]) -> i64 {
    match run(e, c, args).await {
        RValue::Int { v } => v.parse().unwrap(),
        other => panic!("{args:?} → {other:?}"),
    }
}

/// `n` string keys `<prefix>:<i>`, written in pipelines.
async fn seed(e: &Engine, c: &str, prefix: &str, n: usize) {
    for chunk in (0..n).collect::<Vec<_>>().chunks(1000) {
        e.pipeline(PipelineRequest {
            request_id: rid(),
            connection_id: c.into(),
            db: None,
            commands: chunk
                .iter()
                .map(|i| vec![t("SET"), t(&format!("{prefix}:{i}")), t("v")])
                .collect(),
            timeout_ms: None,
        })
        .await
        .unwrap();
    }
}

async fn plan(e: &Engine, c: &str, pattern: &str, max: Option<u32>) -> BulkPlan {
    e.bulk_plan(BulkPlanRequest {
        request_id: rid(),
        connection_id: c.into(),
        db: None,
        pattern: t(pattern),
        type_filter: None,
        max_keys: max,
    })
    .await
    .unwrap()
}

fn run_req(c: &str, plan_id: &str, action: BulkAction) -> BulkRunRequest {
    BulkRunRequest {
        confirmed_keys: None,
        request_id: rid(),
        connection_id: c.into(),
        plan_id: plan_id.into(),
        action,
        batch_size: Some(200),
    }
}

#[tokio::test]
async fn delete_touches_exactly_the_previewed_keys() {
    let Some(url) = env_url("KH_TEST_REDIS_URL") else {
        return;
    };
    let e = Engine::new();
    let c = connect(&e, &url, false).await;
    let p = format!("kh:test:bulk:{}", rid());
    seed(&e, &c, &p, 1200).await;
    seed(&e, &c, &format!("{p}x"), 3).await; // similar prefix, not matched by "{p}:*"
    run(&e, &c, &["HSET", &format!("{p}:h"), "f", "v"]).await;
    run(&e, &c, &["EXPIRE", &format!("{p}:0"), "600"]).await;

    let pl = plan(&e, &c, &format!("{p}:*"), None).await;
    assert_eq!(pl.total, 1201.0);
    assert!(pl.complete && !pl.truncated);
    assert_eq!(
        pl.by_type,
        vec![("string".to_string(), 1200.0), ("hash".to_string(), 1.0)]
    );
    assert_eq!(pl.with_ttl, 1.0);
    assert_eq!(pl.samples.len(), 50);

    // After the preview: 10 planned keys vanish, 5 new matching keys appear.
    for i in 0..10 {
        run(&e, &c, &["DEL", &format!("{p}:{i}")]).await;
    }
    for i in 0..5 {
        run(&e, &c, &["SET", &format!("{p}:new{i}"), "v"]).await;
    }

    let r = e.bulk_run(run_req(&c, &pl.plan_id, BulkAction::Delete)).await.unwrap();
    assert_eq!(
        (r.done, r.unchanged, r.failed, r.not_attempted),
        (1191.0, 10.0, 0.0, 0.0)
    );
    assert!(!r.stopped && r.aborted.is_none());
    // New keys were not in the preview, so they survive; the similar prefix too.
    assert_eq!(
        int(&e, &c, &["EXISTS", &format!("{p}:new0"), &format!("{p}:new4")]).await,
        2
    );
    assert_eq!(
        int(&e, &c, &["EXISTS", &format!("{p}x:0"), &format!("{p}x:2")]).await,
        2
    );
    assert_eq!(
        int(&e, &c, &["EXISTS", &format!("{p}:500"), &format!("{p}:h")]).await,
        0
    );

    // A plan runs once.
    let again = e
        .bulk_run(run_req(&c, &pl.plan_id, BulkAction::Delete))
        .await
        .unwrap_err();
    assert_eq!(again.kind, ErrorKind::InvalidInput);
}

#[tokio::test]
async fn expire_and_persist_report_effect_per_key() {
    let Some(url) = env_url("KH_TEST_REDIS_URL") else {
        return;
    };
    let e = Engine::new();
    let c = connect(&e, &url, false).await;
    let p = format!("kh:test:bulk:{}", rid());
    seed(&e, &c, &p, 30).await;

    let pl = plan(&e, &c, &format!("{p}:*"), None).await;
    let r = e
        .bulk_run(run_req(&c, &pl.plan_id, BulkAction::Expire { ttl_ms: 120_000.0 }))
        .await
        .unwrap();
    assert_eq!(r.done, 30.0);
    let ttl = int(&e, &c, &["PTTL", &format!("{p}:7")]).await;
    assert!((100_000..=120_000).contains(&ttl), "{ttl}");

    run(&e, &c, &["PERSIST", &format!("{p}:7")]).await;
    let pl = plan(&e, &c, &format!("{p}:*"), None).await;
    assert_eq!(pl.with_ttl, 29.0);
    let r = e.bulk_run(run_req(&c, &pl.plan_id, BulkAction::Persist)).await.unwrap();
    assert_eq!((r.done, r.unchanged), (29.0, 1.0), "the key without TTL is unchanged");
    assert_eq!(int(&e, &c, &["PTTL", &format!("{p}:3")]).await, -1);

    let bad = e
        .bulk_run(run_req(&c, "x", BulkAction::Expire { ttl_ms: 0.0 }))
        .await
        .unwrap_err();
    assert_eq!(bad.kind, ErrorKind::InvalidInput);
    // cleanup
    let pl = plan(&e, &c, &format!("{p}:*"), None).await;
    e.bulk_run(run_req(&c, &pl.plan_id, BulkAction::Delete)).await.unwrap();
}

#[tokio::test]
async fn limits_glob_escaping_and_read_only() {
    let Some(url) = env_url("KH_TEST_REDIS_URL") else {
        return;
    };
    let e = Engine::new();
    let c = connect(&e, &url, false).await;
    let p = format!("kh:test:bulk:{}", rid());
    seed(&e, &c, &p, 300).await;

    let pl = plan(&e, &c, &format!("{p}:*"), Some(100)).await;
    assert_eq!(pl.total, 100.0);
    // Hit the limit: truncated, whether or not the scan also reached the end.
    assert!(pl.truncated, "{pl:?}");
    assert!(e.bulk_discard(&pl.plan_id));

    // A literal "*" in a key name: the escaped pattern matches only that prefix.
    run(&e, &c, &["SET", &format!("{p}:a*b:1"), "v"]).await;
    run(&e, &c, &["SET", &format!("{p}:aXb:1"), "v"]).await;
    let pl = plan(&e, &c, &format!("{p}:a\\*b:*"), None).await;
    assert_eq!(pl.total, 1.0);
    e.bulk_discard(&pl.plan_id);

    // Read-only: previews work, runs are refused before anything is sent.
    let ro = connect(&e, &url, true).await;
    let pl = plan(&e, &ro, &format!("{p}:*"), None).await;
    assert_eq!(pl.total, 302.0);
    let r = e.bulk_run(run_req(&ro, &pl.plan_id, BulkAction::Delete)).await.unwrap();
    assert_eq!(r.aborted.as_ref().map(|a| a.kind), Some(ErrorKind::ReadOnlyMode));
    assert_eq!((r.done, r.not_attempted), (0.0, 302.0));
    assert_eq!(int(&e, &c, &["EXISTS", &format!("{p}:1")]).await, 1);

    // Empty pattern is refused; a plan from another connection can't be run here.
    let err = e
        .bulk_plan(BulkPlanRequest {
            request_id: rid(),
            connection_id: c.clone(),
            db: None,
            pattern: t(""),
            type_filter: None,
            max_keys: None,
        })
        .await
        .unwrap_err();
    assert_eq!(err.kind, ErrorKind::InvalidInput);
    let pl = plan(&e, &c, &format!("{p}:*"), None).await;
    assert!(e.bulk_run(run_req(&ro, &pl.plan_id, BulkAction::Delete)).await.is_err());
    let r = e.bulk_run(run_req(&c, &pl.plan_id, BulkAction::Delete)).await.unwrap();
    assert_eq!(r.done, 302.0);
}

#[tokio::test]
async fn stopping_leaves_the_rest_untouched() {
    let Some(url) = env_url("KH_TEST_REDIS_URL") else {
        return;
    };
    let e = Arc::new(Engine::new());
    let c = connect(&e, &url, false).await;
    let p = format!("kh:test:bulk:{}", rid());
    seed(&e, &c, &p, 20_000).await;
    let pl = plan(&e, &c, &format!("{p}:*"), None).await;
    assert_eq!(pl.total, 20_000.0);

    let mut req = run_req(&c, &pl.plan_id, BulkAction::Delete);
    req.batch_size = Some(50);
    let id = req.request_id.clone();
    let runner = {
        let e = e.clone();
        tokio::spawn(async move { e.bulk_run(req).await })
    };
    // Wait for visible progress, then stop.
    for _ in 0..200 {
        if e.bulk_progress(&id).is_some_and(|p| p.count > 0.0) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(e.cancel(&id));
    let r = runner.await.unwrap().unwrap();
    assert!(r.stopped && r.aborted.is_none(), "stopped between batches: {r:?}");
    assert!(r.done > 0.0 && r.done < 20_000.0, "{r:?}");
    let left = int(&e, &c, &["DBSIZE"]).await;
    assert!(left as f64 >= r.not_attempted, "untouched keys still exist");
    assert_eq!(r.outcome_unknown, 0.0);
    assert_eq!(r.done + r.unchanged + r.failed + r.not_attempted, 20_000.0, "{r:?}");
    assert!(e.bulk_progress(&id).is_none(), "progress cleared after the run");

    // cleanup
    let pl = plan(&e, &c, &format!("{p}:*"), None).await;
    e.bulk_run(run_req(&c, &pl.plan_id, BulkAction::Delete)).await.unwrap();
}
