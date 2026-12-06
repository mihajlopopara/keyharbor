//! Contract tests: one scenario, run through the App and each store's driver
//! against every RESP store in the fixtures (Redis, Valkey, Dragonfly, and
//! Upstash's REST API and Memcached through their own drivers). A
//! store that can't do something must say so in its capabilities instead of
//! failing here.
//! Run with: scripts/dev.sh cargo test -p kh-resp --test contract

use std::collections::BTreeSet;
use std::sync::Arc;

use base64::Engine as _;
use kh_app::activity::ActivityLog;
use kh_app::snapshot_files::SnapshotLibrary;
use kh_app::App;
use kh_memcached::MemcachedDriver;
use kh_resp::command::{CommandOutcome, Element, ElementRef, KeyCommand};
use kh_resp::driver::RespDriver;
use kh_resp::keyspace::{LoadRequest, ScanRequest};
use kh_resp::profile::{ConnectionProfile, Secrets, StoreKind};
use kh_resp::snapshot::{
    CaptureRequest, CaptureScope, CompareRequest, ConflictPolicy, FieldTtlFallback, RestorePlanRequest,
    RestoreRunRequest, TtlPolicy,
};
use kh_resp::value::Arg;
use kh_resp::Engine;
use kh_upstash::UpstashDriver;

const STORES: &[(&str, &str)] = &[
    ("redis", "KH_TEST_REDIS_URL"),
    ("valkey", "KH_TEST_VALKEY_URL"),
    ("dragonfly", "KH_TEST_DRAGONFLY_URL"),
    ("upstash", "KH_TEST_UPSTASH_URL"),
    ("memcached", "KH_TEST_MEMCACHED_URL"),
];

fn rid() -> String {
    uuid::Uuid::new_v4().to_string()
}

fn t(s: &str) -> Arg {
    Arg::Text { text: s.into() }
}

fn urls() -> Vec<(&'static str, String)> {
    let mut out = vec![];
    for (name, var) in STORES {
        match std::env::var(var) {
            Ok(v) if !v.is_empty() => out.push((*name, v)),
            _ => {
                assert!(
                    std::env::var("KH_REQUIRE_INTEGRATION").is_err(),
                    "{var} must be set when KH_REQUIRE_INTEGRATION=1"
                );
                eprintln!("skipping {name}: {var} not set (run via scripts/dev.sh)");
            }
        }
    }
    out
}

async fn open(store: &str, url: &str) -> (App, String) {
    let log = Arc::new(ActivityLog::default());
    let library = Arc::new(SnapshotLibrary::default());
    let engine = Arc::new(Engine::with_shared(log.clone(), library.clone()));
    let mut app = App::new(log.clone(), library);
    app.register(Arc::new(RespDriver::new(engine)));
    app.register(Arc::new(UpstashDriver::new(log.clone())));
    app.register(Arc::new(MemcachedDriver::new(log)));
    let (p, pw) = if store == "memcached" {
        let (host, port) = url.split_once(':').unwrap();
        let mut p = ConnectionProfile::new_tcp("contract", host, port.parse().unwrap());
        p.kind = StoreKind::Memcached;
        (p, None)
    } else if store == "upstash" {
        // http://host:port of the REST API; the token is the password.
        let hp = url.trim_start_matches("http://");
        let (host, port) = hp.split_once(':').unwrap();
        let mut p = ConnectionProfile::new_tcp("contract", host, port.parse().unwrap());
        p.kind = StoreKind::UpstashRest;
        (p, std::env::var("KH_TEST_UPSTASH_TOKEN").ok())
    } else {
        ConnectionProfile::from_uri("contract", url).unwrap()
    };
    let secrets = Secrets {
        password: pw,
        ..Default::default()
    };
    let c = app.connect(p, secrets).await.unwrap().connection_id;
    (app, c)
}

async fn apply(app: &App, c: &str, store: &str, cmd: KeyCommand) -> CommandOutcome {
    let what = format!("{cmd:?}");
    match app.key_apply(&rid(), c, None, cmd).await {
        Ok(r) => r.outcome,
        Err(e) => panic!("{store}: {what} failed: {e:?}"),
    }
}

fn decode(a: &kh_resp::value::Blob) -> String {
    String::from_utf8(base64::engine::general_purpose::STANDARD.decode(&a.b64).unwrap()).unwrap()
}

#[tokio::test]
async fn every_resp_store_passes_the_key_contract() {
    for (store, url) in urls() {
        let (app, c) = open(store, &url).await;
        let info = app.sessions().pop().unwrap();
        let caps = &info.capabilities;
        eprintln!(
            "{store}: server {:?} {:?}, capabilities {caps:?}",
            info.server.server_name, info.server.version
        );
        let base = format!("kh:contract:{}", rid());
        let key = |s: &str| format!("{base}:{s}");

        // Every type the store says it holds: create, then read back.
        let firsts = [
            ("string", Element::String { value: t("v1") }),
            (
                "hash",
                Element::HashField {
                    field: t("f"),
                    value: t("1"),
                },
            ),
            (
                "list",
                Element::ListItem {
                    value: t("a"),
                    head: false,
                },
            ),
            ("set", Element::SetMember { member: t("m") }),
            (
                "zset",
                Element::ZsetMember {
                    member: t("z"),
                    score: "1.5".into(),
                },
            ),
            (
                "stream",
                Element::StreamEntry {
                    fields: vec![(t("f"), t("v"))],
                },
            ),
        ];
        let mut created = BTreeSet::new();
        for (ty, first) in firsts {
            if !caps.data_types.iter().any(|d| d == ty) {
                continue;
            }
            let create = KeyCommand::Create {
                key: t(&key(ty)),
                first,
                ttl_s: caps.key_ttl.then_some(600.0),
            };
            assert_eq!(
                apply(&app, &c, store, create.clone()).await,
                CommandOutcome::Applied,
                "{store}: create {ty}"
            );
            assert_eq!(
                apply(&app, &c, store, create).await,
                CommandOutcome::KeyExists,
                "{store}: create {ty} twice"
            );
            let d = app
                .key_load(LoadRequest {
                    request_id: rid(),
                    connection_id: c.clone(),
                    db: None,
                    key: t(&key(ty)),
                    cursor: None,
                    limit: 100,
                    max_bytes: 1 << 20,
                })
                .await
                .unwrap_or_else(|e| panic!("{store}: load {ty}: {e:?}"));
            assert_eq!(d.key_type, ty, "{store}: type of {ty}");
            if caps.key_ttl {
                assert!(d.ttl_ms > 0.0, "{store}: {ty} has the TTL it was created with");
            }
            created.insert(ty);
        }
        assert!(created.contains("string"), "{store}: every store holds strings");

        // Listing with a pattern finds exactly what was created.
        let mut found = BTreeSet::new();
        let mut cursor = "0".to_string();
        for _ in 0..10_000 {
            let page = app
                .keys_scan(ScanRequest {
                    request_id: rid(),
                    connection_id: c.clone(),
                    db: None,
                    cursor: cursor.clone(),
                    pattern: caps.scan_pattern.then(|| t(&format!("{base}:*"))),
                    count: 1000,
                    type_filter: None,
                })
                .await
                .unwrap_or_else(|e| panic!("{store}: scan: {e:?}"));
            for k in page.keys {
                let name = decode(&k.key);
                if let Some(rest) = name.strip_prefix(&format!("{base}:")) {
                    found.insert(rest.to_string());
                }
            }
            if page.complete {
                break;
            }
            cursor = page.cursor;
        }
        if caps.scan_complete {
            let want: BTreeSet<String> = created.iter().map(|s| s.to_string()).collect();
            assert_eq!(found, want, "{store}: scan sees every created key");
        }

        // Compare-and-set edits: stale values are refused, current ones apply.
        let s = key("string");
        let replace = |expected: &str, value: &str| KeyCommand::ReplaceString {
            key: t(&s),
            expected: t(expected),
            value: t(value),
        };
        assert_eq!(
            apply(&app, &c, store, replace("stale", "x")).await,
            CommandOutcome::Changed,
            "{store}"
        );
        assert_eq!(
            apply(&app, &c, store, replace("v1", "v2")).await,
            CommandOutcome::Applied,
            "{store}"
        );
        if created.contains("hash") {
            let h = key("hash");
            let edit = |expected: &str| KeyCommand::ReplaceElement {
                key: t(&h),
                old: ElementRef::HashField {
                    field: t("f"),
                    expected: t(expected),
                },
                new: Element::HashField {
                    field: t("g"),
                    value: t("2"),
                },
            };
            assert_eq!(
                apply(&app, &c, store, edit("0")).await,
                CommandOutcome::Changed,
                "{store}: hash"
            );
            assert_eq!(
                apply(&app, &c, store, edit("1")).await,
                CommandOutcome::Applied,
                "{store}: hash"
            );
        }
        if created.contains("list") {
            let l = key("list");
            let add = KeyCommand::AddElement {
                key: t(&l),
                element: Element::ListItem {
                    value: t("b"),
                    head: true,
                },
            };
            assert_eq!(
                apply(&app, &c, store, add).await,
                CommandOutcome::Applied,
                "{store}: list push"
            );
            let remove = |expected: &str| KeyCommand::RemoveElement {
                key: t(&l),
                element: ElementRef::ListItem {
                    index: 0.0,
                    expected: t(expected),
                },
            };
            assert_eq!(
                apply(&app, &c, store, remove("a")).await,
                CommandOutcome::Changed,
                "{store}: list"
            );
            assert_eq!(
                apply(&app, &c, store, remove("b")).await,
                CommandOutcome::Applied,
                "{store}: list"
            );
        }
        if created.contains("set") {
            let replace = KeyCommand::ReplaceElement {
                key: t(&key("set")),
                old: ElementRef::SetMember { member: t("m") },
                new: Element::SetMember { member: t("n") },
            };
            assert_eq!(
                apply(&app, &c, store, replace).await,
                CommandOutcome::Applied,
                "{store}: set"
            );
        }
        if created.contains("zset") {
            let replace = KeyCommand::ReplaceElement {
                key: t(&key("zset")),
                old: ElementRef::ZsetMember { member: t("z") },
                new: Element::ZsetMember {
                    member: t("y"),
                    score: "-inf".into(),
                },
            };
            assert_eq!(
                apply(&app, &c, store, replace).await,
                CommandOutcome::Applied,
                "{store}: zset"
            );
        }

        // Snapshot of everything created, kept for the restore at the end.
        let dir = std::env::temp_dir().join(format!("kh-contract-{store}-{}", rid()));
        let snapshot = if caps.snapshots {
            let summary = app
                .snapshot_capture(
                    CaptureRequest {
                        request_id: rid(),
                        connection_id: c.clone(),
                        db: None,
                        scope: CaptureScope::Pattern {
                            pattern: t(&format!("{base}:*")),
                            type_filter: None,
                        },
                        name: "contract".into(),
                        note: None,
                        limits: None,
                    },
                    &dir,
                )
                .await
                .unwrap_or_else(|e| panic!("{store}: capture: {e:?}"));
            assert_eq!(summary.key_count, created.len() as f64, "{store}: captured keys");
            Some(summary)
        } else {
            None
        };

        // Expiry, rename and delete.
        if caps.key_ttl {
            let persist = KeyCommand::Persist { key: t(&s) };
            assert_eq!(
                apply(&app, &c, store, persist).await,
                CommandOutcome::Applied,
                "{store}"
            );
            let expire = KeyCommand::Expire {
                key: t(&s),
                ttl_s: 30.0,
            };
            assert_eq!(apply(&app, &c, store, expire).await, CommandOutcome::Applied, "{store}");
        }
        let renamed = key("renamed");
        let rename = |overwrite| KeyCommand::Rename {
            key: t(&s),
            to: t(&renamed),
            overwrite,
        };
        assert_eq!(
            apply(&app, &c, store, rename(false)).await,
            CommandOutcome::Applied,
            "{store}: rename"
        );
        for ty in &created {
            let k = if *ty == "string" { renamed.clone() } else { key(ty) };
            let del = KeyCommand::Delete { key: t(&k) };
            assert_eq!(
                apply(&app, &c, store, del).await,
                CommandOutcome::Applied,
                "{store}: delete {ty}"
            );
        }

        // Restore what was deleted, then the store matches the snapshot.
        if let Some(summary) = snapshot {
            let path = dir.join(&summary.file_name);
            let plan = app
                .restore_plan(
                    RestorePlanRequest {
                        request_id: rid(),
                        snapshot_id: summary.id.clone(),
                        connection_id: c.clone(),
                        db: None,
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
                .unwrap_or_else(|e| panic!("{store}: restore plan: {e:?}"));
            let report = app
                .restore_run(RestoreRunRequest {
                    confirmed_keys: None,
                    confirmed_deletes: Some(plan.counts.delete.selected),
                    request_id: rid(),
                    connection_id: c.clone(),
                    plan_id: plan.plan_id.clone(),
                    undo_snapshot_id: None,
                    accept_unavailable: false,
                    batch_size: None,
                })
                .await
                .unwrap_or_else(|e| panic!("{store}: restore: {e:?}"));
            assert_eq!(report.accounted(), report.planned, "{store}: {report:?}");
            let cmp = app
                .compare(
                    CompareRequest {
                        request_id: rid(),
                        snapshot_id: summary.id.clone(),
                        connection_id: c.clone(),
                        db: None,
                    },
                    &path,
                )
                .await
                .unwrap_or_else(|e| panic!("{store}: compare: {e:?}"));
            assert_eq!(cmp.counts.differences(), 0.0, "{store}: after restore {:?}", cmp.counts);
            for ty in &created {
                let del = KeyCommand::Delete { key: t(&key(ty)) };
                apply(&app, &c, store, del).await;
            }
            let _ = std::fs::remove_dir_all(&dir);
        }
        assert!(app.disconnect(&c));
    }
}
