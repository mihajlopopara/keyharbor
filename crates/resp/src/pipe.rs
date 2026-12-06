//! The transport under RESP logic: something that runs commands in order and
//! returns their replies. Key browsing and key commands are written against
//! it, so the same code serves a Redis connection and stores reached another
//! way (Upstash over HTTP).

use async_trait::async_trait;
/// The reply type pipes return (redis-rs's), for adapters that build replies.
pub use redis::Value as RespValue;
use redis::Value;

use crate::error::{EngineError, EngineResult};
use crate::manager::Engine;
use crate::slot::key_slot;
use crate::topology::PipelineRoute;

#[async_trait]
pub trait RespPipe: Send + Sync {
    /// Runs `cmds` in order: one reply or error per command, and the time
    /// taken in milliseconds. `key`: the key every command is about, when
    /// there is one (a Cluster routes by it). `Err` only when nothing could
    /// be sent or no reply arrived.
    async fn send(
        &self,
        request_id: &str,
        db: Option<u32>,
        cmds: &[Vec<Vec<u8>>],
        key: Option<&[u8]>,
    ) -> EngineResult<(Vec<Result<Value, EngineError>>, f64)>;
}

/// An open engine session as a pipe.
pub struct SessionPipe<'a> {
    pub engine: &'a Engine,
    pub connection_id: &'a str,
}

#[async_trait]
impl RespPipe for SessionPipe<'_> {
    async fn send(
        &self,
        request_id: &str,
        db: Option<u32>,
        cmds: &[Vec<Vec<u8>>],
        key: Option<&[u8]>,
    ) -> EngineResult<(Vec<Result<Value, EngineError>>, f64)> {
        let route = match key {
            Some(k) => PipelineRoute::Slot(key_slot(k)),
            None => PipelineRoute::Auto,
        };
        self.engine
            .pipeline_raw_routed(request_id, self.connection_id, db, cmds, None, route)
            .await
    }
}
