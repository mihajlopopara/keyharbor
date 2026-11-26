//! TLS / mTLS integration tests against the `redis-tls` fixture.
//! Server cert is issued for `redis-tls.test` by a throwaway test CA, while the
//! container is reached as `redis-tls` — so SNI/hostname handling is exercised.

use kh_engine::manager::{install_crypto_provider, ExecRequest};
use kh_engine::profile::{ConnectionProfile, Secrets};
use kh_engine::value::Arg;
use kh_engine::{Engine, ErrorKind};

struct Fx {
    host: String,
    dir: String,
    tls_port: u16,
    mtls_port: u16,
}

fn fx() -> Option<Fx> {
    match (std::env::var("KH_TEST_TLS_HOST"), std::env::var("KH_TEST_TLS_DIR")) {
        (Ok(host), Ok(dir)) => {
            let port =
                |var: &str, default: u16| std::env::var(var).ok().and_then(|p| p.parse().ok()).unwrap_or(default);
            Some(Fx {
                host,
                dir,
                tls_port: port("KH_TEST_TLS_PORT", 6379),
                mtls_port: port("KH_TEST_MTLS_PORT", 6380),
            })
        }
        _ => {
            assert!(
                std::env::var("KH_REQUIRE_INTEGRATION").is_err(),
                "TLS fixture env missing"
            );
            eprintln!("skipping: TLS fixture env not set");
            None
        }
    }
}

fn base(fx: &Fx, port: u16) -> ConnectionProfile {
    let mut p = ConnectionProfile::new_tcp("tls", &fx.host, port);
    p.tls.enabled = true;
    p.tls.verify = true;
    p.tls.server_name = Some("redis-tls.test".into());
    p.tls.ca_cert_path = Some(format!("{}/ca.crt", fx.dir));
    p.timeouts.connect_ms = 3000;
    p
}

async fn ping(e: &Engine, p: ConnectionProfile) -> Result<(), kh_engine::EngineError> {
    let c = e.connect(p, Secrets::default()).await?.connection_id;
    e.exec(ExecRequest {
        request_id: uuid::Uuid::new_v4().to_string(),
        connection_id: c,
        db: None,
        args: vec![Arg::Text { text: "PING".into() }],
        timeout_ms: None,
        target: None,
    })
    .await
    .map(|_| ())
}

#[tokio::test]
async fn verified_tls_with_custom_ca_and_sni() {
    let Some(fx) = fx() else { return };
    let e = Engine::new();
    ping(&e, base(&fx, fx.tls_port))
        .await
        .expect("TLS with custom CA + SNI must work");
}

#[tokio::test]
async fn hostname_mismatch_is_rejected() {
    let Some(fx) = fx() else { return };
    let e = Engine::new();
    let mut p = base(&fx, fx.tls_port);
    p.tls.server_name = None; // cert is for redis-tls.test, we dial redis-tls
    let err = ping(&e, p).await.unwrap_err();
    assert_eq!(err.kind, ErrorKind::Tls, "{err:?}");
}

#[tokio::test]
async fn unknown_ca_is_rejected() {
    let Some(fx) = fx() else { return };
    let e = Engine::new();
    let mut p = base(&fx, fx.tls_port);
    p.tls.ca_cert_path = Some(format!("{}/other-ca.crt", fx.dir));
    let err = ping(&e, p).await.unwrap_err();
    assert_eq!(err.kind, ErrorKind::Tls, "{err:?}");
}

#[tokio::test]
async fn system_roots_reject_test_ca() {
    let Some(fx) = fx() else { return };
    let e = Engine::new();
    let mut p = base(&fx, fx.tls_port);
    p.tls.ca_cert_path = None;
    let err = ping(&e, p).await.unwrap_err();
    assert_eq!(err.kind, ErrorKind::Tls, "{err:?}");
}

#[tokio::test]
async fn verification_off_requires_explicit_setting() {
    let Some(fx) = fx() else { return };
    let e = Engine::new();
    let mut p = base(&fx, fx.tls_port);
    p.tls.ca_cert_path = None;
    p.tls.server_name = None;
    p.tls.verify = false;
    ping(&e, p).await.expect("explicitly insecure TLS should connect");
}

#[tokio::test]
async fn mtls_requires_client_certificate() {
    let Some(fx) = fx() else { return };
    install_crypto_provider();
    let e = Engine::new();
    let without = ping(&e, base(&fx, fx.mtls_port)).await.unwrap_err();
    assert!(
        matches!(
            without.kind,
            ErrorKind::Tls | ErrorKind::Network | ErrorKind::OutcomeUnknown
        ),
        "{without:?}"
    );

    let mut p = base(&fx, fx.mtls_port);
    p.tls.client_cert_path = Some(format!("{}/client.crt", fx.dir));
    p.tls.client_key_path = Some(format!("{}/client.key", fx.dir));
    ping(&e, p).await.expect("mTLS with client cert must work");
}

#[tokio::test]
async fn half_configured_client_cert_is_an_input_error() {
    let Some(fx) = fx() else { return };
    let e = Engine::new();
    let mut p = base(&fx, fx.mtls_port);
    p.tls.client_cert_path = Some(format!("{}/client.crt", fx.dir));
    let err = ping(&e, p).await.unwrap_err();
    assert_eq!(err.kind, ErrorKind::Tls);
    assert!(err.message.contains("together"), "{err:?}");
}
