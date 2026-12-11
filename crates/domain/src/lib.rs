//! KeyHarbor domain model. Plain data and rules shared by every store adapter
//! and by the desktop app; nothing here talks to a store or to the network.

pub mod bulk;
pub mod capabilities;
pub mod catalog;
pub mod classification;
pub mod command;
pub mod encoding;
pub mod error;
pub mod keyspace;
pub mod monitor;
pub mod parser;
pub mod profile;
pub mod pubsub;
pub mod raw;
pub mod secrets;
pub mod session;
pub mod snapshot;
pub mod topology;
pub mod value;

pub use error::{EngineError, EngineResult, ErrorKind};
