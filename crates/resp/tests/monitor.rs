//! Monitoring against real servers from docker-compose.yml.
//! Run with: scripts/dev.sh cargo test -p kh-resp --test monitor
mod common_topology;

use std::time::Duration;

use common_topology::{cluster_profile, connect, env_list, run};
use kh_resp::profile::{ConnectionProfile, Secrets};
use kh_resp::topology::NodeTarget;
use kh_resp::{Engine, ErrorKind};

fn standalone() -> Option<(ConnectionProfile, Secrets)> {
    let url = env_list("KH_TEST_REDIS_URL")?.remove(0);
    let (p, pw) = ConnectionProfile::from_uri("monitor", &url).unwrap();
    Some((
        p,
        Secrets {
            password: pw,
            ..Default::default()
        },
    ))
}

#[tokio::test]
async fn stats_are_read_without_logging() {
    let Some((p, s)) = standalone() else { return };
    let e = Engine::new();
    let c = e.connect(p, s).await.unwrap().connection_id;
    run(&e, &c, NodeTarget::Auto, &["SET", "kh:monitor:stats", "1"])
        .await
        .unwrap();
    let logged = e.activity.since(0.0, Some(&c), 1000).len();

    let a = e.monitor_stats(&c).await.unwrap();
    assert_eq!(a.nodes, 1);
    assert!(a.at_ms > 0.0);
    assert!(a.memory_used.unwrap() > 0.0);
    assert!(a.clients.unwrap() >= 1.0);
    assert!(a.keys.unwrap() >= 1.0);
    assert!(a.uptime_s.is_some() && a.cpu_s.is_some() && a.ops_per_sec.is_some());
    let b = e.monitor_stats(&c).await.unwrap();
    assert!(b.commands_total.unwrap() > a.commands_total.unwrap());
    assert_eq!(
        e.activity.since(0.0, Some(&c), 1000).len(),
        logged,
        "polled readings stay out of the activity log"
    );
    run(&e, &c, NodeTarget::Auto, &["DEL", "kh:monitor:stats"])
        .await
        .unwrap();
}

#[tokio::test]
async fn clients_and_command_stats_are_listed() {
    let Some((p, s)) = standalone() else { return };
    let e = Engine::new();
    let c = e.connect(p, s).await.unwrap().connection_id;
    run(&e, &c, NodeTarget::Auto, &["GET", "kh:monitor:none"])
        .await
        .unwrap();

    let clients = e.monitor_clients(&c).await.unwrap();
    assert!(!clients.is_empty());
    assert!(clients.iter().all(|r| !r.id.is_empty() && !r.addr.is_empty()));
    assert!(clients.iter().any(|r| r.command == "client list"), "{clients:?}");

    let stats = e.monitor_command_stats(&c).await.unwrap();
    let get = stats.iter().find(|s| s.name == "GET").expect("GET was called");
    assert!(get.calls >= 1.0 && get.avg_us >= 0.0);
    assert!(
        stats.windows(2).all(|w| w[0].total_us >= w[1].total_us),
        "sorted by total time"
    );

    let log = e.activity.since(0.0, Some(&c), 1000);
    assert!(log.iter().any(|l| l.command == "CLIENT LIST"));
    assert!(log.iter().any(|l| l.command == "INFO commandstats"));
}

#[tokio::test]
async fn slow_log_lists_slow_commands_newest_first() {
    let Some((p, s)) = standalone() else { return };
    let e = Engine::new();
    let c = e.connect(p, s).await.unwrap().connection_id;
    // DEBUG SLEEP may be disabled; a blocking script is slow everywhere.
    let lua = "local t = redis.call('TIME') local s = t[1] * 1000000 + t[2] while true do local n = redis.call('TIME') if n[1] * 1000000 + n[2] - s > 30000 then return 1 end end";
    run(&e, &c, NodeTarget::Auto, &["EVAL", lua, "0"]).await.unwrap();

    let slow = e.monitor_slow_log(&c, 50).await.unwrap();
    let entry = slow
        .iter()
        .find(|s| s.command.starts_with("EVAL"))
        .unwrap_or_else(|| panic!("the slow script is logged: {slow:?}"));
    assert!(entry.duration_us >= 30_000.0);
    assert!(entry.at_ms > 1_600_000_000_000.0);
    assert!(entry.client.is_some() && entry.node.is_none());
    assert!(slow.windows(2).all(|w| w[0].at_ms >= w[1].at_ms));
}

#[tokio::test]
async fn command_stream_shows_other_clients_commands() {
    let Some((p, s)) = standalone() else { return };
    let e = Engine::new();
    let c = e.connect(p.clone(), s.clone()).await.unwrap().connection_id;
    // The command table tells which argument is the key.
    let server = e.fetch_server_commands(&c).await.unwrap();
    e.build_catalog(&c, Some(server), false, vec![]).await.unwrap();

    let id = e.command_stream_open(&c).await.unwrap();
    assert!(e
        .activity
        .since(0.0, Some(&c), 1000)
        .iter()
        .any(|l| l.command == "MONITOR"));
    let other = e.connect(p, s).await.unwrap().connection_id;
    run(&e, &other, NodeTarget::Auto, &["SET", "kh:monitor:live:1", "v"])
        .await
        .unwrap();
    run(&e, &other, NodeTarget::Auto, &["AUTH", "nobody", "hunter2"])
        .await
        .ok();

    let mut seen = vec![];
    let mut after = 0.0;
    for _ in 0..50 {
        let poll = e.command_stream_poll(&id, after, 500).unwrap();
        assert!(poll.connected && !poll.source.is_empty());
        if let Some(last) = poll.events.last() {
            after = last.seq;
        }
        seen.extend(poll.events);
        if seen.iter().any(|ev| ev.name == "AUTH") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let set = seen
        .iter()
        .find(|ev| ev.name == "SET" && ev.key.as_deref() == Some("kh:monitor:live:1"))
        .unwrap_or_else(|| panic!("SET with its key is seen: {seen:?}"));
    assert_eq!(set.text, "SET kh:monitor:live:1 v");
    assert!(set.db.is_some() && !set.client.is_empty() && set.at_ms > 1_600_000_000_000.0);
    assert!(seen.windows(2).all(|w| w[1].seq == w[0].seq + 1.0));
    assert!(seen.iter().all(|ev| !ev.text.contains("hunter2")), "secrets are hidden");

    assert!(e.command_stream_close(&id));
    assert_eq!(
        e.command_stream_poll(&id, 0.0, 10).unwrap_err().kind,
        ErrorKind::NotConnected
    );
    assert!(!e.command_stream_close(&id));
    run(&e, &other, NodeTarget::Auto, &["DEL", "kh:monitor:live:1"])
        .await
        .unwrap();
}

#[tokio::test]
async fn command_stream_ends_with_the_connection_and_is_refused_read_only() {
    let Some((mut p, s)) = standalone() else { return };
    let e = Engine::new();
    let c = e.connect(p.clone(), s.clone()).await.unwrap().connection_id;
    let id = e.command_stream_open(&c).await.unwrap();
    assert!(e.disconnect(&c));
    assert_eq!(
        e.command_stream_poll(&id, 0.0, 10).unwrap_err().kind,
        ErrorKind::NotConnected
    );

    p.read_only = true;
    let ro = e.connect(p, s).await.unwrap().connection_id;
    assert_eq!(
        e.command_stream_open(&ro).await.unwrap_err().kind,
        ErrorKind::ReadOnlyMode
    );
    // Reading is still fine.
    assert!(e.monitor_stats(&ro).await.unwrap().memory_used.is_some());
    assert!(!e.monitor_clients(&ro).await.unwrap().is_empty());
    e.monitor_slow_log(&ro, 10).await.unwrap();
    e.monitor_command_stats(&ro).await.unwrap();
}

#[tokio::test]
async fn cluster_readings_cover_every_primary() {
    let Some(seeds) = env_list("KH_TEST_CLUSTER_SEEDS") else {
        return;
    };
    let e = Engine::new();
    let c = connect(&e, cluster_profile(&seeds)).await;
    let stats = e.monitor_stats(&c).await.unwrap();
    assert!(stats.nodes >= 3, "{stats:?}");
    assert!(stats.memory_used.unwrap() > 0.0 && stats.clients.unwrap() >= stats.nodes as f64);

    let clients = e.monitor_clients(&c).await.unwrap();
    let nodes: std::collections::BTreeSet<_> = clients.iter().filter_map(|r| r.node.clone()).collect();
    assert_eq!(nodes.len() as u32, stats.nodes, "clients are listed per node");
    assert!(e
        .monitor_command_stats(&c)
        .await
        .unwrap()
        .iter()
        .any(|s| s.name == "INFO"));
    e.monitor_slow_log(&c, 10).await.unwrap();

    let id = e.command_stream_open(&c).await.unwrap();
    assert!(e.command_stream_poll(&id, 0.0, 10).unwrap().connected);
    assert!(e.command_stream_close(&id));
}
