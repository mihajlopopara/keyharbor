//! Redis Cluster and Sentinel support.
//!
//! Cluster
//! - One `ClusterConnection` per session (redis-rs keeps the slot map, follows
//!   MOVED/ASK and refreshes topology). KeyHarbor routes *explicitly*:
//!   commands with keys go to the slot owner (keys found with `COMMAND GETKEYS`,
//!   so module commands work too); keys in different slots are refused up front
//!   (CROSSSLOT) instead of being split, because a split is not atomic.
//! - Keyless commands need a target: a node, all primaries or all nodes, with
//!   results shown per node. Harmless keyless commands (PING, ECHO, COMMAND…)
//!   go to any node.
//! - Database 0 only.
//!
//! Sentinel
//! - The master is looked up from the sentinels whenever a new data connection
//!   is opened and verified with ROLE; a READONLY reply or a dropped connection
//!   forgets it, so the next request follows a failover.
//! - Before every write all sentinels are asked (`SentinelPool`): the old master
//!   keeps accepting writes for seconds after its replica was promoted, and
//!   loses them when it is demoted. A write is refused, unsent, while a failover
//!   runs or when no sentinel answers; reads are never held up.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use redis::cluster_async::ClusterConnection;
use redis::cluster_routing::{MultipleNodeRoutingInfo, Route, RoutingInfo, SingleNodeRoutingInfo, SlotAddr};
use redis::{ConnectionAddr, IntoConnectionInfo, ProtocolVersion, Value};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::activity::RecordCommands;
use crate::catalog::{Classification, Risk, SessionKind};
use crate::conn::build_client;
use crate::error::{EngineError, EngineResult, ErrorKind};
use crate::manager::{Engine, ExecResponse};
use crate::profile::{parse_host_port, ConnectionProfile, Endpoint, Resp, Secrets, Topology};
use crate::slot::key_slot;
use crate::value::{approx_size, convert};

/// Where a command runs in a Cluster.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS, Default)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[ts(export)]
pub enum NodeTarget {
    /// Route by the command's keys (Cluster) / the connection's server.
    #[default]
    Auto,
    /// One node, by the address KeyHarbor lists in the topology.
    Node {
        address: String,
    },
    AllPrimaries,
    AllNodes,
}

/// Keyless commands that are safe on any node.
const ANY_NODE: &[&str] = &["PING", "ECHO", "COMMAND", "LOLWUT", "TIME"];

pub(crate) enum Backend {
    Standalone,
    Cluster(ClusterConnection),
    Sentinel {
        master: std::sync::Mutex<Option<(String, u16)>>,
    },
}

pub(crate) enum PipelineRoute {
    Auto,
    /// All commands are for keys in this slot.
    Slot(u16),
    /// A specific node (`host:port` as listed in the topology).
    Address(String),
}

fn split_addr(a: &str) -> EngineResult<(String, u16)> {
    parse_host_port(a).map_err(|e| EngineError::new(ErrorKind::InvalidInput, e))
}

fn redis_err(e: &redis::RedisError, mutating: bool) -> EngineError {
    crate::error::from_redis(e, mutating)
}

// ------------------------------------------------------------------ cluster

pub(crate) async fn build_cluster(p: &ConnectionProfile, secrets: &Secrets) -> EngineResult<ClusterConnection> {
    let mut seeds: Vec<String> = vec![];
    if let Endpoint::Tcp { host, port } = &p.endpoint {
        seeds.push(format!("{host}:{port}"));
    }
    seeds.extend(
        p.cluster
            .seeds
            .iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
    );
    if seeds.is_empty() {
        return Err(EngineError::new(
            ErrorKind::InvalidInput,
            "Cluster needs at least one seed node (host:port)",
        ));
    }
    let mut infos = vec![];
    for s in &seeds {
        let (host, port) = split_addr(s)?;
        let addr = if p.tls.enabled {
            ConnectionAddr::TcpTls {
                host,
                port,
                insecure: !p.tls.verify,
                tls_params: None,
            }
        } else {
            ConnectionAddr::Tcp(host, port)
        };
        infos.push(addr.into_connection_info().map_err(|e| redis_err(&e, false))?);
    }
    let mut b = redis::cluster::ClusterClientBuilder::new(infos)
        .use_protocol(match p.resp {
            Resp::Resp2 => ProtocolVersion::RESP2,
            Resp::Resp3 => ProtocolVersion::RESP3,
        })
        .connection_timeout(Duration::from_millis(p.timeouts.connect_ms.max(1) as u64))
        .response_timeout(Duration::from_millis(p.timeouts.command_ms.max(1) as u64));
    if let Some(u) = p.username.as_deref().filter(|u| !u.is_empty()) {
        b = b.username(u);
    }
    if let Some(pw) = secrets.password.as_deref() {
        b = b.password(pw);
    }
    if p.cluster.read_from_replicas {
        b = b.read_routing_strategy(redis::cluster_read_routing::RandomReplicaStrategy);
    }
    if p.tls.enabled {
        b = b.tls(if p.tls.verify {
            redis::TlsMode::Secure
        } else {
            redis::TlsMode::Insecure
        });
    }
    if !p.cluster.address_map.is_empty() {
        let mut map = HashMap::new();
        for m in &p.cluster.address_map {
            let (fh, fp) = split_addr(&m.from)?;
            let (th, tp) = split_addr(&m.to)?;
            map.insert(
                redis::cluster::NodeAddress::new(fh, fp),
                redis::cluster::NodeAddress::new(th, tp),
            );
        }
        b = b.node_address_map(map);
    }
    let client = b.build().map_err(|e| redis_err(&e, false))?;
    client.get_async_connection().await.map_err(|e| {
        let mut err = redis_err(&e, false);
        if err.kind == ErrorKind::Server {
            err.message = format!("cannot reach the cluster through {}: {}", seeds.join(", "), err.message);
        }
        err
    })
}

async fn route(con: &mut ClusterConnection, args: &[Vec<u8>], routing: RoutingInfo) -> redis::RedisResult<Value> {
    let mut cmd = redis::Cmd::new();
    for a in args {
        cmd.arg(a.as_slice());
    }
    con.route_command(cmd, routing).await
}

/// Key arguments of a command according to the server (`COMMAND GETKEYS`).
/// `None` = the command has no keys.
async fn command_keys(con: &mut ClusterConnection, args: &[Vec<u8>]) -> EngineResult<Option<Vec<Vec<u8>>>> {
    let mut q = vec![b"COMMAND".to_vec(), b"GETKEYS".to_vec()];
    q.extend(args.iter().cloned());
    match route(con, &q, RoutingInfo::SingleNode(SingleNodeRoutingInfo::Random)).await {
        Ok(Value::Array(ks)) => Ok(Some(
            ks.into_iter()
                .filter_map(|k| match k {
                    Value::BulkString(b) => Some(b),
                    Value::SimpleString(s) => Some(s.into_bytes()),
                    _ => None,
                })
                .collect(),
        )),
        Ok(_) => Ok(None),
        Err(e) => {
            let msg = e.to_string().to_ascii_lowercase();
            if msg.contains("no key arguments") || msg.contains("has no key") {
                Ok(None)
            } else {
                // Unknown command / wrong arity: let the real command produce the server's error.
                Ok(Some(vec![]))
            }
        }
    }
}

/// Single slot of all keys, or a CROSSSLOT error naming the slots.
fn single_slot(keys: &[Vec<u8>]) -> EngineResult<Option<u16>> {
    let mut slots: Vec<u16> = keys.iter().map(|k| key_slot(k)).collect();
    slots.sort_unstable();
    slots.dedup();
    match slots.len() {
        0 => Ok(None),
        1 => Ok(Some(slots[0])),
        _ => Err(EngineError {
            kind: ErrorKind::CrossSlot,
            code: Some("CROSSSLOT".into()),
            message: format!(
                "keys map to different hash slots ({}); Redis Cluster only runs multi-key commands within one slot. Use a hash tag like {{user:1}}… to keep related keys together. Nothing was sent.",
                slots.iter().map(|s| s.to_string()).collect::<Vec<_>>().join(", ")
            ),
        }),
    }
}

impl Engine {
    /// Route + run one command on a Cluster session.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn cluster_exec(
        &self,
        con: &ClusterConnection,
        read_from_replicas: bool,
        name: &str,
        args: &[Vec<u8>],
        class: Classification,
        target: &NodeTarget,
        timeout: Option<Duration>,
        token: &tokio_util::sync::CancellationToken,
        closed: &tokio_util::sync::CancellationToken,
    ) -> EngineResult<ExecResponse> {
        let mut con = con.clone();
        match class.session {
            SessionKind::Stateful | SessionKind::Blocking => {
                return Err(EngineError::new(
                    ErrorKind::SessionRequired,
                    format!("{name} needs one fixed node in a Cluster: pick a node as the console target (it then gets its own session)."),
                ));
            }
            SessionKind::Subscription => {
                return Err(EngineError::new(
                    ErrorKind::SessionRequired,
                    format!("{name}: use the Pub/Sub tab"),
                ));
            }
            SessionKind::Shared => {}
        }
        let mutating = class.risk != Risk::Read;
        let (routing, where_) = match target {
            NodeTarget::Node { address } => {
                let (host, port) = split_addr(address)?;
                (RoutingInfo::SingleNode(SingleNodeRoutingInfo::ByAddress { host, port }), address.clone())
            }
            NodeTarget::AllPrimaries => (RoutingInfo::MultiNode((MultipleNodeRoutingInfo::AllMasters, None)), "all primaries".into()),
            NodeTarget::AllNodes => (RoutingInfo::MultiNode((MultipleNodeRoutingInfo::AllNodes, None)), "all nodes".into()),
            NodeTarget::Auto => match command_keys(&mut con, args).await? {
                None if ANY_NODE.contains(&name) => (RoutingInfo::SingleNode(SingleNodeRoutingInfo::Random), "any node".into()),
                None => {
                    return Err(EngineError::new(
                        ErrorKind::InvalidInput,
                        format!("{name} has no key, so the Cluster can't route it. Choose a node, \"All primaries\" or \"All nodes\" as the target."),
                    ))
                }
                Some(keys) => match single_slot(&keys)? {
                    Some(slot) => {
                        let addr = if read_from_replicas && !mutating { SlotAddr::ReplicaOptional } else { SlotAddr::Master };
                        (RoutingInfo::SingleNode(SingleNodeRoutingInfo::SpecificNode(Route::new(slot, addr))), format!("slot {slot}"))
                    }
                    None => (RoutingInfo::SingleNode(SingleNodeRoutingInfo::RandomPrimary), "any primary".into()),
                },
            },
        };
        let started = Instant::now();
        let sleep = async {
            match timeout {
                Some(t) => tokio::time::sleep(t).await,
                None => std::future::pending().await,
            }
        };
        let r = tokio::select! {
            r = route(&mut con, args, routing) => r,
            _ = token.cancelled() => return Err(crate::manager::after_send_abort(mutating, "cancelled")),
            _ = closed.cancelled() => return Err(crate::manager::after_send_abort(mutating, "connection closed")),
            _ = sleep => return Err(crate::manager::after_send_abort(mutating, "timed out")),
        };
        let v = r.map_err(|e| redis_err(&e, mutating))?;
        Ok(ExecResponse {
            response_bytes: approx_size(&v),
            value: convert(&v, &self.limits),
            duration_ms: started.elapsed().as_secs_f64() * 1000.0,
            db: 0,
            target: format!("cluster · {where_}"),
            classification: class,
        })
    }

    /// Pipeline on a Cluster: every command must target the same node.
    pub(crate) async fn cluster_pipeline(
        &self,
        con: &ClusterConnection,
        read_from_replicas: bool,
        cmds: &[Vec<Vec<u8>>],
        route_hint: PipelineRoute,
        mutating: bool,
    ) -> EngineResult<Vec<Result<Value, EngineError>>> {
        let mut con = con.clone();
        let node = match route_hint {
            PipelineRoute::Address(a) => {
                let (host, port) = split_addr(&a)?;
                SingleNodeRoutingInfo::ByAddress { host, port }
            }
            PipelineRoute::Slot(slot) => SingleNodeRoutingInfo::SpecificNode(Route::new(
                slot,
                if read_from_replicas && !mutating {
                    SlotAddr::ReplicaOptional
                } else {
                    SlotAddr::Master
                },
            )),
            PipelineRoute::Auto => {
                let mut keys = vec![];
                for c in cmds {
                    if let Some(k) = command_keys(&mut con, c).await? {
                        keys.extend(k);
                    }
                }
                match single_slot(&keys)? {
                    Some(slot) => SingleNodeRoutingInfo::SpecificNode(Route::new(slot, SlotAddr::Master)),
                    None => SingleNodeRoutingInfo::RandomPrimary,
                }
            }
        };
        let mut pipe = redis::pipe();
        pipe.ignore_errors();
        for c in cmds {
            let mut cmd = redis::Cmd::new();
            for a in c {
                cmd.arg(a.as_slice());
            }
            pipe.add_command(cmd);
        }
        let values = con
            .route_pipeline(pipe, 0, cmds.len(), node)
            .await
            .map_err(|e| redis_err(&e, mutating))?;
        Ok(values
            .into_iter()
            .map(|v| match v {
                Value::ServerError(e) => Err(crate::error::from_server(e.code(), e.details().unwrap_or_default())),
                other => Ok(other),
            })
            .collect())
    }

    /// `{address → node id}` for primaries (or all nodes), as redis-rs addresses them.
    pub(crate) async fn cluster_node_ids(con: &ClusterConnection, all: bool) -> EngineResult<Vec<(String, String)>> {
        let mut con = con.clone();
        let which = if all {
            MultipleNodeRoutingInfo::AllNodes
        } else {
            MultipleNodeRoutingInfo::AllMasters
        };
        let v = route(
            &mut con,
            &[b"CLUSTER".to_vec(), b"MYID".to_vec()],
            RoutingInfo::MultiNode((which, None)),
        )
        .await
        .map_err(|e| redis_err(&e, false))?;
        let mut out = vec![];
        if let Value::Map(kv) = v {
            for (k, id) in kv {
                if let (Value::BulkString(a), Some(id)) = (k, value_string(&id)) {
                    out.push((String::from_utf8_lossy(&a).into_owned(), id));
                }
            }
        }
        out.sort();
        Ok(out)
    }

    pub(crate) async fn cluster_scan_node(
        con: &ClusterConnection,
        address: &str,
        args: &[Vec<u8>],
    ) -> EngineResult<Value> {
        let mut con = con.clone();
        let (host, port) = split_addr(address)?;
        route(
            &mut con,
            args,
            RoutingInfo::SingleNode(SingleNodeRoutingInfo::ByAddress { host, port }),
        )
        .await
        .map_err(|e| redis_err(&e, false))
    }

    pub(crate) async fn cluster_introspect(con: &ClusterConnection, resp3: bool) -> crate::manager::ServerSummary {
        let mut con = con.clone();
        let mut s = crate::manager::ServerSummary {
            resp3,
            databases: Some(1),
            mode: Some("cluster".into()),
            ..Default::default()
        };
        match route(
            &mut con,
            &[b"INFO".to_vec(), b"server".to_vec()],
            RoutingInfo::SingleNode(SingleNodeRoutingInfo::Random),
        )
        .await
        {
            Ok(v) => {
                let t = value_string(&v).unwrap_or_default();
                s.server_name = info_field(&t, "server_name");
                s.version = info_field(&t, "valkey_version").or_else(|| info_field(&t, "redis_version"));
            }
            Err(e) => s
                .warnings
                .push(format!("INFO unavailable: {}", redis_err(&e, false).message)),
        }
        if let Ok(v) = route(
            &mut con,
            &[b"INFO".to_vec(), b"modules".to_vec()],
            RoutingInfo::SingleNode(SingleNodeRoutingInfo::Random),
        )
        .await
        {
            s.modules = crate::manager::parse_modules(&value_string(&v).unwrap_or_default());
        }
        s.role = Some("cluster".into());
        s
    }
}

// ------------------------------------------------------------------ sentinel

fn sentinel_profile(
    p: &ConnectionProfile,
    node: &str,
    secrets: &Secrets,
) -> EngineResult<(ConnectionProfile, Secrets)> {
    let (host, port) = split_addr(node)?;
    let mut sp = p.clone();
    sp.endpoint = Endpoint::Tcp { host, port };
    sp.topology = Topology::Standalone;
    sp.username = p.sentinel.username.clone().filter(|u| !u.is_empty());
    sp.db = 0;
    sp.resp = Resp::Resp2;
    let ss = Secrets {
        password: secrets.sentinel_password.clone(),
        ..Default::default()
    };
    Ok((sp, ss))
}

/// Runs a command on the first sentinel that answers. Returns (sentinel, reply).
pub(crate) async fn sentinel_query(
    p: &ConnectionProfile,
    secrets: &Secrets,
    args: &[&[u8]],
) -> EngineResult<(String, Value)> {
    if p.sentinel.nodes.iter().all(|n| n.trim().is_empty()) {
        return Err(EngineError::new(
            ErrorKind::InvalidInput,
            "Sentinel needs at least one sentinel node (host:port)",
        ));
    }
    let mut errors = vec![];
    for node in p.sentinel.nodes.iter().map(|n| n.trim()).filter(|n| !n.is_empty()) {
        let (sp, ss) = sentinel_profile(p, node, secrets)?;
        let built = match build_client(&sp, &ss, 0, None) {
            Ok(b) => b,
            Err(e) => {
                errors.push(format!("{node}: {}", e.message));
                continue;
            }
        };
        let attempt = async {
            let mut c = built
                .client
                .get_multiplexed_async_connection_with_config(&built.config)
                .await?;
            let mut cmd = redis::Cmd::new();
            for a in args {
                cmd.arg(*a);
            }
            cmd.query_async::<Value>(&mut c).await
        };
        match tokio::time::timeout(Duration::from_millis(p.timeouts.connect_ms.max(1) as u64), attempt).await {
            Ok(Ok(v)) => return Ok((node.to_string(), v)),
            Ok(Err(e)) => errors.push(format!("{node}: {}", redis_err(&e, false).message)),
            Err(_) => errors.push(format!("{node}: timed out")),
        }
    }
    Err(EngineError::new(
        ErrorKind::Network,
        format!("no sentinel answered: {}", errors.join("; ")),
    ))
}

pub(crate) async fn resolve_master(p: &ConnectionProfile, secrets: &Secrets) -> EngineResult<(String, u16)> {
    let name = p.sentinel.master_name.trim();
    if name.is_empty() {
        return Err(EngineError::new(
            ErrorKind::InvalidInput,
            "Sentinel master name is required",
        ));
    }
    let (sentinel, v) = sentinel_query(p, secrets, &[b"SENTINEL", b"GET-MASTER-ADDR-BY-NAME", name.as_bytes()]).await?;
    match v {
        Value::Array(xs) if xs.len() == 2 => {
            let host = value_string(&xs[0]).unwrap_or_default();
            let port = value_string(&xs[1]).and_then(|s| s.parse().ok());
            match port {
                Some(port) if !host.is_empty() => Ok((host, port)),
                _ => Err(EngineError::new(
                    ErrorKind::Protocol,
                    "unexpected master address from sentinel",
                )),
            }
        }
        Value::Nil => Err(EngineError::new(
            ErrorKind::InvalidInput,
            format!("sentinel {sentinel} does not monitor a master named '{name}'"),
        )),
        _ => Err(EngineError::new(
            ErrorKind::Protocol,
            "unexpected reply to SENTINEL GET-MASTER-ADDR-BY-NAME",
        )),
    }
}

/// What the sentinels say about the master, taken together.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MasterView {
    pub addr: (String, u16),
    /// A sentinel is failing over now, or they disagree about the master.
    pub failover: bool,
}

/// One sentinel's answer. `epoch` is unknown when `SENTINEL MASTER` is refused
/// (ACL) and only the address could be asked.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Vote {
    addr: (String, u16),
    epoch: Option<u64>,
    failover: bool,
}

/// The newest configuration wins (the failover's leader switches first, the
/// other sentinels follow within seconds).
fn decide(votes: &[Vote]) -> Option<MasterView> {
    let top = votes.iter().filter_map(|v| v.epoch).max();
    let newest: Vec<&Vote> = votes.iter().filter(|v| v.epoch == top).collect();
    let addr = newest.first()?.addr.clone();
    Some(MasterView {
        failover: votes.iter().any(|v| v.failover) || newest.iter().any(|v| v.addr != addr),
        addr,
    })
}

fn parse_vote(v: &Value) -> Option<Vote> {
    let mut f: HashMap<String, String> = crate::keyspace::pairs(v)
        .iter()
        .filter_map(|(k, v)| Some((value_string(k)?, value_string(v)?)))
        .collect();
    let host = f.remove("ip").filter(|h| !h.is_empty())?;
    Some(Vote {
        addr: (host, f.get("port")?.parse().ok()?),
        epoch: f.get("config-epoch").and_then(|e| e.parse().ok()),
        failover: f
            .get("flags")
            .is_some_and(|x| x.split(',').any(|x| x == "failover_in_progress")),
    })
}

/// A sentinel that doesn't answer is left out this long, so a dead one
/// doesn't slow down every write.
const SENTINEL_RETRY: Duration = Duration::from_secs(10);
/// Longest wait for one sentinel before a write (or the connect timeout, if shorter).
const SENTINEL_WAIT_MS: u32 = 2000;

/// Connections to a session's sentinels, kept open: they are asked before every write.
#[derive(Default)]
pub(crate) struct SentinelPool {
    nodes: std::sync::Mutex<HashMap<String, PoolNode>>,
}

#[derive(Default, Clone)]
struct PoolNode {
    con: Option<redis::aio::MultiplexedConnection>,
    retry_at: Option<Instant>,
}

impl SentinelPool {
    /// Asks every sentinel (`None`: no usable answer).
    pub(crate) async fn view(&self, p: &ConnectionProfile, secrets: &Secrets) -> Option<MasterView> {
        let all: Vec<&str> = p
            .sentinel
            .nodes
            .iter()
            .map(|n| n.trim())
            .filter(|n| !n.is_empty())
            .collect();
        let now = Instant::now();
        let due: Vec<&str> = {
            let nodes = self.nodes.lock().unwrap();
            let waits = |n: &str| nodes.get(n).and_then(|x| x.retry_at).is_some_and(|t| t > now);
            all.iter().copied().filter(|n| !waits(n)).collect()
        };
        // All of them failed lately: try all again rather than give up.
        let due = if due.is_empty() { all } else { due };
        let wait = Duration::from_millis(p.timeouts.connect_ms.clamp(1, SENTINEL_WAIT_MS) as u64);
        let votes = futures_util::future::join_all(due.into_iter().map(|n| async move {
            let r = tokio::time::timeout(wait, self.ask(p, secrets, n)).await;
            let vote = r.unwrap_or(Err(()));
            let mut nodes = self.nodes.lock().unwrap();
            let x = nodes.entry(n.to_string()).or_default();
            x.retry_at = vote.is_err().then(|| Instant::now() + SENTINEL_RETRY);
            if vote.is_err() {
                x.con = None;
            }
            vote.ok().flatten()
        }))
        .await;
        decide(&votes.into_iter().flatten().collect::<Vec<_>>())
    }

    /// `Err`: not reachable. `Ok(None)`: it answered, but not with a master.
    async fn ask(&self, p: &ConnectionProfile, secrets: &Secrets, node: &str) -> Result<Option<Vote>, ()> {
        let name = p.sentinel.master_name.trim();
        let cached = self.nodes.lock().unwrap().get(node).and_then(|x| x.con.clone());
        if let Some(mut c) = cached {
            if let Ok(v) = ask_master(&mut c, name).await {
                return Ok(v);
            }
        }
        let (sp, ss) = sentinel_profile(p, node, secrets).map_err(|_| ())?;
        let built = build_client(&sp, &ss, 0, None).map_err(|_| ())?;
        let mut c = built
            .client
            .get_multiplexed_async_connection_with_config(&built.config)
            .await
            .map_err(|_| ())?;
        let v = ask_master(&mut c, name).await?;
        self.nodes.lock().unwrap().entry(node.to_string()).or_default().con = Some(c);
        Ok(v)
    }
}

async fn ask_master(c: &mut redis::aio::MultiplexedConnection, name: &str) -> Result<Option<Vote>, ()> {
    let lost = |e: &redis::RedisError| e.is_io_error() || e.is_timeout() || e.is_connection_dropped();
    match redis::cmd("SENTINEL")
        .arg("MASTER")
        .arg(name)
        .query_async::<Value>(c)
        .await
    {
        Ok(v) => Ok(parse_vote(&v)),
        Err(e) if lost(&e) => Err(()),
        // Refused (ACL): the address alone.
        Err(_) => match redis::cmd("SENTINEL")
            .arg("GET-MASTER-ADDR-BY-NAME")
            .arg(name)
            .query_async::<Value>(c)
            .await
        {
            Ok(Value::Array(xs)) if xs.len() == 2 => Ok(value_string(&xs[0])
                .zip(value_string(&xs[1]).and_then(|p| p.parse().ok()))
                .map(|addr| Vote {
                    addr,
                    epoch: None,
                    failover: false,
                })),
            Ok(_) => Ok(None),
            Err(e) if lost(&e) => Err(()),
            Err(_) => Ok(None),
        },
    }
}

/// The profile used for data connections: for Sentinel, the current master.
pub(crate) fn with_endpoint(p: &ConnectionProfile, host: &str, port: u16) -> ConnectionProfile {
    let mut d = p.clone();
    d.endpoint = Endpoint::Tcp {
        host: host.into(),
        port,
    };
    d.topology = Topology::Standalone;
    d
}

// ------------------------------------------------------------------ topology view

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct ReplicaInfo {
    pub address: String,
    pub state: String,
    pub offset: Option<f64>,
    pub lag: Option<f64>,
}

#[derive(Debug, Clone, Serialize, TS, Default)]
#[ts(export)]
pub struct ReplicationInfo {
    pub role: Option<String>,
    pub master_address: Option<String>,
    pub master_link_status: Option<String>,
    pub master_repl_offset: Option<f64>,
    pub replicas: Vec<ReplicaInfo>,
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct ClusterNode {
    pub id: String,
    /// Address KeyHarbor uses to target this node.
    pub address: String,
    /// Announced `ip:port@cport[,hostname]`.
    pub announced: String,
    pub role: String,
    pub primary_id: Option<String>,
    pub flags: Vec<String>,
    pub link_state: String,
    pub epoch: f64,
    pub slots: Vec<(u16, u16)>,
    /// Slots being migrated out / imported (raw entries like `[123->-id]`).
    pub migrating: Vec<String>,
}

#[derive(Debug, Clone, Serialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[ts(export)]
pub enum TopologyInfo {
    Standalone {
        replication: ReplicationInfo,
    },
    Cluster {
        info: Vec<(String, String)>,
        nodes: Vec<ClusterNode>,
        slots_covered: f64,
    },
    Sentinel {
        master_name: String,
        master_address: Option<String>,
        queried_sentinel: String,
        master: Vec<(String, String)>,
        replicas: Vec<Vec<(String, String)>>,
        sentinels: Vec<Vec<(String, String)>>,
        replication: ReplicationInfo,
    },
}

pub(crate) fn value_string(v: &Value) -> Option<String> {
    match v {
        Value::BulkString(b) => Some(String::from_utf8_lossy(b).into_owned()),
        Value::SimpleString(s) => Some(s.clone()),
        Value::VerbatimString { text, .. } => Some(text.clone()),
        Value::Int(i) => Some(i.to_string()),
        Value::Double(d) => Some(d.to_string()),
        _ => None,
    }
}

fn info_field(info: &str, key: &str) -> Option<String> {
    info.lines()
        .find_map(|l| l.strip_prefix(key)?.strip_prefix(':'))
        .map(|s| s.trim().to_string())
}

pub fn parse_replication(info: &str) -> ReplicationInfo {
    let mut r = ReplicationInfo {
        role: info_field(info, "role"),
        ..Default::default()
    };
    if let (Some(h), Some(p)) = (info_field(info, "master_host"), info_field(info, "master_port")) {
        r.master_address = Some(format!("{h}:{p}"));
    }
    r.master_link_status = info_field(info, "master_link_status");
    r.master_repl_offset = info_field(info, "master_repl_offset").and_then(|s| s.parse().ok());
    for line in info.lines() {
        // slave0:ip=10.0.0.2,port=6379,state=online,offset=123,lag=0
        if let Some((k, v)) = line.split_once(':') {
            if k.starts_with("slave") && k[5..].chars().all(|c| c.is_ascii_digit()) {
                let kv: HashMap<&str, &str> = v.split(',').filter_map(|p| p.split_once('=')).collect();
                r.replicas.push(ReplicaInfo {
                    address: format!("{}:{}", kv.get("ip").unwrap_or(&"?"), kv.get("port").unwrap_or(&"?")),
                    state: kv.get("state").unwrap_or(&"?").to_string(),
                    offset: kv.get("offset").and_then(|s| s.parse().ok()),
                    lag: kv.get("lag").and_then(|s| s.parse().ok()),
                });
            }
        }
    }
    r
}

/// Parses `CLUSTER NODES`. `ids` maps node id → address as redis-rs uses it.
pub fn parse_cluster_nodes(text: &str, ids: &HashMap<String, String>) -> Vec<ClusterNode> {
    let mut nodes: Vec<ClusterNode> = text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            if f.len() < 8 {
                return None;
            }
            let flags: Vec<String> = f[2].split(',').map(str::to_string).collect();
            let role = if flags.iter().any(|x| x == "master") {
                "primary"
            } else if flags.iter().any(|x| x == "slave") {
                "replica"
            } else {
                "unknown"
            };
            let (endpoint, hostname) = match f[1].split_once(',') {
                Some((e, h)) => (e, Some(h)),
                None => (f[1], None),
            };
            let ip_port = endpoint.split('@').next().unwrap_or(endpoint);
            let port = ip_port.rsplit_once(':').map(|(_, p)| p).unwrap_or("");
            let fallback = match hostname.filter(|h| !h.is_empty()) {
                Some(h) => format!("{h}:{port}"),
                None => ip_port.to_string(),
            };
            let mut slots = vec![];
            let mut migrating = vec![];
            for s in &f[8..] {
                if s.starts_with('[') {
                    migrating.push(s.to_string());
                } else if let Some((a, b)) = s.split_once('-') {
                    if let (Ok(a), Ok(b)) = (a.parse(), b.parse()) {
                        slots.push((a, b));
                    }
                } else if let Ok(a) = s.parse::<u16>() {
                    slots.push((a, a));
                }
            }
            Some(ClusterNode {
                id: f[0].to_string(),
                address: ids.get(f[0]).cloned().unwrap_or(fallback),
                announced: f[1].to_string(),
                role: role.into(),
                primary_id: (f[3] != "-").then(|| f[3].to_string()),
                flags,
                link_state: f[7].to_string(),
                epoch: f[6].parse().unwrap_or(0.0),
                slots,
                migrating,
            })
        })
        .collect();
    nodes.sort_by(|a, b| {
        (a.role != "primary", a.slots.first().map(|s| s.0), &a.address).cmp(&(
            b.role != "primary",
            b.slots.first().map(|s| s.0),
            &b.address,
        ))
    });
    nodes
}

fn flat_map(v: &Value) -> Vec<(String, String)> {
    match v {
        Value::Map(kv) => kv
            .iter()
            .filter_map(|(k, v)| Some((value_string(k)?, value_string(v)?)))
            .collect(),
        Value::Array(xs) => xs
            .chunks(2)
            .filter_map(|c| Some((value_string(c.first()?)?, value_string(c.get(1)?)?)))
            .collect(),
        _ => vec![],
    }
}

fn list_of_maps(v: &Value) -> Vec<Vec<(String, String)>> {
    match v {
        Value::Array(xs) | Value::Set(xs) => xs.iter().map(flat_map).collect(),
        _ => vec![],
    }
}

impl Engine {
    pub async fn topology(&self, connection_id: &str) -> EngineResult<TopologyInfo> {
        let (profile, secrets, _closed, _tunnel) = self.connection_parts(connection_id)?;
        let started = Instant::now();
        let r = self.topology_inner(connection_id, &profile, &secrets).await;
        self.activity.record(
            connection_id,
            0,
            &[vec![
                b"TOPOLOGY".to_vec(),
                format!("{:?}", profile.topology).to_ascii_lowercase().into_bytes(),
            ]],
            started.elapsed().as_secs_f64() * 1000.0,
            r.as_ref().err().map(|e| (e.kind, e.message.as_str())),
        );
        r
    }

    async fn topology_inner(
        &self,
        connection_id: &str,
        profile: &ConnectionProfile,
        secrets: &Secrets,
    ) -> EngineResult<TopologyInfo> {
        let replication = async |engine: &Engine| -> EngineResult<ReplicationInfo> {
            let (v, _) = engine
                .pipeline_raw(
                    &uuid::Uuid::new_v4().to_string(),
                    connection_id,
                    None,
                    &[vec![b"INFO".to_vec(), b"replication".to_vec()]],
                    None,
                )
                .await?;
            let v = v.into_iter().next().unwrap()?;
            Ok(parse_replication(&value_string(&v).unwrap_or_default()))
        };
        match profile.topology {
            Topology::Standalone => Ok(TopologyInfo::Standalone {
                replication: replication(self).await?,
            }),
            Topology::Cluster => {
                let con = self.cluster_conn(connection_id)?.expect("cluster session");
                let ids: HashMap<String, String> = Engine::cluster_node_ids(&con, true)
                    .await?
                    .into_iter()
                    .map(|(a, id)| (id, a))
                    .collect();
                let mut c = con.clone();
                let nodes_txt = route(
                    &mut c,
                    &[b"CLUSTER".to_vec(), b"NODES".to_vec()],
                    RoutingInfo::SingleNode(SingleNodeRoutingInfo::Random),
                )
                .await
                .map_err(|e| redis_err(&e, false))?;
                let info_txt = route(
                    &mut c,
                    &[b"CLUSTER".to_vec(), b"INFO".to_vec()],
                    RoutingInfo::SingleNode(SingleNodeRoutingInfo::Random),
                )
                .await
                .map_err(|e| redis_err(&e, false))?;
                let nodes = parse_cluster_nodes(&value_string(&nodes_txt).unwrap_or_default(), &ids);
                let covered: f64 = nodes
                    .iter()
                    .filter(|n| n.role == "primary")
                    .flat_map(|n| n.slots.iter())
                    .map(|(a, b)| (*b as f64) - (*a as f64) + 1.0)
                    .sum();
                let info = value_string(&info_txt)
                    .unwrap_or_default()
                    .lines()
                    .filter_map(|l| {
                        l.split_once(':')
                            .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
                    })
                    .collect();
                Ok(TopologyInfo::Cluster {
                    info,
                    nodes,
                    slots_covered: covered,
                })
            }
            Topology::Sentinel => {
                let name = profile.sentinel.master_name.trim().as_bytes().to_vec();
                let (queried, master) = sentinel_query(profile, secrets, &[b"SENTINEL", b"MASTER", &name]).await?;
                let (_, replicas) = sentinel_query(profile, secrets, &[b"SENTINEL", b"REPLICAS", &name]).await?;
                let (_, sentinels) = sentinel_query(profile, secrets, &[b"SENTINEL", b"SENTINELS", &name]).await?;
                let master = flat_map(&master);
                let addr = {
                    let get = |k: &str| master.iter().find(|(a, _)| a == k).map(|(_, v)| v.clone());
                    get("ip").zip(get("port")).map(|(h, p)| format!("{h}:{p}"))
                };
                Ok(TopologyInfo::Sentinel {
                    master_name: profile.sentinel.master_name.clone(),
                    master_address: addr,
                    queried_sentinel: queried,
                    master,
                    replicas: list_of_maps(&replicas),
                    sentinels: list_of_maps(&sentinels),
                    replication: replication(self).await.unwrap_or_default(),
                })
            }
        }
    }

    /// Connection test for Cluster / Sentinel profiles: discover, connect, PING.
    pub async fn diagnose_topology(
        &self,
        profile: ConnectionProfile,
        secrets: Secrets,
    ) -> Vec<crate::conn::DiagResult> {
        use crate::conn::{DiagResult, DiagStep};
        let t = Instant::now();
        let ms = |t: Instant| t.elapsed().as_secs_f64() * 1000.0;
        let mut out = vec![];
        let detail_before = match profile.topology {
            Topology::Sentinel => match resolve_master(&profile, &secrets).await {
                Ok((h, p)) => format!("sentinels report master '{}' at {h}:{p}", profile.sentinel.master_name),
                Err(e) => {
                    out.push(DiagResult {
                        step: DiagStep::Topology,
                        ok: false,
                        ms: ms(t),
                        detail: e.message.clone(),
                        error: Some(e),
                    });
                    return out;
                }
            },
            _ => String::new(),
        };
        match self.connect(profile, secrets).await {
            Ok(info) => {
                let detail = match self.topology(&info.connection_id).await {
                    Ok(TopologyInfo::Cluster {
                        nodes, slots_covered, ..
                    }) => format!(
                        "{} primaries, {} replicas, {} of 16384 slots covered",
                        nodes.iter().filter(|n| n.role == "primary").count(),
                        nodes.iter().filter(|n| n.role == "replica").count(),
                        slots_covered
                    ),
                    Ok(TopologyInfo::Sentinel {
                        replicas, sentinels, ..
                    }) => {
                        format!(
                            "{detail_before}; {} replica(s), {} other sentinel(s)",
                            replicas.len(),
                            sentinels.len()
                        )
                    }
                    Ok(_) => detail_before.clone(),
                    Err(e) => format!("connected; topology unavailable: {}", e.message),
                };
                out.push(DiagResult {
                    step: DiagStep::Topology,
                    ok: true,
                    ms: ms(t),
                    detail,
                    error: None,
                });
                let t2 = Instant::now();
                let ping = self
                    .exec_bytes(
                        &uuid::Uuid::new_v4().to_string(),
                        &info.connection_id,
                        None,
                        vec![b"PING".to_vec()],
                        None,
                        None,
                        &NodeTarget::Auto,
                    )
                    .await;
                out.push(match ping {
                    Ok(_) => DiagResult {
                        step: DiagStep::Ping,
                        ok: true,
                        ms: ms(t2),
                        detail: "PONG".into(),
                        error: None,
                    },
                    Err(e) => DiagResult {
                        step: DiagStep::Ping,
                        ok: false,
                        ms: ms(t2),
                        detail: e.message.clone(),
                        error: Some(e),
                    },
                });
                self.disconnect(&info.connection_id);
            }
            Err(e) => out.push(DiagResult {
                step: DiagStep::Topology,
                ok: false,
                ms: ms(t),
                detail: e.message.clone(),
                error: Some(e),
            }),
        }
        out
    }

    /// `SENTINEL FAILOVER <master>`; the next request follows the new master.
    pub async fn sentinel_failover(&self, connection_id: &str) -> EngineResult<String> {
        let (profile, secrets, _closed, _tunnel) = self.connection_parts(connection_id)?;
        if profile.topology != Topology::Sentinel {
            return Err(EngineError::new(ErrorKind::InvalidInput, "not a Sentinel connection"));
        }
        if profile.read_only {
            return Err(EngineError::new(
                ErrorKind::ReadOnlyMode,
                "failover is blocked by this connection's read-only mode",
            ));
        }
        let name = profile.sentinel.master_name.trim().as_bytes().to_vec();
        let started = Instant::now();
        let r = sentinel_query(&profile, &secrets, &[b"SENTINEL", b"FAILOVER", &name]).await;
        self.activity.record(
            connection_id,
            0,
            &[vec![b"SENTINEL".to_vec(), b"FAILOVER".to_vec(), name]],
            started.elapsed().as_secs_f64() * 1000.0,
            r.as_ref().err().map(|e| (e.kind, e.message.as_str())),
        );
        let (sentinel, _) = r?;
        self.forget_master(connection_id);
        Ok(format!(
            "failover started by sentinel {sentinel}; the next request reconnects to the new master"
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_newest_sentinel_configuration_decides() {
        let v = |h: &str, epoch: Option<u64>, failover| Vote {
            addr: (h.into(), 6379),
            epoch,
            failover,
        };
        let is = |votes: &[Vote], h: &str, failover| {
            let m = decide(votes).unwrap();
            assert_eq!((m.addr.0.as_str(), m.failover), (h, failover), "{votes:?}");
        };
        is(&[v("a", Some(3), false), v("a", Some(3), false)], "a", false);
        // Only the leader knows the new master yet.
        is(&[v("a", Some(3), false), v("b", Some(4), false)], "b", false);
        // A running failover holds writes, whoever reports it.
        is(&[v("a", Some(3), false), v("a", Some(3), true)], "a", true);
        // No epochs (ACL): a disagreement can't be resolved.
        is(&[v("a", None, false), v("b", None, false)], "a", true);
        is(&[v("a", None, false), v("a", None, false)], "a", false);
        is(&[v("a", None, false), v("b", Some(4), false)], "b", false);
        assert!(decide(&[]).is_none());
    }

    #[test]
    fn sentinel_master_reply_in_both_protocols() {
        let b = |s: &str| Value::BulkString(s.as_bytes().to_vec());
        let kv = [
            ("name", "m"),
            ("ip", "10.0.0.1"),
            ("port", "6379"),
            ("flags", "master,failover_in_progress,force_failover"),
            ("config-epoch", "7"),
        ];
        let want = Vote {
            addr: ("10.0.0.1".into(), 6379),
            epoch: Some(7),
            failover: true,
        };
        let flat = Value::Array(kv.iter().flat_map(|(k, v)| [b(k), b(v)]).collect());
        let map = Value::Map(kv.iter().map(|(k, v)| (b(k), b(v))).collect());
        assert_eq!(parse_vote(&flat), Some(want.clone()));
        assert_eq!(parse_vote(&map), Some(want));
        assert_eq!(parse_vote(&Value::Nil), None);
    }

    #[test]
    fn parses_cluster_nodes_with_hostnames_and_migration() {
        let txt = "\
a1 172.20.0.11:6379@16379,redis-cluster-1 myself,master - 0 0 1 connected 0-5460 [5461->-b2]
b2 172.20.0.12:6379@16379,redis-cluster-2 master - 0 1700000000000 2 connected 5461-10922
c3 172.20.0.13:6379@16379 slave a1 0 1700000000000 1 connected
d4 172.20.0.14:6379@16379,redis-cluster-4 master,fail - 0 0 3 disconnected 10923 10924-16383
";
        let ids = HashMap::from([("a1".to_string(), "redis-cluster-1:6379".to_string())]);
        let n = parse_cluster_nodes(txt, &ids);
        assert_eq!(n.len(), 4);
        let a = n.iter().find(|x| x.id == "a1").unwrap();
        assert_eq!(a.address, "redis-cluster-1:6379", "address from redis-rs map wins");
        assert_eq!(a.slots, vec![(0, 5460)]);
        assert_eq!(a.migrating, vec!["[5461->-b2]".to_string()]);
        let c = n.iter().find(|x| x.id == "c3").unwrap();
        assert_eq!(
            (c.role.as_str(), c.primary_id.as_deref(), c.address.as_str()),
            ("replica", Some("a1"), "172.20.0.13:6379")
        );
        let d = n.iter().find(|x| x.id == "d4").unwrap();
        assert_eq!(
            d.address, "redis-cluster-4:6379",
            "hostname preferred when no redis-rs address"
        );
        assert!(d.flags.contains(&"fail".to_string()));
        assert_eq!(d.slots, vec![(10923, 10923), (10924, 16383)]);
        assert_eq!(n[0].role, "primary", "primaries sorted first");
    }

    #[test]
    fn parses_replication_info() {
        let info = "# Replication\r\nrole:master\r\nconnected_slaves:1\r\nslave0:ip=10.0.0.2,port=6380,state=online,offset=1234,lag=1\r\nmaster_repl_offset:1300\r\n";
        let r = parse_replication(info);
        assert_eq!(r.role.as_deref(), Some("master"));
        assert_eq!(r.replicas.len(), 1);
        assert_eq!(r.replicas[0].address, "10.0.0.2:6380");
        assert_eq!((r.replicas[0].offset, r.replicas[0].lag), (Some(1234.0), Some(1.0)));
        assert_eq!(r.master_repl_offset, Some(1300.0));
        let rep = parse_replication("role:slave\nmaster_host:m\nmaster_port:6379\nmaster_link_status:up\n");
        assert_eq!(
            (rep.master_address.as_deref(), rep.master_link_status.as_deref()),
            (Some("m:6379"), Some("up"))
        );
    }

    #[test]
    fn crossslot_precheck() {
        assert_eq!(
            single_slot(&[b"{u}1".to_vec(), b"{u}2".to_vec()]).unwrap(),
            Some(key_slot(b"u"))
        );
        let e = single_slot(&[b"foo".to_vec(), b"bar".to_vec()]).unwrap_err();
        assert_eq!(e.kind, ErrorKind::CrossSlot);
        assert!(e.message.contains("Nothing was sent"));
        assert_eq!(single_slot(&[]).unwrap(), None);
    }
}
