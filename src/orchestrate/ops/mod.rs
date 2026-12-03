//! The executor side of orchestration: value evaluation, run records, the
//! scheduler and the composite carrier (#498).
//!
//! Everything here depends on `kernel` and `platform` only. Step calls go
//! through the `StepCalls` seam, whose implementation lives in `daemon` so the
//! orchestrate domain never imports supervise (no module cycle).

pub mod calls;
pub mod engine;
pub mod eval;
mod notify;
pub mod run;
pub mod store;
