//! Server command catalog against real servers (Redis 8.2, 7.4 with ACL, 6.2).
//! Run with: scripts/dev.sh cargo test -p kh-engine --test commands

use kh_engine::commands::{
    evaluate_rules, parse_getuser, CatalogOrigin, CommandCatalog, CommandSpec, CommandStatus, Perm,
};
use kh_engine::manager::{ExecRequest, ExecResponse};
use kh_engine::profile::{ConnectionProfile, Secrets};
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

async fn run(e: &Engine, conn: &str, args: &[&str]) -> EngineResult<ExecResponse> {
    e.exec(ExecRequest {
        request_id: uuid::Uuid::new_v4().to_string(),
        connection_id: conn.into(),
        db: None,
        args: args.iter().map(|a| Arg::Text { text: (*a).into() }).collect(),
        timeout_ms: None,
        target: None,
    })
    .await
}

async fn load(e: &Engine, conn: &str) -> CommandCatalog {
    let server = e.fetch_server_commands(conn).await.unwrap();
    e.build_catalog(conn, Some(server), false, vec![]).await.unwrap()
}

fn find<'a>(c: &'a CommandCatalog, name: &str) -> &'a CommandSpec {
    let (top, sub) = match name.split_once(' ') {
        Some((t, _)) => (t, Some(name)),
        None => (name, None),
    };
    let t = c
        .commands
        .iter()
        .find(|s| s.name == top)
        .unwrap_or_else(|| panic!("{top} missing"));
    match sub {
        Some(n) => t
            .subcommands
            .iter()
            .find(|s| s.name == n)
            .unwrap_or_else(|| panic!("{n} missing")),
        None => t,
    }
}

#[tokio::test]
async fn redis8_catalog_has_docs_syntax_and_statuses() {
    let Some(url) = env_url("KH_TEST_REDIS_URL") else {
        return;
    };
    let e = Engine::new();
    let (p, s) = profile(&url);
    let c = e.connect(p, s).await.unwrap().connection_id;
    let cat = load(&e, &c).await;
    assert_eq!(cat.origin, CatalogOrigin::Server);
    assert!(cat.docs_available);
    assert_eq!(cat.acl_user.as_deref(), Some("default"));
    assert!(cat.permission_note.is_none(), "{:?}", cat.permission_note);
    assert!(cat.commands.len() > 200);

    let set = find(&cat, "SET");
    assert_eq!(set.status, CommandStatus::Supported);
    let syntax = set.syntax.as_deref().unwrap();
    assert!(syntax.starts_with("SET key value "), "{syntax}");
    assert!(syntax.contains("[NX | XX"), "{syntax}");
    assert!(syntax.contains("KEEPTTL]"), "{syntax}");
    let doc = set.doc.as_ref().unwrap();
    assert_eq!(doc.group.as_deref(), Some("string"));
    assert!(doc.history.iter().any(|h| h.version == "6.2.0"));
    assert!(set.acl_categories.iter().any(|c| c == "@write"));
    assert!(!set.key_specs.is_empty());

    let cfg_get = find(&cat, "CONFIG GET");
    assert_eq!(cfg_get.syntax.as_deref(), Some("CONFIG GET parameter [parameter ...]"));
    assert_eq!(cfg_get.classification.risk, kh_engine::catalog::Risk::Read);
    assert_eq!(
        find(&cat, "CONFIG SET").classification.risk,
        kh_engine::catalog::Risk::Admin
    );
    assert_eq!(find(&cat, "CONFIG").status, CommandStatus::Supported);

    // Deprecated commands carry their replacement.
    let getset = find(&cat, "GETSET").doc.as_ref().unwrap();
    assert!(
        getset.deprecated_since.is_some() && getset.replaced_by.is_some(),
        "{getset:?}"
    );

    // Module commands are in the catalog with their module name.
    let vcard = find(&cat, "VCARD");
    assert!(vcard.flags.iter().any(|f| f == "readonly"));
    assert_eq!(
        vcard.classification.risk,
        kh_engine::catalog::Risk::Read,
        "server readonly flag (D25)"
    );
    // Every command promoted to a read by server flags is keyed and not internal.
    for top in &cat.commands {
        for s in std::iter::once(top).chain(top.subcommands.iter()) {
            let words: Vec<Vec<u8>> = s.name.split(' ').map(|w| w.as_bytes().to_vec()).collect();
            if kh_engine::catalog::classify(&words).risk == kh_engine::catalog::Risk::Unknown
                && s.classification.risk == kh_engine::catalog::Risk::Read
            {
                assert!(
                    !s.id.starts_with('_') && (s.first_key > 0 || !s.key_specs.is_empty()),
                    "{} promoted",
                    s.name
                );
            }
        }
    }
    let dbg = find(&cat, "_FT.DEBUG SET_MAX_INDEXES");
    assert_ne!(dbg.classification.risk, kh_engine::catalog::Risk::Read);
    assert!(
        cat.commands.last().unwrap().name.starts_with('_'),
        "internal commands sort last"
    );

    // Everything the local table knows exists on 8.2, except SENTINEL
    // (only Sentinel processes have it).
    let unsupported: Vec<&str> = cat
        .commands
        .iter()
        .filter(|s| s.status == CommandStatus::Unsupported)
        .map(|s| s.name.as_str())
        .collect();
    assert_eq!(unsupported, ["SENTINEL"]);

    // The catalog round-trips through JSON (that is how it is cached).
    let json = serde_json::to_string(&e.fetch_server_commands(&c).await.unwrap()).unwrap();
    let back: kh_engine::commands::ServerCommands = serde_json::from_str(&json).unwrap();
    assert_eq!(
        back.commands.len(),
        cat.commands
            .iter()
            .filter(|s| s.status != CommandStatus::Unsupported)
            .count()
    );
    let cached = e.build_catalog(&c, Some(back), true, vec![]).await.unwrap();
    assert_eq!(cached.origin, CatalogOrigin::Cache);
    assert_eq!(find(&cached, "SET").syntax, find(&cat, "SET").syntax);

    // Identity: profile + server + version + modules.
    let ident = e.catalog_identity(&c).unwrap().unwrap();
    assert!(ident.contains("|8.2") && ident.contains("search@"), "{ident}");
}

#[tokio::test]
async fn redis6_has_commands_but_no_docs() {
    let Some(url) = env_url("KH_TEST_REDIS6_URL") else {
        return;
    };
    let e = Engine::new();
    let (p, s) = profile(&url);
    let c = e.connect(p, s).await.unwrap().connection_id;
    let cat = load(&e, &c).await;
    assert_eq!(cat.origin, CatalogOrigin::Server);
    assert!(!cat.docs_available);
    assert!(
        cat.warnings.iter().any(|w| w.contains("COMMAND DOCS")),
        "{:?}",
        cat.warnings
    );
    assert_eq!(find(&cat, "GET").status, CommandStatus::Supported);
    assert!(find(&cat, "GET").syntax.is_none());
    // Added in 7.0 / 8.0: known locally, missing on 6.2.
    assert_eq!(find(&cat, "LMPOP").status, CommandStatus::Unsupported);
    assert_eq!(find(&cat, "HGETDEL").status, CommandStatus::Unsupported);
    // 6.2 reports no subcommands; CONFIG is a plain entry.
    assert!(find(&cat, "CONFIG").subcommands.is_empty());
}

#[tokio::test]
async fn restricted_user_learns_refusals_and_readonly_gate_uses_server_flags() {
    let Some(url) = env_url("KH_TEST_REDIS_ACL_URL") else {
        return;
    };
    let e = Engine::new();
    let (mut p, _) = profile(&url);
    p.username = Some("reader".into());
    let c = e
        .connect(
            p,
            Secrets {
                password: Some("reader-secret".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .connection_id;
    let cat = load(&e, &c).await;
    // reader (-@all +@read +@connection) may run COMMAND but not ACL GETUSER.
    assert_eq!(cat.origin, CatalogOrigin::Server);
    assert!(cat.permission_note.is_some());
    assert_eq!(find(&cat, "SET").status, CommandStatus::Unknown);

    let err = run(&e, &c, &["SET", "kh:catalog", "v"]).await.unwrap_err();
    assert_eq!(err.kind, ErrorKind::Permission);
    let now = e.current_catalog(&c).unwrap().unwrap();
    assert_eq!(find(&now, "SET").status, CommandStatus::Forbidden);
    assert_eq!(find(&now, "GET").status, CommandStatus::Unknown);
}

#[tokio::test]
async fn read_only_mode_admits_server_flagged_reads_after_catalog() {
    let Some(url) = env_url("KH_TEST_REDIS_URL") else {
        return;
    };
    let e = Engine::new();
    let (mut p, s) = profile(&url);
    p.read_only = true;
    let c = e.connect(p, s).await.unwrap().connection_id;
    // VCARD (vector sets, 8.0) is not in the local table.
    let before = run(&e, &c, &["VCARD", "kh:catalog:none"]).await.unwrap_err();
    assert_eq!(before.kind, ErrorKind::ReadOnlyMode);
    load(&e, &c).await;
    let after = run(&e, &c, &["VCARD", "kh:catalog:none"]).await.unwrap();
    assert!(
        matches!(after.value, RValue::Int { .. } | RValue::Nil),
        "{:?}",
        after.value
    );
    // Writes stay blocked; the local table is authoritative for known commands.
    assert_eq!(
        run(&e, &c, &["VADD", "kh:catalog:v", "VALUES", "1", "0.5", "m"])
            .await
            .unwrap_err()
            .kind,
        ErrorKind::ReadOnlyMode
    );
    assert_eq!(
        run(&e, &c, &["SET", "k", "v"]).await.unwrap_err().kind,
        ErrorKind::ReadOnlyMode
    );
}

/// The ACL evaluator agrees with the server's own `ACL DRYRUN` for every
/// command and subcommand, for users with mixed category, command,
/// subcommand and selector rules.
async fn acl_oracle(url: &str) {
    let e = Engine::new();
    let (p, s) = profile(url);
    let c = e.connect(p, s).await.unwrap().connection_id;
    let cat = load(&e, &c).await;
    let users = [
        (
            "kh-oracle-a",
            vec!["+@all", "-@dangerous", "+info", "-config|set", "-@pubsub", "+publish"],
        ),
        (
            "kh-oracle-b",
            vec![
                "-@all",
                "+@read",
                "+@connection",
                "+config",
                "-config|resetstat",
                "+client|list",
                "-@slow",
                "+keys",
                "(+set ~*)",
            ],
        ),
    ];
    for (user, rules) in users {
        let mut args = vec!["ACL", "SETUSER", user, "reset", "on", "nopass", "~*", "&*"];
        args.extend(rules.iter().copied());
        run(&e, &c, &args).await.unwrap();
        let v = run(&e, &c, &["ACL", "GETUSER", user]).await.unwrap();
        let parsed = parse_getuser(&to_redis(&v.value)).expect("GETUSER rules");

        let mut compared = 0;
        let mut mismatches = vec![];
        // (command, categories incl. the parent's for subcommands)
        let mut all: Vec<(&CommandSpec, Vec<String>)> = vec![];
        for s in &cat.commands {
            if s.subcommands.is_empty() {
                all.push((s, s.acl_categories.clone()));
            } else {
                for sub in &s.subcommands {
                    all.push((
                        sub,
                        sub.acl_categories.iter().chain(&s.acl_categories).cloned().collect(),
                    ));
                }
            }
        }
        for (s, cats) in all.into_iter().filter(|(s, _)| s.arity != 0) {
            let mut dry: Vec<String> = vec!["ACL".into(), "DRYRUN".into(), user.into()];
            dry.extend(s.name.split(' ').map(str::to_string));
            let have = s.name.split(' ').count() as i32;
            let need = s.arity.unsigned_abs() as i32;
            for _ in have..need {
                dry.push("0".into());
            }
            let refs: Vec<&str> = dry.iter().map(String::as_str).collect();
            let server = match run(&e, &c, &refs).await {
                Ok(r) => match &r.value {
                    RValue::Okay => Perm::Allow,
                    RValue::Simple { v } if v == "OK" => Perm::Allow,
                    RValue::Bulk { .. } | RValue::Simple { .. } | RValue::Verbatim { .. } => {
                        let t = text_of(&r.value);
                        if t.contains("no permissions to run") {
                            Perm::Deny
                        } else {
                            continue; // key/channel denial or other note
                        }
                    }
                    _ => continue,
                },
                Err(_) => continue, // arity/syntax the dummy args don't satisfy
            };
            let ours = parsed.evaluate(&s.id, &cats);
            if ours == Perm::Partial {
                continue;
            }
            compared += 1;
            if ours != server {
                mismatches.push(format!("{} ours={ours:?} server={server:?} cats={cats:?}", s.id));
            }
        }
        run(&e, &c, &["ACL", "DELUSER", user]).await.unwrap();
        assert!(compared > 200, "{user}: only {compared} compared");
        assert!(
            mismatches.is_empty(),
            "{user} rules {:?}:\n{}",
            parsed,
            mismatches.join("\n")
        );
    }
    // Sanity: a direct check of the shared evaluator.
    assert_eq!(evaluate_rules("+@all", "get", &[]), Perm::Allow);
}

fn text_of(v: &RValue) -> String {
    use base64::Engine as _;
    match v {
        RValue::Simple { v } => v.clone(),
        RValue::Verbatim { text, .. } => text.clone(),
        RValue::Bulk { v } => {
            String::from_utf8_lossy(&base64::engine::general_purpose::STANDARD.decode(&v.b64).unwrap()).into_owned()
        }
        _ => String::new(),
    }
}

/// Typed result back to a redis::Value (strings, arrays, maps), enough for GETUSER.
fn to_redis(v: &RValue) -> redis::Value {
    match v {
        RValue::Array { items, .. } | RValue::Set { items, .. } => {
            redis::Value::Array(items.iter().map(to_redis).collect())
        }
        RValue::Map { entries, .. } => {
            redis::Value::Map(entries.iter().map(|(k, v)| (to_redis(k), to_redis(v))).collect())
        }
        RValue::Int { v } => redis::Value::Int(v.parse().unwrap_or(0)),
        other => redis::Value::BulkString(text_of(other).into_bytes()),
    }
}

#[tokio::test]
async fn acl_evaluator_matches_dryrun_on_redis8() {
    if let Some(url) = env_url("KH_TEST_REDIS_URL") {
        acl_oracle(&url).await;
    }
}

#[tokio::test]
async fn acl_evaluator_matches_dryrun_on_redis74() {
    if let Some(url) = env_url("KH_TEST_REDIS_ACL_URL") {
        acl_oracle(&url).await;
    }
}
