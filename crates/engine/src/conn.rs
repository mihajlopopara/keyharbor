//! Building redis-rs clients from profiles, plus step-by-step connection diagnostics.

use std::net::SocketAddr;
use std::time::{Duration, Instant};

use redis::io::tcp::TcpSettings;
use redis::{AsyncConnectionConfig, ConnectionAddr, IntoConnectionInfo, ProtocolVersion, RedisConnectionInfo};
use serde::Serialize;
use ts_rs::TS;

use crate::error::{EngineError, EngineResult, ErrorKind};
use crate::profile::{ConnectionProfile, Endpoint, Resp, Secrets};

/// Where a mapped hostname really goes.
enum MapTarget {
    /// Resolve this other hostname instead (TLS server name ≠ TCP host).
    Host(String),
    /// Fixed socket address (local end of an SSH tunnel); the port is ignored.
    Addr(SocketAddr),
}

/// Resolves `alias` to the real target so TLS SNI/certificate checks keep
/// using the configured name while the socket goes elsewhere.
struct MappedResolver {
    alias: String,
    target: MapTarget,
}

impl redis::io::AsyncDNSResolver for MappedResolver {
    fn resolve<'a, 'b: 'a>(
        &'a self,
        host: &'b str,
        port: u16,
    ) -> redis::RedisFuture<'a, Box<dyn Iterator<Item = SocketAddr> + Send + 'a>> {
        let fixed = match &self.target {
            MapTarget::Addr(a) if host == self.alias => Some(*a),
            _ => None,
        };
        let target = match &self.target {
            MapTarget::Host(h) if host == self.alias => h.clone(),
            _ => host.to_string(),
        };
        Box::pin(async move {
            if let Some(a) = fixed {
                return Ok(Box::new(std::iter::once(a)) as Box<dyn Iterator<Item = SocketAddr> + Send>);
            }
            let addrs: Vec<SocketAddr> = tokio::net::lookup_host((target.as_str(), port)).await?.collect();
            Ok(Box::new(addrs.into_iter()) as Box<dyn Iterator<Item = SocketAddr> + Send>)
        })
    }
}

fn read_pem(path: &Option<String>, what: &str) -> EngineResult<Option<Vec<u8>>> {
    match path {
        None => Ok(None),
        Some(p) if p.trim().is_empty() => Ok(None),
        Some(p) => std::fs::read(p)
            .map(Some)
            .map_err(|e| EngineError::new(ErrorKind::Tls, format!("cannot read {what} file '{p}': {e}"))),
    }
}

pub struct BuiltClient {
    pub client: redis::Client,
    pub config: AsyncConnectionConfig,
}

/// `tunnel`: local end of an SSH tunnel; all traffic for the Redis host goes there.
pub fn build_client(
    p: &ConnectionProfile,
    secrets: &Secrets,
    db: u32,
    tunnel: Option<SocketAddr>,
) -> EngineResult<BuiltClient> {
    let mut resolver = None;
    let addr = match &p.endpoint {
        Endpoint::Tcp { host, port } if p.tls.enabled => {
            let sni = p.tls.server_name.clone().filter(|s| !s.trim().is_empty());
            let name = sni.clone().unwrap_or_else(|| host.clone());
            if let Some(t) = tunnel {
                resolver = Some(MappedResolver {
                    alias: name.clone(),
                    target: MapTarget::Addr(t),
                });
            } else if name != *host {
                resolver = Some(MappedResolver {
                    alias: name.clone(),
                    target: MapTarget::Host(host.clone()),
                });
            }
            ConnectionAddr::TcpTls {
                host: name,
                port: *port,
                insecure: !p.tls.verify,
                tls_params: None,
            }
        }
        Endpoint::Tcp { host, port } => {
            if let Some(t) = tunnel {
                resolver = Some(MappedResolver {
                    alias: host.clone(),
                    target: MapTarget::Addr(t),
                });
            }
            ConnectionAddr::Tcp(host.clone(), *port)
        }
        Endpoint::Unix { .. } if tunnel.is_some() => {
            return Err(EngineError::new(
                ErrorKind::Unsupported,
                "Unix sockets cannot be reached through an SSH tunnel",
            ))
        }
        #[cfg(unix)]
        Endpoint::Unix { path } => ConnectionAddr::Unix(path.into()),
        #[cfg(not(unix))]
        Endpoint::Unix { .. } => {
            return Err(EngineError::new(
                ErrorKind::Unsupported,
                "Unix sockets are not supported on this platform",
            ))
        }
    };

    let mut redis_info = RedisConnectionInfo::default()
        .set_db(db as i64)
        .set_protocol(match p.resp {
            Resp::Resp2 => ProtocolVersion::RESP2,
            Resp::Resp3 => ProtocolVersion::RESP3,
        })
        .set_lib_name("keyharbor", env!("CARGO_PKG_VERSION"));
    if let Some(u) = p.username.as_deref().filter(|u| !u.is_empty()) {
        redis_info = redis_info.set_username(u);
    }
    if let Some(pw) = secrets.password.as_deref() {
        redis_info = redis_info.set_password(pw);
    }

    let mut tcp = TcpSettings::default();
    if p.timeouts.keepalive_s > 0 {
        tcp = tcp
            .set_keepalive(socket2::TcpKeepalive::new().with_time(Duration::from_secs(p.timeouts.keepalive_s as u64)));
    }

    let info = addr
        .into_connection_info()
        .map_err(|e| crate::error::from_redis(&e, false))?
        .set_redis_settings(redis_info)
        .set_tcp_settings(tcp);

    let ca = read_pem(&p.tls.ca_cert_path, "CA certificate")?;
    let cert = read_pem(&p.tls.client_cert_path, "client certificate")?;
    let key = read_pem(&p.tls.client_key_path, "client key")?;
    let client = if p.tls.enabled && (ca.is_some() || cert.is_some()) {
        let client_tls = match (cert, key) {
            (Some(client_cert), Some(client_key)) => Some(redis::ClientTlsConfig {
                client_cert,
                client_key,
            }),
            (None, None) => None,
            _ => {
                return Err(EngineError::new(
                    ErrorKind::Tls,
                    "client certificate and key must be set together",
                ))
            }
        };
        redis::Client::build_with_tls(
            info,
            redis::TlsCertificates {
                client_tls,
                root_cert: ca,
            },
        )
    } else {
        redis::Client::open(info)
    }
    .map_err(|e| {
        let mut err = crate::error::from_redis(&e, false);
        if p.tls.enabled {
            err.kind = ErrorKind::Tls;
        }
        err
    })?;

    // Per-request timeouts are enforced by the engine (so blocking commands can
    // wait indefinitely); only the connect timeout is set here.
    let mut config = AsyncConnectionConfig::new()
        .set_connection_timeout(Some(Duration::from_millis(p.timeouts.connect_ms.max(1) as u64)))
        .set_response_timeout(None);
    if let Some(r) = resolver {
        config = config.set_dns_resolver(r);
    }
    Ok(BuiltClient { client, config })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum DiagStep {
    /// Sentinel lookup or Cluster topology discovery.
    Topology,
    /// SSH connect, host key, authentication and tunnel.
    Ssh,
    Dns,
    Tcp,
    /// TLS handshake + AUTH/HELLO + PING (redis-rs performs these together).
    Handshake,
    Ping,
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct DiagResult {
    pub step: DiagStep,
    pub ok: bool,
    pub ms: f64,
    pub detail: String,
    pub error: Option<EngineError>,
}

fn elapsed_ms(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.0
}

/// Step-by-step connection test separating DNS, TCP, TLS/auth and Redis errors.
pub async fn diagnose(p: &ConnectionProfile, secrets: &Secrets, known: &crate::ssh::KnownHosts) -> Vec<DiagResult> {
    let mut out = Vec::new();
    let connect_to = Duration::from_millis(p.timeouts.connect_ms.max(1) as u64);

    // Through SSH, DNS/TCP to the Redis host happen on the bastion; test the tunnel instead.
    let mut tunnel = None;
    if p.ssh.enabled {
        let t = Instant::now();
        let (host, port) = match &p.endpoint {
            Endpoint::Tcp { host, port } => (host.clone(), *port),
            Endpoint::Unix { .. } => {
                out.push(fail(
                    DiagStep::Ssh,
                    t,
                    ErrorKind::Unsupported,
                    "Unix sockets cannot be reached through SSH".into(),
                ));
                return out;
            }
        };
        match crate::ssh::open_tunnel(
            &p.ssh,
            secrets.ssh_secret.as_deref(),
            &host,
            port,
            known,
            secrets.ssh_accept_host_key.as_deref(),
            connect_to,
        )
        .await
        {
            Ok(tun) => {
                out.push(DiagResult {
                    step: DiagStep::Ssh,
                    ok: true,
                    ms: elapsed_ms(t),
                    detail: format!("{}@{}:{} → {host}:{port}", p.ssh.username, p.ssh.host, p.ssh.port),
                    error: None,
                });
                tunnel = Some(tun);
            }
            Err(e) => {
                out.push(DiagResult {
                    step: DiagStep::Ssh,
                    ok: false,
                    ms: elapsed_ms(t),
                    detail: e.message.clone(),
                    error: Some(e),
                });
                return out;
            }
        }
    }

    if let (false, Endpoint::Tcp { host, port }) = (p.ssh.enabled, &p.endpoint) {
        let t = Instant::now();
        let addrs: Vec<SocketAddr> =
            match tokio::time::timeout(connect_to, tokio::net::lookup_host((host.as_str(), *port))).await {
                Ok(Ok(a)) => a.collect(),
                Ok(Err(e)) => {
                    out.push(fail(
                        DiagStep::Dns,
                        t,
                        ErrorKind::Dns,
                        format!("cannot resolve '{host}': {e}"),
                    ));
                    return out;
                }
                Err(_) => {
                    out.push(fail(
                        DiagStep::Dns,
                        t,
                        ErrorKind::Dns,
                        format!("DNS lookup for '{host}' timed out"),
                    ));
                    return out;
                }
            };
        let list = addrs.iter().map(|a| a.ip().to_string()).collect::<Vec<_>>().join(", ");
        out.push(DiagResult {
            step: DiagStep::Dns,
            ok: true,
            ms: elapsed_ms(t),
            detail: list,
            error: None,
        });

        let t = Instant::now();
        let mut last_err = String::from("no addresses");
        let mut connected = None;
        for a in &addrs {
            match tokio::time::timeout(connect_to, tokio::net::TcpStream::connect(a)).await {
                Ok(Ok(_)) => {
                    connected = Some(*a);
                    break;
                }
                Ok(Err(e)) => last_err = format!("{a}: {e}"),
                Err(_) => last_err = format!("{a}: connect timed out"),
            }
        }
        match connected {
            Some(a) => out.push(DiagResult {
                step: DiagStep::Tcp,
                ok: true,
                ms: elapsed_ms(t),
                detail: a.to_string(),
                error: None,
            }),
            None => {
                out.push(fail(DiagStep::Tcp, t, ErrorKind::Network, last_err));
                return out;
            }
        }
    }

    let t = Instant::now();
    let built = match build_client(p, secrets, p.db, tunnel.as_ref().map(|t| t.local_addr)) {
        Ok(b) => b,
        Err(e) => {
            out.push(DiagResult {
                step: DiagStep::Handshake,
                ok: false,
                ms: elapsed_ms(t),
                detail: e.message.clone(),
                error: Some(e),
            });
            return out;
        }
    };
    let mut con = match built
        .client
        .get_multiplexed_async_connection_with_config(&built.config)
        .await
    {
        Ok(c) => c,
        Err(e) => {
            let mut err = crate::error::from_redis(&e, false);
            if p.tls.enabled && matches!(err.kind, ErrorKind::Network | ErrorKind::Server | ErrorKind::Protocol) {
                err.kind = ErrorKind::Tls;
            }
            out.push(DiagResult {
                step: DiagStep::Handshake,
                ok: false,
                ms: elapsed_ms(t),
                detail: err.message.clone(),
                error: Some(err),
            });
            return out;
        }
    };
    let detail = format!(
        "{}{}",
        if p.tls.enabled { "TLS ok, " } else { "" },
        if p.username.is_some() || secrets.password.is_some() {
            "authenticated"
        } else {
            "no auth"
        }
    );
    out.push(DiagResult {
        step: DiagStep::Handshake,
        ok: true,
        ms: elapsed_ms(t),
        detail,
        error: None,
    });

    let t = Instant::now();
    let res: redis::RedisResult<redis::Value> =
        tokio::time::timeout(connect_to, redis::cmd("PING").query_async(&mut con))
            .await
            .unwrap_or_else(|_| {
                Err(redis::RedisError::from(std::io::Error::from(
                    std::io::ErrorKind::TimedOut,
                )))
            });
    match res {
        Ok(_) => out.push(DiagResult {
            step: DiagStep::Ping,
            ok: true,
            ms: elapsed_ms(t),
            detail: "PONG".into(),
            error: None,
        }),
        Err(e) => {
            let err = crate::error::from_redis(&e, false);
            out.push(DiagResult {
                step: DiagStep::Ping,
                ok: false,
                ms: elapsed_ms(t),
                detail: err.message.clone(),
                error: Some(err),
            });
        }
    }
    out
}

fn fail(step: DiagStep, t: Instant, kind: ErrorKind, msg: String) -> DiagResult {
    DiagResult {
        step,
        ok: false,
        ms: elapsed_ms(t),
        detail: msg.clone(),
        error: Some(EngineError::new(kind, msg)),
    }
}
