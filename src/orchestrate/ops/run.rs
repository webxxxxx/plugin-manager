//! One live run: the DAG scheduler, retries, loops, joins and the run record.
//!
//! The engine admits and cancels runs; `ActiveRun` owns everything that happens
//! between admission and the terminal state. Step calls only leave through
//! `StepCalls`, so the scheduler can be tested with a scripted caller.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::mpsc::Sender;
use std::time::Duration;

use serde_json::Value;

use crate::kernel::contract::{CancelToken, Reply, ReplySink};
use crate::kernel::failure::{Class, Failure, Retry, RetryShape};
use crate::orchestrate::model::run::{
    LoopFailure, LoopRecord, Notification, NotificationState, RunError, RunRecord, RunState,
    SkipReason, StepRecord, StepState, Trigger,
};
use crate::orchestrate::model::step::Step;
use crate::orchestrate::model::Join;
use crate::platform::clock::{iso8601, Clock, Now};
use crate::platform::log::LogSink;

use super::calls::{StepCalls, StepDone, TargetFacts};
use super::checkpoint::{Checkpoint, CheckpointMeta, CheckpointStore, StepCheckpoint};
use super::eval::{evaluate, evaluate_bool, EvalError, Scope, StepView};
use super::log_line;
use super::store::FileStore;

/// The static bounds from 490 §4. They guard one run, not the definition.
const MAX_RUN_STEPS: u32 = 1024;
const MAX_RUN_BYTES: usize = 8 * 1024 * 1024;
pub(super) const MAX_ATTEMPTS: u32 = 3;
pub(super) const MAX_BACKOFF_MS: u64 = 5_000;
const PREVIEW_BYTES: usize = 8 * 1024;
const MAX_LOOP_FAILURES: usize = 32;

pub(crate) struct RunEnv<'a> {
    pub store: &'a FileStore,
    pub checkpoints: &'a CheckpointStore,
    pub log: &'a mut Option<LogSink>,
    pub done: Sender<StepDone>,
}

/// What `advance` decided for the engine.
pub(crate) enum RunEnd {
    Continue,
    Finished(Result<Reply, Failure>),
}

struct StepRun {
    record_index: usize,
    state: StepState,
    attempts: u32,
    /// Attempts for the current loop item; reset when the item succeeds.
    item_attempts: u32,
    facts: Option<TargetFacts>,
    token: Option<CancelToken>,
    deadline_ms: Option<u64>,
    started_ms: Option<u64>,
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
    current_item: Option<Value>,
    current_index: Option<usize>,
}

struct LoopState {
    items: Vec<Value>,
    next: usize,
    filtered: u32,
    succeeded: u32,
    failed: u32,
    failures: Vec<LoopFailure>,
    outputs: Vec<Value>,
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
    finished: bool,
    cancelled: bool,
    end_outcome: Option<Result<Reply, Failure>>,
    queued_ms: u64,
    started_ms: Option<u64>,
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
    ) -> ActiveRun {
        let input_bytes = serde_json::to_vec(&input)
            .map(|bytes| bytes.len())
            .unwrap_or(0);
        let steps: Vec<StepRecord> = flow
            .steps
            .iter()
            .map(|step| StepRecord {
                id: step.id.clone(),
                target: format!("{}.{}", step.target.service, step.target.capability),
                state: StepState::Pending,
                attempts: 0,
                started_at: None,
                finished_at: None,
                duration_ms: None,
                class: None,
                skip_reason: None,
                output_bytes: None,
                output_preview: None,
                truncated: false,
                blob: None,
                loop_: None,
                resumed: false,
            })
            .collect();
        let record = RunRecord {
            schema: 1,
            id,
            flow: service.clone(),
            trigger,
            state: RunState::Queued,
            partial: false,
            input_bytes,
            queued_at: iso8601(now_ms),
            started_at: None,
            finished_at: None,
            steps,
            error: None,
            notification: None,
            resumed_from: None,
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
                    facts: None,
                    token: None,
                    deadline_ms: None,
                    started_ms: None,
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
                    current_item: None,
                    current_index: None,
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
            finished: false,
            cancelled: false,
            end_outcome: None,
            queued_ms: now_ms,
            started_ms: None,
        }
    }

    pub(crate) fn mark_started(&mut self, now_ms: u64, env: &mut RunEnv) {
        self.record.state = RunState::Running;
        self.record.started_at = Some(iso8601(now_ms));
        self.started_ms = Some(now_ms);
        if let Err(error) = env.store.save(&self.record) {
            log_line(
                env.log,
                now_ms,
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
        let Some(step) = self.steps.get_mut(&done.step) else {
            return;
        };
        if step.state != StepState::Running || step.attempts != done.attempt {
            return;
        }
        let is_loop = step.loop_state.is_some();
        step.token = None;
        step.deadline_ms = None;
        self.in_flight = self.in_flight.saturating_sub(1);
        match done.outcome {
            Ok(value) if is_loop => self.loop_item_succeeded(&done.step, value, now, clock, env),
            Ok(value) => {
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
        let now_ms = clock.epoch_ms();
        self.expire_deadlines(now.mono_ms, now_ms, clock, env);
        if self.finished {
            return RunEnd::Continue;
        }
        self.wake_retries(now.mono_ms);
        loop {
            let mut changed = false;
            for id in self.order.clone() {
                if self.finished {
                    break;
                }
                let Some(step) = self.steps.get(&id) else {
                    continue;
                };
                if step.state != StepState::Pending {
                    continue;
                }
                if step.retry_at_ms.is_some_and(|at| at > now.mono_ms) {
                    continue;
                }
                if !self.needs_settled(&id) {
                    continue;
                }
                if self.in_flight >= self.parallel_limit() {
                    continue;
                }
                self.schedule(&id, now, clock, env, calls);
                changed = true;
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

    fn schedule(
        &mut self,
        id: &str,
        now: Now,
        clock: &Clock,
        env: &mut RunEnv,
        calls: &mut dyn StepCalls,
    ) {
        let Some(step) = self.flow.step(id).cloned() else {
            return;
        };
        let join = self.join_admits(&step);
        if !join {
            self.settle_skipped(id, SkipReason::Join, clock.epoch_ms(), env);
            return;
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
                    return;
                }
                Err(error) => {
                    self.settle_failed(id, eval_failure(error), clock.epoch_ms(), clock, env);
                    return;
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
            return;
        };
        if let Some(step) = self.steps.get_mut(id) {
            step.facts = Some(facts);
        }
        if step.loop_.is_some() {
            self.schedule_loop(id, &step, facts, now, clock, env, calls);
        } else {
            self.dispatch(id, &step, facts, None, None, clock, env, calls);
        }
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

    #[allow(clippy::too_many_arguments)]
    fn dispatch(
        &mut self,
        id: &str,
        step: &Step,
        facts: TargetFacts,
        item: Option<Value>,
        index: Option<usize>,
        clock: &Clock,
        env: &mut RunEnv,
        calls: &mut dyn StepCalls,
    ) {
        if self.budget_steps >= MAX_RUN_STEPS {
            self.fail_run(
                Failure::new(
                    Class::ImplementationError,
                    Retry::Never,
                    format!("run budget exceeded: more than {MAX_RUN_STEPS} step calls"),
                ),
                clock.epoch_ms(),
                env,
            );
            return;
        }
        let input = match self.steps.get(id).and_then(|step| step.fixed_input.clone()) {
            Some(input) => input,
            None => match self.eval_value(&step.input, item.as_ref(), index) {
                Ok(value) => value,
                Err(error) => {
                    self.settle_failed(id, eval_failure(error), clock.epoch_ms(), clock, env);
                    return;
                }
            },
        };
        let timeout = step
            .timeout_secs
            .map(Duration::from_secs)
            .unwrap_or(facts.default_timeout);
        let attempt = {
            let Some(state) = self.steps.get_mut(id) else {
                return;
            };
            state.attempts += 1;
            state.item_attempts += 1;
            state.state = StepState::Running;
            state.current_input = Some(input.clone());
            state.current_item = item;
            state.current_index = index;
            state.retry_at_ms = None;
            if state.started_ms.is_none() {
                state.started_ms = Some(clock.epoch_ms());
                state.started_at = Some(iso8601(clock.epoch_ms()));
            }
            state.attempts
        };
        self.budget_steps += 1;
        let run_id = self.record.id.clone();
        let step_id = id.to_string();
        let tx = env.done.clone();
        let done: ReplySink = Box::new(move |outcome| {
            let outcome = match outcome {
                Ok(Reply::Value(value)) => Ok(value),
                Err(failure) => Err(failure),
            };
            let _ = tx.send(StepDone {
                run: run_id,
                step: step_id,
                attempt,
                outcome,
            });
        });
        match calls.invoke(
            &step.target.service,
            &step.target.capability,
            input,
            timeout,
            done,
        ) {
            Ok(token) => {
                self.in_flight += 1;
                if let Some(state) = self.steps.get_mut(id) {
                    state.token = Some(token);
                    state.deadline_ms = Some(clock.now().mono_ms + timeout.as_millis() as u64);
                }
            }
            Err(error) => {
                if let Some(state) = self.steps.get_mut(id) {
                    state.deadline_ms = None;
                }
                self.fail_step(id, error.into_failure(), clock.now(), clock, env);
            }
        }
    }

    fn expire_deadlines(
        &mut self,
        now_ms: u64,
        now_epoch_ms: u64,
        clock: &Clock,
        env: &mut RunEnv,
    ) {
        let expired: Vec<String> = self
            .steps
            .iter()
            .filter(|(_, step)| {
                step.state == StepState::Running
                    && step.deadline_ms.is_some_and(|deadline| deadline <= now_ms)
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in expired {
            if let Some(step) = self.steps.get_mut(&id) {
                if let Some(token) = step.token.take() {
                    token.cancel();
                }
                step.deadline_ms = None;
                step.token = None;
            }
            self.in_flight = self.in_flight.saturating_sub(1);
            let failure = Failure::new(
                Class::Timeout,
                Retry::After(Duration::from_secs(1)),
                "step timed out",
            );
            let now = Now {
                mono_ms: now_ms,
                epoch_secs: now_epoch_ms / 1000,
            };
            self.fail_step(&id, failure, now, clock, env);
        }
    }

    fn wake_retries(&mut self, now_ms: u64) {
        for step in self.steps.values_mut() {
            if step.state == StepState::Pending && step.retry_at_ms.is_some_and(|at| at <= now_ms) {
                step.retry_at_ms = None;
            }
        }
    }

    /// Seed a resumed run: the failed/selected step keeps its stored input,
    /// completed ancestors are inherited as succeeded, and every step downstream
    /// of the resume point starts pending again.
    pub(crate) fn seed_resume(&mut self, checkpoint: &Checkpoint, from: &str) {
        self.resumed_step = Some(from.to_string());
        let mut downstream: BTreeSet<String> = BTreeSet::new();
        downstream.insert(from.to_string());
        loop {
            let mut changed = false;
            for step in &self.flow.steps {
                if downstream.contains(&step.id) {
                    continue;
                }
                if step.needs.iter().any(|need| downstream.contains(need)) {
                    downstream.insert(step.id.clone());
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        let order = self.order.clone();
        for id in order {
            let cp = checkpoint.steps.get(&id);
            if id == from {
                if let (Some(cp), Some(step)) = (cp, self.steps.get_mut(&id)) {
                    step.fixed_input = Some(cp.input.clone());
                }
                continue;
            }
            if downstream.contains(&id) {
                continue;
            }
            let Some(cp) = cp else {
                continue;
            };
            if cp.state != StepState::Succeeded {
                continue;
            }
            let output = cp.output.clone().unwrap_or(Value::Null);
            let bytes = serde_json::to_vec(&output)
                .map(|bytes| bytes.len())
                .unwrap_or(0);
            let (preview, truncated, blob) = settle::preview(&output);
            let (Some(step), record) = (self.steps.get_mut(&id), &mut self.record.steps) else {
                continue;
            };
            step.state = StepState::Succeeded;
            step.output = cp.output.clone();
            let record = &mut record[step.record_index];
            record.state = StepState::Succeeded;
            record.resumed = true;
            record.output_bytes = Some(bytes);
            record.output_preview = Some(preview);
            record.truncated = truncated;
            record.blob = blob;
            record.loop_ = cp.loop_.clone();
        }
    }

    /// Persist one step when the flow enabled per-step checkpointing. A failed
    /// write is logged and never fails the run.
    fn persist_step(
        &mut self,
        id: &str,
        state: StepState,
        error: Option<RunError>,
        now_ms: u64,
        env: &mut RunEnv,
    ) {
        if !self.checkpoint {
            return;
        }
        let Some(step) = self.steps.get(id) else {
            return;
        };
        let checkpoint = StepCheckpoint {
            id: id.to_string(),
            state,
            input: step.current_input.clone().unwrap_or(Value::Null),
            output: step.output.clone(),
            error,
            loop_: step.loop_state.as_ref().map(settle::loop_record),
        };
        if let Err(error) = env
            .checkpoints
            .save_step(&self.service, &self.record.id, &checkpoint)
        {
            log_line(
                env.log,
                now_ms,
                &format!(
                    "run {} checkpoint {id} write failed: {error}",
                    self.record.id
                ),
            );
        }
        self.checkpoint_written = true;
    }

    /// Persist the failure checkpoint when the flow did not enable per-step
    /// checkpointing: every completed output plus the failed step's input.
    fn persist_failure(
        &mut self,
        failed: Option<(&str, &RunError)>,
        now_ms: u64,
        env: &mut RunEnv,
    ) {
        if self.checkpoint || self.failure_checkpointed {
            return;
        }
        self.failure_checkpointed = true;
        let meta = self.checkpoint_meta("failure");
        if let Err(error) = env.checkpoints.save_meta(&meta) {
            log_line(
                env.log,
                now_ms,
                &format!(
                    "run {} checkpoint meta write failed: {error}",
                    self.record.id
                ),
            );
            return;
        }
        let failed_id = failed.map(|(id, _)| id.to_string());
        for (id, step) in &self.steps {
            if step.state != StepState::Succeeded && Some(id) != failed_id.as_ref() {
                continue;
            }
            let checkpoint = StepCheckpoint {
                id: id.clone(),
                state: step.state,
                input: step.current_input.clone().unwrap_or(Value::Null),
                output: step.output.clone(),
                error: failed.and_then(|(failed, error)| (failed == id).then(|| error.clone())),
                loop_: step.loop_state.as_ref().map(settle::loop_record),
            };
            if let Err(error) =
                env.checkpoints
                    .save_step(&self.service, &self.record.id, &checkpoint)
            {
                log_line(
                    env.log,
                    now_ms,
                    &format!(
                        "run {} checkpoint {id} write failed: {error}",
                        self.record.id
                    ),
                );
            }
        }
        self.checkpoint_written = true;
    }

    fn checkpoint_meta(&self, mode: &str) -> CheckpointMeta {
        CheckpointMeta {
            schema: 1,
            run: self.record.id.clone(),
            flow: self.service.clone(),
            binding: self.binding.clone(),
            input: self.input.clone(),
            mode: mode.to_string(),
            resumed_from: self.record.resumed_from.clone(),
            resumed_step: self.resumed_step.clone(),
            queued_at: self.record.queued_at.clone(),
            finished_at: None,
        }
    }

    pub(crate) fn checkpoint_written(&self) -> bool {
        self.checkpoint_written
    }

    fn fail_step(&mut self, id: &str, failure: Failure, now: Now, clock: &Clock, env: &mut RunEnv) {
        let now_ms = clock.epoch_ms();
        let Some(step) = self.steps.get(id) else {
            return;
        };
        let safe = step.facts.is_some_and(|facts| {
            failure.retry.shape() == RetryShape::Retryable
                && (facts.effect == crate::kernel::contract::Effect::Read || facts.idempotent)
        });
        if safe && step.item_attempts < MAX_ATTEMPTS && !self.cancelled {
            let backoff = backoff_ms(&failure);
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

fn save(record: &RunRecord, env: &mut RunEnv) {
    if let Err(error) = env.store.save(record) {
        log_line(
            env.log,
            0,
            &format!("run {} record write failed: {}", record.id, error),
        );
    }
}

/// Backoff for a retryable failure, clamped to the five-second cap. One
/// mapping for step retries and completion notifications (#486 §3).
pub(super) fn backoff_ms(failure: &Failure) -> u64 {
    match failure.retry {
        Retry::After(delay) => (delay.as_millis() as u64).min(MAX_BACKOFF_MS),
        Retry::Never | Retry::Now => 0,
    }
}

mod end;
mod loops;
mod settle;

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
