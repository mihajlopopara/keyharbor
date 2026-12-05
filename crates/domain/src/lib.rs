//! KeyHarbor domain model. Plain data and rules shared by every store adapter
//! and by the desktop app; nothing here talks to a store or to the network.

pub mod bulk;
pub mod command;
pub mod encoding;
pub mod error;
pub mod keyspace;
pub mod parser;
pub mod profile;
pub mod snapshot;
pub mod value;

pub use error::{EngineError, EngineResult, ErrorKind};
