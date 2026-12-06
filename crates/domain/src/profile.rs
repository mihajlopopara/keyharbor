//! Connection profile model. Profiles never contain secrets; secrets are
//! supplied separately (`Secrets`) from the OS credential store or the session.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// Which kind of store a profile connects to; picks the adapter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS, Default)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum StoreKind {
    /// Redis and stores that speak its protocol: Valkey, KeyDB, Dragonfly,
    /// Garnet.
    #[default]
    Resp,
    /// Upstash (and compatible servers) over its REST API: the endpoint is
    /// the REST host (TLS = https), the password is the REST token.
    UpstashRest,
    /// Memcached (text/meta protocol): string values with expiry only.
    Memcached,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS, Default)]
#[serde(rename_all = "lowercase")]
#[ts(export)]
pub enum Resp {
    Resp2,
    /// Default: every supported server (Redis 6+) speaks RESP3, and it keeps
    /// maps, doubles, booleans and big numbers typed.
    #[default]
    Resp3,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS, Default)]
#[serde(rename_all = "lowercase")]
#[ts(export)]
pub enum Environment {
    /// Local / development servers.
    #[default]
    Development,
    Staging,
    Production,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS, Default)]
#[serde(rename_all = "lowercase")]
#[ts(export)]
pub enum Topology {
    #[default]
    Standalone,
    Cluster,
    Sentinel,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "lowercase")]
#[ts(export)]
pub enum Endpoint {
    Tcp {
        host: String,
        port: u16,
    },
    /// Unix domain socket path (macOS/Linux only).
    Unix {
        path: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS, Default)]
#[ts(export)]
pub struct TlsSettings {
    pub enabled: bool,
    /// Certificate *and* hostname verification. Default on; turning it off is an
    /// explicit, visible profile setting.
    pub verify: bool,
    /// Name presented via SNI and checked against the certificate when it
    /// differs from the TCP host (e.g. connecting through an IP or tunnel).
    pub server_name: Option<String>,
    /// PEM file paths. Contents are read at connect time.
    pub ca_cert_path: Option<String>,
    pub client_cert_path: Option<String>,
    pub client_key_path: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS, Default)]
#[serde(rename_all = "lowercase")]
#[ts(export)]
pub enum SshAuth {
    #[default]
    Password,
    /// Private key file (optionally passphrase-protected).
    Key,
    /// Keys held by a running ssh-agent (SSH_AUTH_SOCK).
    Agent,
}

/// SSH tunnel to reach Redis. Secrets (password / key passphrase) are stored
/// separately in the credential store.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct SshSettings {
    pub enabled: bool,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub auth: SshAuth,
    pub key_path: Option<String>,
    /// Whether a password / passphrase is expected in the credential store.
    pub has_secret: bool,
}

impl Default for SshSettings {
    fn default() -> Self {
        SshSettings {
            enabled: false,
            host: String::new(),
            port: 22,
            username: String::new(),
            auth: SshAuth::Password,
            key_path: None,
            has_secret: false,
        }
    }
}

/// One "announced address → reachable address" rule, e.g. a Docker-internal
/// node IP mapped to a published port on this machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct AddressMapping {
    /// As the cluster announces it: `host:port`.
    pub from: String,
    /// Where to actually connect: `host:port`.
    pub to: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS, Default)]
#[ts(export)]
pub struct ClusterSettings {
    /// Extra seed nodes (`host:port`) besides the profile endpoint.
    pub seeds: Vec<String>,
    /// Allow read-only commands to be served by replicas (may lag).
    pub read_from_replicas: bool,
    pub address_map: Vec<AddressMapping>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS, Default)]
#[ts(export)]
pub struct SentinelSettings {
    /// Sentinel endpoints (`host:port`, usually port 26379).
    pub nodes: Vec<String>,
    /// Monitored master group name (`sentinel monitor <name> …`).
    pub master_name: String,
    /// Sentinel ACL user; Redis data nodes use the profile's username.
    pub username: Option<String>,
    /// Whether a sentinel password is stored separately.
    pub has_password: bool,
}

/// Parses `host:port` (IPv6 as `[::1]:port`).
pub fn parse_host_port(s: &str) -> Result<(String, u16), String> {
    let s = s.trim();
    let (h, p) = split_host_port(s)?;
    let p = p.ok_or_else(|| format!("'{s}' needs a port"))?;
    if h.is_empty() {
        return Err(format!("'{s}' needs a host"));
    }
    Ok((h, p))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct Timeouts {
    pub connect_ms: u32,
    pub command_ms: u32,
    /// Idle connections are closed after this long. 0 = never.
    pub idle_ms: u32,
    /// TCP keepalive interval; 0 disables.
    pub keepalive_s: u32,
}

impl Default for Timeouts {
    fn default() -> Self {
        Timeouts {
            connect_ms: 10_000,
            command_ms: 30_000,
            idle_ms: 0,
            keepalive_s: 60,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct ConnectionProfile {
    pub id: String,
    pub name: String,
    /// Profiles saved before this field existed are RESP profiles.
    #[serde(default)]
    pub kind: StoreKind,
    pub endpoint: Endpoint,
    pub topology: Topology,
    /// ACL username. `None` = legacy `AUTH <password>` / default user.
    pub username: Option<String>,
    /// Whether a password is expected (stored separately).
    pub has_password: bool,
    pub db: u32,
    pub resp: Resp,
    pub tls: TlsSettings,
    /// Absent in profiles saved before SSH support; defaults to disabled.
    #[serde(default)]
    pub ssh: SshSettings,
    #[serde(default)]
    pub cluster: ClusterSettings,
    #[serde(default)]
    pub sentinel: SentinelSettings,
    pub timeouts: Timeouts,
    pub read_only: bool,
    pub environment: Environment,
    pub color: Option<String>,
    pub tags: Vec<String>,
    pub folder: Option<String>,
    pub favorite: bool,
}

impl ConnectionProfile {
    pub fn new_tcp(name: &str, host: &str, port: u16) -> Self {
        ConnectionProfile {
            id: uuid::Uuid::new_v4().to_string(),
            name: name.into(),
            kind: StoreKind::Resp,
            endpoint: Endpoint::Tcp {
                host: host.into(),
                port,
            },
            topology: Topology::Standalone,
            username: None,
            has_password: false,
            db: 0,
            resp: Resp::default(),
            tls: TlsSettings {
                verify: true,
                ..Default::default()
            },
            ssh: SshSettings::default(),
            cluster: ClusterSettings::default(),
            sentinel: SentinelSettings::default(),
            timeouts: Timeouts::default(),
            read_only: false,
            environment: Environment::Development,
            color: None,
            tags: vec![],
            folder: None,
            favorite: false,
        }
    }

    /// Parse `redis://` / `rediss://` / `unix://` URIs. Any password found in the
    /// URI is returned separately so it never lands in the profile.
    pub fn from_uri(name: &str, uri: &str) -> Result<(Self, Option<String>), String> {
        let (scheme, rest) = uri.split_once("://").ok_or("missing scheme")?;
        let mut p = ConnectionProfile::new_tcp(name, "127.0.0.1", 6379);
        let mut password = None;
        match scheme {
            "redis" | "rediss" | "valkey" | "valkeys" => {
                p.tls.enabled = matches!(scheme, "rediss" | "valkeys");
                let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
                let (userinfo, hostport) = match authority.rsplit_once('@') {
                    Some((u, h)) => (Some(u), h),
                    None => (None, authority),
                };
                if let Some(u) = userinfo {
                    let (user, pass) = u.split_once(':').unwrap_or((u, ""));
                    let user = pct_decode(user)?;
                    if !user.is_empty() {
                        p.username = Some(user);
                    }
                    if !pass.is_empty() {
                        password = Some(pct_decode(pass)?);
                        p.has_password = true;
                    }
                }
                let (host, port) = split_host_port(hostport)?;
                p.endpoint = Endpoint::Tcp {
                    host,
                    port: port.unwrap_or(6379),
                };
                let (db_part, query) = path.split_once('?').unwrap_or((path, ""));
                if !db_part.is_empty() {
                    p.db = db_part.parse().map_err(|_| format!("invalid database '{db_part}'"))?;
                }
                for kv in query.split('&').filter(|s| !s.is_empty()) {
                    match kv.split_once('=').unwrap_or((kv, "")) {
                        ("protocol", "resp3" | "3") => p.resp = Resp::Resp3,
                        ("protocol", "resp2" | "2") => p.resp = Resp::Resp2,
                        _ => {}
                    }
                }
            }
            "unix" | "redis+unix" => {
                let (path, _) = rest.split_once('?').unwrap_or((rest, ""));
                p.endpoint = Endpoint::Unix {
                    path: format!("/{}", path.trim_start_matches('/')),
                };
            }
            other => return Err(format!("unsupported scheme '{other}'")),
        }
        Ok((p, password))
    }
}

fn split_host_port(s: &str) -> Result<(String, Option<u16>), String> {
    if let Some(rest) = s.strip_prefix('[') {
        let (h, after) = rest.split_once(']').ok_or("unterminated IPv6 address")?;
        let port = match after.strip_prefix(':') {
            Some(p) => Some(p.parse().map_err(|_| format!("invalid port '{p}'"))?),
            None => None,
        };
        return Ok((h.to_string(), port));
    }
    match s.rsplit_once(':') {
        Some((h, p)) => Ok((
            h.to_string(),
            Some(p.parse().map_err(|_| format!("invalid port '{p}'"))?),
        )),
        None => Ok((s.to_string(), None)),
    }
}

fn pct_decode(s: &str) -> Result<String, String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let h = s.get(i + 1..i + 3).ok_or("bad percent-encoding")?;
            out.push(u8::from_str_radix(h, 16).map_err(|_| "bad percent-encoding")?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| "percent-encoded value is not UTF-8".into())
}

/// Secrets supplied at connect time. Never serialized, never logged.
#[derive(Clone, Default)]
pub struct Secrets {
    pub password: Option<String>,
    pub client_key_passphrase: Option<String>,
    /// SSH password or private-key passphrase.
    pub ssh_secret: Option<String>,
    /// Password for Sentinel nodes (separate from the data nodes).
    pub sentinel_password: Option<String>,
    /// SHA256 fingerprint the user just confirmed for an unknown SSH host.
    pub ssh_accept_host_key: Option<String>,
}

impl std::fmt::Debug for Secrets {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Secrets")
            .field("password", &self.password.as_ref().map(|_| "<redacted>"))
            .field(
                "client_key_passphrase",
                &self.client_key_passphrase.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct StoredProfile {
    pub profile: ConnectionProfile,
    /// Unix millis, as string-free number (always < 2^53).
    pub last_used_at: Option<f64>,
}

/// Versioned, secret-free profile export.
#[derive(Debug, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct ProfileExport {
    pub format: String,
    pub version: u32,
    pub profiles: Vec<ConnectionProfile>,
}

pub const EXPORT_FORMAT: &str = "keyharbor.profiles";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uri_parsing_extracts_password_separately() {
        let (p, pw) =
            ConnectionProfile::from_uri("x", "rediss://alice:s%40cret@example.com:6380/3?protocol=resp3").unwrap();
        assert_eq!(
            p.endpoint,
            Endpoint::Tcp {
                host: "example.com".into(),
                port: 6380
            }
        );
        assert_eq!(p.username.as_deref(), Some("alice"));
        assert_eq!(pw.as_deref(), Some("s@cret"));
        assert!(p.tls.enabled && p.tls.verify);
        assert_eq!((p.db, p.resp), (3, Resp::Resp3));
        assert!(!serde_json::to_string(&p).unwrap().contains("s@cret"));
    }

    #[test]
    fn uri_ipv6_and_legacy_password() {
        let (p, pw) = ConnectionProfile::from_uri("x", "redis://:pw@[::1]:7000").unwrap();
        assert!(!p.tls.enabled, "redis:// must not enable TLS");
        assert_eq!(p.resp, Resp::Resp3, "URI without ?protocol= keeps the RESP3 default");
        assert_eq!(
            p.endpoint,
            Endpoint::Tcp {
                host: "::1".into(),
                port: 7000
            }
        );
        assert_eq!(p.username, None);
        assert_eq!(pw.as_deref(), Some("pw"));
    }

    #[test]
    fn host_port_parsing() {
        assert_eq!(parse_host_port("redis-1:7000"), Ok(("redis-1".into(), 7000)));
        assert_eq!(parse_host_port(" [::1]:26379 "), Ok(("::1".into(), 26379)));
        assert!(parse_host_port("nohost").is_err());
        assert!(parse_host_port(":6379").is_err());
    }

    #[test]
    fn profiles_saved_before_cluster_support_still_load() {
        let mut v = serde_json::to_value(ConnectionProfile::new_tcp("old", "h", 1)).unwrap();
        let o = v.as_object_mut().unwrap();
        o.remove("cluster");
        o.remove("sentinel");
        let p: ConnectionProfile = serde_json::from_value(v).unwrap();
        assert!(p.cluster.seeds.is_empty() && p.sentinel.nodes.is_empty());
    }

    #[test]
    fn profiles_saved_before_store_kinds_are_resp_profiles() {
        let mut v = serde_json::to_value(ConnectionProfile::new_tcp("old", "h", 1)).unwrap();
        assert_eq!(v["kind"], "resp");
        v.as_object_mut().unwrap().remove("kind");
        let p: ConnectionProfile = serde_json::from_value(v).unwrap();
        assert_eq!(p.kind, StoreKind::Resp);
    }

    #[test]
    fn profiles_saved_before_ssh_support_still_load() {
        let mut v = serde_json::to_value(ConnectionProfile::new_tcp("old", "h", 1)).unwrap();
        v.as_object_mut().unwrap().remove("ssh");
        let p: ConnectionProfile = serde_json::from_value(v).unwrap();
        assert!(!p.ssh.enabled);
    }

    #[test]
    fn uri_unix_socket() {
        let (p, _) = ConnectionProfile::from_uri("x", "unix:///tmp/redis.sock").unwrap();
        assert_eq!(
            p.endpoint,
            Endpoint::Unix {
                path: "/tmp/redis.sock".into()
            }
        );
    }

    #[test]
    fn secrets_debug_is_redacted() {
        let s = Secrets {
            password: Some("hunter2".into()),
            client_key_passphrase: None,
            ssh_secret: Some("ssh-hunter3".into()),
            sentinel_password: Some("sentinel-hunter4".into()),
            ssh_accept_host_key: None,
        };
        let d = format!("{s:?}");
        assert!(
            !d.contains("hunter2") && !d.contains("hunter3") && !d.contains("hunter4"),
            "{d}"
        );
    }
}
