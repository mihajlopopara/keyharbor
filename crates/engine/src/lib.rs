//! KeyHarbor Redis engine. Everything that talks to Redis lives here and is
//! testable without Tauri.

pub mod activity;
pub mod bulk;
pub mod catalog;
pub mod commands;
pub mod conn;
pub mod console;
pub mod encoding;
pub mod error;
pub mod keyspace;
pub mod manager;
pub mod parser;
pub mod profile;
pub mod pubsub;
pub mod slot;
pub mod snapshot;
pub mod ssh;
pub mod topology;
pub mod value;

pub use error::{EngineError, EngineResult, ErrorKind};
pub use manager::Engine;
