//! The executor's two seams: how a step reaches a service, and the facts it
//! needs from that service's contract.
//!
//! The implementation lives in `daemon` (it owns the supervisor), so the
//! orchestrate domain never imports supervise — that would close a module cycle
//! with the loader, which already calls into orchestrate.

use std::time::Duration;

use serde_json::Value;

use crate::kernel::contract::{CancelToken, ReplySink};
use crate::kernel::failure::Failure;

/// Contract facts for one step target. The engine reads them at dispatch and
/// keeps them for the retry decision.
#[derive(Clone, Copy, Debug)]
pub struct TargetFacts {
    pub effect: crate::kernel::contract::Effect,
    pub idempotent: bool,
    pub default_timeout: Duration,
}

/// A step was accepted by the carrier; the completion arrives through the sink.
pub trait StepCalls {
    /// `None` means the target service/capability disappeared (reload/removal).
    fn target(&self, service: &str, capability: &str) -> Option<TargetFacts>;
    /// The flow service's current binding, to detect a definition change before
    /// a queued run starts.
    fn binding(&self, service: &str) -> Option<Value>;
    /// Submit one step call. `Err` is a failure that never reached the carrier.
    fn invoke(
        &mut self,
        service: &str,
        capability: &str,
        arguments: Value,
        timeout: Duration,
        done: ReplySink,
    ) -> Result<CancelToken, Failure>;
}

/// One step completion, sent from the sink into the engine's queue.
pub struct StepDone {
    pub run: String,
    pub step: String,
    pub attempt: u32,
    pub outcome: Result<Value, Failure>,
}
