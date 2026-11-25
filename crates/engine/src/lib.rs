//! KeyHarbor Redis engine. Everything that talks to Redis lives here and is
//! testable without Tauri.

pub mod catalog;
pub mod conn;
pub mod encoding;
pub mod error;
pub mod manager;
pub mod parser;
pub mod profile;
pub mod slot;
pub mod value;

pub use error::{EngineError, EngineResult, ErrorKind};
pub use manager::Engine;
