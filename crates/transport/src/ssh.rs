//! SSH tunnels to reach a store through a bastion host.
//!
//! - A local listener on 127.0.0.1:<random> forwards each accepted socket over
//!   an SSH `direct-tcpip` channel to the store host *as seen from the bastion*.
//! - Host keys: the user's ~/.ssh/known_hosts is consulted read-only, then
//!   KeyHarbor's own known_hosts file. Unknown hosts fail with their SHA256
//!   fingerprint until the user confirms it; confirmed keys are stored in the
//!   app file only. A changed key always aborts.
//! - Auth: password, private key (optional passphrase), or ssh-agent.
//! - Dropping/closing the tunnel stops the listener and the SSH session.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use russh::client::{self, Handle};
use russh::keys::{HashAlg, PrivateKeyWithHashAlg, PublicKey, PublicKeyOrCertificate};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

use kh_domain::error::{EngineError, EngineResult, ErrorKind};
use kh_domain::profile::{SshAuth, SshSettings};

pub const CODE_UNKNOWN_HOST: &str = "SSH_UNKNOWN_HOST";
pub const CODE_HOST_KEY_CHANGED: &str = "SSH_HOST_KEY_CHANGED";

#[derive(Debug, Clone)]
pub struct KnownHosts {
    /// The user's OpenSSH file; read-only.
    pub user_file: Option<PathBuf>,
    /// KeyHarbor's own file; confirmed keys are appended here.
    pub app_file: PathBuf,
}

impl KnownHosts {
    pub fn with_app_file(app_file: PathBuf) -> Self {
        let user_file = home_dir()
            .map(|h| h.join(".ssh").join("known_hosts"))
            .filter(|p| p.exists());
        KnownHosts { user_file, app_file }
    }
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

fn expand_tilde(p: &str) -> PathBuf {
    match (p.strip_prefix("~/"), home_dir()) {
        (Some(rest), Some(h)) => h.join(rest),
        _ => PathBuf::from(p),
    }
}

fn ssh_err(code: Option<&str>, msg: impl Into<String>) -> EngineError {
    EngineError {
        kind: ErrorKind::Ssh,
        code: code.map(str::to_string),
        message: msg.into(),
    }
}

pub fn fingerprint(key: &PublicKey) -> String {
    key.fingerprint(HashAlg::Sha256).to_string()
}

#[derive(Debug, Clone)]
enum HostKeyIssue {
    Unknown {
        fingerprint: String,
        algorithm: String,
    },
    Changed {
        fingerprint: String,
        file: PathBuf,
        line: usize,
    },
    Unsupported(String),
    Io(String),
}

struct Client {
    host: String,
    port: u16,
    known: KnownHosts,
    accept: Option<String>,
    issue: Arc<Mutex<Option<HostKeyIssue>>>,
}

fn check_file(host: &str, port: u16, key: &PublicKey, path: &Path) -> Result<bool, HostKeyIssue> {
    if !path.exists() {
        return Ok(false);
    }
    match russh::keys::check_known_hosts_path(host, port, key, path) {
        Ok(found) => Ok(found),
        Err(russh::keys::Error::KeyChanged { line }) => Err(HostKeyIssue::Changed {
            fingerprint: fingerprint(key),
            file: path.to_path_buf(),
            line,
        }),
        Err(e) => Err(HostKeyIssue::Io(format!("cannot read {}: {e}", path.display()))),
    }
}

impl client::Handler for Client {
    type Error = russh::Error;

    async fn check_server_key(&mut self, server: &PublicKeyOrCertificate) -> Result<bool, Self::Error> {
        let key = match server {
            PublicKeyOrCertificate::PublicKey { key, .. } => key.clone(),
            PublicKeyOrCertificate::Certificate(_) => {
                *self.issue.lock().unwrap() = Some(HostKeyIssue::Unsupported(
                    "SSH host certificates are not supported yet".into(),
                ));
                return Ok(false);
            }
        };
        let files: Vec<PathBuf> = self
            .known
            .user_file
            .iter()
            .cloned()
            .chain([self.known.app_file.clone()])
            .collect();
        for f in &files {
            match check_file(&self.host, self.port, &key, f) {
                Ok(true) => return Ok(true),
                Ok(false) => {}
                Err(issue) => {
                    *self.issue.lock().unwrap() = Some(issue);
                    return Ok(false);
                }
            }
        }
        let fp = fingerprint(&key);
        if self.accept.as_deref() == Some(fp.as_str()) {
            if let Err(e) =
                russh::keys::known_hosts::learn_known_hosts_path(&self.host, self.port, &key, &self.known.app_file)
            {
                *self.issue.lock().unwrap() = Some(HostKeyIssue::Io(format!("cannot save host key: {e}")));
                return Ok(false);
            }
            return Ok(true);
        }
        *self.issue.lock().unwrap() = Some(HostKeyIssue::Unknown {
            fingerprint: fp,
            algorithm: key.algorithm().to_string(),
        });
        Ok(false)
    }
}

pub struct SshTunnel {
    pub local_addr: SocketAddr,
    closed: CancellationToken,
    _session: Arc<Handle<Client>>,
}

impl Drop for SshTunnel {
    fn drop(&mut self) {
        self.closed.cancel();
    }
}

impl SshTunnel {
    pub fn close(&self) {
        self.closed.cancel();
    }
}

/// Opens an SSH session, authenticates and starts forwarding to
/// `target_host:target_port` (resolved on the SSH server side).
pub async fn open_tunnel(
    s: &SshSettings,
    secret: Option<&str>,
    target_host: &str,
    target_port: u16,
    known: &KnownHosts,
    accept_fingerprint: Option<&str>,
    connect_timeout: Duration,
) -> EngineResult<SshTunnel> {
    if s.host.trim().is_empty() || s.username.trim().is_empty() {
        return Err(EngineError::new(
            ErrorKind::InvalidInput,
            "SSH host and user are required",
        ));
    }
    let issue = Arc::new(Mutex::new(None));
    let handler = Client {
        host: s.host.clone(),
        port: s.port,
        known: known.clone(),
        accept: accept_fingerprint.map(str::to_string),
        issue: issue.clone(),
    };
    let config = Arc::new(client::Config {
        inactivity_timeout: None,
        keepalive_interval: Some(Duration::from_secs(30)),
        keepalive_max: 3,
        ..Default::default()
    });
    let connect = client::connect(config, (s.host.as_str(), s.port), handler);
    let mut session = match tokio::time::timeout(connect_timeout, connect).await {
        Err(_) => {
            return Err(ssh_err(
                None,
                format!("SSH connection to {}:{} timed out", s.host, s.port),
            ))
        }
        Ok(Ok(h)) => h,
        Ok(Err(e)) => {
            let issue = issue.lock().unwrap().clone();
            return Err(match issue {
                Some(HostKeyIssue::Unknown { fingerprint, algorithm }) => ssh_err(
                    Some(CODE_UNKNOWN_HOST),
                    format!("Unknown SSH host {}:{}. Its {algorithm} key fingerprint is {fingerprint}. Verify it with the server's administrator, then confirm to trust it.", s.host, s.port),
                ),
                Some(HostKeyIssue::Changed { fingerprint, file, line }) => ssh_err(
                    Some(CODE_HOST_KEY_CHANGED),
                    format!("The SSH host key for {}:{} CHANGED (now {fingerprint}; recorded in {} line {line}). This could be an attack. Connection aborted — remove the old entry only if the change is expected.", s.host, s.port, file.display()),
                ),
                Some(HostKeyIssue::Unsupported(m)) | Some(HostKeyIssue::Io(m)) => ssh_err(None, m),
                None => ssh_err(None, format!("SSH connection to {}:{} failed: {e}", s.host, s.port)),
            });
        }
    };

    let authed = match s.auth {
        SshAuth::Password => session
            .authenticate_password(&s.username, secret.unwrap_or_default())
            .await
            .map_err(|e| ssh_err(None, format!("SSH password authentication failed: {e}")))?
            .success(),
        SshAuth::Key => {
            let path = s
                .key_path
                .as_deref()
                .filter(|p| !p.trim().is_empty())
                .ok_or_else(|| EngineError::new(ErrorKind::InvalidInput, "SSH private key path is required"))?;
            let key = russh::keys::load_secret_key(expand_tilde(path), secret.filter(|p| !p.is_empty()))
                .map_err(|e| ssh_err(None, format!("cannot load SSH key {path}: {e} (wrong passphrase?)")))?;
            let hash = session.best_supported_rsa_hash().await.ok().flatten().flatten();
            session
                .authenticate_publickey(&s.username, PrivateKeyWithHashAlg::new(Arc::new(key), hash))
                .await
                .map_err(|e| ssh_err(None, format!("SSH key authentication failed: {e}")))?
                .success()
        }
        SshAuth::Agent => agent_auth(&mut session, &s.username).await?,
    };
    if !authed {
        return Err(EngineError {
            kind: ErrorKind::Ssh,
            code: Some("SSH_AUTH".into()),
            message: format!(
                "SSH server {}:{} rejected the credentials for user '{}'",
                s.host, s.port, s.username
            ),
        });
    }

    let listener = TcpListener::bind(("127.0.0.1", 0))
        .await
        .map_err(|e| EngineError::new(ErrorKind::Internal, format!("cannot open local tunnel port: {e}")))?;
    let local_addr = listener
        .local_addr()
        .map_err(|e| EngineError::new(ErrorKind::Internal, e.to_string()))?;
    let session = Arc::new(session);
    let closed = CancellationToken::new();
    let (sess, stop, host, port) = (session.clone(), closed.clone(), target_host.to_string(), target_port);
    tokio::spawn(async move {
        loop {
            let accepted = tokio::select! {
                _ = stop.cancelled() => break,
                a = listener.accept() => a,
            };
            let Ok((mut sock, peer)) = accepted else { continue };
            let (sess, stop, host) = (sess.clone(), stop.clone(), host.clone());
            tokio::spawn(async move {
                let ch = match sess
                    .channel_open_direct_tcpip(host, port as u32, peer.ip().to_string(), peer.port() as u32)
                    .await
                {
                    Ok(ch) => ch,
                    Err(e) => {
                        tracing::warn!("SSH direct-tcpip open failed: {e}");
                        return;
                    }
                };
                let mut stream = ch.into_stream();
                tokio::select! {
                    _ = stop.cancelled() => {}
                    _ = tokio::io::copy_bidirectional(&mut sock, &mut stream) => {}
                }
            });
        }
        let _ = sess.disconnect(russh::Disconnect::ByApplication, "closed", "en").await;
    });
    Ok(SshTunnel {
        local_addr,
        closed,
        _session: session,
    })
}

#[cfg(unix)]
async fn agent_auth(session: &mut Handle<Client>, user: &str) -> EngineResult<bool> {
    let mut agent = russh::keys::agent::client::AgentClient::connect_env()
        .await
        .map_err(|e| ssh_err(None, format!("ssh-agent not available (SSH_AUTH_SOCK): {e}")))?;
    let ids = agent
        .request_identities()
        .await
        .map_err(|e| ssh_err(None, format!("cannot list ssh-agent keys: {e}")))?;
    if ids.is_empty() {
        return Err(ssh_err(None, "ssh-agent holds no keys (run ssh-add)"));
    }
    let hash = session.best_supported_rsa_hash().await.ok().flatten().flatten();
    for id in ids {
        let key = match id {
            russh::keys::agent::AgentIdentity::PublicKey { key, .. } => key,
            _ => continue,
        };
        if let Ok(r) = session.authenticate_publickey_with(user, key, hash, &mut agent).await {
            if r.success() {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

#[cfg(not(unix))]
async fn agent_auth(_session: &mut Handle<Client>, _user: &str) -> EngineResult<bool> {
    Err(EngineError::new(
        ErrorKind::Unsupported,
        "ssh-agent authentication is not supported on this platform yet; use a key file",
    ))
}
