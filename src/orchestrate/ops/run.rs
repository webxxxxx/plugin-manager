//! One live run: the DAG scheduler, retries, loops, joins and the run record.
//!
//! The engine admits and cancels runs; `ActiveRun` owns everything that happens
//! between admission and the terminal state. Step calls only leave through
//! `StepCalls`, so the scheduler can be tested with a scripted caller.

use std::cell::Cell;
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
use super::eval::{evaluate_bool_in, evaluate_in, EvalCaps, EvalError, EvalWork, Scope, StepView};
use super::log_line;
use dispatch::release_target;

pub(crate) use env::{RetryLimits, RunBudget, RunEnd, RunEnv};
use env::{MAX_LOOP_FAILURES, PREVIEW_BYTES};
pub(crate) use journal::{put_blob, read_blob, RunJournal};
pub(crate) use settle::preview;

mod checkpoint;
mod control;
mod dispatch;
mod end;
mod env;
mod eval;
mod events;
mod items;
mod journal;
mod loops;
mod resume;
mod retry;
mod schedule;
mod settle;
mod stream;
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
    /// 这一步至少有一次真实派发（缓存未命中）：混合 loop 不算「全命中」。
    cache_missed: bool,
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
    /// 写进 journal 的 mapped output blob（#692）：snapshot 与恢复都用它。
    journal_output: Option<String>,
    /// 恢复重试沿用的幂等键（#692）：同一 step/item 的每次 attempt 共用。
    idempotency: Option<String>,
    /// 崩溃在 step.completed 之后、step.settled 之前：结果已经在 journal 里，
    /// 恢复时直接按它结算，不重放调用（#692）。
    recovered_completion: Option<RecoveredCompletion>,
    /// loop item 的逐项重放状态（#693）；恢复首 tick 消费。
    loop_replay: Option<LoopReplay>,
    /// repeat 的逐轮重放状态（#693）；恢复首 tick 消费。
    repeat_replay: Option<RepeatReplay>,
    /// 暂停在某个未知 repeat 轮次上（#693）；等 flow.recover。
    recovered_round: Option<u64>,
}

/// loop item 在 journal 里的最后状态（#693）。
#[derive(Clone)]
pub(super) enum ItemReplay {
    SettledSucceeded {
        value: Option<Value>,
        blob: Option<String>,
    },
    SettledFailed {
        class: Option<String>,
        detail: Option<String>,
    },
    SettledSkipped,
    SettledPending,
    Completed {
        state: StepState,
        reply: Option<Value>,
        class: Option<String>,
        detail: Option<String>,
    },
    Dispatched,
}

#[derive(Clone, Default)]
pub(super) struct LoopReplay {
    pub(super) items: BTreeMap<usize, ItemReplay>,
    pub(super) attempts: BTreeMap<usize, u32>,
}

#[derive(Clone)]
pub(super) struct RoundReplay {
    pub(super) state: StepState,
    pub(super) reply: Option<Value>,
    pub(super) class: Option<String>,
    pub(super) detail: Option<String>,
}

#[derive(Clone, Default)]
pub(super) struct RepeatReplay {
    pub(super) completed: BTreeMap<u64, RoundReplay>,
    pub(super) settled: std::collections::BTreeSet<u64>,
    pub(super) dispatched_round: Option<u64>,
}

/// 旧 run 里一个 loop item 的结算记录，用来给新 run 做种子（#693）。
#[derive(Clone)]
pub(crate) struct ItemSeed {
    pub(crate) state: StepState,
    pub(crate) value: Option<Value>,
    pub(crate) blob: Option<String>,
    pub(crate) class: Option<String>,
    pub(crate) detail: Option<String>,
}

/// journal 里已经记下的调用结果（#692）：恢复时只要跑 output 映射与结算。
#[derive(Clone)]
pub(super) struct RecoveredCompletion {
    pub(super) state: StepState,
    pub(super) output: Option<Value>,
    pub(super) class: Option<String>,
    pub(super) detail: Option<String>,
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
    /// 每个成功项的 output blob 引用（#693）：snapshot 只存引用，不复制值。
    blobs: Vec<Option<String>>,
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
    pub(crate) flow: Arc<crate::orchestrate::model::Flow>,
    pub(crate) binding: Arc<Value>,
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
    /// 表达式求值的工作量与上限（#604），按 run 计。
    eval_work: Cell<EvalWork>,
    eval_caps: EvalCaps,
    pub(crate) finished: bool,
    cancelled: bool,
    /// 进入 Paused 的单调时刻，用于批准后把暂停时长从墙钟预算里扣掉（#591）。
    pub(crate) paused_mono_ms: Option<u64>,
    /// 父 step 的取消 token（#589）：父 run 取消或该 step 超时都会触发它。
    parent_cancel: Option<crate::kernel::contract::CancelToken>,
    /// 这条 run 的 journal 写入端（#692）；`None` 只出现在单元测试直接构造的
    /// run 上，引擎派生的 run 一定有。
    journal: Option<RunJournal>,
    /// 从 journal 恢复出来、还没分流未知 in-flight step（#692）。
    pending_triage: bool,
    /// 这条 run 是从 journal 恢复出来的（#692）：级联取消要补上丢失的
    /// parent_cancel token 的缺口。
    recovered: bool,
    /// run.queued 的输入/定义 blob 引用（#693）：compact 删掉 run.queued 之后，
    /// snapshot 靠它们恢复 run 的输入与 flow 定义。
    input_ref: Option<String>,
    binding_ref: Option<String>,
    /// 子 run 暂停期间冻结的 step（#591 × #589）：不再判超时。
    pub(crate) suspended_steps: std::collections::BTreeSet<String>,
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
        flow: Arc<crate::orchestrate::model::Flow>,
        binding: Arc<Value>,
        input: Value,
        trigger: Trigger,
        reply: Option<ReplySink>,
        now_ms: u64,
        parallel_steps: u32,
        checkpoint: bool,
        eval_caps: EvalCaps,
        parent: Option<crate::kernel::contract::ParentRef>,
        parent_cancel: Option<crate::kernel::contract::CancelToken>,
    ) -> ActiveRun {
        let input_bytes = crate::orchestrate::ops::json_bytes(&input);
        let steps: Vec<StepRecord> = flow
            .steps
            .iter()
            .map(|step| StepRecord {
                queue_ms: None,
                repeat_: None,
                cached: false,
                id: step.id.clone(),
                target: step
                    .target
                    .as_ref()
                    .map(|target| format!("{}.{}", target.service, target.capability)),
                state: StepState::Pending,
                attempts: 0,
                started_at: None,
                finished_at: None,
                duration_ms: None,
                class: None,
                detail: None,
                skip_reason: None,
                admission: None,
                output_bytes: None,
                output_preview: None,
                truncated: false,
                blob: None,
                events: Vec::new(),
                events_truncated: false,
                events_dropped: 0,
                loop_: None,
                resumed: false,
                operator: false,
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
            resumed_item: None,
            resumed_force: false,
            gate_step: None,
            paused_at: None,
            approved_at: None,
            approve_note: None,
            approvals: Vec::new(),
            pause_reason: None,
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
                    cache_missed: false,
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
                    journal_output: None,
                    idempotency: None,
                    recovered_completion: None,
                    loop_replay: None,
                    repeat_replay: None,
                    recovered_round: None,
                },
            );
        }
        let order: Vec<String> = flow.steps.iter().map(|step| step.id.clone()).collect();
        let parallel_steps = flow
            .limits
            .max_parallel_steps
            .unwrap_or(parallel_steps)
            .max(1) as usize;
        ActiveRun {
            record,
            flow,
            binding,
            service,
            input,
            reply,
            steps: map,
            order,
            parallel_steps,
            checkpoint,
            checkpoint_written: false,
            failure_checkpointed: false,
            resumed_step: None,
            in_flight: 0,
            budget_steps: 0,
            eval_work: Cell::new(EvalWork::default()),
            eval_caps,
            bytes: 0,
            event_bytes: 0,
            finished: false,
            cancelled: false,
            paused_mono_ms: None,
            parent_cancel,
            suspended_steps: std::collections::BTreeSet::new(),
            end_outcome: None,
            queued_ms: now_ms,
            started_ms: None,
            start_mono_ms: None,
            journal: None,
            pending_triage: false,
            recovered: false,
            input_ref: None,
            binding_ref: None,
        }
    }

    /// 接上这条 run 的 journal（#692）。引擎派生 run 后第一件事。
    pub(crate) fn attach_journal(&mut self, journal: RunJournal) {
        self.journal = Some(journal);
    }

    /// 把 journal 写入端交给引擎（通知 outbox 在 run 结束后还要写事件）。
    pub(crate) fn take_journal(&mut self) -> Option<RunJournal> {
        self.journal.take()
    }

    /// 通知 outbox 在 run 终态之后写 `notification.queued` 用。
    pub(crate) fn journal_mut(&mut self) -> Option<&mut RunJournal> {
        self.journal.as_mut()
    }

    /// 已写进记录的输出字节数（恢复时做 size 检查用）。
    pub(crate) fn output_bytes(&self) -> usize {
        self.bytes
    }

    /// 这条 run 是不是从 journal 恢复出来的（#692）。
    pub(crate) fn recovered_flag(&self) -> bool {
        self.recovered
    }

    /// 恢复出来的暂停 run：暂停计时从重启这一刻重新开始（#692）。
    pub(crate) fn restart_pause_clock(&mut self, mono_ms: u64) {
        self.paused_mono_ms = Some(mono_ms);
    }

    /// 是否还有不能自动结算的未知 in-flight step（#692）：决定 --step 裁决
    /// 之后 run 能不能继续。带 recovered_completion 的步骤由 triage 自动结算。
    pub(crate) fn unknown_steps_remain(&self) -> bool {
        self.steps.values().any(|step| {
            let loop_inflight = step
                .loop_state
                .as_ref()
                .is_some_and(|loop_state| loop_state.status.contains(&LoopItemStatus::Inflight));
            // loop step 没有在飞 item 时不算未知：剩下的 Pending 项会被调度。
            let step_unknown = step.state == StepState::Running
                && step.recovered_completion.is_none()
                && (step.loop_state.is_none() || loop_inflight);
            step_unknown || step.recovered_round.is_some() || loop_inflight
        })
    }

    /// 恢复出来的 run 是否还要分流未知 in-flight step（#692）。
    pub(crate) fn pending_triage(&self) -> bool {
        self.pending_triage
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
        self.record_started(now_ms, env);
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
            .and_then(|step| step.target.as_ref())
            .map(|target| target.service.clone());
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
            // #692：先把调用结果写进 journal，再结算。
            if !self.record_result(&done, Some(index as u64), now_ms, env) {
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
        // #692：先把调用结果写进 journal，再结算。
        if !self.record_result(&done, None, now_ms, env) {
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
                    Some(mapping) => match self.eval_output(mapping, &value, None, None) {
                        Ok(output) => output,
                        Err(error) => {
                            self.fail_step(&done.step, eval_failure(error), now, clock, env);
                            return;
                        }
                    },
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
                // 值节点不占调用名额，也不该被满额的在飞调用挡住（#601）。
                let is_call = self
                    .flow
                    .step(&id)
                    .is_some_and(|step| step.target.is_some());
                if is_call && self.in_flight >= self.parallel_limit() {
                    continue;
                }
                if top_up {
                    let Some(facts) = facts else {
                        continue;
                    };
                    let Some(plan) = self.dispatch_plan(&id) else {
                        continue;
                    };
                    let before = self.in_flight;
                    self.schedule_loop(&id, &plan, facts, now, clock, env, calls);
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
