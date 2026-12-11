//! KeyHarbor adapter for Redis and stores that speak its protocol (RESP).
//! Everything that talks to such a store lives here and is testable without
//! Tauri; it implements the ports of kh-app (see `driver`).

pub mod activity;
pub mod bulk;
pub mod catalog;
pub mod commands;
pub mod conn;
pub mod console;
pub mod driver;
pub mod error;
pub mod key_commands;
pub mod keyspace;
pub mod manager;
pub mod monitor;
pub mod pipe;
pub mod pubsub;
pub mod slot;
pub mod snapshot;
pub mod topology;
pub mod value;

pub use kh_domain::{command, encoding, parser, profile};
pub use kh_transport::ssh;

pub use error::{EngineError, EngineResult, ErrorKind};
pub use manager::Engine;
