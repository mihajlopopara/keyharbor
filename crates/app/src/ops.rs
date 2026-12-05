//! Registry of running operations, so a request can be cancelled by id and
//! everything on a connection can be cancelled when it closes.

use std::collections::HashMap;
use std::sync::Mutex;

use kh_domain::error::{EngineError, EngineResult, ErrorKind};
use tokio_util::sync::CancellationToken;

struct OpHandle {
    connection_id: String,
    token: CancellationToken,
}

#[derive(Default)]
pub struct OpRegistry {
    ops: Mutex<HashMap<String, OpHandle>>,
}

/// Removes the op from the registry however the request ends.
pub struct OpGuard<'a> {
    registry: &'a OpRegistry,
    id: String,
}

impl Drop for OpGuard<'_> {
    fn drop(&mut self) {
        self.registry.ops.lock().unwrap().remove(&self.id);
    }
}

impl OpRegistry {
    /// Registers `request_id` until the returned guard is dropped. Ids must be
    /// unique while running.
    pub fn register(
        &self,
        request_id: &str,
        connection_id: &str,
        token: CancellationToken,
    ) -> EngineResult<OpGuard<'_>> {
        let mut ops = self.ops.lock().unwrap();
        if ops.contains_key(request_id) {
            return Err(EngineError::new(
                ErrorKind::InvalidInput,
                format!("duplicate request id '{request_id}'"),
            ));
        }
        ops.insert(
            request_id.to_string(),
            OpHandle {
                connection_id: connection_id.to_string(),
                token,
            },
        );
        Ok(OpGuard {
            registry: self,
            id: request_id.to_string(),
        })
    }

    /// Request cancellation of `request_id` and of its per-line operations
    /// (`request_id#0`, `#1`, …). Cancelling does NOT prove the server didn't
    /// execute it.
    pub fn cancel(&self, request_id: &str) -> bool {
        let prefix = format!("{request_id}#");
        let mut hit = false;
        for (id, op) in self.ops.lock().unwrap().iter() {
            if id == request_id || id.starts_with(&prefix) {
                op.token.cancel();
                hit = true;
            }
        }
        hit
    }

    /// Cancels every operation running on `connection_id`.
    pub fn cancel_connection(&self, connection_id: &str) {
        for op in self.ops.lock().unwrap().values() {
            if op.connection_id == connection_id {
                op.token.cancel();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancel_reaches_children_and_guard_unregisters() {
        let reg = OpRegistry::default();
        let (parent, child, other) = (
            CancellationToken::new(),
            CancellationToken::new(),
            CancellationToken::new(),
        );
        let _p = reg.register("r1", "c", parent.clone()).unwrap();
        let g = reg.register("r1#0", "c", child.clone()).unwrap();
        let _o = reg.register("r10", "c", other.clone()).unwrap();
        assert!(
            reg.register("r1", "c", CancellationToken::new()).is_err(),
            "duplicate id"
        );
        assert!(reg.cancel("r1"));
        assert!(parent.is_cancelled() && child.is_cancelled());
        assert!(!other.is_cancelled(), "r10 is not a child of r1");
        drop(g);
        assert!(
            reg.register("r1#0", "c", CancellationToken::new()).is_ok(),
            "guard removed the id"
        );
        assert!(!reg.cancel("missing"));
    }

    #[test]
    fn closing_a_connection_cancels_only_its_ops() {
        let reg = OpRegistry::default();
        let (a, b) = (CancellationToken::new(), CancellationToken::new());
        let _a = reg.register("x", "c1", a.clone()).unwrap();
        let _b = reg.register("y", "c2", b.clone()).unwrap();
        reg.cancel_connection("c1");
        assert!(a.is_cancelled() && !b.is_cancelled());
    }
}
