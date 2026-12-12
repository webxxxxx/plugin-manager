//! Per-service concurrency lane for hook calls.
//!
//! Every hook call is already one short-lived process; what this lane decides is
//! how many of those processes may exist at once for one package, and what a
//! call does when the lane is full.
//!
//! - `concurrent` (the default) allows up to [`PARALLEL`] in flight; the next
//!   one is refused with `Busy` (backpressure, not a queue).
//! - `concurrent: false` allows one; the rest wait in a bounded FIFO
//!   (`SERIAL_QUEUE` deep) and run in turn. This is the shape a package declares
//!   when its hook processes share files or configuration and must not overlap.
//!
//! A queue entry is a [`HookTask`] whose caller budget started when the task was
//! built: waiting in the lane counts against the caller's timeout, and a task
//! that is already past its deadline answers `Timeout` without spawning. The
//! lane never holds a pool worker while it waits: the next task is launched only
//! when the previous one answers.
//!
//! The completion is observed by wrapping the task's reply sink. The wrapper
//! holds a [`Weak`] reference, so a dropped lane does not keep itself alive
//! through its own queued tasks.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, Weak};

use crate::supervise::ops::slot::HookTask;

/// How many hook processes one package may have in flight by default.
///
/// Four is the historical hook ceiling (#342's `MAX_HOOK_CALLS`); keeping it
/// here means a tool-only package and a stopped service share one number.
pub(crate) const PARALLEL: usize = 4;

/// How many calls a `concurrent: false` package may have waiting in turn.
pub(crate) const SERIAL_QUEUE: usize = 16;

/// A lane that is at its limit and has no room to queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Full;

struct LaneState {
    running: usize,
    waiting: VecDeque<HookTask>,
}

/// The launcher owns the "where does a task run" decision: a slot spawns a
/// short-lived thread, a tool-only package hands the task to the daemon's
/// blocking pool. The lane only counts and orders.
type Launch = Box<dyn Fn(HookTask) + Send + Sync>;

pub(crate) struct HookLane {
    state: Mutex<LaneState>,
    max: usize,
    queue: usize,
    launch: Launch,
}

impl HookLane {
    pub(crate) fn new(
        max: usize,
        queue: usize,
        launch: impl Fn(HookTask) + Send + Sync + 'static,
    ) -> Arc<HookLane> {
        Arc::new(HookLane {
            state: Mutex::new(LaneState {
                running: 0,
                waiting: VecDeque::new(),
            }),
            max: max.max(1),
            queue,
            launch: Box::new(launch),
        })
    }

    /// A lane shaped by the package's `concurrent` declaration.
    pub(crate) fn for_policy(
        concurrent: bool,
        launch: impl Fn(HookTask) + Send + Sync + 'static,
    ) -> Arc<HookLane> {
        if concurrent {
            HookLane::new(PARALLEL, 0, launch)
        } else {
            HookLane::new(1, SERIAL_QUEUE, launch)
        }
    }

    /// Take one task. On `Err` the task was never counted and is handed back so
    /// the caller can answer it; on `Ok` the lane owns it until it answers.
    pub(crate) fn submit(self: &Arc<Self>, task: HookTask) -> Result<(), (Full, HookTask)> {
        let mut state = self.state.lock().expect("hook lane");
        if state.running < self.max {
            state.running += 1;
            drop(state);
            self.launch_with_release(task);
            return Ok(());
        }
        if state.waiting.len() < self.queue {
            // Not counted yet: `finish` counts it when it leaves the queue.
            state.waiting.push_back(task);
            return Ok(());
        }
        drop(state);
        Err((Full, task))
    }

    /// One task answered: free its unit and start the next waiter, if any.
    fn finish(self: &Arc<Self>) {
        let next = {
            let mut state = self.state.lock().expect("hook lane");
            state.running = state.running.saturating_sub(1);
            match state.waiting.pop_front() {
                Some(task) => {
                    state.running += 1;
                    Some(task)
                }
                None => None,
            }
        };
        if let Some(task) = next {
            self.launch_with_release(task);
        }
    }

    /// Wrap the task's sink so its answer frees the lane *before* the caller's
    /// sink runs: a caller that immediately issues the next call already sees
    /// the unit back (#362).
    fn launch_with_release(self: &Arc<Self>, task: HookTask) {
        let lane: Weak<HookLane> = Arc::downgrade(self);
        let task = task.map_sink(move |sink| {
            Box::new(move |outcome| {
                if let Some(lane) = lane.upgrade() {
                    lane.finish();
                }
                sink(outcome);
            })
        });
        (self.launch)(task);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kernel::contract::Invocation;
    use crate::kernel::contract::ReplySink;
    use crate::kernel::registry::Hook;
    use crate::supervise::ops::slot::HookCall;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    fn task(id: &str, done: Arc<AtomicUsize>) -> HookTask {
        let hook = Hook {
            path: "/bin/true".into(),
            args: Vec::new(),
            env: Default::default(),
            timeout_ms: 1_000,
            interpreter: None,
        };
        let invocation = Invocation::new("echo", serde_json::Value::Null, Duration::from_secs(1));
        let call = HookCall::new(
            id,
            hook,
            invocation,
            Duration::from_secs(1),
            std::sync::Arc::new(crate::platform::paths::Paths::under(
                &std::env::temp_dir().join("svcd-hook-lane-test"),
            )),
            None,
            None,
            None,
            crate::platform::test_support::limits(),
            1024,
        );
        let sink: ReplySink = Box::new(move |_| {
            done.fetch_add(1, Ordering::SeqCst);
        });
        HookTask::new(call, sink)
    }

    #[test]
    fn a_serial_lane_runs_one_at_a_time() {
        let done = Arc::new(AtomicUsize::new(0));
        let wake: Arc<Mutex<Vec<HookTask>>> = Arc::new(Mutex::new(Vec::new()));
        let held = wake.clone();
        let lane = HookLane::new(1, 4, move |task| held.lock().expect("wake").push(task));
        for index in 0..3 {
            lane.submit(task(&format!("call-{index}"), done.clone()))
                .unwrap_or_else(|_| panic!("lane has room"));
        }
        assert_eq!(lane.state.lock().unwrap().running, 1);
        assert_eq!(lane.state.lock().unwrap().waiting.len(), 2);
        // Answer the first task; the lane starts exactly one waiter.
        let first = wake.lock().unwrap().pop().unwrap();
        first.run();
        assert_eq!(lane.state.lock().unwrap().running, 1);
        assert_eq!(lane.state.lock().unwrap().waiting.len(), 1);
    }

    #[test]
    fn a_full_lane_hands_the_task_back() {
        let done = Arc::new(AtomicUsize::new(0));
        let wake: Arc<Mutex<Vec<HookTask>>> = Arc::new(Mutex::new(Vec::new()));
        let held = wake.clone();
        let lane = HookLane::new(1, 1, move |task| held.lock().expect("wake").push(task));
        lane.submit(task("a", done.clone()))
            .unwrap_or_else(|_| panic!("first"));
        lane.submit(task("b", done.clone()))
            .unwrap_or_else(|_| panic!("queued"));
        let (full, task) = lane.submit(task("c", done.clone())).expect_err("full");
        assert_eq!(full, Full);
        drop(task);
        assert_eq!(
            done.load(Ordering::SeqCst),
            1,
            "the refused task is answered"
        );
    }
}
