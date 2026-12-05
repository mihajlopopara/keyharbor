//! KeyHarbor application layer. Store-neutral orchestration used by every
//! store adapter; it depends on the domain model only.

pub mod activity;
pub mod app;
pub mod ops;
pub mod ports;

pub use app::App;
