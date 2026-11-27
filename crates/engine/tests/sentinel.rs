//! Sentinel against the primary + replica + 3 sentinels fixture.
mod common_topology;
use common_topology::*;

use kh_engine::topology::{NodeTarget, TopologyInfo};
use kh_engine::value::RValue;
use kh_engine::{Engine, ErrorKind};

#[tokio::test]
async fn connects_to_the_master_through_sentinels() {
    let Some(nodes) = env_list("KH_TEST_SENTINELS") else {
        return;
    };
    let master = std::env::var("KH_TEST_SENTINEL_MASTER").unwrap();
    let e = Engine::new();
    // First sentinel unreachable: the next one must be used.
    let mut list = vec!["no-such-sentinel.invalid:26379".to_string()];
    list.extend(nodes.clone());
    let info = e
        .connect(sentinel_profile(&list, &master), Default::default())
        .await
        .unwrap();
    assert!(
        info.server
            .mode
            .as_deref()
            .unwrap_or("")
            .starts_with("sentinel · master"),
        "{:?}",
        info.server
    );
    assert_eq!(info.server.role.as_deref(), Some("master"));
    let c = info.connection_id;
    let k = format!("kh:test:sen:{}", rid());
    run(&e, &c, NodeTarget::Auto, &["SET", &k, "v"]).await.unwrap();
    assert!(matches!(
        run(&e, &c, NodeTarget::Auto, &["GET", &k]).await.unwrap().value,
        RValue::Bulk { .. }
    ));

    let TopologyInfo::Sentinel {
        master_address,
        replicas,
        sentinels,
        master: m,
        ..
    } = e.topology(&c).await.unwrap()
    else {
        panic!()
    };
    assert!(master_address.is_some());
    assert_eq!(replicas.len(), 1, "{replicas:?}");
    assert_eq!(sentinels.len(), 2, "the queried sentinel lists the other two");
    assert!(m.iter().any(|(k, v)| k == "quorum" && v == "2"));
    run(&e, &c, NodeTarget::Auto, &["DEL", &k]).await.unwrap();

    let err = run(&e, &c, NodeTarget::AllPrimaries, &["PING"]).await.unwrap_err();
    assert_eq!(err.kind, ErrorKind::InvalidInput, "node targets are cluster-only");
}

#[tokio::test]
async fn unknown_master_name_is_a_clear_error() {
    let Some(nodes) = env_list("KH_TEST_SENTINELS") else {
        return;
    };
    let e = Engine::new();
    let err = e
        .connect(sentinel_profile(&nodes, "no-such-master"), Default::default())
        .await
        .unwrap_err();
    assert!(err.message.contains("does not monitor a master named"), "{err:?}");
}

#[tokio::test]
async fn command_catalog_through_sentinel() {
    let Some(nodes) = env_list("KH_TEST_SENTINELS") else {
        return;
    };
    let master = std::env::var("KH_TEST_SENTINEL_MASTER").unwrap();
    let e = Engine::new();
    let c = e
        .connect(sentinel_profile(&nodes, &master), Default::default())
        .await
        .unwrap()
        .connection_id;
    // Comes from the data node (the master), not from a sentinel process.
    let server = e.fetch_server_commands(&c).await.unwrap();
    let cat = e.build_catalog(&c, Some(server), false, vec![]).await.unwrap();
    let get = cat.commands.iter().find(|s| s.name == "GET").unwrap();
    assert_eq!(get.status, kh_engine::commands::CommandStatus::Supported);
    assert!(cat.docs_available);
}
