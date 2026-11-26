// Shared helpers for cluster/sentinel tests (included with `mod`).
#![allow(dead_code)]
use kh_engine::manager::{ExecRequest, ExecResponse};
use kh_engine::profile::{ConnectionProfile, Endpoint, Secrets, Topology};
use kh_engine::topology::NodeTarget;
use kh_engine::value::Arg;
use kh_engine::{Engine, EngineResult};

pub fn rid() -> String {
    uuid::Uuid::new_v4().to_string()
}

pub fn env_list(var: &str) -> Option<Vec<String>> {
    match std::env::var(var) {
        Ok(v) if !v.is_empty() => Some(v.split(',').map(|s| s.trim().to_string()).collect()),
        _ => {
            assert!(std::env::var("KH_REQUIRE_INTEGRATION").is_err(), "{var} missing");
            eprintln!("skipping: {var} not set");
            None
        }
    }
}

pub fn cluster_profile(seeds: &[String]) -> ConnectionProfile {
    let (h, p) = kh_engine::profile::parse_host_port(&seeds[0]).unwrap();
    let mut prof = ConnectionProfile::new_tcp("cluster", &h, p);
    prof.topology = Topology::Cluster;
    prof.cluster.seeds = seeds[1..].to_vec();
    prof.timeouts.command_ms = 5000;
    prof
}

pub fn sentinel_profile(nodes: &[String], master: &str) -> ConnectionProfile {
    let mut prof = ConnectionProfile::new_tcp("sentinel", "unused", 6379);
    prof.endpoint = Endpoint::Tcp {
        host: "unused".into(),
        port: 6379,
    };
    prof.topology = Topology::Sentinel;
    prof.sentinel.nodes = nodes.to_vec();
    prof.sentinel.master_name = master.into();
    prof.timeouts.connect_ms = 3000;
    prof
}

pub async fn connect(e: &Engine, p: ConnectionProfile) -> String {
    e.connect(p, Secrets::default()).await.unwrap().connection_id
}

pub async fn run(e: &Engine, c: &str, target: NodeTarget, args: &[&str]) -> EngineResult<ExecResponse> {
    e.exec(ExecRequest {
        request_id: rid(),
        connection_id: c.into(),
        db: None,
        args: args.iter().map(|s| Arg::Text { text: (*s).into() }).collect(),
        timeout_ms: None,
        target: Some(target),
    })
    .await
}
