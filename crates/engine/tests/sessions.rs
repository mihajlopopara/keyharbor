//! Console sessions, Pub/Sub sessions and the activity log against real Redis.
use std::sync::Arc;
use std::time::Duration;

use kh_engine::manager::ExecRequest;
use kh_engine::profile::{ConnectionProfile, Secrets};
use kh_engine::value::{Arg, RValue};
use kh_engine::{Engine, ErrorKind};

fn url() -> Option<String> {
    match std::env::var("KH_TEST_REDIS_URL") {
        Ok(u) => Some(u),
        Err(_) => {
            assert!(
                std::env::var("KH_REQUIRE_INTEGRATION").is_err(),
                "KH_TEST_REDIS_URL missing"
            );
            None
        }
    }
}
fn rid() -> String {
    uuid::Uuid::new_v4().to_string()
}
fn args(s: &str) -> Vec<Vec<u8>> {
    s.split(' ').map(|p| p.as_bytes().to_vec()).collect()
}
async fn connect(e: &Engine, read_only: bool) -> String {
    let (mut p, pw) = ConnectionProfile::from_uri("t", &url().unwrap()).unwrap();
    p.read_only = read_only;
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
async fn shared(e: &Engine, c: &str, db: u32, cmd: &str) -> RValue {
    e.exec(ExecRequest {
        request_id: rid(),
        connection_id: c.into(),
        db: Some(db),
        args: cmd.split(' ').map(|s| Arg::Text { text: s.into() }).collect(),
        timeout_ms: None,
        target: None,
    })
    .await
    .unwrap()
    .value
}

#[tokio::test]
async fn console_transactions_select_and_watch() {
    if url().is_none() {
        return;
    }
    let e = Engine::new();
    let c = connect(&e, false).await;
    let con = e.console_open(&c, Some(4), None).await.unwrap().console_id;
    let k = format!("kh:test:console:{}", rid());
    let run = |cmd: String| {
        let (e, con) = (&e, con.clone());
        async move { e.console_exec(&con, &rid(), args(&cmd), None).await.0 }
    };

    // MULTI queues, EXEC runs atomically.
    assert!(run("MULTI".into()).await.is_ok());
    assert!(e.console_info(&con).unwrap().in_multi);
    assert_eq!(
        run(format!("INCR {k}")).await.unwrap().value,
        RValue::Simple { v: "QUEUED".into() }
    );
    run(format!("INCR {k}")).await.unwrap();
    let exec = run("EXEC".into()).await.unwrap().value;
    assert!(
        matches!(exec, RValue::Array { ref items, .. } if items.len() == 2),
        "{exec:?}"
    );
    assert!(!e.console_info(&con).unwrap().in_multi);

    // WATCH + concurrent change from another connection → EXEC aborts (nil).
    run(format!("WATCH {k}")).await.unwrap();
    shared(&e, &c, 4, &format!("SET {k} changed")).await;
    run("MULTI".into()).await.unwrap();
    run(format!("SET {k} mine")).await.unwrap();
    assert_eq!(
        run("EXEC".into()).await.unwrap().value,
        RValue::Nil,
        "WATCH must abort the transaction"
    );

    // SELECT changes only this console's database.
    run("SELECT 5".into()).await.unwrap();
    assert_eq!(e.console_info(&con).unwrap().db, 5);
    assert_eq!(
        run(format!("EXISTS {k}")).await.unwrap().value,
        RValue::Int { v: "0".into() }
    );
    assert_ne!(
        shared(&e, &c, 4, &format!("EXISTS {k}")).await,
        RValue::Int { v: "0".into() }
    );

    // Subscriptions belong to the Pub/Sub tab.
    let err = run("SUBSCRIBE x".into()).await.unwrap_err();
    assert_eq!(err.kind, ErrorKind::SessionRequired);

    shared(&e, &c, 4, &format!("DEL {k}")).await;
    assert!(e.console_close(&con));
}

#[tokio::test]
async fn console_blocking_cancel_resets_session() {
    if url().is_none() {
        return;
    }
    let e = Arc::new(Engine::new());
    let c = connect(&e, false).await;
    let con = e.console_open(&c, Some(4), None).await.unwrap().console_id;
    let id = rid();
    let (e2, con2, id2) = (e.clone(), con.clone(), id.clone());
    let q = format!("kh:test:cq:{}", rid());
    let task = tokio::spawn(async move { e2.console_exec(&con2, &id2, args(&format!("BLPOP {q} 0")), None).await });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(e.cancel(&id));
    let (r, reset) = task.await.unwrap();
    assert_eq!(r.unwrap_err().kind, ErrorKind::OutcomeUnknown);
    assert!(reset, "cancelling a blocking command resets the console session");
    // The console keeps working on a fresh connection.
    let (r, _) = e.console_exec(&con, &rid(), args("PING"), None).await;
    assert!(r.is_ok());
}

#[tokio::test]
async fn console_respects_read_only_mode() {
    if url().is_none() {
        return;
    }
    let e = Engine::new();
    let c = connect(&e, true).await;
    let con = e.console_open(&c, None, None).await.unwrap().console_id;
    let (r, _) = e.console_exec(&con, &rid(), args("SET a b"), None).await;
    assert_eq!(r.unwrap_err().kind, ErrorKind::ReadOnlyMode);
    let (r, _) = e.console_exec(&con, &rid(), args("GET a"), None).await;
    assert!(r.is_ok());
}

async fn wait_for(e: &Engine, ps: &str, after: f64, pred: impl Fn(&kh_engine::pubsub::PubSubMessage) -> bool) -> f64 {
    for _ in 0..100 {
        let poll = e.pubsub_poll(ps, after, 1000).unwrap();
        if let Some(m) = poll.messages.iter().find(|m| pred(m)) {
            return m.seq;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("expected Pub/Sub event did not arrive");
}

#[tokio::test]
async fn pubsub_subscribe_publish_pattern_and_reconnect() {
    if url().is_none() {
        return;
    }
    let e = Engine::new();
    let c = connect(&e, false).await;
    let ps = e.pubsub_open(&c, None).await.unwrap();
    let ch = format!("kh-test-{}", rid());
    e.pubsub_subscribe(
        &ps,
        vec![ch.clone().into_bytes()],
        vec![format!("{ch}.*").into_bytes()],
        true,
    )
    .await
    .unwrap();
    wait_for(&e, &ps, 0.0, |m| m.kind == "psubscribe").await;

    // Binary payload on the channel, text payload matched by the pattern.
    e.exec(ExecRequest {
        request_id: rid(),
        connection_id: c.clone(),
        db: None,
        args: vec![
            Arg::Text { text: "PUBLISH".into() },
            Arg::Text { text: ch.clone() },
            Arg::Bytes { b64: "AP8=".into() },
        ],
        timeout_ms: None,
        target: None,
    })
    .await
    .unwrap();
    shared(&e, &c, 0, &format!("PUBLISH {ch}.eu hello")).await;
    let s1 = wait_for(&e, &ps, 0.0, |m| m.kind == "message" && m.size == 2.0).await;
    wait_for(&e, &ps, 0.0, |m| m.kind == "pmessage" && m.pattern.is_some()).await;
    let poll = e.pubsub_poll(&ps, 0.0, 1000).unwrap();
    assert_eq!(poll.channels.len(), 1);
    assert_eq!(poll.patterns.len(), 1);
    assert!(poll.connected);

    // Server drops the subscriber → session reconnects and resubscribes.
    shared(&e, &c, 0, "CLIENT KILL TYPE pubsub").await;
    let gap = wait_for(&e, &ps, s1, |m| m.kind == "reconnected").await;
    shared(&e, &c, 0, &format!("PUBLISH {ch} after-reconnect")).await;
    wait_for(&e, &ps, gap, |m| m.kind == "message").await;

    // Unsubscribe stops delivery.
    e.pubsub_subscribe(
        &ps,
        vec![ch.clone().into_bytes()],
        vec![format!("{ch}.*").into_bytes()],
        false,
    )
    .await
    .unwrap();
    assert!(e.pubsub_poll(&ps, 0.0, 0).unwrap().channels.is_empty());
    assert!(e.pubsub_close(&ps));
}

#[tokio::test]
async fn activity_log_records_and_redacts() {
    if url().is_none() {
        return;
    }
    let e = Engine::new();
    let c = connect(&e, false).await;
    shared(&e, &c, 0, "PING").await;
    // Refused before sending (AUTH needs a console session) — but still logged, redacted.
    let err = e
        .exec(ExecRequest {
            request_id: rid(),
            connection_id: c.clone(),
            db: None,
            args: ["AUTH", "someone", "hunter2-secret"]
                .iter()
                .map(|s| Arg::Text { text: (*s).into() })
                .collect(),
            timeout_ms: None,
            target: None,
        })
        .await
        .unwrap_err();
    assert_eq!(err.kind, ErrorKind::SessionRequired);
    let log = e.activity.since(0.0, Some(&c), 100);
    assert!(log.iter().any(|l| l.command == "PING" && l.ok));
    let auth = log.iter().find(|l| l.command.starts_with("AUTH")).expect("AUTH logged");
    assert!(
        !auth.command.contains("hunter2") && !auth.command.contains("someone"),
        "{}",
        auth.command
    );
    assert!(!auth.ok);
}
