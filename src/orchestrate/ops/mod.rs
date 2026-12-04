//! The executor side of orchestration: value evaluation, run records, the
//! scheduler and the composite carrier (#498).
//!
//! Everything here depends on `kernel` and `platform` only. Step calls go
//! through the `StepCalls` seam, whose implementation lives in `daemon` so the
//! orchestrate domain never imports supervise (no module cycle).

use crate::platform::clock::iso8601;
use crate::platform::log::LogSink;

pub mod calls;
pub mod checkpoint;
pub mod engine;
pub mod eval;
mod notify;
pub mod resume;
pub mod run;
pub mod store;

/// One flows.log line: ISO stamp plus the engine's message. Steps, the engine
/// and completion notifications share this spelling.
pub(super) fn log_line(log: &mut Option<LogSink>, epoch_ms: u64, message: &str) {
    if let Some(sink) = log.as_mut() {
        let _ = sink.line(&format!("{} {}", iso8601(epoch_ms), message));
    }
}
