//! Cluster failover (own test binary: runs after the other cluster tests).
mod common_topology;
use common_topology::*;
use std::time::Duration;

use kh_engine::topology::{NodeTarget, TopologyInfo};
use kh_engine::Engine;

#[tokio::test]
async fn manual_failover_is_followed() {
    let Some(seeds) = env_list("KH_TEST_CLUSTER_SEEDS") else {
        return;
    };
    let e = Engine::new();
    let c = connect(&e, cluster_profile(&seeds)).await;
    let key = format!("kh:test:fo:{}", rid());
    run(&e, &c, NodeTarget::Auto, &["SET", &key, "before"]).await.unwrap();
    let slot = kh_engine::slot::key_slot(key.as_bytes());
    let TopologyInfo::Cluster { nodes, .. } = e.topology(&c).await.unwrap() else {
        panic!()
    };
    let owner = nodes
        .iter()
        .find(|n| n.role == "primary" && n.slots.iter().any(|(a, b)| *a <= slot && slot <= *b))
        .unwrap();
    let replica = nodes
        .iter()
        .find(|n| n.primary_id.as_deref() == Some(owner.id.as_str()))
        .expect("owner has a replica");

    run(
        &e,
        &c,
        NodeTarget::Node {
            address: replica.address.clone(),
        },
        &["CLUSTER", "FAILOVER"],
    )
    .await
    .unwrap();
    let mut promoted = false;
    for _ in 0..60 {
        tokio::time::sleep(Duration::from_millis(250)).await;
        if let Ok(TopologyInfo::Cluster { nodes, .. }) = e.topology(&c).await {
            if nodes.iter().any(|n| n.id == replica.id && n.role == "primary") {
                promoted = true;
                break;
            }
        }
    }
    assert!(promoted, "replica was promoted");
    // Same connection keeps working: redis-rs follows MOVED to the new owner.
    let mut ok = false;
    for _ in 0..20 {
        if run(&e, &c, NodeTarget::Auto, &["SET", &key, "after"]).await.is_ok() {
            ok = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    assert!(ok, "writes reach the new primary");
    run(&e, &c, NodeTarget::Auto, &["DEL", &key]).await.unwrap();
}
