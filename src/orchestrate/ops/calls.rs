//! The executor's two seams: how a step reaches a service, and the facts it
//! needs from that service's contract.
//!
//! The implementation lives in `daemon` (it owns the supervisor), so the
//! orchestrate domain never imports supervise — that would close a module cycle
//! with the loader, which already calls into orchestrate.

use std::time::Duration;

use serde_json::Value;

use crate::kernel::contract::{CancelToken, EventSink, ReplySink};
use crate::kernel::failure::{Class, Failure, Rejection, Retry};

/// Contract facts for one step target. The engine reads them at dispatch and
/// keeps them for the retry decision.
#[derive(Clone, Copy, Debug)]
pub struct TargetFacts {
    pub effect: crate::kernel::contract::Effect,
    pub idempotent: bool,
    pub default_timeout: Duration,
}

/// Why a call never reached the carrier. A `Rejected` invocation was not
/// attempted, so a notification records its code instead of a failure class.
pub enum CallError {
    Rejected(Rejection),
    Failure(Failure),
}

impl CallError {
    /// The step boundary's view: a rejection is a permanent implementation
    /// failure, exactly the shape the daemon used to build at the seam.
    pub fn into_failure(self) -> Failure {
        match self {
            CallError::Failure(failure) => failure,
            CallError::Rejected(rejection) => Failure::new(
                Class::ImplementationError,
                Retry::Never,
                format!("target rejected the step: {}", rejection.as_str()),
            ),
        }
    }
}

/// A step was accepted by the carrier; the completion arrives through the sink.
pub trait StepCalls {
    /// `None` means the target service/capability disappeared (reload/removal).
    fn target(&self, service: &str, capability: &str) -> Option<TargetFacts>;
    /// The flow service's current binding, to detect a definition change before
    /// a queued run starts.
    fn binding(&self, service: &str) -> Option<Value>;
    /// Submit one call. `Err` never reached the carrier. `events` is `Some` for
    /// a flow step: the carrier must deliver events there instead of a
    /// control-channel reply.
    fn invoke(
        &mut self,
        service: &str,
        capability: &str,
        arguments: Value,
        timeout: Duration,
        events: Option<EventSink>,
        done: ReplySink,
    ) -> Result<CancelToken, CallError>;
}

/// One step completion, sent from the sink into the engine's queue.
pub struct StepDone {
    pub run: String,
    pub step: String,
    pub attempt: u32,
    pub outcome: Result<Value, Failure>,
}
