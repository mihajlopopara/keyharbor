//! Key browser backend against real Redis (RESP2 and RESP3).
use base64::Engine as _;
use kh_engine::keyspace::{KeyValue, LoadRequest, ScanRequest};
use kh_engine::manager::PipelineRequest;
use kh_engine::profile::{ConnectionProfile, Resp, Secrets};
use kh_engine::value::{Arg, Blob};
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
fn t(s: &str) -> Arg {
    Arg::Text { text: s.into() }
}
fn b(bytes: &[u8]) -> Arg {
    Arg::Bytes {
        b64: base64::engine::general_purpose::STANDARD.encode(bytes),
    }
}
fn raw(blob: &Blob) -> Vec<u8> {
    base64::engine::general_purpose::STANDARD.decode(&blob.b64).unwrap()
}

async fn connect(e: &Engine, resp: Resp, read_only: bool) -> String {
    let (mut p, pw) = ConnectionProfile::from_uri("t", &url().unwrap()).unwrap();
    p.resp = resp;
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

/// Seeds one key of every type under a unique prefix in db 3.
async fn seed(e: &Engine, c: &str, prefix: &str) {
    let k = |s: &str| format!("{prefix}:{s}");
    let mut cmds: Vec<Vec<Arg>> = vec![
        vec![t("SET"), t(&k("str")), b(&[0, 0xff, b'x'])],
        vec![t("EXPIRE"), t(&k("str")), t("1000")],
        vec![t("RPUSH"), t(&k("list")), t("a"), t("b"), t("c"), t("d"), t("e")],
        vec![t("SADD"), t(&k("set")), t("m1"), t("m2"), t("m3")],
        vec![t("ZADD"), t(&k("zset")), t("1.5"), t("one"), t("+inf"), t("top")],
        vec![t("XADD"), t(&k("stream")), t("1-1"), t("f"), t("v1"), t("f"), t("dup")],
        vec![t("XADD"), t(&k("stream")), t("2-1"), t("f"), t("v2")],
        vec![t("XADD"), t(&k("stream")), t("3-1"), t("f"), t("v3")],
    ];
    let mut hset = vec![t("HSET"), t(&k("hash"))];
    for i in 0..30 {
        hset.push(t(&format!("field{i}")));
        hset.push(t(&format!("value{i}")));
    }
    cmds.push(hset);
    let mut bin_key = format!("{prefix}:bin:").into_bytes();
    bin_key.extend_from_slice(&[0x00, 0xfe]);
    cmds.push(vec![t("SET"), b(&bin_key), t("v")]);
    let r = e
        .pipeline(PipelineRequest {
            request_id: rid(),
            connection_id: c.into(),
            db: Some(3),
            commands: cmds,
            timeout_ms: None,
        })
        .await
        .unwrap();
    assert!(r
        .items
        .iter()
        .all(|i| matches!(i, kh_engine::manager::PipelineItem::Ok { .. })));
}

async fn load(e: &Engine, c: &str, key: Arg, cursor: Option<String>, limit: u32) -> kh_engine::keyspace::KeyDetails {
    e.load_key(LoadRequest {
        request_id: rid(),
        connection_id: c.into(),
        db: Some(3),
        key,
        cursor,
        limit,
        max_bytes: 1 << 16,
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn scan_and_load_every_type_resp2_and_resp3() {
    if url().is_none() {
        return;
    }
    for resp in [Resp::Resp2, Resp::Resp3] {
        let e = Engine::new();
        let c = connect(&e, resp, false).await;
        let prefix = format!("kh:test:ks:{}", rid());
        seed(&e, &c, &prefix).await;

        // Full scan with MATCH; loop until complete.
        let mut cursor = "0".to_string();
        let mut seen = vec![];
        loop {
            let page = e
                .scan_page(ScanRequest {
                    request_id: rid(),
                    connection_id: c.clone(),
                    db: Some(3),
                    cursor: cursor.clone(),
                    pattern: Some(t(&format!("{prefix}:*"))),
                    count: 100,
                    type_filter: None,
                })
                .await
                .unwrap();
            seen.extend(page.keys);
            cursor = page.cursor;
            if page.complete {
                break;
            }
        }
        seen.sort_by(|a, b| a.key.b64.cmp(&b.key.b64));
        seen.dedup_by(|a, b| a.key.b64 == b.key.b64);
        assert_eq!(seen.len(), 7, "{resp:?}: {seen:?}");
        let str_entry = seen.iter().find(|k| raw(&k.key).ends_with(b":str")).unwrap();
        assert_eq!(str_entry.key_type.as_deref(), Some("string"));
        assert!(str_entry.ttl_ms > 0.0);
        assert!(
            seen.iter().any(|k| raw(&k.key).ends_with(&[0x00, 0xfe])),
            "binary key must survive SCAN"
        );
        let hash_entry = seen.iter().find(|k| raw(&k.key).ends_with(b":hash")).unwrap();
        assert_eq!(hash_entry.ttl_ms, -1.0);

        // TYPE filter.
        let only_sets = e
            .scan_page(ScanRequest {
                request_id: rid(),
                connection_id: c.clone(),
                db: Some(3),
                cursor: "0".into(),
                pattern: Some(t(&format!("{prefix}:*"))),
                count: 1000,
                type_filter: Some("set".into()),
            })
            .await
            .unwrap();
        assert!(only_sets.keys.iter().all(|k| k.key_type.as_deref() == Some("set")));

        let k = |s: &str| t(&format!("{prefix}:{s}"));
        let d = load(&e, &c, k("str"), None, 100).await;
        let KeyValue::String { value } = &d.value else {
            panic!("{d:?}")
        };
        assert_eq!(raw(value), vec![0, 0xff, b'x']);
        assert_eq!(d.len, Some(3.0));

        // Hash: page through all 30 fields with a small COUNT.
        let mut fields = 0;
        let mut cur = None;
        loop {
            let d = load(&e, &c, k("hash"), cur.clone(), 7).await;
            let KeyValue::Hash { entries, next } = d.value else {
                panic!()
            };
            fields += entries.len();
            match next {
                Some(n) => cur = Some(n),
                None => break,
            }
        }
        assert!(fields >= 30, "{resp:?} saw {fields} hash fields");

        let d = load(&e, &c, k("list"), None, 2).await;
        let KeyValue::List { items, next, .. } = d.value else {
            panic!()
        };
        assert_eq!(items.len(), 2);
        assert_eq!(next.as_deref(), Some("2"));
        let d = load(&e, &c, k("list"), Some("4".into()), 2).await;
        let KeyValue::List { items, next, offset } = d.value else {
            panic!()
        };
        assert_eq!((items.len(), next, offset), (1, None, 4.0));

        let d = load(&e, &c, k("set"), None, 100).await;
        let KeyValue::Set { members, .. } = d.value else {
            panic!()
        };
        assert_eq!(members.len(), 3);

        let d = load(&e, &c, k("zset"), None, 100).await;
        let KeyValue::Zset { members, .. } = d.value else {
            panic!()
        };
        assert_eq!(members.len(), 2);
        assert_eq!(members[1].1, "inf", "{resp:?}: {members:?}");

        let d = load(&e, &c, k("stream"), None, 2).await;
        let KeyValue::Stream { entries, next } = d.value else {
            panic!()
        };
        assert_eq!(entries[0].id, "3-1", "newest first");
        assert_eq!(next.as_deref(), Some("2-1"));
        let d = load(&e, &c, k("stream"), next, 2).await;
        let KeyValue::Stream { entries, .. } = d.value else {
            panic!()
        };
        assert_eq!(entries[0].id, "1-1");
        assert_eq!(entries[0].fields.len(), 2, "repeated field names are kept");

        let d = load(&e, &c, k("does-not-exist"), None, 10).await;
        assert!(matches!(d.value, KeyValue::Missing));

        // Clean up.
        let mut del = vec![t("DEL")];
        for s in ["str", "hash", "list", "set", "zset", "stream"] {
            del.push(k(s));
        }
        let mut bin_key = format!("{prefix}:bin:").into_bytes();
        bin_key.extend_from_slice(&[0x00, 0xfe]);
        del.push(b(&bin_key));
        e.pipeline(PipelineRequest {
            request_id: rid(),
            connection_id: c.clone(),
            db: Some(3),
            commands: vec![del],
            timeout_ms: None,
        })
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn browsing_works_in_read_only_mode_and_writes_do_not() {
    if url().is_none() {
        return;
    }
    let e = Engine::new();
    let c = connect(&e, Resp::Resp3, true).await;
    let page = e
        .scan_page(ScanRequest {
            request_id: rid(),
            connection_id: c.clone(),
            db: Some(3),
            cursor: "0".into(),
            pattern: None,
            count: 10,
            type_filter: None,
        })
        .await;
    assert!(page.is_ok(), "{page:?}");
    let d = load(&e, &c, t("kh:test:any"), None, 10).await;
    assert!(matches!(d.value, KeyValue::Missing));
    let err = e
        .pipeline(PipelineRequest {
            request_id: rid(),
            connection_id: c,
            db: Some(3),
            commands: vec![vec![t("GET"), t("x")], vec![t("DEL"), t("x")]],
            timeout_ms: None,
        })
        .await
        .unwrap_err();
    assert_eq!(err.kind, ErrorKind::ReadOnlyMode);
}

#[tokio::test]
async fn pipeline_reports_per_command_errors_in_order() {
    if url().is_none() {
        return;
    }
    let e = Engine::new();
    let c = connect(&e, Resp::Resp3, false).await;
    let k = format!("kh:test:pipe:{}", rid());
    let r = e
        .pipeline(PipelineRequest {
            request_id: rid(),
            connection_id: c.clone(),
            db: Some(3),
            commands: vec![
                vec![t("RPUSH"), t(&k), t("x")],
                vec![t("GET"), t(&k)],
                vec![t("LLEN"), t(&k)],
                vec![t("DEL"), t(&k)],
            ],
            timeout_ms: None,
        })
        .await
        .unwrap();
    use kh_engine::manager::PipelineItem::*;
    assert!(matches!(r.items[0], Ok { .. }));
    assert!(matches!(&r.items[1], Err { error } if error.kind == ErrorKind::WrongType));
    assert!(matches!(r.items[2], Ok { .. }), "later commands still run");
    let blocked = e
        .pipeline(PipelineRequest {
            request_id: rid(),
            connection_id: c,
            db: None,
            commands: vec![vec![t("BLPOP"), t("q"), t("0")]],
            timeout_ms: None,
        })
        .await
        .unwrap_err();
    assert_eq!(blocked.kind, ErrorKind::SessionRequired);
}
