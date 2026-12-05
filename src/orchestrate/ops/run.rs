//! One live run: the DAG scheduler, retries, loops, joins and the run record.
//!
//! The engine admits and cancels runs; `ActiveRun` owns everything that happens
//! between admission and the terminal state. Step calls only leave through
//! `StepCalls`, so the scheduler can be tested with a scripted caller.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;

use crate::kernel::contract::{CancelToken, Reply, ReplySink};
use crate::kernel::failure::{Class, Failure, Retry, RetryShape};
use crate::orchestrate::model::run::{
    LoopFailure, LoopRecord, Notification, NotificationState, RepeatRecord, RunError, RunRecord,
    RunState, SkipReason, StepRecord, StepState, Trigger,
};
use crate::orchestrate::model::step::{OnError, Step};
use crate::orchestrate::model::Join;
use crate::platform::clock::{iso8601, Clock, Now};
use crate::platform::log::Level;

use super::calls::{EventTally, StepCalls, StepDone, TargetFacts};
use super::eval::{evaluate, evaluate_bool, EvalError, Scope, StepView};
use super::log_line;
use dispatch::release_target;

pub(crate) use env::{RetryLimits, RunBudget, RunEnd, RunEnv};
use env::{MAX_LOOP_FAILURES, PREVIEW_BYTES};
pub(super) const MAX_ATTEMPTS: u32 = 3;
pub(super) const MAX_BACKOFF_MS: u64 = 5_000;

struct StepRun {
    record_index: usize,
    state: StepState,
    attempts: u32,
    /// Attempts for the current loop item; reset when the item succeeds.
    item_attempts: u32,
    /// When the step first became ready to run (#585): the queue clock base.
    ready_ms: Option<u64>,
    /// A gated step was approved once; it will not pause again（#591）.
    gate_approved: bool,
    /// 条件循环的运行态（#592）：已完成轮数与下一轮时间。
    repeat_state: Option<RepeatState>,
    /// 这次输出命中了步骤缓存（#594）。
    cached: bool,
    facts: Option<TargetFacts>,
    token: Option<CancelToken>,
    deadline_ms: Option<u64>,
    started_ms: Option<u64>,
    /// Monotonic dispatch time; `at_ms` on an event is relative to this.
    started_mono_ms: Option<u64>,
    started_at: Option<String>,
    retry_at_ms: Option<u64>,
    last_failure: Option<Failure>,
    class: Option<String>,
    detail: Option<String>,
    output: Option<Value>,
    /// The mapped argument tree computed at dispatch; a checkpoint keeps it
    /// before the daemon resolves blob refs.
    current_input: Option<Value>,
    /// A resume pins the failing/selected step's stored input so a retry or a
    /// changed mapping cannot alter what the step receives.
    fixed_input: Option<Value>,
    when_checked: bool,
    loop_state: Option<LoopState>,
    current_index: Option<usize>,
    /// Shared with the call's event sink; read into the record at settle.
    tally: Arc<EventTally>,
    /// Monotonic per step across attempts, stamped by the engine on receipt.
    event_seq: u32,
    /// Accepted payload bytes for this step, mirroring `record.events`.
    event_bytes: usize,
    /// The current attempt's stream accumulator (#524).
    stream: Option<stream::StreamState>,
}

/// One loop item's lifecycle (#582). A filtered item never dispatches; a
/// failed item becomes `Pending` again while its retry is due.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LoopItemStatus {
    Pending,
    Inflight,
    Done,
    /// 永久失败但被 `loop.max_failures` 容忍：输出里占 null 位（#587）。
    Failed,
    Filtered,
}

struct RepeatState {
    /// 已完成（已求值 until）的轮数。
    rounds: u32,
    /// 下一轮最早派发的单调毫秒时间；`None` = 立即。
    next_at_ms: Option<u64>,
}

struct LoopState {
    items: Vec<Value>,
    /// The step's declared concurrency, recorded in the loop summary.
    parallel: u32,
    /// Per-item status, indexed like `items` (#582).
    status: Vec<LoopItemStatus>,
    /// Per-item output, filled when the item succeeds; `None` until then.
    outputs: Vec<Option<Value>>,
    /// Dispatches per item; drives the per-item retry budget.
    attempts: Vec<u32>,
    /// Earliest retry time (monotonic ms) for a failed-but-retryable item.
    retry_at: Vec<Option<u64>>,
    /// Items currently awaiting a completion.
    inflight: std::collections::BTreeSet<usize>,
    /// Per-item deadlines and cancel tokens, only for in-flight items.
    deadlines: BTreeMap<usize, u64>,
    tokens: BTreeMap<usize, CancelToken>,
    filtered: u32,
    succeeded: u32,
    failed: u32,
    failures: Vec<LoopFailure>,
}

pub(crate) struct ActiveRun {
    pub(crate) record: RunRecord,
    pub(crate) flow: crate::orchestrate::model::Flow,
    pub(crate) binding: Value,
    pub(crate) service: String,
    pub(crate) input: Value,
    pub(crate) reply: Option<ReplySink>,
    /// The flow opted into per-step checkpointing (flow.checkpoint or the
    /// global default).
    checkpoint: bool,
    checkpoint_written: bool,
    failure_checkpointed: bool,
    pub(crate) resumed_step: Option<String>,
    steps: BTreeMap<String, StepRun>,
    order: Vec<String>,
    parallel_steps: usize,
    in_flight: usize,
    budget_steps: u32,
    bytes: usize,
    /// Accepted event payload bytes for this run (the record budget).
    event_bytes: usize,
    pub(crate) finished: bool,
    cancelled: bool,
    /// 进入 Paused 的单调时刻，用于批准后把暂停时长从墙钟预算里扣掉（#591）。
    pub(crate) paused_mono_ms: Option<u64>,
    /// 父 step 的取消 token（#589）：父 run 取消或该 step 超时都会触发它。
    parent_cancel: Option<crate::kernel::contract::CancelToken>,
    end_outcome: Option<Result<Reply, Failure>>,
    queued_ms: u64,
    started_ms: Option<u64>,
    /// Monotonic start, for the wall-clock budget (`flow_max_run_secs`).
    start_mono_ms: Option<u64>,
}

impl ActiveRun {
    // Context (now/clock/env/calls) is threaded explicitly instead of being
    // stored or reconstructed; the argument count is the seam's shape.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        id: String,
        service: String,
        flow: crate::orchestrate::model::Flow,
        binding: Value,
        input: Value,
        trigger: Trigger,
        reply: Option<ReplySink>,
        now_ms: u64,
        parallel_steps: u32,
        checkpoint: bool,
        parent: Option<crate::kernel::contract::ParentRef>,
        parent_cancel: Option<crate::kernel::contract::CancelToken>,
    ) -> ActiveRun {
        let input_bytes = serde_json::to_vec(&input)
            .map(|bytes| bytes.len())
            .unwrap_or(0);
        let steps: Vec<StepRecord> = flow
            .steps
            .iter()
            .map(|step| StepRecord {
                queue_ms: None,
                repeat_: None,
                cached: false,
                id: step.id.clone(),
                target: format!("{}.{}", step.target.service, step.target.capability),
                state: StepState::Pending,
                attempts: 0,
                started_at: None,
                finished_at: None,
                duration_ms: None,
                class: None,
                detail: None,
                skip_reason: None,
                output_bytes: None,
                output_preview: None,
                truncated: false,
                blob: None,
                events: Vec::new(),
                events_truncated: false,
                events_dropped: 0,
                loop_: None,
                resumed: false,
            })
            .collect();
        let record = RunRecord {
            schema: 1,
            id,
            parent_run: parent.as_ref().map(|parent| parent.run.clone()),
            parent_step: parent.as_ref().map(|parent| parent.step.clone()),
            flow: service.clone(),
            trigger,
            state: RunState::Queued,
            partial: false,
            input_bytes,
            input_preview: None,
            input_truncated: false,
            input_blob: None,
            queued_at: iso8601(now_ms),
            started_at: None,
            finished_at: None,
            steps,
            error: None,
            notification: None,
            resumed_from: None,
            resumed_step: None,
            resumed_force: false,
            gate_step: None,
            paused_at: None,
            approved_at: None,
            approve_note: None,
            approvals: Vec::new(),
        };
        let mut map = BTreeMap::new();
        for (index, step) in flow.steps.iter().enumerate() {
            map.insert(
                step.id.clone(),
                StepRun {
                    record_index: index,
                    state: StepState::Pending,
                    attempts: 0,
                    item_attempts: 0,
                    ready_ms: None,
                    gate_approved: false,
                    repeat_state: None,
                    cached: false,
                    facts: None,
                    token: None,
                    deadline_ms: None,
                    started_ms: None,
                    started_mono_ms: None,
                    started_at: None,
                    retry_at_ms: None,
                    last_failure: None,
                    class: None,
                    detail: None,
                    output: None,
                    current_input: None,
                    fixed_input: None,
                    when_checked: false,
                    loop_state: None,
                    current_index: None,
                    tally: Arc::new(EventTally::default()),
                    event_seq: 0,
                    event_bytes: 0,
                    stream: None,
                },
            );
        }
        ActiveRun {
            record,
            flow: flow.clone(),
            binding,
            service,
            input,
            reply,
            steps: map,
            order: flow.steps.iter().map(|step| step.id.clone()).collect(),
            parallel_steps: flow
                .limits
                .max_parallel_steps
                .unwrap_or(parallel_steps)
                .max(1) as usize,
            checkpoint,
            checkpoint_written: false,
            failure_checkpointed: false,
            resumed_step: None,
            in_flight: 0,
            budget_steps: 0,
            bytes: 0,
            event_bytes: 0,
            finished: false,
            cancelled: false,
            paused_mono_ms: None,
            parent_cancel,
            end_outcome: None,
            queued_ms: now_ms,
            started_ms: None,
            start_mono_ms: None,
        }
    }

    pub(crate) fn mark_started(&mut self, now_ms: u64, mono_ms: u64, env: &mut RunEnv) {
        self.record.state = RunState::Running;
        self.record.started_at = Some(iso8601(now_ms));
        self.started_ms = Some(now_ms);
        self.start_mono_ms = Some(mono_ms);
        if let Err(error) = env.store.save(&self.record) {
            log_line(
                env.log,
                now_ms,
                Level::Error,
                &format!("run {} record write failed: {}", self.record.id, error),
            );
        }
    }

    /// Apply one completion. A stale attempt (timeout or cancellation already
    /// settled the step) is ignored.
    pub(crate) fn apply_done(&mut self, done: StepDone, now: Now, clock: &Clock, env: &mut RunEnv) {
        if self.finished {
            return;
        }
        let now_ms = clock.epoch_ms();
        let service = self
            .flow
            .step(&done.step)
            .map(|step| step.target.service.clone());
        let Some(step) = self.steps.get(&done.step) else {
            return;
        };
        if let Some(index) = done.item {
            let live = step.loop_state.as_ref().is_some_and(|state| {
                matches!(state.status.get(index), Some(LoopItemStatus::Inflight))
                    && state.attempts.get(index).copied() == Some(done.attempt)
            });
            if !live {
                return;
            }
            if !done.cached {
                if let Some(service) = &service {
                    release_target(env, service);
                }
                self.in_flight = self.in_flight.saturating_sub(1);
            }
            if let Some(state) = self
                .steps
                .get_mut(&done.step)
                .and_then(|step| step.loop_state.as_mut())
            {
                state.inflight.remove(&index);
                state.tokens.remove(&index);
                state.deadlines.remove(&index);
            }
            match done.outcome {
                Ok(value) => {
                    if let Some(key) = &done.cache_key {
                        store_cache(env, now_ms, key, &value);
                    }
                    self.loop_item_succeeded(&done.step, index, value, now, clock, env);
                }
                Err(failure) => self.fail_loop_item(&done.step, index, failure, now, clock, env),
            }
            return;
        }
        if step.state != StepState::Running || step.attempts != done.attempt {
            return;
        }
        if !done.cached {
            if let Some(service) = &service {
                release_target(env, service);
            }
        }
        let Some(step) = self.steps.get_mut(&done.step) else {
            return;
        };
        step.token = None;
        step.deadline_ms = None;
        if !done.cached {
            self.in_flight = self.in_flight.saturating_sub(1);
        }
        if self
            .steps
            .get(&done.step)
            .is_some_and(|state| state.repeat_state.is_some())
        {
            match done.outcome {
                Ok(value) => self.repeat_round_done(&done.step, value, now, clock, env),
                Err(failure) => {
                    self.fail_step(&done.step, failure, now, clock, env);
                }
            }
            return;
        }
        match done.outcome {
            Ok(value) => {
                if let Some(key) = &done.cache_key {
                    store_cache(env, now_ms, key, &value);
                }
                let value = match self.take_stream_value(&done.step) {
                    None => value,
                    Some(Ok(value)) => value,
                    Some(Err(failure)) => {
                        self.fail_step(&done.step, failure, now, clock, env);
                        return;
                    }
                };
                let output = match self
                    .flow
                    .step(&done.step)
                    .and_then(|step| step.output.as_ref())
                {
                    None => value,
                    Some(mapping) => {
                        let reply = value.clone();
                        match self.eval_output(mapping, &reply, None, None) {
                            Ok(output) => output,
                            Err(error) => {
                                self.fail_step(&done.step, eval_failure(error), now, clock, env);
                                return;
                            }
                        }
                    }
                };
                self.succeed_step(&done.step, output, now_ms, clock, env);
            }
            Err(failure) => {
                // A deterministic stream failure (overflow, bad fold
                // expression) outranks the call failure: retrying would only
                // reproduce it.
                let failure = match self.take_stream_value(&done.step) {
                    Some(Err(stream_failure)) => stream_failure,
                    _ => failure,
                };
                self.fail_step(&done.step, failure, now, clock, env);
            }
        }
    }
    /// One scheduling pass: deadlines, retry timers, then ready steps.
    pub(crate) fn advance(
        &mut self,
        now: Now,
        clock: &Clock,
        env: &mut RunEnv,
        calls: &mut dyn StepCalls,
    ) -> RunEnd {
        if self.finished || self.cancelled {
            return self.take_end();
        }
        // 父 run 取消/父 step 超时：子 run 走同一条取消路径（#589）。
        if self
            .parent_cancel
            .as_ref()
            .is_some_and(|cancel| cancel.is_cancelled())
        {
            return self.cancel(clock.epoch_ms(), env, "parent run cancelled");
        }
        let now_ms = clock.epoch_ms();
        // 墙钟预算走与 `flow.cancel` 相同的取消路径：卡死的 run 不能一直占着
        // 并发槽（#578）。
        if let Some(timeout) = env.budget.timeout {
            if self.start_mono_ms.is_some_and(|start| {
                now.mono_ms.saturating_sub(start) >= timeout.as_millis() as u64
            }) {
                return self.cancel(
                    now_ms,
                    env,
                    &format!("run exceeded flow_max_run_secs = {}s", timeout.as_secs()),
                );
            }
        }
        self.expire_deadlines(now.mono_ms, now_ms, clock, env);
        if self.finished {
            return RunEnd::Continue;
        }
        self.wake_retries(now.mono_ms);
        // 闸门暂停后不再调度：这一趟到此为止（#591）。
        if self.record.state != RunState::Running {
            return RunEnd::Continue;
        }
        loop {
            let mut changed = false;
            for id in self.order.clone() {
                if self.finished || self.record.state != RunState::Running {
                    break;
                }
                let (step_state, ready, retry_at, facts, looped) = {
                    let Some(step) = self.steps.get(&id) else {
                        continue;
                    };
                    (
                        step.state,
                        step.ready_ms,
                        step.retry_at_ms,
                        step.facts,
                        step.loop_state.is_some(),
                    )
                };
                // A running loop tops up its in-flight items on every pass
                // (#582); a pending step starts.
                let top_up = step_state == StepState::Running && looped;
                if step_state != StepState::Pending && !top_up {
                    continue;
                }
                if retry_at.is_some_and(|at| at > now.mono_ms) {
                    continue;
                }
                if !self.needs_settled(&id) {
                    continue;
                }
                // First time this step is ready to run: start its queue clock
                // (#585). Retry backoff does not restart it.
                if step_state == StepState::Pending && ready.is_none() {
                    if let Some(state) = self.steps.get_mut(&id) {
                        state.ready_ms = Some(now.mono_ms);
                    }
                }
                if self.in_flight >= self.parallel_limit() {
                    continue;
                }
                if top_up {
                    let Some(facts) = facts else {
                        continue;
                    };
                    let Some(step_def) = self.flow.step(&id).cloned() else {
                        continue;
                    };
                    let before = self.in_flight;
                    self.schedule_loop(&id, &step_def, facts, now, clock, env, calls);
                    changed |= self.in_flight > before;
                } else {
                    changed |= self.schedule(&id, now, clock, env, calls);
                }
            }
            if !changed || self.finished {
                break;
            }
        }
        if self.finished {
            return self.take_end();
        }
        if self.all_settled() {
            return self.finalize(now, clock, env);
        }
        RunEnd::Continue
    }

    fn parallel_limit(&self) -> usize {
        // The per-flow run limit is applied by the engine; this is the per-run
        // step cap (flow.limits.max_parallel_steps or the configured default).
        self.parallel_steps
    }

    fn needs_settled(&self, id: &str) -> bool {
        let Some(step) = self.flow.step(id) else {
            return true;
        };
        step.needs.iter().all(|need| {
            self.steps
                .get(need)
                .map(|step| step.state.is_settled())
                .unwrap_or(true)
        })
    }

    /// 返回这一趟是否有进展；被 target 名额挡住的步骤留在 Pending 并返回
    /// `false`，让 `advance` 停止空转（#585）。
    fn schedule(
        &mut self,
        id: &str,
        now: Now,
        clock: &Clock,
        env: &mut RunEnv,
        calls: &mut dyn StepCalls,
    ) -> bool {
        let Some(step) = self.flow.step(id).cloned() else {
            return false;
        };
        let join = self.join_admits(&step);
        if !join {
            self.settle_skipped(id, SkipReason::Join, clock.epoch_ms(), env);
            return true;
        }
        if !self.when_checked(id) {
            let checked = match step.when.as_ref() {
                None => Ok(true),
                Some(when) => self.eval_when(when),
            };
            match checked {
                Ok(true) => {
                    if let Some(step) = self.steps.get_mut(id) {
                        step.when_checked = true;
                    }
                }
                Ok(false) => {
                    self.settle_skipped(id, SkipReason::When, clock.epoch_ms(), env);
                    return true;
                }
                Err(error) => {
                    self.settle_failed(id, eval_failure(error), clock.epoch_ms(), clock, env);
                    return true;
                }
            }
        }
        let Some(facts) = calls.target(&step.target.service, &step.target.capability) else {
            let failure = Failure::new(
                Class::MissingDependency,
                Retry::After(Duration::from_secs(5)),
                format!(
                    "target {}.{} is gone",
                    step.target.service, step.target.capability
                ),
            );
            self.settle_failed(id, failure, clock.epoch_ms(), clock, env);
            return true;
        };
        if let Some(step) = self.steps.get_mut(id) {
            step.facts = Some(facts);
        }
        // 人工闸门（#591）：派发这一步之前暂停整条 run，批准后只放过一次。
        let approved = self.steps.get(id).is_some_and(|state| state.gate_approved);
        if step.gate && !approved {
            self.pause(id, now, clock, env);
            return true;
        }
        if step.loop_.is_some() {
            self.schedule_loop(id, &step, facts, now, clock, env, calls);
            return true;
        }
        if step.repeat.is_some() {
            let ready = self
                .steps
                .get(id)
                .and_then(|state| state.repeat_state.as_ref())
                .is_none_or(|state| state.next_at_ms.is_none_or(|at| at <= now.mono_ms));
            if !ready {
                return false;
            }
        }
        self.dispatch(id, &step, facts, None, None, now, clock, env, calls)
    }

    fn join_admits(&self, step: &Step) -> bool {
        let mut succeeded = 0usize;
        for need in &step.needs {
            if self
                .steps
                .get(need)
                .is_some_and(|state| state.state == StepState::Succeeded)
            {
                succeeded += 1;
            }
        }
        match step.join {
            Join::AllSuccess => step.needs.iter().all(|need| {
                self.steps
                    .get(need)
                    .is_some_and(|state| state.state == StepState::Succeeded)
            }),
            Join::AnySuccess => succeeded > 0,
            Join::Quorum(count) => succeeded >= count as usize,
            Join::BestEffort => true,
        }
    }

    fn when_checked(&self, id: &str) -> bool {
        self.steps.get(id).is_some_and(|step| step.when_checked)
    }

    pub(crate) fn expire_deadlines(
        &mut self,
        now_ms: u64,
        now_epoch_ms: u64,
        clock: &Clock,
        env: &mut RunEnv,
    ) {
        // A one-shot step has one deadline; a loop step has one per in-flight
        // item (#582). The item index rides along so the failure can name it.
        let mut expired: Vec<(String, Option<usize>)> = Vec::new();
        for (id, step) in &self.steps {
            if step.state != StepState::Running {
                continue;
            }
            match step.loop_state.as_ref() {
                Some(state) => {
                    for (index, deadline) in &state.deadlines {
                        if *deadline <= now_ms {
                            expired.push((id.clone(), Some(*index)));
                        }
                    }
                }
                None => {
                    if step.deadline_ms.is_some_and(|deadline| deadline <= now_ms) {
                        expired.push((id.clone(), None));
                    }
                }
            }
        }
        for (id, item) in expired {
            let now = Now {
                mono_ms: now_ms,
                epoch_secs: now_epoch_ms / 1000,
                epoch_frac_ms: (now_epoch_ms % 1000) as u16,
            };
            let failure = Failure::new(
                Class::Timeout,
                Retry::After(Duration::from_secs(1)),
                "step timed out",
            );
            let service = self.flow.step(&id).map(|step| step.target.service.clone());
            match item {
                Some(index) => {
                    let live = self
                        .steps
                        .get(&id)
                        .and_then(|step| step.loop_state.as_ref())
                        .is_some_and(|state| {
                            matches!(state.status.get(index), Some(LoopItemStatus::Inflight))
                        });
                    if !live {
                        continue;
                    }
                    if let Some(state) = self
                        .steps
                        .get_mut(&id)
                        .and_then(|step| step.loop_state.as_mut())
                    {
                        if let Some(token) = state.tokens.remove(&index) {
                            token.cancel();
                        }
                        state.deadlines.remove(&index);
                        state.inflight.remove(&index);
                    }
                    if let Some(service) = &service {
                        release_target(env, service);
                    }
                    self.in_flight = self.in_flight.saturating_sub(1);
                    self.fail_loop_item(&id, index, failure, now, clock, env);
                }
                None => {
                    if let Some(step) = self.steps.get_mut(&id) {
                        if let Some(token) = step.token.take() {
                            token.cancel();
                        }
                        step.deadline_ms = None;
                        step.token = None;
                    }
                    if let Some(service) = &service {
                        release_target(env, service);
                    }
                    self.in_flight = self.in_flight.saturating_sub(1);
                    self.fail_step(&id, failure, now, clock, env);
                }
            }
        }
    }

    fn wake_retries(&mut self, now_ms: u64) {
        for step in self.steps.values_mut() {
            if step.state == StepState::Pending && step.retry_at_ms.is_some_and(|at| at <= now_ms) {
                step.retry_at_ms = None;
            }
        }
    }

    fn fail_step(&mut self, id: &str, failure: Failure, now: Now, clock: &Clock, env: &mut RunEnv) {
        let now_ms = clock.epoch_ms();
        let (safe, attempts, backoff) = {
            let Some(step) = self.steps.get(id) else {
                return;
            };
            let safe = step.facts.is_some_and(|facts| {
                failure.retry.shape() == RetryShape::Retryable
                    && (facts.effect == crate::kernel::contract::Effect::Read || facts.idempotent)
            });
            let Some(definition) = self.flow.step(id) else {
                return;
            };
            (
                safe,
                effective_attempts(definition, env.retry),
                retry_backoff(&failure, definition, env.retry),
            )
        };
        if safe
            && self
                .steps
                .get(id)
                .is_some_and(|step| step.item_attempts < attempts)
            && !self.cancelled
        {
            if let Some(step) = self.steps.get_mut(id) {
                step.state = StepState::Pending;
                step.retry_at_ms = Some(now.mono_ms + backoff);
                step.last_failure = Some(failure);
                step.deadline_ms = None;
                step.token = None;
            }
            return;
        }
        self.settle_failed(id, failure, now_ms, clock, env);
    }

    /// 一轮 repeat 完成：求值 until，决定继续、成功或超限失败（#592）。
    fn repeat_round_done(
        &mut self,
        id: &str,
        reply: Value,
        now: Now,
        clock: &Clock,
        env: &mut RunEnv,
    ) {
        let Some(step) = self.flow.step(id).cloned() else {
            return;
        };
        let Some(repeat) = step.repeat.as_ref() else {
            return;
        };
        let done = match self.eval_reply_bool(&repeat.until, &reply) {
            Ok(done) => done,
            Err(error) => {
                self.settle_failed(id, eval_failure(error), clock.epoch_ms(), clock, env);
                return;
            }
        };
        let rounds = self
            .steps
            .get(id)
            .and_then(|state| state.repeat_state.as_ref())
            .map(|state| state.rounds + 1)
            .unwrap_or(1);
        if done {
            let output = match step.output.as_ref() {
                None => reply,
                Some(mapping) => match self.eval_output(mapping, &reply, None, None) {
                    Ok(output) => output,
                    Err(error) => {
                        self.settle_failed(id, eval_failure(error), clock.epoch_ms(), clock, env);
                        return;
                    }
                },
            };
            if let Some(state) = self.steps.get_mut(id) {
                state.item_attempts = 0;
                if let Some(repeat_state) = state.repeat_state.as_mut() {
                    repeat_state.rounds = rounds;
                }
            }
            self.succeed_step(id, output, clock.epoch_ms(), clock, env);
            return;
        }
        if rounds >= repeat.max {
            if let Some(state) = self.steps.get_mut(id) {
                if let Some(repeat_state) = state.repeat_state.as_mut() {
                    repeat_state.rounds = rounds;
                }
            }
            self.settle_failed(
                id,
                Failure::new(
                    Class::ImplementationError,
                    Retry::Never,
                    format!("repeat.until still false after {rounds} rounds"),
                ),
                clock.epoch_ms(),
                clock,
                env,
            );
            return;
        }
        if let Some(state) = self.steps.get_mut(id) {
            state.state = StepState::Pending;
            state.token = None;
            state.deadline_ms = None;
            // 每一轮有自己的重试预算（#592）：轮数不消耗 step 的重试次数。
            state.item_attempts = 0;
            if let Some(repeat_state) = state.repeat_state.as_mut() {
                repeat_state.rounds = rounds;
                repeat_state.next_at_ms = Some(now.mono_ms + repeat.interval_ms);
            }
        }
    }

    /// 在派发 `id` 之前把整条 run 停进 `Paused`（#591）。
    pub(crate) fn pause(&mut self, id: &str, now: Now, clock: &Clock, env: &mut RunEnv) {
        self.record.state = RunState::Paused;
        self.record.gate_step = Some(id.to_string());
        self.record.paused_at = Some(iso8601(clock.epoch_ms()));
        self.paused_mono_ms = Some(now.mono_ms);
        save(&self.record, env);
    }

    /// 批准当前闸门：回到 Running，并把暂停时长从墙钟预算里扣掉（#591）。
    pub(crate) fn approve(
        &mut self,
        note: Option<String>,
        now: Now,
        clock: &Clock,
        env: &mut RunEnv,
    ) -> bool {
        if self.record.state != RunState::Paused {
            return false;
        }
        if let (Some(start), Some(paused)) = (self.start_mono_ms, self.paused_mono_ms) {
            self.start_mono_ms = Some(start + now.mono_ms.saturating_sub(paused));
        }
        let gate = self.record.gate_step.clone();
        if let Some(gate) = &gate {
            if let Some(step) = self.steps.get_mut(gate) {
                step.gate_approved = true;
            }
        }
        self.record.state = RunState::Running;
        let approved_at = iso8601(clock.epoch_ms());
        self.record.approved_at = Some(approved_at.clone());
        self.record.approve_note = note.clone();
        self.record.paused_at = None;
        if let Some(step) = gate {
            self.record
                .approvals
                .push(crate::orchestrate::model::run::GateApproval {
                    step,
                    approved_at,
                    note,
                });
        }
        save(&self.record, env);
        true
    }

    /// 父 step 的取消 token 是否已触发（#589）。
    pub(crate) fn parent_cancelled(&self) -> bool {
        self.parent_cancel
            .as_ref()
            .is_some_and(|cancel| cancel.is_cancelled())
    }

    fn all_settled(&self) -> bool {
        self.steps.values().all(|step| step.state.is_settled())
    }

    fn eval_value(
        &self,
        expr: &crate::orchestrate::model::Expr,
        item: Option<&Value>,
        index: Option<usize>,
    ) -> Result<Value, EvalError> {
        let views = self.views();
        let scope = Scope {
            input: &self.input,
            consts: &self.flow.consts,
            steps: &views,
            run: None,
            reply: None,
            item,
            index,
            acc: None,
            chunk: None,
        };
        evaluate(expr, &scope)
    }

    fn eval_bool(
        &self,
        expr: &crate::orchestrate::model::Expr,
        item: Option<&Value>,
        index: Option<usize>,
    ) -> Result<bool, EvalError> {
        let views = self.views();
        let scope = Scope {
            input: &self.input,
            consts: &self.flow.consts,
            steps: &views,
            run: None,
            reply: None,
            item,
            index,
            acc: None,
            chunk: None,
        };
        evaluate_bool(expr, &scope)
    }

    /// `repeat.until` 的求值：`/reply` 可见（#592）。
    fn eval_reply_bool(
        &self,
        expr: &crate::orchestrate::model::Expr,
        reply: &Value,
    ) -> Result<bool, EvalError> {
        let views = self.views();
        let scope = Scope {
            input: &self.input,
            consts: &self.flow.consts,
            steps: &views,
            run: None,
            reply: Some(reply),
            item: None,
            index: None,
            acc: None,
            chunk: None,
        };
        evaluate_bool(expr, &scope)
    }

    fn eval_when(&self, expr: &crate::orchestrate::model::Expr) -> Result<bool, EvalError> {
        self.eval_bool(expr, None, None)
    }

    fn eval_output(
        &self,
        expr: &crate::orchestrate::model::Expr,
        reply: &Value,
        item: Option<&Value>,
        index: Option<usize>,
    ) -> Result<Value, EvalError> {
        let views = self.views();
        let scope = Scope {
            input: &self.input,
            consts: &self.flow.consts,
            steps: &views,
            run: None,
            reply: Some(reply),
            item,
            index,
            acc: None,
            chunk: None,
        };
        evaluate(expr, &scope)
    }

    fn views(&self) -> BTreeMap<String, StepView<'_>> {
        self.steps
            .iter()
            .map(|(id, step)| {
                (
                    id.clone(),
                    StepView {
                        state: step.state,
                        class: step.class.as_deref(),
                        output: step.output.as_ref(),
                    },
                )
            })
            .collect()
    }
}

fn eval_failure(error: EvalError) -> Failure {
    Failure::new(Class::ImplementationError, Retry::Never, error.detail)
}

/// 一次输入采集的结果（#579）：记录字段与 blob 引用一起走，避免三处
/// 重复赋值。
pub(crate) struct InputCapture {
    preview: String,
    truncated: bool,
    blob: Option<String>,
}

impl InputCapture {
    pub(crate) fn apply(self, record: &mut crate::orchestrate::model::run::RunRecord) {
        record.input_preview = Some(self.preview);
        record.input_truncated = self.truncated;
        record.input_blob = self.blob;
    }
}

/// 记录一条 run 的输入（#579）：前 8 KiB 进预览，超限时把完整序列化内容写成
/// `sha256:` blob。写 blob 失败只影响 `input_blob`，预览照记，并留一条 warn
/// （失败不能静默，否则丢的正是排障要的输入）。
pub(crate) fn capture_input(
    store: &crate::orchestrate::ops::store::FileStore,
    log: &mut Option<crate::platform::log::LogSink>,
    now_ms: u64,
    run_id: &str,
    input: &Value,
) -> InputCapture {
    let (preview, truncated, text) = settle::preview_parts(input);
    let blob = if truncated {
        match store.put_blob(text.as_bytes()) {
            Ok(id) => Some(id),
            Err(error) => {
                log_line(
                    log,
                    now_ms,
                    Level::Warn,
                    &format!("run {run_id} input blob write failed: {error}"),
                );
                None
            }
        }
    } else {
        None
    };
    InputCapture {
        preview,
        truncated,
        blob,
    }
}

/// 写一条缓存；失败与「值太大跳过」都只记日志，绝不影响 step（#594）。
fn store_cache(env: &mut RunEnv, now_ms: u64, key: &str, value: &Value) {
    match env.cache.put(key, value) {
        Ok(true) => {}
        Ok(false) => log_line(
            env.log,
            now_ms,
            Level::Warn,
            "flow-cache entry skipped: value is larger than the cache limit",
        ),
        Err(error) => log_line(
            env.log,
            now_ms,
            Level::Warn,
            &format!("flow-cache write failed: {error}"),
        ),
    }
}

fn save(record: &RunRecord, env: &mut RunEnv) {
    if let Err(error) = env.store.save(record) {
        log_line(
            env.log,
            0,
            Level::Error,
            &format!("run {} record write failed: {}", record.id, error),
        );
    }
}

/// 类别建议的退避值，不在这里夹帽：步骤的硬帽（`flow_retry_backoff_max_ms`）
/// 由 [`retry_backoff`] 统一施加（#584）。
pub(super) fn class_backoff(failure: &Failure) -> u64 {
    match failure.retry {
        Retry::After(delay) => delay.as_millis() as u64,
        Retry::Never | Retry::Now => 0,
    }
}

/// 通知重试沿用自己的 5s 上限；步骤重试走 [`retry_backoff`]（#584）。
pub(super) fn backoff_ms(failure: &Failure) -> u64 {
    class_backoff(failure).min(MAX_BACKOFF_MS)
}

/// 生效的重试次数（#584）：显式 `retry.attempts` > stream 的 1 > 全局
/// `flow_retry_attempts`。stream 的默认 1 不受全局键影响。
pub(super) fn effective_attempts(step: &Step, limits: RetryLimits) -> u32 {
    if let Some(attempts) = step.retry.as_ref().and_then(|retry| retry.attempts) {
        return u32::from(attempts);
    }
    if step.stream.is_some() {
        1
    } else {
        limits.attempts.max(1)
    }
}

/// 生效的退避（#584）：显式 `backoff_ms` 覆盖类别建议值，再夹到全局帽。
pub(super) fn retry_backoff(failure: &Failure, step: &Step, limits: RetryLimits) -> u64 {
    let base = step
        .retry
        .as_ref()
        .and_then(|retry| retry.backoff_ms)
        .unwrap_or_else(|| class_backoff(failure));
    base.min(limits.backoff_max_ms)
}

mod checkpoint;
mod dispatch;
mod end;
mod env;
mod events;
mod loops;
mod settle;
mod stream;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_backoff_is_capped_at_five_seconds() {
        let after = Failure::new(
            Class::Timeout,
            Retry::After(Duration::from_secs(60)),
            "slow",
        );
        assert_eq!(backoff_ms(&after), MAX_BACKOFF_MS);
        let never = Failure::new(Class::ImplementationError, Retry::Never, "no");
        assert_eq!(backoff_ms(&never), 0);
    }
}
