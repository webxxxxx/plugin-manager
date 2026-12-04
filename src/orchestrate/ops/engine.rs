//! The flow engine: admission, the queue, per-flow caps, tick dispatch, run
//! records and the composite launcher.
//!
//! The engine is a field of `Daemon`, driven by the same event loop as the
//! supervisor: no thread, no sleep. A composite call arrives through a bounded
//! admission counter and a channel, so a flow step calling another flow cannot
//! re-enter the engine that is dispatching it.

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, SyncSender, TryRecvError};
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;

use crate::kernel::contract::{
    Contract, Control, ImplRef, Invocation, Launcher, ReplySink, Settled, Wire,
};
use crate::kernel::failure::{Class, Failure, Rejection, Retry};
use crate::orchestrate::model::run::{NotificationState, Trigger};
use crate::orchestrate::model::Flow;
use crate::platform::clock::{iso8601, Clock, Now};
use crate::platform::config::Config;
use crate::platform::log::LogSink;
use crate::platform::settings::FlowSettings;

use super::calls::{StepCalls, StepDone, StepEventMsg, EVENT_QUEUE};
use super::checkpoint::CheckpointStore;
use super::log_line;
use super::notify::Notifier;
use super::run::{ActiveRun, RunEnd, RunEnv};
use super::store::{FileStore, Ring, StoreLimits};

mod admit;
mod checkpoint;
mod trigger;

use trigger::Schedule;

/// A composite call waiting for the engine's next tick.
pub struct Enqueue {
    pub service: String,
    pub flow: Flow,
    pub binding: Value,
    pub input: Value,
    pub trigger: Trigger,
    pub done: Option<ReplySink>,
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

struct CompositeLauncher {
    handle: EngineHandle,
}

impl Launcher for CompositeLauncher {
    fn launch(&self, contract: &Contract, spec: &ImplRef) -> Result<Box<dyn Wire>, Failure> {
        Ok(Box::new(CompositeWire {
            handle: self.handle.clone(),
            service: contract.id.as_str().to_string(),
            binding: spec.binding.clone(),
        }))
    }
}

struct CompositeWire {
    handle: EngineHandle,
    service: String,
    binding: Value,
}

impl Wire for CompositeWire {
    fn call(
        &mut self,
        invocation: Invocation,
        _events: Option<crate::kernel::contract::EventSink>,
        done: ReplySink,
    ) -> Result<(), Rejection> {
        if invocation.cancel.is_cancelled() {
            done(Err(Failure::new(
                Class::Cancelled,
                Retry::Never,
                "call was cancelled before the run was queued",
            )));
            return Ok(());
        }
        let flow = match crate::orchestrate::parse(&self.binding, &self.handle.platform) {
            Ok(flow) => flow,
            Err(error) => {
                done(Err(Failure::new(
                    Class::ImplementationError,
                    Retry::Never,
                    error.to_string(),
                )));
                return Ok(());
            }
        };
        if !self.handle.admit() {
            done(Err(Failure::new(
                Class::Busy,
                Retry::After(Duration::from_millis(100)),
                "the flow run queue is full",
            )));
            return Ok(());
        }
        let call = invocation
            .trace
            .as_deref()
            .and_then(|trace| trace.parse::<u64>().ok());
        let enqueue = Enqueue {
            service: self.service.clone(),
            flow,
            binding: self.binding.clone(),
            input: invocation.arguments,
            trigger: Trigger::Capability { call },
            done: Some(done),
        };
        match self.handle.tx.send(enqueue) {
            Ok(()) => {}
            Err(error) => {
                self.handle.release();
                if let Some(done) = error.0.done {
                    done(Err(Failure::new(
                        Class::NotRunning,
                        Retry::After(Duration::from_secs(1)),
                        "the flow engine is gone",
                    )));
                }
            }
        }
        Ok(())
    }

    fn lifecycle(&mut self, _control: Control) -> Result<Settled, Failure> {
        Err(Failure::new(
            Class::ImplementationError,
            Retry::Never,
            "a composite service has no separate lifecycle",
        ))
    }
}

/// The engine itself.
pub struct Engine {
    settings: FlowSettings,
    store: FileStore,
    checkpoints: CheckpointStore,
    ring: Ring,
    log: Option<LogSink>,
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
        let (inbound_tx, inbound_rx) = std::sync::mpsc::channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let (event_tx, event_rx) = std::sync::mpsc::sync_channel(EVENT_QUEUE);
        Engine {
            settings,
            store,
            checkpoints,
            ring,
            log,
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
                &format!("{repaired_checkpoints} checkpoint(s) marked interrupted"),
            );
        }
        for id in &repaired {
            log_line(
                &mut self.log,
                now_ms,
                &format!("run {id} marked failed: daemon restarted"),
            );
        }
        // A pending notification has no sender after a restart: mark it failed
        // and never resend (#486 §5). The run's terminal state is untouched.
        for id in self.store.fail_pending_notifications(&iso8601(now_ms)) {
            log_line(
                &mut self.log,
                now_ms,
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
                    &format!("checkpoint GC removed {orphans} orphan(s)"),
                );
            }
            let removed_checkpoints = self.checkpoints.gc(clock.epoch_ms());
            if removed_checkpoints > 0 {
                log_line(
                    &mut self.log,
                    clock.epoch_ms(),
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

    fn admit(&mut self, now: Now, clock: &Clock, calls: &mut dyn StepCalls) {
        let mut running_total = self
            .runs
            .values()
            .filter(|run| run.record.state == crate::orchestrate::model::RunState::Running)
            .count();
        if running_total >= self.settings.max_runs {
            return;
        }
        let mut per_flow: BTreeMap<String, usize> = BTreeMap::new();
        for run in self.runs.values() {
            if run.record.state == crate::orchestrate::model::RunState::Running {
                *per_flow.entry(run.record.flow.clone()).or_default() += 1;
            }
        }
        let mut deferred: VecDeque<String> = VecDeque::new();
        while let Some(id) = self.queue.pop_front() {
            if running_total >= self.settings.max_runs {
                deferred.push_back(id);
                continue;
            }
            let Some(run) = self.runs.get(&id) else {
                self.queued.fetch_sub(1, Ordering::SeqCst);
                continue;
            };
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
            };
            run.mark_started(clock.epoch_ms(), &mut env);
            log_line(
                &mut self.log,
                clock.epoch_ms(),
                &format!("run {id} started flow={}", run.record.flow),
            );
            running_total += 1;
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
        };
        let end = run.cancel(clock.epoch_ms(), &mut env, "run cancelled");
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

    pub fn get(&self, id: &str) -> Option<crate::orchestrate::model::RunRecord> {
        if let Some(run) = self.runs.get(id) {
            return Some(run.record.clone());
        }
        if let Some(record) = self.ring.iter().find(|record| record.id == id) {
            return Some(record.clone());
        }
        self.store.load(id).ok()
    }
}

#[cfg(test)]
mod tests;
