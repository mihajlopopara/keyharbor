//! KeyHarbor Redis engine. Everything that talks to Redis lives here and is
//! testable without Tauri.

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
pub mod pubsub;
pub mod slot;
pub mod snapshot;
pub mod ssh;
pub mod topology;
pub mod value;

pub use kh_domain::{command, encoding, parser, profile};

pub use error::{EngineError, EngineResult, ErrorKind};
pub use manager::Engine;
