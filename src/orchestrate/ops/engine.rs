//! The flow engine: admission, the queue, per-flow caps, tick dispatch, run
//! records and the composite launcher.
//!
//! The engine is a field of `Daemon`, driven by the same event loop as the
//! supervisor: no thread, no sleep. A composite call arrives through a bounded
//! admission counter and a channel, so a flow step calling another flow cannot
//! re-enter the engine that is dispatching it.

use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, SyncSender, TryRecvError};
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;

use crate::kernel::contract::{Launcher, ReplySink};
use crate::kernel::failure::{Problem, ProblemError};
// The engine's test modules (and their `use super::*`) build failures through
// these names; production code only needs them in `launcher`.
#[cfg(test)]
use crate::kernel::failure::{Class, Failure, Retry};
use crate::orchestrate::model::run::{NotificationState, Trigger};
use crate::orchestrate::model::Flow;
use crate::platform::clock::{iso8601, Clock, Now};
use crate::platform::config::Config;
use crate::platform::log::{Level, LogSink};
use crate::platform::settings::FlowSettings;

use super::calls::{StepCalls, StepDone, StepEventMsg, EVENT_QUEUE};
use super::checkpoint::CheckpointStore;
use super::log_line;
use super::notify::Notifier;
use super::run::{ActiveRun, RetryLimits, RunBudget, RunEnd, RunEnv};
use super::store::{FileStore, Ring, StoreLimits};

mod admit;
mod checkpoint;
mod launcher;
mod trigger;

use launcher::CompositeLauncher;
use trigger::Schedule;

/// A composite call waiting for the engine's next tick.
pub struct Enqueue {
    pub service: String,
    pub flow: Flow,
    pub binding: Value,
    pub input: Value,
    pub trigger: Trigger,
    pub done: Option<ReplySink>,
    /// 父 run / 父 step（#589）；顶层 run 为 None。
    pub parent: Option<crate::kernel::contract::ParentRef>,
    /// 父 step 的取消 token：父取消/超时会让子 run 走取消路径（#589）。
    pub cancel: Option<crate::kernel::contract::CancelToken>,
}

/// 读一条 run 的完整输入时的两种失败（#579）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunInputError {
    /// 没有这条 run。
    UnknownRun,
    /// 记录在，但输入（blob 或预览）读不回。
    Unavailable,
}

/// The handle the launcher keeps: admission is an atomic so `Wire::call` can
/// answer Busy synchronously without touching the engine.
#[derive(Clone)]
pub struct EngineHandle {
    tx: Sender<Enqueue>,
    queued: Arc<AtomicUsize>,
    limit: usize,
    platform: crate::platform::limits::Limits,
}

impl EngineHandle {
    fn admit(&self) -> bool {
        loop {
            let current = self.queued.load(Ordering::SeqCst);
            if current >= self.limit {
                return false;
            }
            if self
                .queued
                .compare_exchange(current, current + 1, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
            {
                return true;
            }
        }
    }

    fn release(&self) {
        self.queued.fetch_sub(1, Ordering::SeqCst);
    }

    pub fn launcher(&self) -> Box<dyn Launcher> {
        Box::new(CompositeLauncher {
            handle: self.clone(),
        })
    }
}

/// The engine itself.
pub struct Engine {
    settings: FlowSettings,
    /// 启动时从 settings 固化的每-run 预算（#578）。
    budget: RunBudget,
    /// 启动时从 settings 固化的重试上限（#584）。
    retry: RetryLimits,
    /// 每 target 的进程级在途名额上限（#585）；空 = 不限。
    target_limits: std::collections::BTreeMap<String, u32>,
    /// 步骤级缓存（#594）。
    cache: crate::orchestrate::ops::cache::CacheStore,
    /// 人工闸门的等待上限；`None` = 不限（#591）。
    pause_timeout: Option<std::time::Duration>,
    /// 当前在途计数，只由在途调用持有（#585）。
    target_in_flight: std::collections::BTreeMap<String, u32>,
    store: FileStore,
    checkpoints: CheckpointStore,
    ring: Ring,
    log: Option<LogSink>,
    /// The directory `flows.log` lives in, for the fallback when the sink
    /// could not be opened at startup.
    logs_dir: PathBuf,
    boot_ms: u64,
    platform: crate::platform::limits::Limits,
    pid: u32,
    seq: u64,
    runs: BTreeMap<String, ActiveRun>,
    queue: VecDeque<String>,
    queued: Arc<AtomicUsize>,
    inbound_tx: Sender<Enqueue>,
    inbound_rx: Receiver<Enqueue>,
    done_tx: Sender<StepDone>,
    done_rx: Receiver<StepDone>,
    event_tx: SyncSender<StepEventMsg>,
    event_rx: Receiver<StepEventMsg>,
    /// Bytes in flight in `event_tx`; the sink's byte budget.
    event_queue_bytes: Arc<AtomicUsize>,
    next_gc_ms: u64,
    /// Armed timer triggers, keyed by flow service id. In memory only.
    schedules: BTreeMap<String, Schedule>,
    /// Terminal-run notifications waiting for a call or a retry (#486).
    notifier: Notifier,
}

impl Engine {
    pub fn new(config: &Config, boot_ms: u64) -> Engine {
        let settings = config.settings.flow();
        let store = FileStore::new(
            &config.paths.data_dir,
            StoreLimits {
                runs_max: settings.runs_max,
                keep_days: settings.runs_keep_days,
            },
        );
        let checkpoints = CheckpointStore::new(
            &config.paths.data_dir,
            StoreLimits {
                runs_max: settings.checkpoint_max,
                keep_days: settings.checkpoint_keep_days,
            },
        );
        let ring = Ring::new(128, 2 * 1024 * 1024);
        let log = LogSink::open(&config.paths.logs_dir, "flows", &config.limits).ok();
        let logs_dir = config.paths.logs_dir.clone();
        let (inbound_tx, inbound_rx) = std::sync::mpsc::channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let (event_tx, event_rx) = std::sync::mpsc::sync_channel(EVENT_QUEUE);
        let budget = RunBudget {
            max_steps: settings.max_steps_per_run,
            max_bytes: settings.max_bytes_per_run,
            timeout: (settings.max_run_secs > 0)
                .then(|| std::time::Duration::from_secs(u64::from(settings.max_run_secs))),
        };
        let retry = RetryLimits {
            attempts: settings.retry_attempts,
            backoff_max_ms: settings.retry_backoff_max_ms,
        };
        let target_limits = settings.target_concurrency.clone();
        let cache = crate::orchestrate::ops::cache::CacheStore::new(
            &config.paths.data_dir,
            settings.cache_max,
        );
        let pause_timeout = (settings.pause_timeout_secs > 0)
            .then(|| std::time::Duration::from_secs(u64::from(settings.pause_timeout_secs)));
        Engine {
            settings,
            budget,
            retry,
            target_limits,
            cache,
            pause_timeout,
            target_in_flight: std::collections::BTreeMap::new(),
            store,
            checkpoints,
            ring,
            log,
            logs_dir,
            boot_ms,
            platform: (*config.limits).clone(),
            pid: std::process::id(),
            seq: 0,
            runs: BTreeMap::new(),
            queue: VecDeque::new(),
            queued: Arc::new(AtomicUsize::new(0)),
            inbound_tx,
            inbound_rx,
            done_tx,
            done_rx,
            event_tx,
            event_rx,
            event_queue_bytes: Arc::new(AtomicUsize::new(0)),
            next_gc_ms: 0,
            schedules: BTreeMap::new(),
            notifier: Notifier::new(),
        }
    }

    pub fn handle(&self) -> EngineHandle {
        EngineHandle {
            tx: self.inbound_tx.clone(),
            queued: self.queued.clone(),
            limit: self.settings.queue,
            platform: self.platform.clone(),
        }
    }

    /// Startup repair + the ring seed + the first GC. Called once before the
    /// event loop begins.
    pub fn restore(&mut self, clock: &Clock) {
        let now_ms = clock.epoch_ms();
        let repaired = self.store.mark_interrupted(&iso8601(now_ms));
        let repaired_checkpoints = self.checkpoints.mark_interrupted(&iso8601(now_ms));
        if repaired_checkpoints > 0 {
            log_line(
                &mut self.log,
                now_ms,
                Level::Warn,
                &format!("{repaired_checkpoints} checkpoint(s) marked interrupted"),
            );
        }
        for id in &repaired {
            log_line(
                &mut self.log,
                now_ms,
                Level::Warn,
                &format!("run {id} marked failed: daemon restarted"),
            );
        }
        // A pending notification has no sender after a restart: mark it failed
        // and never resend (#486 §5). The run's terminal state is untouched.
        for id in self.store.fail_pending_notifications(&iso8601(now_ms)) {
            log_line(
                &mut self.log,
                now_ms,
                Level::Warn,
                &format!("run {id} notification marked failed: daemon restarted"),
            );
        }
        // `scan` is newest-first; push oldest-first so the ring's front is
        // evicted and its tail holds the newest records.
        for record in self.store.scan().into_iter().rev() {
            if record.state.is_finished() {
                self.ring.push(record);
            }
        }
        self.next_gc_ms = 0;
    }

    /// Clear `flows.log` (and its rotations) through the sink that holds the
    /// open handle, then write the audit line into the file it just reopened.
    /// Going through the sink is what keeps the engine writing into the
    /// visible file: on Windows a removed-but-open path becomes delete-pending
    /// (#262), and on Unix the handle would keep appending to an unlinked
    /// inode. A sink that failed to open at startup has no handle, so the
    /// files are removed directly instead.
    pub fn clear_log(&mut self, clock: &Clock) -> std::io::Result<usize> {
        let removed = match self.log.as_mut() {
            Some(sink) => sink.reset()?,
            None => crate::platform::log::remove_log_files(
                &self.logs_dir,
                "flows",
                self.platform.log_rotations,
            )?,
        };
        if removed > 0 {
            log_line(
                &mut self.log,
                clock.epoch_ms(),
                Level::Info,
                &format!("logs cleared: flows ({} files)", removed),
            );
        }
        Ok(removed)
    }

    /// 批准一条暂停中的 run（#591）。未暂停或不存在返回 `None`。
    pub fn approve(
        &mut self,
        id: &str,
        note: Option<String>,
        now: Now,
        clock: &Clock,
    ) -> Option<Value> {
        let mut run = self.runs.remove(id)?;
        if run.record.state != crate::orchestrate::model::RunState::Paused {
            self.runs.insert(id.to_string(), run);
            return None;
        }
        // 暂停不占名额；批准时要能重新占回一个（#591）。
        // 只有根 run 计入 flow_max_runs；子 run 不受这条限制（#590）。
        let running_roots = self.running_roots();
        let per_flow = self
            .running_by_flow()
            .get(&run.record.flow)
            .copied()
            .unwrap_or(0);
        if self.root_blocked(&run, running_roots) || per_flow >= self.per_flow_limit(&run) {
            self.runs.insert(id.to_string(), run);
            return None;
        }
        let mut env = RunEnv {
            store: &self.store,
            checkpoints: &self.checkpoints,
            log: &mut self.log,
            done: self.done_tx.clone(),
            events: self.event_tx.clone(),
            queue_bytes: self.event_queue_bytes.clone(),
            budget: self.budget,
            retry: self.retry,
            target_in_flight: &mut self.target_in_flight,
            target_limits: &self.target_limits,
            cache: &self.cache,
        };
        let approved = run.approve(note, now, clock, &mut env);
        let state = run.record.state.as_str();
        self.runs.insert(id.to_string(), run);
        approved.then(|| serde_json::json!({"run": id, "state": state}))
    }

    /// 父 step 的 token 已触发时，取消它的子 run——queued / paused / running
    /// 都算（#589）：queued 不必等准入，paused 不必等批准。
    fn expire_child_cancels(&mut self, now: Now, clock: &Clock) {
        use crate::orchestrate::model::RunState;
        let ids: Vec<String> = self
            .runs
            .iter()
            .filter(|(_, run)| {
                matches!(
                    run.record.state,
                    RunState::Queued | RunState::Paused | RunState::Running
                ) && run.parent_cancelled()
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in ids {
            let Some(mut run) = self.runs.remove(&id) else {
                continue;
            };
            if run.record.state == RunState::Queued {
                self.queue.retain(|queued| queued != &id);
                self.queued.fetch_sub(1, Ordering::SeqCst);
            }
            let mut env = RunEnv {
                store: &self.store,
                checkpoints: &self.checkpoints,
                log: &mut self.log,
                done: self.done_tx.clone(),
                events: self.event_tx.clone(),
                queue_bytes: self.event_queue_bytes.clone(),
                budget: self.budget,
                retry: self.retry,
                target_in_flight: &mut self.target_in_flight,
                target_limits: &self.target_limits,
                cache: &self.cache,
            };
            let end = run.cancel(clock.epoch_ms(), &mut env, "parent run cancelled");
            self.finish_run(run, end, now, clock);
        }
    }

    /// 暂停中的 run 不再派发，但已派发的调用仍要按自己的 deadline 结算（#591）。
    fn tick_paused_runs(&mut self, now: Now, clock: &Clock) {
        let ids: Vec<String> = self
            .runs
            .iter()
            .filter(|(_, run)| run.record.state == crate::orchestrate::model::RunState::Paused)
            .map(|(id, _)| id.clone())
            .collect();
        for id in ids {
            let Some(mut run) = self.runs.remove(&id) else {
                continue;
            };
            let mut env = RunEnv {
                store: &self.store,
                checkpoints: &self.checkpoints,
                log: &mut self.log,
                done: self.done_tx.clone(),
                events: self.event_tx.clone(),
                queue_bytes: self.event_queue_bytes.clone(),
                budget: self.budget,
                retry: self.retry,
                target_in_flight: &mut self.target_in_flight,
                target_limits: &self.target_limits,
                cache: &self.cache,
            };
            run.expire_deadlines(now.mono_ms, clock.epoch_ms(), clock, &mut env);
            if run.finished {
                self.finish_run(run, RunEnd::Continue, now, clock);
            } else {
                self.runs.insert(id, run);
            }
        }
    }

    /// 暂停超时：把等太久的闸门按取消处理（#591）。
    fn expire_pauses(&mut self, now: Now, clock: &Clock) {
        let Some(timeout) = self.pause_timeout else {
            return;
        };
        let ids: Vec<String> = self
            .runs
            .iter()
            .filter(|(_, run)| {
                run.record.state == crate::orchestrate::model::RunState::Paused
                    && run.paused_mono_ms.is_some_and(|paused| {
                        now.mono_ms.saturating_sub(paused) >= timeout.as_millis() as u64
                    })
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in ids {
            let Some(mut run) = self.runs.remove(&id) else {
                continue;
            };
            let mut env = RunEnv {
                store: &self.store,
                checkpoints: &self.checkpoints,
                log: &mut self.log,
                done: self.done_tx.clone(),
                events: self.event_tx.clone(),
                queue_bytes: self.event_queue_bytes.clone(),
                budget: self.budget,
                retry: self.retry,
                target_in_flight: &mut self.target_in_flight,
                target_limits: &self.target_limits,
                cache: &self.cache,
            };
            let end = run.cancel(clock.epoch_ms(), &mut env, "pause timed out");
            self.finish_run(run, end, now, clock);
        }
    }

    /// 一条 run 的完整输入（#579）：截断过就从 `input_blob` 读回，否则预览
    /// 本身就是完整 JSON。未知 run 与「记录在、输入读不回」分开报。
    pub fn read_run_input(&self, id: &str) -> Result<Value, RunInputError> {
        let record = self.get(id).ok_or(RunInputError::UnknownRun)?;
        if let Some(blob) = record.input_blob.as_deref() {
            let bytes = self
                .store
                .read_blob(blob)
                .ok_or(RunInputError::Unavailable)?;
            return serde_json::from_slice(&bytes).map_err(|_| RunInputError::Unavailable);
        }
        record
            .input_preview
            .as_deref()
            .and_then(|preview| serde_json::from_str(preview).ok())
            .ok_or(RunInputError::Unavailable)
    }

    /// 测试用：按 id 读回一条 run 输入的 blob（#579）。
    #[cfg(test)]
    pub fn read_input_blob(&self, id: &str) -> Option<Vec<u8>> {
        self.store.read_blob(id)
    }

    /// Test accessor for the process-wide in-flight counters (#585).
    #[cfg(test)]
    pub fn target_in_flight(&self) -> &std::collections::BTreeMap<String, u32> {
        &self.target_in_flight
    }

    pub fn next_wait(&self, now: Now) -> Duration {
        let mut wait = 50u64;
        for run in self.runs.values() {
            wait = wait.min(run.next_delay_ms(now.mono_ms));
        }
        wait = wait.min(self.next_gc_ms.saturating_sub(now.mono_ms));
        if let Some(trigger) = self.next_trigger_wait(now) {
            wait = wait.min(trigger);
        }
        if let Some(notification) = self.notifier.next_wait(now) {
            wait = wait.min(notification);
        }
        Duration::from_millis(wait.min(50))
    }

    /// One engine pass. Called by the daemon event loop after the supervisor
    /// pump so step completions are already in the queue.
    pub fn tick(&mut self, now: Now, clock: &Clock, calls: &mut dyn StepCalls) {
        self.drain_inbound(clock);
        // Events are accepted before completions: a synchronous carrier emits
        // then completes in the same dispatch, and the events must land while
        // the attempt is still Running.
        self.apply_events(now);
        self.apply_completions(now, clock);
        self.expire_pauses(now, clock);
        self.expire_child_cancels(now, clock);
        self.tick_paused_runs(now, clock);
        self.notifier
            .drain(now, clock, &self.store, &mut self.ring, &mut self.log);
        self.fire_triggers(now, clock);
        self.admit(now, clock, calls);
        let ids: Vec<String> = self
            .runs
            .iter()
            .filter(|(_, run)| run.record.state == crate::orchestrate::model::RunState::Running)
            .map(|(id, _)| id.clone())
            .collect();
        for id in ids {
            self.tick_run(&id, now, clock, calls);
        }
        // Runs that finished in this pass have their notification queued; the
        // call starts in the same tick, after the reply was already delivered.
        self.notifier.dispatch(
            now,
            clock,
            calls,
            &self.store,
            &mut self.ring,
            &mut self.log,
        );
        if now.mono_ms >= self.next_gc_ms {
            let removed = self.store.gc(clock.epoch_ms());
            if removed > 0 {
                log_line(
                    &mut self.log,
                    clock.epoch_ms(),
                    Level::Debug,
                    &format!("run store GC removed {removed} file(s)"),
                );
            }
            let kept: std::collections::BTreeSet<String> = self
                .store
                .scan()
                .into_iter()
                .map(|record| record.id)
                .collect();
            // An empty scan can also mean a transient read_dir failure; do
            // not wipe every checkpoint in that case.
            let orphans = if kept.is_empty() {
                0
            } else {
                self.checkpoints.retain_runs(&kept)
            };
            if orphans > 0 {
                log_line(
                    &mut self.log,
                    clock.epoch_ms(),
                    Level::Debug,
                    &format!("checkpoint GC removed {orphans} orphan(s)"),
                );
            }
            let removed_checkpoints = self.checkpoints.gc(clock.epoch_ms());
            if removed_checkpoints > 0 {
                log_line(
                    &mut self.log,
                    clock.epoch_ms(),
                    Level::Debug,
                    &format!("checkpoint GC removed {removed_checkpoints} run(s)"),
                );
            }
            self.next_gc_ms = now.mono_ms + 3_600_000;
        }
    }

    fn drain_inbound(&mut self, clock: &Clock) {
        loop {
            match self.inbound_rx.try_recv() {
                Ok(enqueue) => self.admit_enqueued(enqueue, clock),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => break,
            }
        }
    }

    fn apply_events(&mut self, now: Now) {
        loop {
            match self.event_rx.try_recv() {
                Ok(event) => {
                    self.event_queue_bytes
                        .fetch_sub(event.bytes, Ordering::Relaxed);
                    if let Some(run) = self.runs.get_mut(&event.run) {
                        run.apply_event(event, now);
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => break,
            }
        }
    }

    fn apply_completions(&mut self, now: Now, clock: &Clock) {
        loop {
            match self.done_rx.try_recv() {
                Ok(done) => {
                    let mut env = RunEnv {
                        store: &self.store,
                        checkpoints: &self.checkpoints,
                        log: &mut self.log,
                        done: self.done_tx.clone(),
                        events: self.event_tx.clone(),
                        queue_bytes: self.event_queue_bytes.clone(),
                        budget: self.budget,
                        retry: self.retry,
                        target_in_flight: &mut self.target_in_flight,
                        target_limits: &self.target_limits,
                        cache: &self.cache,
                    };
                    if let Some(run) = self.runs.get_mut(&done.run) {
                        run.apply_done(done, now, clock, &mut env);
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => break,
            }
        }
        // A completion can fail the run itself (budget): such a run never
        // reaches `advance` again, so finish it here instead of leaking it.
        let finished: Vec<String> = self
            .runs
            .iter()
            .filter(|(_, run)| run.is_finished())
            .map(|(id, _)| id.clone())
            .collect();
        for id in finished {
            if let Some(mut run) = self.runs.remove(&id) {
                let end = run.take_end();
                self.finish_run(run, end, now, clock);
            }
        }
    }

    /// 并发根 run 数；子 run 不计入 `flow_max_runs`（#590）。
    fn running_roots(&self) -> usize {
        self.runs
            .values()
            .filter(|run| {
                run.record.state == crate::orchestrate::model::RunState::Running
                    && run.record.parent_run.is_none()
            })
            .count()
    }

    /// 每流正在跑的 run 数（含子 run）；`approve` 与 `admit` 共用（#590）。
    fn running_by_flow(&self) -> BTreeMap<String, usize> {
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        for run in self.runs.values() {
            if run.record.state == crate::orchestrate::model::RunState::Running {
                *counts.entry(run.record.flow.clone()).or_default() += 1;
            }
        }
        counts
    }

    /// 根 run 是否已触到 `flow_max_runs`；子 run 永远不触这条线。
    fn root_blocked(&self, run: &ActiveRun, running_roots: usize) -> bool {
        run.record.parent_run.is_none() && running_roots >= self.settings.max_runs
    }

    fn admit(&mut self, now: Now, clock: &Clock, calls: &mut dyn StepCalls) {
        let mut running_roots = self.running_roots();
        let mut per_flow = self.running_by_flow();
        let mut deferred: VecDeque<String> = VecDeque::new();
        while let Some(id) = self.queue.pop_front() {
            let Some(run) = self.runs.get(&id) else {
                self.queued.fetch_sub(1, Ordering::SeqCst);
                continue;
            };
            if self.root_blocked(run, running_roots) {
                deferred.push_back(id);
                continue;
            }
            let limit = self.per_flow_limit(run);
            let current = per_flow.get(&run.record.flow).copied().unwrap_or(0);
            if current >= limit {
                deferred.push_back(id);
                continue;
            }
            let binding_changed = calls
                .binding(&run.service)
                .map(|binding| binding != run.binding)
                .unwrap_or(true);
            self.queued.fetch_sub(1, Ordering::SeqCst);
            let Some(mut run) = self.runs.remove(&id) else {
                continue;
            };
            if binding_changed {
                let mut env = RunEnv {
                    store: &self.store,
                    checkpoints: &self.checkpoints,
                    log: &mut self.log,
                    done: self.done_tx.clone(),
                    events: self.event_tx.clone(),
                    queue_bytes: self.event_queue_bytes.clone(),
                    budget: self.budget,
                    retry: self.retry,
                    target_in_flight: &mut self.target_in_flight,
                    target_limits: &self.target_limits,
                    cache: &self.cache,
                };
                let end = run.cancel(
                    clock.epoch_ms(),
                    &mut env,
                    "flow definition changed before start",
                );
                self.finish_run(run, end, now, clock);
                continue;
            }
            let mut env = RunEnv {
                store: &self.store,
                checkpoints: &self.checkpoints,
                log: &mut self.log,
                done: self.done_tx.clone(),
                events: self.event_tx.clone(),
                queue_bytes: self.event_queue_bytes.clone(),
                budget: self.budget,
                retry: self.retry,
                target_in_flight: &mut self.target_in_flight,
                target_limits: &self.target_limits,
                cache: &self.cache,
            };
            run.mark_started(clock.epoch_ms(), now.mono_ms, &mut env);
            log_line(
                &mut self.log,
                clock.epoch_ms(),
                Level::Info,
                &format!("run {id} started flow={}", run.record.flow),
            );
            if run.record.parent_run.is_none() {
                running_roots += 1;
            }
            *per_flow.entry(run.record.flow.clone()).or_default() += 1;
            self.runs.insert(id, run);
        }
        self.queue = deferred;
    }

    fn per_flow_limit(&self, run: &ActiveRun) -> usize {
        run.flow
            .limits
            .max_runs
            .map(|value| value as usize)
            .unwrap_or(self.settings.runs_per_flow as usize)
    }

    fn tick_run(&mut self, id: &str, now: Now, clock: &Clock, calls: &mut dyn StepCalls) {
        let Some(mut run) = self.runs.remove(id) else {
            return;
        };
        let end = {
            let mut env = RunEnv {
                store: &self.store,
                checkpoints: &self.checkpoints,
                log: &mut self.log,
                done: self.done_tx.clone(),
                events: self.event_tx.clone(),
                queue_bytes: self.event_queue_bytes.clone(),
                budget: self.budget,
                retry: self.retry,
                target_in_flight: &mut self.target_in_flight,
                target_limits: &self.target_limits,
                cache: &self.cache,
            };
            run.advance(now, clock, &mut env, calls)
        };
        if matches!(end, RunEnd::Finished(_)) {
            self.finish_run(run, end, now, clock);
        } else {
            self.runs.insert(id.to_string(), run);
        }
    }

    fn finish_run(&mut self, mut run: ActiveRun, end: RunEnd, now: Now, clock: &Clock) {
        // The capability caller is answered first; the notification starts
        // after it and never makes the caller wait (#486 §1).
        if let RunEnd::Finished(outcome) = end {
            if let Some(done) = run.reply.take() {
                done(outcome);
            }
        }
        if run.checkpoint_written() {
            if let Some(finished) = run.record.finished_at.clone() {
                if let Err(error) =
                    self.checkpoints
                        .mark_finished(&run.record.flow, &run.record.id, &finished)
                {
                    log_line(
                        &mut self.log,
                        clock.epoch_ms(),
                        Level::Warn,
                        &format!("run {} checkpoint finish failed: {error}", run.record.id),
                    );
                }
            }
        }
        self.ring.push(run.record.clone());
        self.enqueue_notification(&run, now, clock);
    }

    /// Evaluate the matching hook while the run still holds every step output,
    /// then queue the call. An input that cannot be evaluated settles the
    /// notification failed; the run state does not change.
    fn enqueue_notification(&mut self, run: &ActiveRun, now: Now, clock: &Clock) {
        let Some(notification) = run.record.notification.as_ref() else {
            return;
        };
        if notification.state != NotificationState::Pending {
            return;
        }
        let Some((notify, _)) = run.flow.notify_for(run.record.state) else {
            return;
        };
        let service = notify.target.service.clone();
        let capability = notify.target.capability.clone();
        match run.notification_args(clock.epoch_ms()) {
            Some(Ok(args)) => {
                self.notifier.enqueue(
                    run.record.id.clone(),
                    run.record.flow.clone(),
                    service,
                    capability,
                    args,
                    now.mono_ms,
                );
            }
            Some(Err(error)) => {
                log_line(
                    &mut self.log,
                    clock.epoch_ms(),
                    Level::Warn,
                    &format!(
                        "run {} notification input failed: {}",
                        run.record.id, error.detail
                    ),
                );
                super::notify::settle_failed(
                    &self.store,
                    &mut self.ring,
                    &mut self.log,
                    &run.record.id,
                    Some("implementation_error".into()),
                    None,
                    error.detail,
                    clock.epoch_ms(),
                );
            }
            None => {}
        }
    }

    fn next_id(&mut self) -> String {
        let seq = self.seq;
        self.seq = self.seq.wrapping_add(1);
        format!("r-{}-{}-{}", self.boot_ms, self.pid, seq)
    }

    /// Direct submission for triggers (#499) and tests. Composite calls use the
    /// channel so they can answer Busy synchronously.
    #[allow(dead_code)]
    #[allow(clippy::too_many_arguments)]
    pub fn cancel(&mut self, id: &str, clock: &Clock) -> bool {
        let was_queued = self
            .runs
            .get(id)
            .is_some_and(|run| run.record.state == crate::orchestrate::model::RunState::Queued);
        let Some(mut run) = self.runs.remove(id) else {
            return false;
        };
        if was_queued {
            self.queue.retain(|queued| queued != id);
            self.queued.fetch_sub(1, Ordering::SeqCst);
        }
        let mut env = RunEnv {
            store: &self.store,
            checkpoints: &self.checkpoints,
            log: &mut self.log,
            done: self.done_tx.clone(),
            events: self.event_tx.clone(),
            queue_bytes: self.event_queue_bytes.clone(),
            budget: self.budget,
            retry: self.retry,
            target_in_flight: &mut self.target_in_flight,
            target_limits: &self.target_limits,
            cache: &self.cache,
        };
        let detail = format!("run {id} cancelled");
        let end = run.cancel(clock.epoch_ms(), &mut env, &detail);
        self.finish_run(run, end, clock.now(), clock);
        true
    }

    /// Daemon shutdown: cancel every queued and running run and write records.
    pub fn shutdown(&mut self, clock: &Clock) {
        let ids: Vec<String> = self.runs.keys().cloned().collect();
        for id in ids {
            self.cancel(&id, clock);
        }
        // Terminal runs cancelled above queued their notifications; no sender
        // can outlive the loop, so everything still pending is failed here.
        self.notifier.fail_all(
            "daemon stopped",
            clock,
            &self.store,
            &mut self.ring,
            &mut self.log,
        );
    }

    /// The management view: active runs plus the ring, newest first.
    pub fn list(&self) -> Vec<crate::orchestrate::model::RunRecord> {
        let mut records: Vec<_> = self.runs.values().map(|run| run.record.clone()).collect();
        records.extend(self.ring.iter().cloned());
        records.sort_by(|left, right| right.queued_at.cmp(&left.queued_at));
        let mut seen = std::collections::BTreeSet::new();
        records.retain(|record| seen.insert(record.id.clone()));
        records
    }

    /// 统计窗口（#580）：内存里的活跃 run + ring + 磁盘上仍保留的记录，
    /// 按 id 去重（磁盘记录只保留终态，优先用内存/ring 里的同一份）。
    pub fn history(&self) -> Vec<crate::orchestrate::model::RunRecord> {
        let mut records = self.list();
        records.extend(self.store.scan());
        let mut seen = std::collections::BTreeSet::new();
        records.retain(|record| seen.insert(record.id.clone()));
        records
    }

    pub fn get(&self, id: &str) -> Option<crate::orchestrate::model::RunRecord> {
        if let Some(run) = self.runs.get(id) {
            return Some(run.record.clone());
        }
        if let Some(record) = self.ring.iter().find(|record| record.id == id) {
            return Some(record.clone());
        }
        self.store.load(id).ok()
    }

    /// Delete one finished record from the ring and the files. A queued or
    /// running run is still owned by the engine and must not disappear.
    pub fn delete_run(&mut self, id: &str) -> Result<(), ProblemError> {
        if let Some(run) = self.runs.get(id) {
            return Err(Problem::Conflict.error(format!(
                "run \"{id}\" is still {}",
                run.record.state.as_str()
            )));
        }
        let held = self.ring.remove(id);
        let on_disk = self
            .store
            .remove(id)
            .map_err(|error| Problem::Internal.error(format!("cannot remove run {id}: {error}")))?;
        if !held && !on_disk {
            return Err(Problem::UnknownService.error(format!("unknown run: {id}")));
        }
        // 删除记录也要删掉不再被引用的输入副本（#579）。
        self.store.purge_unreferenced_blobs();
        Ok(())
    }

    /// Delete every finished record of one flow. Active runs stay: the engine
    /// still owns their records and will write the terminal state itself.
    pub fn clear_runs(&mut self, flow: &str) -> Result<usize, ProblemError> {
        let mut ids = std::collections::BTreeSet::new();
        for record in self.store.scan() {
            if record.flow.as_str() == flow {
                ids.insert(record.id);
            }
        }
        for record in self.ring.iter() {
            if record.flow.as_str() == flow {
                ids.insert(record.id.clone());
            }
        }
        let mut removed = 0;
        for id in ids {
            if self.runs.contains_key(&id) {
                continue;
            }
            let held = self.ring.remove(&id);
            let on_disk = self.store.remove(&id).map_err(|error| {
                Problem::Internal.error(format!("cannot remove run {id}: {error}"))
            })?;
            if held || on_disk {
                removed += 1;
            }
        }
        // 清空一个 flow 的记录后，未被引用的输入副本一并删掉（#579）。
        self.store.purge_unreferenced_blobs();
        Ok(removed)
    }
}

#[cfg(test)]
mod tests;
