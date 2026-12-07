//! Loop scheduling: bounded concurrent for-each (#582), per-item filter and
//! retries, fail-fast on a permanent item failure.
//!
//! Concurrency is a step-internal detail: the step keeps one record, one
//! `loop_` summary and one output array ordered by item index. Items are
//! dispatched up to `loop.parallel`, capped by the run's remaining
//! `flow_parallel_steps` slots; every dispatched item counts as one call.

use super::dispatch::{target_blocked, DispatchPlan};
use super::*;

impl ActiveRun {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn schedule_loop(
        &mut self,
        id: &str,
        plan: &DispatchPlan,
        facts: TargetFacts,
        now: Now,
        clock: &Clock,
        env: &mut RunEnv,
        calls: &mut dyn StepCalls,
    ) {
        let (max, parallel) = match self.flow.step(id).and_then(|step| step.loop_.as_ref()) {
            Some(loop_def) => (loop_def.max, loop_def.parallel),
            None => return,
        };
        let needs_init = self
            .steps
            .get(id)
            .and_then(|step| step.loop_state.as_ref())
            .is_none();
        if needs_init {
            let evaluated = {
                let Some(loop_def) = self.flow.step(id).and_then(|step| step.loop_.as_ref()) else {
                    return;
                };
                self.eval_value(&loop_def.over, None, None)
            };
            let over = match evaluated {
                Ok(value) => value,
                Err(error) => {
                    self.settle_failed(id, eval_failure(error), clock.epoch_ms(), clock, env);
                    return;
                }
            };
            let Some(items) = over.as_array() else {
                self.settle_failed(
                    id,
                    Failure::new(
                        Class::ImplementationError,
                        Retry::Never,
                        "loop.over did not produce an array",
                    ),
                    clock.epoch_ms(),
                    clock,
                    env,
                );
                return;
            };
            if items.len() > max as usize {
                self.settle_failed(
                    id,
                    Failure::new(
                        Class::ImplementationError,
                        Retry::Never,
                        format!(
                            "loop.over produced {} items, above loop.max {}",
                            items.len(),
                            max
                        ),
                    ),
                    clock.epoch_ms(),
                    clock,
                    env,
                );
                return;
            }
            let items = items.clone();
            let len = items.len();
            if let Some(state) = self.steps.get_mut(id) {
                state.loop_state = Some(LoopState {
                    items,
                    parallel,
                    status: vec![LoopItemStatus::Pending; len],
                    outputs: vec![None; len],
                    blobs: vec![None; len],
                    attempts: vec![0; len],
                    retry_at: vec![None; len],
                    inflight: std::collections::BTreeSet::new(),
                    deadlines: BTreeMap::new(),
                    tokens: BTreeMap::new(),
                    filtered: 0,
                    succeeded: 0,
                    failed: 0,
                    failures: Vec::new(),
                });
            }
        }

        // Fill up to the step's own concurrency and the run's remaining slots.
        let step_parallel = parallel.max(1) as usize;
        let run_limit = self.parallel_limit();
        loop {
            // 预算耗尽/被取消时 dispatch 会让 run 结束：别再填 item（#587 修复）。
            if self.finished || self.in_flight >= run_limit {
                break;
            }
            let Some((index, item)) =
                self.next_loop_item(id, &plan.target.service, now.mono_ms, step_parallel, env)
            else {
                break;
            };
            let checked = {
                let Some(loop_def) = self.flow.step(id).and_then(|step| step.loop_.as_ref()) else {
                    return;
                };
                loop_def
                    .filter
                    .as_ref()
                    .map(|filter| self.eval_bool(filter, Some(&item), Some(index)))
            };
            if let Some(checked) = checked {
                match checked {
                    Ok(true) => {}
                    Ok(false) => {
                        self.mark_loop_item(id, index, LoopItemStatus::Filtered);
                        if let Some(state) = self
                            .steps
                            .get_mut(id)
                            .and_then(|step| step.loop_state.as_mut())
                        {
                            state.filtered += 1;
                        }
                        self.record_item_settled(
                            id,
                            index,
                            StepState::Skipped,
                            None,
                            None,
                            None,
                            clock.epoch_ms(),
                            env,
                        );
                        self.journal_boundary(clock, env);
                        continue;
                    }
                    Err(error) => {
                        self.cancel_loop_inflight(id, env);
                        self.settle_failed(id, eval_failure(error), clock.epoch_ms(), clock, env);
                        return;
                    }
                }
            }
            let dispatched = self.dispatch(
                id,
                plan,
                facts,
                Some(item),
                Some(index),
                now,
                clock,
                env,
                calls,
            );
            if !dispatched {
                break;
            }
        }

        self.finish_loop_if_settled(id, now, clock, env);
    }

    /// The lowest pending item whose retry is due, if the step still has a
    /// free in-flight slot.
    fn next_loop_item(
        &self,
        id: &str,
        service: &str,
        now_ms: u64,
        step_parallel: usize,
        env: &RunEnv,
    ) -> Option<(usize, Value)> {
        let state = self.steps.get(id)?.loop_state.as_ref()?;
        if state.inflight.len() >= step_parallel {
            return None;
        }
        // 每 target 名额（#585）：满了就停在这里，item 保持 Pending。
        if target_blocked(env, service) {
            return None;
        }
        let index = state
            .status
            .iter()
            .enumerate()
            .position(|(index, status)| {
                *status == LoopItemStatus::Pending
                    && state.retry_at[index].is_none_or(|at| at <= now_ms)
            })?;
        Some((index, state.items[index].clone()))
    }

    fn mark_loop_item(&mut self, id: &str, index: usize, status: LoopItemStatus) {
        if let Some(state) = self
            .steps
            .get_mut(id)
            .and_then(|step| step.loop_state.as_mut())
        {
            state.status[index] = status;
        }
    }

    /// Settle the step once every item is done or filtered and nothing is in
    /// flight. Outputs keep item order; filtered items are omitted.
    pub(super) fn finish_loop_if_settled(
        &mut self,
        id: &str,
        now: Now,
        clock: &Clock,
        env: &mut RunEnv,
    ) {
        let Some(state) = self.steps.get(id).and_then(|step| step.loop_state.as_ref()) else {
            return;
        };
        if !state.inflight.is_empty() || state.status.contains(&LoopItemStatus::Pending) {
            return;
        }
        let outputs: Vec<Value> = state
            .status
            .iter()
            .enumerate()
            .filter_map(|(index, status)| match status {
                LoopItemStatus::Done => Some(state.outputs[index].clone().unwrap_or(Value::Null)),
                // Tolerated failures keep their slot so downstream indexes
                // stay aligned; filtered items are omitted entirely (#587).
                LoopItemStatus::Failed => Some(Value::Null),
                LoopItemStatus::Pending | LoopItemStatus::Inflight | LoopItemStatus::Filtered => {
                    None
                }
            })
            .collect();
        // 成功边界才 prune（#694）；失败 loop 的输出留给恢复。
        self.prune_loop_boundary(id, clock.epoch_ms(), env);
        self.succeed_step(id, Value::Array(outputs), now.mono_ms, clock, env);
    }

    /// A loop item failed permanently: cancel the siblings in flight and fail
    /// the whole step (fail-fast, 488 §3).
    pub(crate) fn fail_loop_item(
        &mut self,
        id: &str,
        index: usize,
        failure: Failure,
        now: Now,
        clock: &Clock,
        env: &mut RunEnv,
    ) {
        let now_ms = clock.epoch_ms();
        let (attempts, limit, backoff, safe) = {
            let attempts = self
                .steps
                .get(id)
                .and_then(|step| step.loop_state.as_ref())
                .and_then(|state| state.attempts.get(index).copied())
                .unwrap_or(0);
            let safe = self.steps.get(id).is_some_and(|step| {
                step.facts.is_some_and(|facts| {
                    failure.retry.shape() == RetryShape::Retryable
                        && (facts.effect == crate::kernel::contract::Effect::Read
                            || facts.idempotent)
                })
            });
            let Some(definition) = self.flow.step(id) else {
                return;
            };
            (
                attempts,
                effective_attempts(definition, env.retry),
                retry_backoff(&failure, definition, env.retry),
                safe,
            )
        };
        if safe && attempts < limit && !self.cancelled {
            if let Some(state) = self
                .steps
                .get_mut(id)
                .and_then(|step| step.loop_state.as_mut())
            {
                state.status[index] = LoopItemStatus::Pending;
                state.retry_at[index] = Some(now.mono_ms + backoff);
            }
            // 这一项还要再派发：记一个 pending 结算，重放时知道它没被放弃。
            self.record_item_settled(
                id,
                index,
                StepState::Pending,
                None,
                Some(failure.class.as_str()),
                Some(&failure.detail),
                now_ms,
                env,
            );
            self.journal_boundary(clock, env);
            return;
        }
        // #587: a tolerated failure keeps its null slot and the siblings keep
        // running; only exceeding `max_failures` fails the whole step.
        let (max_failures, failed) = {
            let max_failures = self
                .flow
                .step(id)
                .and_then(|definition| definition.loop_.as_ref())
                .map(|loop_def| loop_def.max_failures)
                .unwrap_or(0);
            let failed = self
                .steps
                .get(id)
                .and_then(|step| step.loop_state.as_ref())
                .map(|state| state.failed)
                .unwrap_or(0);
            (max_failures, failed)
        };
        if failed < max_failures {
            let class = failure.class.as_str().to_string();
            if let Some(state) = self
                .steps
                .get_mut(id)
                .and_then(|step| step.loop_state.as_mut())
            {
                state.status[index] = LoopItemStatus::Failed;
                state.failed += 1;
                if state.failures.len() < MAX_LOOP_FAILURES {
                    state.failures.push(LoopFailure {
                        index: index as u32,
                        class,
                        detail: failure.detail.clone(),
                    });
                }
            }
            self.record_item_settled(
                id,
                index,
                StepState::Failed,
                None,
                Some(failure.class.as_str()),
                Some(&failure.detail),
                now_ms,
                env,
            );
            self.journal_boundary(clock, env);
            return;
        }
        self.record_item_settled(
            id,
            index,
            StepState::Failed,
            None,
            Some(failure.class.as_str()),
            Some(&failure.detail),
            now_ms,
            env,
        );
        self.cancel_loop_inflight(id, env);
        if let Some(step) = self.steps.get_mut(id) {
            step.current_index = Some(index);
        }
        self.settle_failed(id, failure, now_ms, clock, env);
    }

    /// Cancel every in-flight call of one step: its own token, plus every
    /// loop item token (#582). Releases the matching in-flight slots.
    pub(super) fn cancel_step_calls(&mut self, id: &str, env: &mut RunEnv) {
        let service = self
            .flow
            .step(id)
            .and_then(|step| step.target.as_ref())
            .map(|target| target.service.clone());
        let token = self.steps.get_mut(id).and_then(|step| step.token.take());
        if let Some(token) = token {
            token.cancel();
            self.in_flight = self.in_flight.saturating_sub(1);
            if let Some(service) = &service {
                release_target(env, service);
            }
        }
        self.cancel_loop_inflight(id, env);
    }

    /// Cancel every in-flight item of a loop step and release their slots.
    pub(super) fn cancel_loop_inflight(&mut self, id: &str, env: &mut RunEnv) {
        let service = self
            .flow
            .step(id)
            .and_then(|step| step.target.as_ref())
            .map(|target| target.service.clone());
        let Some(state) = self
            .steps
            .get_mut(id)
            .and_then(|step| step.loop_state.as_mut())
        else {
            return;
        };
        let tokens: Vec<CancelToken> = state.tokens.values().cloned().collect();
        for token in tokens {
            token.cancel();
            if let Some(service) = &service {
                release_target(env, service);
            }
        }
        // A late completion from a cancelled item must be dropped: the status
        // check in `apply_done` is what makes it stale.
        for index in state.inflight.iter() {
            state.status[*index] = LoopItemStatus::Pending;
        }
        let released = state.inflight.len();
        state.inflight.clear();
        state.tokens.clear();
        state.deadlines.clear();
        self.in_flight = self.in_flight.saturating_sub(released);
    }
}
