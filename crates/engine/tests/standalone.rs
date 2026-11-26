//! Integration tests against real Redis servers from docker-compose.yml.
//! Run with: scripts/dev.sh cargo test -p kh-engine --test standalone
//! Tests are skipped (with a message) when KH_TEST_REDIS_URL is not set, and
//! fail instead when KH_REQUIRE_INTEGRATION=1 (CI).

use std::time::Duration;

use base64::Engine as _;
use kh_engine::conn::{diagnose, DiagStep};
use kh_engine::manager::{ExecRequest, ExecResponse};
use kh_engine::profile::{ConnectionProfile, Resp, Secrets};
use kh_engine::value::{Arg, RValue};
use kh_engine::{Engine, EngineResult, ErrorKind};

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

fn profile(url: &str) -> (ConnectionProfile, Secrets) {
    let (p, pw) = ConnectionProfile::from_uri("test", url).unwrap();
    (
        p,
        Secrets {
            password: pw,
            ..Default::default()
        },
    )
}

fn rid() -> String {
    uuid::Uuid::new_v4().to_string()
}

fn text(s: &str) -> Arg {
    Arg::Text { text: s.into() }
}

fn bytes(b: &[u8]) -> Arg {
    Arg::Bytes {
        b64: base64::engine::general_purpose::STANDARD.encode(b),
    }
}

async fn run(e: &Engine, conn: &str, db: Option<u32>, args: Vec<Arg>) -> EngineResult<ExecResponse> {
    e.exec(ExecRequest {
        request_id: rid(),
        connection_id: conn.into(),
        db,
        args,
        timeout_ms: None,
        target: None,
    })
    .await
}

fn bulk_bytes(v: &RValue) -> Vec<u8> {
    match v {
        RValue::Bulk { v } => {
            assert!(!v.truncated);
            base64::engine::general_purpose::STANDARD.decode(&v.b64).unwrap()
        }
        other => panic!("expected bulk, got {other:?}"),
    }
}

#[tokio::test]
async fn binary_roundtrip_preserves_bytes() {
    let Some(url) = env_url("KH_TEST_REDIS_URL") else {
        return;
    };
    let e = Engine::new();
    let (p, s) = profile(&url);
    let c = e.connect(p, s).await.unwrap().connection_id;

    let all: Vec<u8> = (0u8..=255).collect();
    let mut key = b"kh:test:bin:".to_vec();
    key.extend_from_slice(&[0x00, 0xff, b'{', 0x80, b'}', b'\n']);
    key.extend_from_slice(rid().as_bytes());

    run(&e, &c, None, vec![text("SET"), bytes(&key), bytes(&all)])
        .await
        .unwrap();
    let got = run(&e, &c, None, vec![text("GET"), bytes(&key)]).await.unwrap();
    assert_eq!(bulk_bytes(&got.value), all);

    // Empty string, nil and missing key are distinct.
    run(&e, &c, None, vec![text("SET"), bytes(&key), bytes(b"")])
        .await
        .unwrap();
    let empty = run(&e, &c, None, vec![text("GET"), bytes(&key)]).await.unwrap();
    assert_eq!(bulk_bytes(&empty.value), Vec::<u8>::new());
    run(&e, &c, None, vec![text("DEL"), bytes(&key)]).await.unwrap();
    let missing = run(&e, &c, None, vec![text("GET"), bytes(&key)]).await.unwrap();
    assert_eq!(missing.value, RValue::Nil);

    // Binary key appears unchanged in SCAN output.
    run(&e, &c, None, vec![text("SET"), bytes(&key), text("v")])
        .await
        .unwrap();
    let mut cursor = "0".to_string();
    let mut found = false;
    loop {
        let r = run(
            &e,
            &c,
            None,
            vec![
                text("SCAN"),
                text(&cursor),
                text("MATCH"),
                text("kh:test:bin:*"),
                text("COUNT"),
                text("1000"),
            ],
        )
        .await
        .unwrap();
        let RValue::Array { items, .. } = r.value else { panic!() };
        cursor = String::from_utf8(bulk_bytes(&items[0])).unwrap();
        let RValue::Array { items: keys, .. } = &items[1] else {
            panic!()
        };
        found |= keys.iter().any(|k| bulk_bytes(k) == key);
        if cursor == "0" {
            break;
        }
    }
    assert!(found, "binary key must roundtrip through SCAN");
    run(&e, &c, None, vec![text("DEL"), bytes(&key)]).await.unwrap();
}

#[tokio::test]
async fn large_integers_keep_precision() {
    let Some(url) = env_url("KH_TEST_REDIS_URL") else {
        return;
    };
    let e = Engine::new();
    let (p, s) = profile(&url);
    let c = e.connect(p, s).await.unwrap().connection_id;
    let k = format!("kh:test:int:{}", rid());
    run(&e, &c, None, vec![text("SET"), text(&k), text("9223372036854775806")])
        .await
        .unwrap();
    let r = run(&e, &c, None, vec![text("INCR"), text(&k)]).await.unwrap();
    assert_eq!(
        r.value,
        RValue::Int {
            v: "9223372036854775807".into()
        }
    );
    let err = run(&e, &c, None, vec![text("INCR"), text(&k)]).await.unwrap_err();
    assert_eq!(err.kind, ErrorKind::Server, "overflow is a server error: {err:?}");
    run(&e, &c, None, vec![text("DEL"), text(&k)]).await.unwrap();
}

#[tokio::test]
async fn resp3_types_are_preserved() {
    let Some(url) = env_url("KH_TEST_REDIS_URL") else {
        return;
    };
    let e = Engine::new();
    let (mut p, s) = profile(&url);
    p.resp = Resp::Resp3;
    let info = e.connect(p, s).await.unwrap();
    assert!(info.server.resp3);
    let c = info.connection_id;
    let k = format!("kh:test:resp3:{}", rid());

    run(
        &e,
        &c,
        None,
        vec![text("HSET"), text(&k), text("f2"), text("a"), text("f1"), text("b")],
    )
    .await
    .unwrap();
    let r = run(&e, &c, None, vec![text("HGETALL"), text(&k)]).await.unwrap();
    assert!(
        matches!(r.value, RValue::Map { ref entries, .. } if entries.len() == 2),
        "{:?}",
        r.value
    );
    run(&e, &c, None, vec![text("DEL"), text(&k)]).await.unwrap();

    run(&e, &c, None, vec![text("ZADD"), text(&k), text("+inf"), text("m")])
        .await
        .unwrap();
    let r = run(&e, &c, None, vec![text("ZSCORE"), text(&k), text("m")])
        .await
        .unwrap();
    assert_eq!(r.value, RValue::Double { v: "inf".into() });
    run(&e, &c, None, vec![text("DEL"), text(&k)]).await.unwrap();

    let r = run(&e, &c, None, vec![text("SISMEMBER"), text(&k), text("x")])
        .await
        .unwrap();
    assert_eq!(r.value, RValue::Int { v: "0".into() });
}

#[tokio::test]
async fn databases_are_isolated_and_select_is_refused() {
    let Some(url) = env_url("KH_TEST_REDIS_URL") else {
        return;
    };
    let e = Engine::new();
    let (p, s) = profile(&url);
    let c = e.connect(p, s).await.unwrap().connection_id;
    let k = format!("kh:test:db:{}", rid());
    run(&e, &c, Some(1), vec![text("SET"), text(&k), text("one")])
        .await
        .unwrap();
    assert_eq!(
        run(&e, &c, Some(0), vec![text("GET"), text(&k)]).await.unwrap().value,
        RValue::Nil
    );
    assert_eq!(
        bulk_bytes(&run(&e, &c, Some(1), vec![text("GET"), text(&k)]).await.unwrap().value),
        b"one"
    );
    let err = run(&e, &c, Some(0), vec![text("SELECT"), text("1")]).await.unwrap_err();
    assert_eq!(err.kind, ErrorKind::SessionRequired);
    run(&e, &c, Some(1), vec![text("DEL"), text(&k)]).await.unwrap();
}

#[tokio::test]
async fn read_only_mode_is_enforced_in_backend() {
    let Some(url) = env_url("KH_TEST_REDIS_URL") else {
        return;
    };
    let e = Engine::new();
    let (mut p, s) = profile(&url);
    p.read_only = true;
    let c = e.connect(p, s).await.unwrap().connection_id;
    let k = format!("kh:test:ro:{}", rid());
    for cmd in [
        vec!["SET", &k, "v"],
        vec!["FLUSHALL"],
        vec!["EVAL", "return 1", "0"],
        vec!["SOMEMODULE.WRITE", "x"],
    ] {
        let err = run(&e, &c, None, cmd.iter().map(|s| text(s)).collect())
            .await
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::ReadOnlyMode, "{cmd:?}");
    }
    assert_eq!(
        run(&e, &c, None, vec![text("GET"), text(&k)]).await.unwrap().value,
        RValue::Nil
    );
    let script = e.exec_script(&rid(), &c, None, "GET a\nDEL a").await.unwrap();
    assert!(script[0].is_ok());
    assert_eq!(script[1].as_ref().unwrap_err().kind, ErrorKind::ReadOnlyMode);
}

#[tokio::test]
async fn error_classification() {
    let Some(url) = env_url("KH_TEST_REDIS_URL") else {
        return;
    };
    let e = Engine::new();
    let (p, s) = profile(&url);
    let c = e.connect(p, s).await.unwrap().connection_id;
    let k = format!("kh:test:err:{}", rid());
    run(&e, &c, None, vec![text("LPUSH"), text(&k), text("x")])
        .await
        .unwrap();
    assert_eq!(
        run(&e, &c, None, vec![text("GET"), text(&k)]).await.unwrap_err().kind,
        ErrorKind::WrongType
    );
    assert_eq!(
        run(&e, &c, None, vec![text("NOSUCHCOMMAND")]).await.unwrap_err().kind,
        ErrorKind::Unsupported
    );
    assert_eq!(
        run(&e, &c, None, vec![text("CONFIG"), text("NOSUCHSUB")])
            .await
            .unwrap_err()
            .kind,
        ErrorKind::Unsupported
    );
    run(&e, &c, None, vec![text("DEL"), text(&k)]).await.unwrap();
}

#[tokio::test]
async fn acl_permission_and_auth_errors() {
    let Some(url) = env_url("KH_TEST_REDIS_ACL_URL") else {
        return;
    };
    let e = Engine::new();
    let (p, s) = profile(&url);
    let c = e.connect(p.clone(), s).await.unwrap().connection_id;
    assert!(run(&e, &c, None, vec![text("PING")]).await.is_ok());

    // `reader` may only run @read commands.
    let mut rp = p.clone();
    rp.username = Some("reader".into());
    let reader = e
        .connect(
            rp.clone(),
            Secrets {
                password: Some("reader-secret".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let err = run(
        &e,
        &reader.connection_id,
        None,
        vec![text("SET"), text("kh:acl"), text("v")],
    )
    .await
    .unwrap_err();
    assert_eq!(err.kind, ErrorKind::Permission, "{err:?}");
    assert!(
        reader.server.warnings.iter().any(|w| w.contains("CONFIG GET")),
        "{:?}",
        reader.server.warnings
    );

    let bad = e
        .connect(
            rp.clone(),
            Secrets {
                password: Some("wrong".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert_eq!(bad.kind, ErrorKind::Auth, "{bad:?}");

    // Legacy AUTH <password> for the default user.
    let mut legacy = p.clone();
    legacy.username = None;
    let ok = e
        .connect(
            legacy,
            Secrets {
                password: Some("default-secret".into()),
                ..Default::default()
            },
        )
        .await;
    assert!(ok.is_ok(), "{ok:?}");
}

#[tokio::test]
async fn cancel_blocking_command_releases_connection() {
    let Some(url) = env_url("KH_TEST_REDIS_URL") else {
        return;
    };
    let e = std::sync::Arc::new(Engine::new());
    let (p, s) = profile(&url);
    let c = e.connect(p, s).await.unwrap().connection_id;
    let q = format!("kh:test:blpop:{}", rid());
    let id = rid();

    let e2 = e.clone();
    let (c2, q2, id2) = (c.clone(), q.clone(), id.clone());
    let task = tokio::spawn(async move {
        e2.exec(ExecRequest {
            request_id: id2,
            connection_id: c2,
            db: None,
            args: vec![text("BLPOP"), text(&q2), text("0")],
            timeout_ms: None,
            target: None,
        })
        .await
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    // The shared connection keeps working while BLPOP blocks on its own connection.
    assert!(run(&e, &c, None, vec![text("PING")]).await.is_ok());
    assert!(e.cancel(&id));
    let err = task.await.unwrap().unwrap_err();
    assert_eq!(
        err.kind,
        ErrorKind::OutcomeUnknown,
        "BLPOP mutates; cancel must not claim it didn't run"
    );

    tokio::time::sleep(Duration::from_millis(300)).await;
    let clients = run(&e, &c, None, vec![text("CLIENT"), text("LIST")]).await.unwrap();
    // RESP3 returns CLIENT LIST as a verbatim string, RESP2 as a bulk string.
    let list = match &clients.value {
        RValue::Verbatim { text, .. } => text.clone(),
        other => String::from_utf8(bulk_bytes(other)).unwrap(),
    };
    assert!(!list.contains("cmd=blpop"), "blocked client left behind:\n{list}");
}

#[tokio::test]
async fn read_timeout_is_timeout_not_unknown() {
    let Some(url) = env_url("KH_TEST_REDIS_URL") else {
        return;
    };
    let e = Engine::new();
    let (p, s) = profile(&url);
    let c = e.connect(p, s).await.unwrap().connection_id;
    let k = format!("kh:test:xread:{}", rid());
    let r = e
        .exec(ExecRequest {
            request_id: rid(),
            connection_id: c,
            db: None,
            args: ["XREAD", "BLOCK", "5000", "STREAMS", &k, "$"]
                .iter()
                .map(|s| text(s))
                .collect(),
            timeout_ms: Some(200),
            target: None,
        })
        .await
        .unwrap_err();
    assert_eq!(r.kind, ErrorKind::Timeout);
}

#[tokio::test]
async fn disconnect_cancels_and_forgets_session() {
    let Some(url) = env_url("KH_TEST_REDIS_URL") else {
        return;
    };
    let e = Engine::new();
    let (p, s) = profile(&url);
    let c = e.connect(p, s).await.unwrap().connection_id;
    assert!(e.disconnect(&c));
    assert_eq!(
        run(&e, &c, None, vec![text("PING")]).await.unwrap_err().kind,
        ErrorKind::NotConnected
    );
}

#[tokio::test]
async fn diagnostics_separate_failure_layers() {
    let Some(url) = env_url("KH_TEST_REDIS_URL") else {
        return;
    };
    kh_engine::manager::install_crypto_provider();
    let (p, s) = profile(&url);
    let ok = diagnose(&p, &s, &kh_engine::Engine::new().known_hosts()).await;
    assert!(ok.iter().all(|d| d.ok), "{ok:?}");
    assert_eq!(ok.last().unwrap().step, DiagStep::Ping);

    let mut dns = p.clone();
    dns.endpoint = kh_engine::profile::Endpoint::Tcp {
        host: "no-such-host.invalid".into(),
        port: 6379,
    };
    let r = diagnose(&dns, &s, &kh_engine::Engine::new().known_hosts()).await;
    assert_eq!(
        (r[0].step, r[0].error.as_ref().unwrap().kind),
        (DiagStep::Dns, ErrorKind::Dns)
    );

    let mut tcp = p.clone();
    if let kh_engine::profile::Endpoint::Tcp { port, .. } = &mut tcp.endpoint {
        *port = 1;
    }
    let r = diagnose(&tcp, &s, &kh_engine::Engine::new().known_hosts()).await;
    let last = r.last().unwrap();
    assert_eq!(
        (last.step, last.error.as_ref().unwrap().kind),
        (DiagStep::Tcp, ErrorKind::Network)
    );

    if let Ok(acl) = std::env::var("KH_TEST_REDIS_ACL_URL") {
        let (ap, _) = profile(&acl);
        let r = diagnose(
            &ap,
            &Secrets {
                password: Some("nope".into()),
                ..Default::default()
            },
            &kh_engine::Engine::new().known_hosts(),
        )
        .await;
        let last = r.last().unwrap();
        assert_eq!(
            (last.step, last.error.as_ref().unwrap().kind),
            (DiagStep::Handshake, ErrorKind::Auth),
            "{r:?}"
        );
    }
}

#[tokio::test]
async fn redis6_resp3_and_introspection() {
    let Some(url) = env_url("KH_TEST_REDIS6_URL") else {
        return;
    };
    let e = Engine::new();
    let (mut p, s) = profile(&url);
    p.resp = Resp::Resp3;
    let info = e.connect(p, s).await.unwrap();
    assert!(
        info.server.version.as_deref().unwrap_or("").starts_with("6.2"),
        "{:?}",
        info.server
    );
    assert_eq!(info.server.role.as_deref(), Some("master"));
    assert_eq!(info.server.databases, Some(16));
}
