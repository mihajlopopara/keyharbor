//! Key commands against a real Redis (KH_TEST_REDIS_URL): each command does
//! what it says, and edits of values changed since they were loaded are
//! reported instead of overwriting them.
//! Run with: scripts/dev.sh cargo test -p kh-resp --test key_commands

use base64::Engine as _;
use kh_resp::command::{CommandOutcome, Element, ElementRef, KeyCommand};
use kh_resp::manager::ExecRequest;
use kh_resp::profile::{ConnectionProfile, Secrets};
use kh_resp::value::{Arg, RValue};
use kh_resp::{Engine, ErrorKind};

fn url() -> Option<String> {
    match std::env::var("KH_TEST_REDIS_URL") {
        Ok(v) if !v.is_empty() => Some(v),
        _ => {
            assert!(
                std::env::var("KH_REQUIRE_INTEGRATION").is_err(),
                "KH_TEST_REDIS_URL must be set when KH_REQUIRE_INTEGRATION=1"
            );
            eprintln!("skipping: KH_TEST_REDIS_URL not set (run via scripts/dev.sh)");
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
    let (mut p, pw) = ConnectionProfile::from_uri("test", url).unwrap();
    p.read_only = read_only;
    let s = Secrets {
        password: pw,
        ..Default::default()
    };
    e.connect(p, s).await.unwrap().connection_id
}

async fn apply(e: &Engine, c: &str, cmd: KeyCommand) -> CommandOutcome {
    e.apply_key_command(&rid(), c, None, cmd).await.unwrap().outcome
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

fn text_of(v: &RValue) -> String {
    match v {
        RValue::Bulk { v } => {
            String::from_utf8(base64::engine::general_purpose::STANDARD.decode(&v.b64).unwrap()).unwrap()
        }
        RValue::Int { v } | RValue::Simple { v } | RValue::Double { v } => v.clone(),
        RValue::Nil => "(nil)".into(),
        other => format!("{other:?}"),
    }
}

#[tokio::test]
async fn string_create_replace_rename_ttl_delete() {
    let Some(url) = url() else { return };
    let e = Engine::new();
    let c = connect(&e, &url, false).await;
    let k = format!("kh:test:kc:s:{}", rid());
    let k2 = format!("{k}:renamed");
    let create = || KeyCommand::Create {
        key: t(&k),
        first: Element::String { value: t("v1") },
        ttl_s: Some(100.0),
    };

    assert_eq!(apply(&e, &c, create()).await, CommandOutcome::Applied);
    assert_eq!(apply(&e, &c, create()).await, CommandOutcome::KeyExists);
    assert!(text_of(&run(&e, &c, &["TTL", &k]).await).parse::<i64>().unwrap() > 90);

    // Compare-and-set: a stale expected value is refused and the TTL is kept.
    let replace = |expected: &str, value: &str| KeyCommand::ReplaceString {
        key: t(&k),
        expected: t(expected),
        value: t(value),
    };
    assert_eq!(apply(&e, &c, replace("stale", "x")).await, CommandOutcome::Changed);
    assert_eq!(apply(&e, &c, replace("v1", "v2")).await, CommandOutcome::Applied);
    assert_eq!(text_of(&run(&e, &c, &["GET", &k]).await), "v2");
    assert!(text_of(&run(&e, &c, &["TTL", &k]).await).parse::<i64>().unwrap() > 90);

    assert_eq!(
        apply(&e, &c, KeyCommand::Persist { key: t(&k) }).await,
        CommandOutcome::Applied
    );
    assert_eq!(text_of(&run(&e, &c, &["TTL", &k]).await), "-1");
    assert_eq!(
        apply(
            &e,
            &c,
            KeyCommand::Expire {
                key: t(&k),
                ttl_s: 50.0
            }
        )
        .await,
        CommandOutcome::Applied
    );

    run(&e, &c, &["SET", &k2, "taken"]).await;
    let rename = |overwrite| KeyCommand::Rename {
        key: t(&k),
        to: t(&k2),
        overwrite,
    };
    assert_eq!(apply(&e, &c, rename(false)).await, CommandOutcome::NameTaken);
    assert_eq!(apply(&e, &c, rename(true)).await, CommandOutcome::Applied);
    assert_eq!(text_of(&run(&e, &c, &["GET", &k2]).await), "v2");

    assert_eq!(
        apply(&e, &c, KeyCommand::Delete { key: t(&k2) }).await,
        CommandOutcome::Applied
    );
    assert_eq!(
        apply(&e, &c, KeyCommand::Delete { key: t(&k2) }).await,
        CommandOutcome::Changed
    );
    assert_eq!(
        apply(
            &e,
            &c,
            KeyCommand::Expire {
                key: t(&k2),
                ttl_s: 5.0
            }
        )
        .await,
        CommandOutcome::Changed,
        "no key to expire"
    );
}

#[tokio::test]
async fn collection_elements_add_replace_remove() {
    let Some(url) = url() else { return };
    let e = Engine::new();
    let c = connect(&e, &url, false).await;
    let base = format!("kh:test:kc:{}", rid());
    let (h, l, s, z, x) = (
        format!("{base}:h"),
        format!("{base}:l"),
        format!("{base}:s"),
        format!("{base}:z"),
        format!("{base}:x"),
    );

    // Hash: create with TTL, add, rename a field, refuse a taken name.
    let first = Element::HashField {
        field: t("a"),
        value: t("1"),
    };
    let create = KeyCommand::Create {
        key: t(&h),
        first: first.clone(),
        ttl_s: Some(100.0),
    };
    assert_eq!(apply(&e, &c, create.clone()).await, CommandOutcome::Applied);
    assert_eq!(apply(&e, &c, create).await, CommandOutcome::KeyExists);
    assert!(text_of(&run(&e, &c, &["TTL", &h]).await).parse::<i64>().unwrap() > 90);
    let add = KeyCommand::AddElement {
        key: t(&h),
        element: Element::HashField {
            field: t("b"),
            value: t("2"),
        },
    };
    assert_eq!(apply(&e, &c, add).await, CommandOutcome::Applied);
    let rename_field = |expected: &str, to: &str| KeyCommand::ReplaceElement {
        key: t(&h),
        old: ElementRef::HashField {
            field: t("a"),
            expected: t(expected),
        },
        new: Element::HashField {
            field: t(to),
            value: t("9"),
        },
    };
    assert_eq!(apply(&e, &c, rename_field("stale", "c")).await, CommandOutcome::Changed);
    assert_eq!(apply(&e, &c, rename_field("1", "b")).await, CommandOutcome::NameTaken);
    assert_eq!(apply(&e, &c, rename_field("1", "c")).await, CommandOutcome::Applied);
    assert_eq!(text_of(&run(&e, &c, &["HGET", &h, "c"]).await), "9");
    assert_eq!(text_of(&run(&e, &c, &["HEXISTS", &h, "a"]).await), "0");

    // List: remove exactly the element at an index, only if it still matches.
    for v in ["p", "q", "p"] {
        run(&e, &c, &["RPUSH", &l, v]).await;
    }
    let remove = |index: f64, expected: &str| KeyCommand::RemoveElement {
        key: t(&l),
        element: ElementRef::ListItem {
            index,
            expected: t(expected),
        },
    };
    assert_eq!(apply(&e, &c, remove(2.0, "q")).await, CommandOutcome::Changed);
    assert_eq!(apply(&e, &c, remove(2.0, "p")).await, CommandOutcome::Applied);
    assert_eq!(text_of(&run(&e, &c, &["LLEN", &l]).await), "2");
    assert_eq!(text_of(&run(&e, &c, &["LINDEX", &l, "0"]).await), "p");
    let push_head = KeyCommand::AddElement {
        key: t(&l),
        element: Element::ListItem {
            value: t("first"),
            head: true,
        },
    };
    assert_eq!(apply(&e, &c, push_head).await, CommandOutcome::Applied);
    assert_eq!(text_of(&run(&e, &c, &["LINDEX", &l, "0"]).await), "first");

    // Set and sorted set: replace a member.
    run(&e, &c, &["SADD", &s, "m1", "m2"]).await;
    let set_replace = |to: &str| KeyCommand::ReplaceElement {
        key: t(&s),
        old: ElementRef::SetMember { member: t("m1") },
        new: Element::SetMember { member: t(to) },
    };
    assert_eq!(apply(&e, &c, set_replace("m2")).await, CommandOutcome::NameTaken);
    assert_eq!(apply(&e, &c, set_replace("m3")).await, CommandOutcome::Applied);
    assert_eq!(text_of(&run(&e, &c, &["SISMEMBER", &s, "m3"]).await), "1");

    run(&e, &c, &["ZADD", &z, "1", "a"]).await;
    let z_replace = KeyCommand::ReplaceElement {
        key: t(&z),
        old: ElementRef::ZsetMember { member: t("a") },
        new: Element::ZsetMember {
            member: t("b"),
            score: "-inf".into(),
        },
    };
    assert_eq!(apply(&e, &c, z_replace.clone()).await, CommandOutcome::Applied);
    assert_eq!(text_of(&run(&e, &c, &["ZSCORE", &z, "b"]).await), "-inf");
    assert_eq!(apply(&e, &c, z_replace).await, CommandOutcome::Changed, "a is gone");

    // Stream: add and remove an entry.
    let add = KeyCommand::AddElement {
        key: t(&x),
        element: Element::StreamEntry {
            fields: vec![(t("f"), t("v"))],
        },
    };
    assert_eq!(apply(&e, &c, add).await, CommandOutcome::Applied);
    let id = match run(&e, &c, &["XRANGE", &x, "-", "+"]).await {
        RValue::Array { items, .. } => match &items[0] {
            RValue::Array { items, .. } => text_of(&items[0]),
            other => panic!("{other:?}"),
        },
        other => panic!("{other:?}"),
    };
    let del = KeyCommand::RemoveElement {
        key: t(&x),
        element: ElementRef::StreamEntry { id },
    };
    assert_eq!(apply(&e, &c, del).await, CommandOutcome::Applied);
    assert_eq!(text_of(&run(&e, &c, &["XLEN", &x]).await), "0");

    for k in [&h, &l, &s, &z, &x] {
        run(&e, &c, &["UNLINK", k]).await;
    }
}

#[tokio::test]
async fn read_only_connections_refuse_key_commands() {
    let Some(url) = url() else { return };
    let e = Engine::new();
    let c = connect(&e, &url, true).await;
    let k = format!("kh:test:kc:ro:{}", rid());
    for cmd in [
        KeyCommand::Create {
            key: t(&k),
            first: Element::String { value: t("v") },
            ttl_s: None,
        },
        KeyCommand::Create {
            key: t(&k),
            first: Element::ListItem {
                value: t("v"),
                head: false,
            },
            ttl_s: None,
        },
        KeyCommand::Delete { key: t(&k) },
    ] {
        let err = e.apply_key_command(&rid(), &c, None, cmd).await.unwrap_err();
        assert_eq!(err.kind, ErrorKind::ReadOnlyMode);
    }
    let invalid = e
        .apply_key_command(&rid(), &c, None, KeyCommand::Expire { key: t(&k), ttl_s: 0.0 })
        .await
        .unwrap_err();
    assert_eq!(
        invalid.kind,
        ErrorKind::InvalidInput,
        "validated before anything is sent"
    );
}
