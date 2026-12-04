//! The run call environment and terminal outcome (#518 split).

use std::sync::atomic::AtomicUsize;
use std::sync::mpsc::{Sender, SyncSender};
use std::sync::Arc;

use crate::kernel::contract::Reply;
use crate::kernel::failure::Failure;
use crate::orchestrate::ops::calls::{StepDone, StepEventMsg};
use crate::orchestrate::ops::checkpoint::CheckpointStore;
use crate::orchestrate::ops::store::FileStore;
use crate::platform::log::LogSink;

/// The static bounds from 490 §4. They guard one record, not the definition.
pub(super) const PREVIEW_BYTES: usize = 8 * 1024;
pub(super) const MAX_LOOP_FAILURES: usize = 32;

/// One run's own budgets, copied from the boot settings (#578). The defaults
/// mirror 490's table (1024 calls, 8 MiB); `flow_max_run_secs = 0` disables the
/// wall-clock limit.
#[derive(Clone, Copy, Debug)]
pub(crate) struct RunBudget {
    pub max_steps: u32,
    pub max_bytes: usize,
    /// `None` when the wall-clock limit is off.
    pub timeout: Option<std::time::Duration>,
}

impl Default for RunBudget {
    fn default() -> RunBudget {
        RunBudget {
            max_steps: 1024,
            max_bytes: 8 * 1024 * 1024,
            timeout: None,
        }
    }
}

pub(crate) struct RunEnv<'a> {
    pub store: &'a FileStore,
    pub checkpoints: &'a CheckpointStore,
    pub log: &'a mut Option<LogSink>,
    pub done: Sender<StepDone>,
    pub events: SyncSender<StepEventMsg>,
    /// Bytes currently in the engine's event queue; the sink's byte budget.
    pub queue_bytes: Arc<AtomicUsize>,
    /// This run's step/byte/wall-clock budgets (#578).
    pub budget: RunBudget,
}

/// What `advance` decided for the engine.
pub(crate) enum RunEnd {
    Continue,
    Finished(Result<Reply, Failure>),
}
