//! Sentinel failover (own test binary).
mod common_topology;
use common_topology::*;
use std::time::Duration;

use kh_engine::topology::{NodeTarget, TopologyInfo};
use kh_engine::Engine;

#[tokio::test]
async fn failover_is_followed_by_the_same_connection() {
    let Some(nodes) = env_list("KH_TEST_SENTINELS") else {
        return;
    };
    let master = std::env::var("KH_TEST_SENTINEL_MASTER").unwrap();
    let e = Engine::new();
    let c = connect(&e, sentinel_profile(&nodes, &master)).await;
    let TopologyInfo::Sentinel {
        master_address: before, ..
    } = e.topology(&c).await.unwrap()
    else {
        panic!()
    };
    // Wait until the replica is in sync so the failover can be performed.
    tokio::time::sleep(Duration::from_secs(2)).await;
    e.sentinel_failover(&c).await.unwrap();

    let mut moved = false;
    for _ in 0..80 {
        tokio::time::sleep(Duration::from_millis(250)).await;
        if let Ok(TopologyInfo::Sentinel {
            master_address: now, ..
        }) = e.topology(&c).await
        {
            if now.is_some() && now != before {
                moved = true;
                break;
            }
        }
    }
    assert!(moved, "sentinels elected a new master");
    // The session follows: errors during the switch are typed, then writes succeed.
    let k = format!("kh:test:senfo:{}", rid());
    let mut ok = false;
    for _ in 0..40 {
        match run(&e, &c, NodeTarget::Auto, &["SET", &k, "after-failover"]).await {
            Ok(_) => {
                ok = true;
                break;
            }
            Err(err) => eprintln!("during failover: {:?} {}", err.kind, err.message),
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    assert!(ok, "writes reach the new master");
    run(&e, &c, NodeTarget::Auto, &["DEL", &k]).await.unwrap();
}
