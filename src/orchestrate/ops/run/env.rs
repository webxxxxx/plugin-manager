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

/// The static bounds from 490 §4. They guard one run, not the definition.
pub(super) const MAX_RUN_STEPS: u32 = 1024;
pub(super) const MAX_RUN_BYTES: usize = 8 * 1024 * 1024;
pub(super) const PREVIEW_BYTES: usize = 8 * 1024;
pub(super) const MAX_LOOP_FAILURES: usize = 32;

pub(crate) struct RunEnv<'a> {
    pub store: &'a FileStore,
    pub checkpoints: &'a CheckpointStore,
    pub log: &'a mut Option<LogSink>,
    pub done: Sender<StepDone>,
    pub events: SyncSender<StepEventMsg>,
    /// Bytes currently in the engine's event queue; the sink's byte budget.
    pub queue_bytes: Arc<AtomicUsize>,
}

/// What `advance` decided for the engine.
pub(crate) enum RunEnd {
    Continue,
    Finished(Result<Reply, Failure>),
}
