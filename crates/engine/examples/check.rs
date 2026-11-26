//! Connection check using the real engine, always in read-only mode.
//! Usage: cargo run -p kh-engine --example check -- redis://127.0.0.1:6380
use kh_engine::conn::diagnose;
use kh_engine::manager::ExecRequest;
use kh_engine::profile::{ConnectionProfile, Resp, Secrets};
use kh_engine::value::{Arg, RValue};
use kh_engine::Engine;

#[tokio::main]
async fn main() {
    let uri = std::env::args().nth(1).expect("usage: check <redis-uri>");
    let (mut p, password) = ConnectionProfile::from_uri("check", &uri).expect("invalid URI");
    p.read_only = true;
    p.resp = Resp::Resp3;
    let secrets = Secrets {
        password,
        ..Default::default()
    };
    let engine = Engine::new();

    for d in diagnose(&p, &secrets, &engine.known_hosts()).await {
        println!(
            "{:<10} {:<5} {:>8.1} ms  {}",
            format!("{:?}", d.step),
            if d.ok { "ok" } else { "FAIL" },
            d.ms,
            d.detail
        );
    }
    let info = match engine.connect(p, secrets).await {
        Ok(i) => i,
        Err(e) => return println!("connect failed: {e}"),
    };
    let s = &info.server;
    println!(
        "server     {} {} · mode {} · role {} · dbs {} · RESP3 {}",
        s.server_name.as_deref().unwrap_or("redis"),
        s.version.as_deref().unwrap_or("?"),
        s.mode.as_deref().unwrap_or("?"),
        s.role.as_deref().unwrap_or("?"),
        s.databases.map_or("?".into(), |d| d.to_string()),
        s.resp3
    );
    for w in &s.warnings {
        println!("warning    {w}");
    }
    for cmd in [vec!["DBSIZE"], vec!["SET", "kh:readonly-probe", "x"]] {
        let r = engine
            .exec(ExecRequest {
                request_id: uuid::Uuid::new_v4().to_string(),
                connection_id: info.connection_id.clone(),
                db: None,
                args: cmd.iter().map(|a| Arg::Text { text: (*a).into() }).collect(),
                timeout_ms: None,
                target: None,
            })
            .await;
        match r {
            Ok(r) => println!(
                "{:<10} {}",
                cmd.join(" "),
                match r.value {
                    RValue::Int { v } => v,
                    other => format!("{other:?}"),
                }
            ),
            Err(e) => println!("{:<10} blocked/failed: {:?} — {}", cmd.join(" "), e.kind, e.message),
        }
    }
}
