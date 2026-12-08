//! The flow engine: admission, the queue, per-flow caps, tick dispatch, run
//! records and the composite launcher.
//!
//! The engine is a field of `Daemon`, driven by the same event loop as the
//! supervisor: no thread, no sleep. A composite call arrives through a bounded
//! admission counter and a channel, so a flow step calling another flow cannot
//! re-enter the engine that is dispatching it.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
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
use crate::platform::clock::{Clock, Now};
use crate::platform::config::Config;
use crate::platform::log::{Level, LogSink};
use crate::platform::settings::FlowSettings;

use super::calls::{StepCalls, StepDone, StepEventMsg, EVENT_QUEUE};
use super::journal::JournalStore;
use super::log_line;
use super::notify::Notifier;
use super::run::{
    ActiveRun, RetentionSettings, RetryLimits, RunBudget, RunEnd, RunEnv, RunIds, RunJournal,
};
use super::store::{FileStore, Ring, StoreLimits};

mod admit;
mod launcher;
mod recover;
mod replay;
mod resume;
mod retry;
mod tick;
mod trigger;

pub use recover::FlowSource;

use launcher::CompositeLauncher;
use trigger::Schedule;

/// A composite call waiting for the engine's next tick.
pub struct Enqueue {
    pub service: String,
    pub flow: Arc<Flow>,
    pub binding: Arc<Value>,
    pub input: Value,
    pub trigger: Trigger,
    pub done: Option<ReplySink>,
    /// 父 run / 父 step（#589）；顶层 run 为 None。
    pub parent: Option<crate::kernel::contract::ParentRef>,
    /// 父 step 的取消 token：父取消/超时会让子 run 走取消路径（#589）。
    pub cancel: Option<crate::kernel::contract::CancelToken>,
}

/// 一个 (父 run, 父 step) 被暂停子 run 冻结的 deadline 与它名下的子 run。
struct Suspension {
    frozen: Vec<(Option<usize>, u64)>,
    children: std::collections::BTreeSet<String>,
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
        Box::new(CompositeLauncher::new(self.clone()))
    }
}

/// The engine itself.
pub struct Engine {
    settings: FlowSettings,
    /// 启动时从 settings 固化的每-run 预算（#578）。
    budget: RunBudget,
    /// 启动时从 settings 固化的重试上限（#584）。
    retry: RetryLimits,
    /// 启动时从 settings 固化的输出保留默认值（#694）。
    retention: RetentionSettings,
    /// 每 target 的进程级在途名额上限（#585）；空 = 不限。
    target_limits: std::collections::BTreeMap<String, u32>,
    /// 步骤级缓存（#594）。
    cache: crate::orchestrate::ops::cache::CacheStore,
    /// 人工闸门的等待上限；`None` = 不限（#591）。
    pause_timeout: Option<std::time::Duration>,
    /// 子 run 暂停期间冻结的父 step deadline（#589 × #591）。
    suspended: std::collections::BTreeMap<(String, String), Suspension>,
    /// 当前在途计数，只由在途调用持有（#585）。
    target_in_flight: std::collections::BTreeMap<String, u32>,
    store: FileStore,
    /// journal 根与配置（#691）。#692 才把 writer/reader 接进引擎；启动时先
    /// 清掉上一次原子写失败留下的 `.tmp`。
    journal: JournalStore,
    ring: Ring,
    log: Option<LogSink>,
    /// The directory `flows.log` lives in, for the fallback when the sink
    /// could not be opened at startup.
    logs_dir: PathBuf,
    platform: crate::platform::limits::Limits,
    /// 进程内 run id 分配器（#700）：子流派发前先从这里预分配 child id。
    ids: RunIds,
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
    /// 已终态、但通知还没结算的 run 的 journal 写入端（#692）：outbox 要往
    /// journal 里写 `notification.sent/failed`。
    journals: BTreeMap<String, RunJournal>,
}

impl Engine {
    pub fn new(config: &Config, boot_ms: u64) -> Engine {
        // 部署档夹取后的值；`settings.flow()` 是 operator 写的原值（#727）。
        let settings = config.flow.clone();
        let store = FileStore::new(
            &config.paths.data_dir,
            StoreLimits {
                runs_max: settings.runs_max,
                keep_days: settings.runs_keep_days,
            },
        );
        let journal = JournalStore::new(&config.paths.data_dir, settings.journal.into());
        let ring = Ring::new(settings.runs_ring, settings.runs_ring_bytes);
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
            eval: crate::orchestrate::ops::eval::EvalCaps {
                nodes: settings.max_eval_nodes,
                walked_bytes: settings.max_eval_walked_bytes,
                scans: settings.max_eval_scans,
            },
        };
        let retry = RetryLimits {
            attempts: settings.retry_attempts,
            backoff_max_ms: settings.retry_backoff_max_ms,
        };
        let retention = RetentionSettings {
            loop_items: settings.retention_loop_items,
            step_output: settings.retention_step_output,
            prune: settings.retention,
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
            retention,
            target_limits,
            cache,
            pause_timeout,
            suspended: std::collections::BTreeMap::new(),
            target_in_flight: std::collections::BTreeMap::new(),
            store,
            journal,
            ring,
            log,
            logs_dir,
            platform: (*config.limits).clone(),
            ids: RunIds::new(boot_ms, std::process::id()),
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
            journals: BTreeMap::new(),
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
        // #692：`flow.approve` 只服务人工闸门；未知副作用等的是 flow.recover。
        // 旧记录没有 pause_reason，按 gate 处理。
        if run
            .record
            .pause_reason
            .as_deref()
            .is_some_and(|reason| reason != crate::orchestrate::model::run::PAUSE_GATE)
        {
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
            log: &mut self.log,
            done: self.done_tx.clone(),
            events: self.event_tx.clone(),
            queue_bytes: self.event_queue_bytes.clone(),
            budget: self.budget,
            retry: self.retry,
            target_in_flight: &mut self.target_in_flight,
            target_limits: &self.target_limits,
            cache: &self.cache,

            ids: &self.ids,
        };
        let approved = run.approve(note, now, clock, &mut env);
        let state = run.record.state.as_str();
        self.runs.insert(id.to_string(), run);
        approved.then(|| serde_json::json!({"run": id, "state": state}))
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

    /// 测试用：走生产 blob 写入路径（#693）。
    #[cfg(test)]
    pub fn put_blob_for_test(&self, value: &serde_json::Value) -> Option<String> {
        crate::orchestrate::ops::run::put_blob(&self.store, value).ok()
    }

    /// 测试用：跑一次 blob GC（#694）；生产路径由每小时 retention 触发。
    #[cfg(test)]
    pub fn purge_blobs_for_test(&self) -> usize {
        self.store.purge_unreferenced_blobs()
    }

    /// 测试用：blob 是否还在盘上（#694）。
    #[cfg(test)]
    pub fn blob_exists_for_test(&self, id: &str) -> bool {
        self.store.read_blob(id).is_some()
    }

    /// 测试用：读回一条 blob 的 JSON 值（#694）。
    #[cfg(test)]
    pub fn read_blob_for_test(&self, id: &str) -> Option<serde_json::Value> {
        crate::orchestrate::ops::run::read_blob(&self.store, id)
    }

    /// 测试用：读回一条 run 的 journal（#693）。
    #[cfg(test)]
    pub fn journal_read_for_test(
        &self,
        run: &str,
    ) -> Option<crate::orchestrate::ops::journal::JournalRead> {
        self.journal.read(run).ok()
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
        // 从 journal 恢复出来的未知 in-flight step 先分流，再谈调度（#692）。
        self.triage_recovered(now, clock, calls);
        // Events are accepted before completions: a synchronous carrier emits
        // then completes in the same dispatch, and the events must land while
        // the attempt is still Running.
        self.apply_events(now);
        self.apply_completions(now, clock);
        // child 已经终态的父 step：先结算，再让父 run 继续调度（#700）。
        self.settle_awaiting_children(now, clock);
        self.expire_pauses(now, clock);
        self.expire_child_cancels(now, clock);
        self.tick_paused_runs(now, clock);
        self.notifier.drain(
            now,
            clock,
            &self.store,
            &mut self.ring,
            &mut self.log,
            &mut self.journals,
        );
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
            self.freeze_paused_child(&id, now);
        }
        // 本轮结束的 child：父 step 在同一个 tick 内结算（#700）。
        self.settle_awaiting_children(now, clock);
        self.restore_child_suspensions(now);
        // Runs that finished in this pass have their notification queued; the
        // call starts in the same tick, after the reply was already delivered.
        self.notifier.dispatch(
            now,
            clock,
            calls,
            &self.store,
            &mut self.ring,
            &mut self.log,
            &mut self.journals,
        );
        if now.mono_ms >= self.next_gc_ms {
            // 记录与它的 journal 一起删（#694）：只删记录会让下次启动把终态 run
            // 从 journal 重建回来。通知 outbox 还握着 writer 的 run 先跳过。
            let skip: std::collections::BTreeSet<String> = self.journals.keys().cloned().collect();
            let removed = self.store.gc_except(clock.epoch_ms(), &skip);
            if removed > 0 {
                log_line(
                    &mut self.log,
                    clock.epoch_ms(),
                    Level::Debug,
                    &format!("run store GC removed {removed} file(s)"),
                );
            }
            self.next_gc_ms = now.mono_ms + 3_600_000;
        }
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
            log: &mut self.log,
            done: self.done_tx.clone(),
            events: self.event_tx.clone(),
            queue_bytes: self.event_queue_bytes.clone(),
            budget: self.budget,
            retry: self.retry,
            target_in_flight: &mut self.target_in_flight,
            target_limits: &self.target_limits,
            cache: &self.cache,

            ids: &self.ids,
        };
        let detail = format!("run {id} cancelled");
        let end = run.cancel(clock.epoch_ms(), &mut env, &detail);
        self.finish_run(run, end, clock.now(), clock);
        true
    }

    /// 控制台：暂停一条 Running run。只停后续调度，已派发 step 继续收尾。
    pub fn pause_run(&mut self, id: &str, now: Now, clock: &Clock) -> bool {
        let Some(mut run) = self.runs.remove(id) else {
            return false;
        };
        let mut env = self.run_env();
        let paused = run.pause_manual(now, clock, &mut env);
        self.runs.insert(id.to_string(), run);
        if paused {
            // 子 run 被操作员暂停时，父 step 的超时要跟着冻结（#589 × #591）。
            self.freeze_paused_child(id, now);
            // 暂停父 run 时把活动子 run 一起停住；否则父 step 仍会被子 run
            // 继续推进（numbers-demo 暂停后 numbers-part 还在跑）。
            let children: Vec<String> = self
                .runs
                .iter()
                .filter(|(_, child)| child.record.parent_run.as_deref() == Some(id))
                .map(|(child, _)| child.clone())
                .collect();
            for child in children {
                self.pause_run(&child, now, clock);
            }
        }
        paused
    }

    /// 控制台：继续一条由操作员手动暂停的 run。
    pub fn continue_run(&mut self, id: &str, now: Now, clock: &Clock) -> bool {
        let Some(mut run) = self.runs.remove(id) else {
            return false;
        };
        // 暂停不占名额；继续时要像 approve 一样重新竞争根/每流名额（#591）。
        let manual = run.record.state == crate::orchestrate::model::RunState::Paused
            && run.record.pause_reason.as_deref()
                == Some(crate::orchestrate::model::run::PAUSE_MANUAL);
        if !manual {
            self.runs.insert(id.to_string(), run);
            return false;
        }
        let running_roots = self.running_roots();
        let per_flow = self
            .running_by_flow()
            .get(&run.record.flow)
            .copied()
            .unwrap_or(0);
        if self.root_blocked(&run, running_roots) || per_flow >= self.per_flow_limit(&run) {
            self.runs.insert(id.to_string(), run);
            return false;
        }
        let mut env = self.run_env();
        let continued = run.continue_manual(now, clock, &mut env);
        self.runs.insert(id.to_string(), run);
        if continued {
            self.restore_child_suspensions(now);
            let children: Vec<String> = self
                .runs
                .iter()
                .filter(|(_, child)| {
                    child.record.parent_run.as_deref() == Some(id)
                        && child.record.state == crate::orchestrate::model::RunState::Paused
                })
                .map(|(child, _)| child.clone())
                .collect();
            for child in children {
                self.continue_run(&child, now, clock);
            }
        }
        continued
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
            &mut self.journals,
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
        // #692：journal 是权威，删记录必须连 journal 一起删，否则下次启动会把
        // 这条 run 重建回来。先丢 writer，避免删完又被写回。
        self.journals.remove(id);
        if let Err(error) = self.journal.remove(id) {
            log_line(
                &mut self.log,
                0,
                Level::Warn,
                &format!("run {id} journal remove failed: {error}"),
            );
        }
        // 删除记录也要删掉不再被引用的输入副本（#579）。
        self.store.purge_unreferenced_blobs();
        Ok(())
    }

    /// Delete every finished record of one flow, together with its descended
    /// child runs. Active runs stay: the engine still owns their records and
    /// will write the terminal state itself.
    pub fn clear_runs(&mut self, flow: &str) -> Result<usize, ProblemError> {
        // 记录可能只在 ring 里、只在磁盘上，或两边都有；先合成一张
        // id -> (flow, parent_run) 的表，再按 parent_run 闭包收子 run。
        let mut meta: BTreeMap<String, (String, Option<String>)> = BTreeMap::new();
        for record in self.store.scan() {
            meta.insert(
                record.id.clone(),
                (record.flow.as_str().to_string(), record.parent_run.clone()),
            );
        }
        for record in self.ring.iter() {
            meta.insert(
                record.id.clone(),
                (record.flow.as_str().to_string(), record.parent_run.clone()),
            );
        }
        let mut ids: BTreeSet<String> = meta
            .iter()
            .filter(|(_, (candidate, _))| candidate == flow)
            .map(|(id, _)| id.clone())
            .collect();
        loop {
            let mut added = false;
            for (id, (_, parent)) in &meta {
                if let Some(parent) = parent {
                    if ids.contains(parent) && ids.insert(id.clone()) {
                        added = true;
                    }
                }
            }
            if !added {
                break;
            }
        }

        // 活跃 run 不能删；它们的祖先（父 run 记录）也必须留着，否则子 run
        // 会指向一条已经不存在的父记录。
        let mut protected: BTreeSet<String> = BTreeSet::new();
        for id in &ids {
            if !self.runs.contains_key(id) {
                continue;
            }
            let mut cursor = Some(id.clone());
            while let Some(current) = cursor {
                if !protected.insert(current.clone()) {
                    break;
                }
                cursor = meta.get(&current).and_then(|(_, parent)| parent.clone());
            }
        }

        let mut removed = 0;
        for id in ids {
            if protected.contains(&id) {
                continue;
            }
            let held = self.ring.remove(&id);
            let on_disk = self.store.remove(&id).map_err(|error| {
                Problem::Internal.error(format!("cannot remove run {id}: {error}"))
            })?;
            if held || on_disk {
                removed += 1;
                self.journals.remove(&id);
                if let Err(error) = self.journal.remove(&id) {
                    log_line(
                        &mut self.log,
                        0,
                        Level::Warn,
                        &format!("run {id} journal remove failed: {error}"),
                    );
                }
            }
        }
        // 清空一个 flow 的记录后，未被引用的输入副本一并删掉（#579）。
        self.store.purge_unreferenced_blobs();
        Ok(removed)
    }

    /// 清空所有 flow 的已结束 run 记录（含子 run、journal/snapshot 与
    /// 不再被引用的 blob）。活跃 run 保留，它们的父记录也不删。
    pub fn clear_all_runs(&mut self) -> Result<usize, ProblemError> {
        let mut flows: BTreeSet<String> = BTreeSet::new();
        for record in self.store.scan() {
            flows.insert(record.flow.as_str().to_string());
        }
        for record in self.ring.iter() {
            flows.insert(record.flow.as_str().to_string());
        }
        let mut removed = 0;
        for flow in flows {
            removed += self.clear_runs(&flow)?;
        }
        Ok(removed)
    }
}

#[cfg(test)]
mod tests;
