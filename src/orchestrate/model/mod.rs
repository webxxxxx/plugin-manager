//! The static flow model: pure data, no registry and no clock.

pub mod cron;
pub mod expr;
pub mod fanin;
pub mod flow;
pub mod run;
pub mod step;

pub use expr::Expr;
pub use fanin::Join;
pub use flow::{Entry, Flow, FlowTrigger, Limits, Notify, RecoveryPolicy, Retention, TriggerSpec};
pub use run::{RunRecord, RunState};
pub use step::{Fold, Loop, OnError, Repeat, RetryPolicy, Step, Stream, StreamMode, Target};
