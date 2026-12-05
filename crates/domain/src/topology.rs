//! Deployment topology as shown to the user, and where a command is sent.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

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
