//! SSH tunnel tests against the `redis-ssh` bastion fixture (Alpine OpenSSH),
//! which reaches `redis-standalone` / `redis-tls` by service name.
use std::time::Duration;

use kh_engine::manager::ExecRequest;
use kh_engine::profile::{ConnectionProfile, Secrets, SshAuth};
use kh_engine::value::{Arg, RValue};
use kh_engine::{Engine, ErrorKind};

struct Fx {
    host: String,
    port: u16,
    keys: String,
    target: String,
}

fn fx() -> Option<Fx> {
    match (
        std::env::var("KH_TEST_SSH_HOST"),
        std::env::var("KH_TEST_SSH_KEYS"),
        std::env::var("KH_TEST_SSH_TARGET"),
    ) {
        (Ok(host), Ok(keys), Ok(target)) => Some(Fx {
            host,
            port: std::env::var("KH_TEST_SSH_PORT")
                .ok()
                .and_then(|p| p.parse().ok())
                .unwrap_or(22),
            keys,
            target,
        }),
        _ => {
            assert!(
                std::env::var("KH_REQUIRE_INTEGRATION").is_err(),
                "SSH fixture env missing"
            );
            eprintln!("skipping: SSH fixture env not set");
            None
        }
    }
}

fn rid() -> String {
    uuid::Uuid::new_v4().to_string()
}

fn engine() -> Engine {
    let e = Engine::new();
    // Fresh, isolated known_hosts per test; never the user's file.
    e.set_known_hosts_file(std::env::temp_dir().join(format!("kh-known-{}", rid())));
    e
}

fn profile(fx: &Fx, auth: SshAuth) -> ConnectionProfile {
    let mut p = ConnectionProfile::new_tcp("via-ssh", &fx.target, 6379);
    p.ssh.enabled = true;
    p.ssh.host = fx.host.clone();
    p.ssh.port = fx.port;
    p.ssh.username = "kh".into();
    p.ssh.auth = auth;
    p.timeouts.connect_ms = 5000;
    p
}

fn secrets(ssh: &str, accept: Option<String>) -> Secrets {
    Secrets {
        ssh_secret: Some(ssh.into()),
        ssh_accept_host_key: accept,
        ..Default::default()
    }
}

/// First connect fails with the fingerprint; confirming it connects and stores it.
async fn trust(e: &Engine, fx: &Fx) -> String {
    let err = e
        .connect(profile(fx, SshAuth::Password), secrets("kh-ssh-pass", None))
        .await
        .unwrap_err();
    assert_eq!(
        (err.kind, err.code.as_deref()),
        (ErrorKind::Ssh, Some("SSH_UNKNOWN_HOST")),
        "{err:?}"
    );
    let fp = err
        .message
        .split_whitespace()
        .find(|w| w.starts_with("SHA256:"))
        .unwrap()
        .trim_end_matches('.')
        .to_string();
    e.connect(profile(fx, SshAuth::Password), secrets("kh-ssh-pass", Some(fp.clone())))
        .await
        .unwrap();
    fp
}

async fn run(e: &Engine, c: &str, cmd: &str) -> RValue {
    e.exec(ExecRequest {
        request_id: rid(),
        connection_id: c.into(),
        db: Some(6),
        args: cmd.split(' ').map(|s| Arg::Text { text: s.into() }).collect(),
        timeout_ms: None,
        target: None,
    })
    .await
    .unwrap()
    .value
}

#[tokio::test]
async fn unknown_host_then_trusted_and_remembered() {
    let Some(fx) = fx() else { return };
    let e = engine();
    trust(&e, &fx).await;
    // Remembered: connects without confirmation now.
    let info = e
        .connect(profile(&fx, SshAuth::Password), secrets("kh-ssh-pass", None))
        .await
        .unwrap();
    let k = format!("kh:test:ssh:{}", rid());
    run(&e, &info.connection_id, &format!("SET {k} through-the-tunnel")).await;
    let v = run(&e, &info.connection_id, &format!("GET {k}")).await;
    assert!(matches!(v, RValue::Bulk { .. }), "{v:?}");
    run(&e, &info.connection_id, &format!("DEL {k}")).await;
}

#[tokio::test]
async fn wrong_fingerprint_confirmation_is_not_trusted() {
    let Some(fx) = fx() else { return };
    let e = engine();
    let err = e
        .connect(
            profile(&fx, SshAuth::Password),
            secrets("kh-ssh-pass", Some("SHA256:not-the-real-one".into())),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code.as_deref(), Some("SSH_UNKNOWN_HOST"));
}

#[tokio::test]
async fn changed_host_key_aborts() {
    let Some(fx) = fx() else { return };
    let e = Engine::new();
    let file = std::env::temp_dir().join(format!("kh-known-{}", rid()));
    // Record a different (random) ed25519 key for this host.
    let other = std::fs::read_to_string(format!("{}/id_plain.pub", fx.keys)).unwrap();
    let key = other.split_whitespace().take(2).collect::<Vec<_>>().join(" ");
    let host_entry = if fx.port == 22 {
        fx.host.clone()
    } else {
        format!("[{}]:{}", fx.host, fx.port)
    };
    std::fs::write(&file, format!("{host_entry} {key}\n")).unwrap();
    e.set_known_hosts_file(file);
    let err = e
        .connect(profile(&fx, SshAuth::Password), secrets("kh-ssh-pass", None))
        .await
        .unwrap_err();
    assert_eq!(
        (err.kind, err.code.as_deref()),
        (ErrorKind::Ssh, Some("SSH_HOST_KEY_CHANGED")),
        "{err:?}"
    );
}

#[tokio::test]
async fn password_and_key_authentication() {
    let Some(fx) = fx() else { return };
    let e = engine();
    let fp = trust(&e, &fx).await;
    let _ = fp;

    let err = e
        .connect(profile(&fx, SshAuth::Password), secrets("wrong", None))
        .await
        .unwrap_err();
    assert_eq!(
        (err.kind, err.code.as_deref()),
        (ErrorKind::Ssh, Some("SSH_AUTH")),
        "{err:?}"
    );

    let mut p = profile(&fx, SshAuth::Key);
    p.ssh.key_path = Some(format!("{}/id_plain", fx.keys));
    assert!(e.connect(p, secrets("", None)).await.is_ok(), "plain key");

    let mut p = profile(&fx, SshAuth::Key);
    p.ssh.key_path = Some(format!("{}/id_pass", fx.keys));
    assert!(
        e.connect(p.clone(), secrets("kh-key-pass", None)).await.is_ok(),
        "passphrase key"
    );
    let err = e.connect(p, secrets("bad-pass", None)).await.unwrap_err();
    assert_eq!(err.kind, ErrorKind::Ssh, "{err:?}");
}

#[cfg(unix)]
#[tokio::test]
async fn agent_authentication() {
    let Some(fx) = fx() else { return };
    let sock = std::env::temp_dir().join(format!("kh-agent-{}.sock", &rid()[..8]));
    /// Kills the agent however the test ends, so it never outlives the run.
    struct KillOnDrop(std::process::Child);
    impl Drop for KillOnDrop {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let _agent = KillOnDrop(
        std::process::Command::new("ssh-agent")
            .arg("-D")
            .arg("-a")
            .arg(&sock)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("ssh-agent"),
    );
    for _ in 0..50 {
        if sock.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let ok = std::process::Command::new("ssh-add")
        .arg(format!("{}/id_plain", fx.keys))
        .env("SSH_AUTH_SOCK", &sock)
        .status()
        .unwrap()
        .success();
    assert!(ok, "ssh-add");
    // SAFETY: only this test reads SSH_AUTH_SOCK.
    unsafe { std::env::set_var("SSH_AUTH_SOCK", &sock) };
    let e = engine();
    trust(&e, &fx).await;
    let r = e.connect(profile(&fx, SshAuth::Agent), secrets("", None)).await;
    assert!(r.is_ok(), "{r:?}");
}

#[tokio::test]
async fn console_and_pubsub_go_through_the_tunnel_and_close_with_it() {
    let Some(fx) = fx() else { return };
    let e = engine();
    trust(&e, &fx).await;
    let c = e
        .connect(profile(&fx, SshAuth::Password), secrets("kh-ssh-pass", None))
        .await
        .unwrap()
        .connection_id;

    let con = e.console_open(&c, Some(6), None).await.unwrap().console_id;
    for cmd in ["MULTI", "PING", "EXEC"] {
        let (r, _) = e.console_exec(&con, &rid(), vec![cmd.as_bytes().to_vec()], None).await;
        r.unwrap();
    }

    let ps = e.pubsub_open(&c, None).await.unwrap();
    let ch = format!("kh-ssh-{}", rid());
    e.pubsub_subscribe(&ps, vec![ch.clone().into_bytes()], vec![], true)
        .await
        .unwrap();
    run(&e, &c, &format!("PUBLISH {ch} via-ssh")).await;
    let mut got = false;
    for _ in 0..50 {
        if e.pubsub_poll(&ps, 0.0, 100)
            .unwrap()
            .messages
            .iter()
            .any(|m| m.kind == "message")
        {
            got = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(got, "Pub/Sub message through the tunnel");

    assert!(e.disconnect(&c));
    let err = e
        .exec(ExecRequest {
            request_id: rid(),
            connection_id: c,
            db: None,
            args: vec![Arg::Text { text: "PING".into() }],
            timeout_ms: None,
            target: None,
        })
        .await
        .unwrap_err();
    assert_eq!(err.kind, ErrorKind::NotConnected);
}

#[tokio::test]
async fn tls_through_the_tunnel_keeps_hostname_verification() {
    let Some(fx) = fx() else { return };
    let Ok(tls_dir) = std::env::var("KH_TEST_TLS_DIR") else {
        return;
    };
    let e = engine();
    trust(&e, &fx).await;
    let mut p = profile(&fx, SshAuth::Password);
    p.endpoint = kh_engine::profile::Endpoint::Tcp {
        host: "redis-tls".into(),
        port: 6379,
    };
    p.tls.enabled = true;
    p.tls.verify = true;
    p.tls.ca_cert_path = Some(format!("{tls_dir}/ca.crt"));
    p.tls.server_name = Some("redis-tls.test".into());
    let c = e
        .connect(p.clone(), secrets("kh-ssh-pass", None))
        .await
        .expect("TLS via SSH with SNI")
        .connection_id;
    assert!(matches!(run(&e, &c, "PING").await, RValue::Simple { .. }));
    // Without the right server name, verification must still fail through the tunnel.
    p.tls.server_name = None;
    let err = e.connect(p, secrets("kh-ssh-pass", None)).await.unwrap_err();
    assert_eq!(err.kind, ErrorKind::Tls, "{err:?}");
}
