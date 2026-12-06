//! The application facade over the RESP driver against a real Redis
//! (KH_TEST_REDIS_URL): connect, change and read keys through the ports, see
//! the activity in the shared log, and close.
//! Run with: scripts/dev.sh cargo test -p kh-resp --test app

use std::sync::Arc;

use kh_app::activity::ActivityLog;
use kh_app::snapshot_files::SnapshotLibrary;
use kh_app::App;
use kh_resp::command::{CommandOutcome, Element, KeyCommand};
use kh_resp::driver::RespDriver;
use kh_resp::keyspace::{KeyValue, LoadRequest, ScanRequest};
use kh_resp::manager::ExecRequest;
use kh_resp::profile::{ConnectionProfile, Secrets};
use kh_resp::value::{Arg, RValue};
use kh_resp::{Engine, ErrorKind};

fn rid() -> String {
    uuid::Uuid::new_v4().to_string()
}

fn t(s: &str) -> Arg {
    Arg::Text { text: s.into() }
}

#[tokio::test]
async fn app_over_the_resp_driver() {
    let url = match std::env::var("KH_TEST_REDIS_URL") {
        Ok(v) if !v.is_empty() => v,
        _ => {
            assert!(
                std::env::var("KH_REQUIRE_INTEGRATION").is_err(),
                "KH_TEST_REDIS_URL must be set when KH_REQUIRE_INTEGRATION=1"
            );
            eprintln!("skipping: KH_TEST_REDIS_URL not set (run via scripts/dev.sh)");
            return;
        }
    };
    let log = Arc::new(ActivityLog::default());
    let library = Arc::new(SnapshotLibrary::default());
    let engine = Arc::new(Engine::with_shared(log.clone(), library.clone()));
    let mut app = App::new(log.clone(), library);
    app.register(Arc::new(RespDriver::new(engine)));

    let (p, pw) = ConnectionProfile::from_uri("app", &url).unwrap();
    let secrets = Secrets {
        password: pw,
        ..Default::default()
    };
    assert!(app
        .diagnose(p.clone(), secrets.clone())
        .await
        .unwrap()
        .iter()
        .all(|d| d.ok));
    let c = app.connect(p, secrets).await.unwrap().connection_id;
    assert_eq!(app.sessions().len(), 1);

    let k = format!("kh:test:app:{}", rid());
    let created = app
        .key_apply(
            &rid(),
            &c,
            None,
            KeyCommand::Create {
                key: t(&k),
                first: Element::ListItem {
                    value: t("first"),
                    head: false,
                },
                ttl_s: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(created.outcome, CommandOutcome::Applied);

    let page = app
        .keys_scan(ScanRequest {
            request_id: rid(),
            connection_id: c.clone(),
            db: None,
            cursor: "0".into(),
            pattern: Some(t(&k)),
            count: 1000,
            type_filter: None,
        })
        .await
        .unwrap();
    // One SCAN page may miss it on a big keyspace; the load below is exact.
    assert!(page.keys.len() <= 1);

    let details = app
        .key_load(LoadRequest {
            request_id: rid(),
            connection_id: c.clone(),
            db: None,
            key: t(&k),
            cursor: None,
            limit: 10,
            max_bytes: 1024,
        })
        .await
        .unwrap();
    assert_eq!(details.key_type, "list");
    assert!(matches!(details.value, KeyValue::List { .. }), "{:?}", details.value);

    let reply = app
        .exec(ExecRequest {
            request_id: rid(),
            connection_id: c.clone(),
            db: None,
            args: vec![t("LLEN"), t(&k)],
            timeout_ms: None,
            target: None,
        })
        .await
        .unwrap();
    assert_eq!(reply.value, RValue::Int { v: "1".into() });

    // The engine records into the log the application reads.
    let logged = log.since(0.0, Some(&c), 100);
    assert!(logged.iter().any(|e| e.command.starts_with("RPUSH")), "{logged:?}");

    let console = app.console_open(&c, None, None).await.unwrap();
    assert!(app.console_info(&console.console_id).is_ok());

    app.key_apply(&rid(), &c, None, KeyCommand::Delete { key: t(&k) })
        .await
        .unwrap();
    assert!(app.disconnect(&c));
    assert!(app.sessions().is_empty());
    assert_eq!(
        app.console_info(&console.console_id).unwrap_err().kind,
        ErrorKind::InvalidInput,
        "consoles close with their connection"
    );
}
