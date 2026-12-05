//! Redis Cluster against the 3 primary + 3 replica fixture.
mod common_topology;
use common_topology::*;

use kh_engine::keyspace::{KeyValue, LoadRequest, ScanRequest};
use kh_engine::manager::PipelineRequest;
use kh_engine::topology::{NodeTarget, TopologyInfo};
use kh_engine::value::{Arg, RValue};
use kh_engine::{Engine, ErrorKind};

fn seeds() -> Option<Vec<String>> {
    env_list("KH_TEST_CLUSTER_SEEDS")
}

#[tokio::test]
async fn connects_routes_by_key_and_reports_topology() {
    let Some(seeds) = seeds() else { return };
    let e = Engine::new();
    let info = e.connect(cluster_profile(&seeds), Default::default()).await.unwrap();
    assert_eq!(info.server.mode.as_deref(), Some("cluster"));
    let c = info.connection_id;

    let p = format!("kh:test:cl:{}", rid());
    for i in 0..40 {
        run(&e, &c, NodeTarget::Auto, &["SET", &format!("{p}:{i}"), &i.to_string()])
            .await
            .unwrap();
    }
    for i in 0..40 {
        let v = run(&e, &c, NodeTarget::Auto, &["GET", &format!("{p}:{i}")])
            .await
            .unwrap()
            .value;
        assert!(matches!(v, RValue::Bulk { .. }), "{i}: {v:?}");
    }

    let TopologyInfo::Cluster {
        nodes,
        slots_covered,
        info,
    } = e.topology(&c).await.unwrap()
    else {
        panic!("not cluster")
    };
    assert_eq!(nodes.len(), 6, "{nodes:?}");
    assert_eq!(nodes.iter().filter(|n| n.role == "primary").count(), 3);
    assert_eq!(slots_covered, 16384.0);
    assert!(info.iter().any(|(k, v)| k == "cluster_state" && v == "ok"));
    assert!(nodes
        .iter()
        .filter(|n| n.role == "replica")
        .all(|n| n.primary_id.is_some()));

    let mut del = vec!["DEL".to_string()];
    del.push(format!("{p}:0"));
    run(
        &e,
        &c,
        NodeTarget::Auto,
        &del.iter().map(String::as_str).collect::<Vec<_>>(),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn crossslot_is_refused_before_sending_and_hash_tags_work() {
    let Some(seeds) = seeds() else { return };
    let e = Engine::new();
    let c = connect(&e, cluster_profile(&seeds)).await;
    let id = rid();
    let err = run(
        &e,
        &c,
        NodeTarget::Auto,
        &["MSET", &format!("a{id}"), "1", &format!("b{id}"), "2"],
    )
    .await
    .unwrap_err();
    assert_eq!(err.kind, ErrorKind::CrossSlot, "{err:?}");
    assert!(err.message.contains("Nothing was sent"));
    let exists = run(&e, &c, NodeTarget::Auto, &["EXISTS", &format!("a{id}")])
        .await
        .unwrap()
        .value;
    assert_eq!(exists, RValue::Int { v: "0".into() }, "nothing was written");
    let tag = format!("{{t{id}}}");
    run(
        &e,
        &c,
        NodeTarget::Auto,
        &["MSET", &format!("{tag}a"), "1", &format!("{tag}b"), "2"],
    )
    .await
    .unwrap();
    let v = run(
        &e,
        &c,
        NodeTarget::Auto,
        &["MGET", &format!("{tag}a"), &format!("{tag}b")],
    )
    .await
    .unwrap()
    .value;
    assert!(matches!(v, RValue::Array { ref items, .. } if items.len() == 2));
    run(
        &e,
        &c,
        NodeTarget::Auto,
        &["DEL", &format!("{tag}a"), &format!("{tag}b")],
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn keyless_commands_need_a_target_and_fan_out_per_node() {
    let Some(seeds) = seeds() else { return };
    let e = Engine::new();
    let c = connect(&e, cluster_profile(&seeds)).await;
    let err = run(&e, &c, NodeTarget::Auto, &["DBSIZE"]).await.unwrap_err();
    assert_eq!(err.kind, ErrorKind::InvalidInput);
    assert!(err.message.contains("All primaries"), "{}", err.message);
    assert!(
        run(&e, &c, NodeTarget::Auto, &["PING"]).await.is_ok(),
        "PING goes to any node"
    );

    let v = run(&e, &c, NodeTarget::AllPrimaries, &["DBSIZE"]).await.unwrap();
    let RValue::Map { entries, .. } = v.value else {
        panic!("{:?}", v.value)
    };
    assert_eq!(entries.len(), 3, "one result per primary");
    let all = run(&e, &c, NodeTarget::AllNodes, &["ROLE"]).await.unwrap();
    let RValue::Map { entries, .. } = all.value else {
        panic!()
    };
    assert_eq!(entries.len(), 6);

    let TopologyInfo::Cluster { nodes, .. } = e.topology(&c).await.unwrap() else {
        panic!()
    };
    let replica = nodes.iter().find(|n| n.role == "replica").unwrap();
    let r = run(
        &e,
        &c,
        NodeTarget::Node {
            address: replica.address.clone(),
        },
        &["ROLE"],
    )
    .await
    .unwrap()
    .value;
    let RValue::Array { items, .. } = &r else {
        panic!("{r:?}")
    };
    let RValue::Bulk { v } = &items[0] else { panic!("{r:?}") };
    use base64::Engine as _;
    assert_eq!(
        base64::engine::general_purpose::STANDARD.decode(&v.b64).unwrap(),
        b"slave",
        "routed to the replica"
    );

    assert_eq!(
        e.exec(kh_engine::manager::ExecRequest {
            request_id: rid(),
            connection_id: c.clone(),
            db: Some(3),
            args: vec![Arg::Text { text: "PING".into() }],
            timeout_ms: None,
            target: None
        })
        .await
        .unwrap_err()
        .kind,
        ErrorKind::InvalidInput,
        "db != 0 refused"
    );
}

#[tokio::test]
async fn scan_covers_every_primary_and_loads_keys() {
    let Some(seeds) = seeds() else { return };
    let e = Engine::new();
    let c = connect(&e, cluster_profile(&seeds)).await;
    let p = format!("kh:test:scan:{}", rid());
    let n = 60;
    for i in 0..n {
        run(&e, &c, NodeTarget::Auto, &["SET", &format!("{p}:{i}"), "v"])
            .await
            .unwrap();
    }
    run(&e, &c, NodeTarget::Auto, &["HSET", &format!("{p}:h"), "f", "v"])
        .await
        .unwrap();

    let mut cursor = "0".to_string();
    let mut keys = vec![];
    let mut nodes = std::collections::BTreeSet::new();
    loop {
        let page = e
            .scan_page(ScanRequest {
                request_id: rid(),
                connection_id: c.clone(),
                db: Some(0),
                cursor: cursor.clone(),
                pattern: Some(Arg::Text { text: format!("{p}:*") }),
                count: 50,
                type_filter: None,
            })
            .await
            .unwrap();
        for k in page.keys {
            nodes.insert(k.node.clone().unwrap());
            keys.push(k);
        }
        cursor = page.cursor;
        if page.complete {
            break;
        }
    }
    keys.sort_by(|a, b| a.key.b64.cmp(&b.key.b64));
    keys.dedup_by(|a, b| a.key.b64 == b.key.b64);
    assert_eq!(keys.len(), n + 1, "every key from every primary");
    assert_eq!(nodes.len(), 3, "keys came from all three primaries: {nodes:?}");
    assert!(keys.iter().all(|k| k.key_type.is_some()));

    let d = e
        .load_key(LoadRequest {
            request_id: rid(),
            connection_id: c.clone(),
            db: Some(0),
            key: Arg::Text { text: format!("{p}:h") },
            cursor: None,
            limit: 10,
            max_bytes: 1024,
        })
        .await
        .unwrap();
    assert!(matches!(d.value, KeyValue::Hash { ref entries, .. } if entries.len() == 1));

    // Same-slot pipeline is fine; a cross-slot pipeline is refused.
    let ok = e
        .pipeline(PipelineRequest {
            request_id: rid(),
            connection_id: c.clone(),
            db: Some(0),
            commands: vec![
                vec![
                    Arg::Text { text: "HSET".into() },
                    Arg::Text { text: format!("{p}:h") },
                    Arg::Text { text: "g".into() },
                    Arg::Text { text: "w".into() },
                ],
                vec![
                    Arg::Text { text: "EXPIRE".into() },
                    Arg::Text { text: format!("{p}:h") },
                    Arg::Text { text: "100".into() },
                ],
            ],
            timeout_ms: None,
        })
        .await;
    assert!(ok.is_ok(), "{ok:?}");
    let cross = e
        .pipeline(PipelineRequest {
            request_id: rid(),
            connection_id: c.clone(),
            db: Some(0),
            commands: vec![
                vec![Arg::Text { text: "GET".into() }, Arg::Text { text: format!("{p}:1") }],
                vec![Arg::Text { text: "GET".into() }, Arg::Text { text: format!("{p}:2") }],
                vec![Arg::Text { text: "GET".into() }, Arg::Text { text: format!("{p}:3") }],
            ],
            timeout_ms: None,
        })
        .await;
    assert_eq!(cross.unwrap_err().kind, ErrorKind::CrossSlot);
}

#[tokio::test]
async fn console_auto_and_node_pinned_sessions() {
    let Some(seeds) = seeds() else { return };
    let e = Engine::new();
    let c = connect(&e, cluster_profile(&seeds)).await;
    let auto = e.console_open(&c, None, None).await.unwrap().console_id;
    let (r, _) = e.console_exec(&auto, &rid(), vec![b"PING".to_vec()], None).await;
    assert!(r.is_ok());
    let (r, _) = e.console_exec(&auto, &rid(), vec![b"MULTI".to_vec()], None).await;
    let err = r.unwrap_err();
    assert_eq!(err.kind, ErrorKind::SessionRequired);
    assert!(err.message.contains("pick a node"), "{}", err.message);

    // Pin to the owner of a key's slot: MULTI/EXEC works there.
    let key = format!("{{pin{}}}k", rid());
    let slot = kh_engine::slot::key_slot(key.as_bytes());
    let TopologyInfo::Cluster { nodes, .. } = e.topology(&c).await.unwrap() else {
        panic!()
    };
    let owner = nodes
        .iter()
        .find(|n| n.role == "primary" && n.slots.iter().any(|(a, b)| *a <= slot && slot <= *b))
        .unwrap();
    let pinned = e
        .console_open(&c, None, Some(owner.address.clone()))
        .await
        .unwrap()
        .console_id;
    for cmd in [
        vec![b"MULTI".to_vec()],
        vec![b"INCR".to_vec(), key.clone().into_bytes()],
        vec![b"EXEC".to_vec()],
    ] {
        let (r, _) = e.console_exec(&pinned, &rid(), cmd, None).await;
        r.unwrap();
    }
    let v = run(&e, &c, NodeTarget::Auto, &["GET", &key]).await.unwrap().value;
    assert!(matches!(v, RValue::Bulk { .. }));
    run(&e, &c, NodeTarget::Auto, &["DEL", &key]).await.unwrap();
}

#[tokio::test]
async fn pubsub_works_on_a_cluster() {
    let Some(seeds) = seeds() else { return };
    let e = Engine::new();
    let c = connect(&e, cluster_profile(&seeds)).await;
    let ps = e.pubsub_open(&c, None).await.unwrap();
    let ch = format!("kh-cl-{}", rid());
    e.pubsub_subscribe(&ps, vec![ch.clone().into_bytes()], vec![], true)
        .await
        .unwrap();
    // Classic PUBLISH propagates cluster-wide; send it from all primaries' view.
    run(&e, &c, NodeTarget::AllPrimaries, &["PUBLISH", &ch, "hello"])
        .await
        .unwrap();
    let mut got = false;
    for _ in 0..50 {
        if e.pubsub_poll(&ps, 0.0, 100)
            .unwrap()
            .messages
            .iter()
            .any(|m| m.kind == "message")
        {
            got = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(got);
}

#[tokio::test]
async fn command_catalog_on_cluster() {
    let Some(seeds) = seeds() else { return };
    let e = Engine::new();
    let c = e
        .connect(cluster_profile(&seeds), Default::default())
        .await
        .unwrap()
        .connection_id;
    let server = e.fetch_server_commands(&c).await.unwrap();
    let cat = e.build_catalog(&c, Some(server), false, vec![]).await.unwrap();
    assert_eq!(cat.origin, kh_engine::commands::CatalogOrigin::Server);
    assert!(cat.docs_available);
    let get = cat.commands.iter().find(|s| s.name == "GET").unwrap();
    assert_eq!(get.status, kh_engine::commands::CommandStatus::Supported);
    let cluster = cat.commands.iter().find(|s| s.name == "CLUSTER").unwrap();
    assert!(cluster.subcommands.iter().any(|s| s.name == "CLUSTER SHARDS"));
    assert!(e.catalog_identity(&c).unwrap().is_some_and(|i| i.contains("|8.")));
}

#[tokio::test]
async fn bulk_delete_on_all_primaries() {
    let Some(seeds) = seeds() else { return };
    let e = Engine::new();
    let c = e
        .connect(cluster_profile(&seeds), Default::default())
        .await
        .unwrap()
        .connection_id;
    let p = format!("kh:test:clbulk:{}", rid());
    for i in 0..300 {
        run(&e, &c, NodeTarget::Auto, &["SET", &format!("{p}:{i}"), "v"])
            .await
            .unwrap();
    }
    let plan = e
        .bulk_plan(kh_engine::bulk::BulkPlanRequest {
            request_id: rid(),
            connection_id: c.clone(),
            db: None,
            pattern: Arg::Text { text: format!("{p}:*") },
            type_filter: None,
            max_keys: None,
        })
        .await
        .unwrap();
    assert_eq!(plan.total, 300.0);
    assert_eq!(
        plan.by_node.len(),
        3,
        "keys spread over the three primaries: {:?}",
        plan.by_node
    );
    let r = e
        .bulk_run(kh_engine::bulk::BulkRunRequest {
            confirmed_keys: None,
            request_id: rid(),
            connection_id: c.clone(),
            plan_id: plan.plan_id,
            action: kh_engine::bulk::BulkAction::Delete,
            batch_size: Some(64),
        })
        .await
        .unwrap();
    assert_eq!((r.done, r.failed), (300.0, 0.0), "{r:?}");
    for i in [0, 150, 299] {
        let v = run(&e, &c, NodeTarget::Auto, &["EXISTS", &format!("{p}:{i}")])
            .await
            .unwrap()
            .value;
        assert!(matches!(v, RValue::Int { ref v } if v == "0"), "{v:?}");
    }
}
