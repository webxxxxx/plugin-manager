//! loop/repeat 的逐项/逐轮恢复（#693，ADR-0055 §5/§6/§7）。
//!
//! 重放只把 journal 里已记下的 item/round 状态装回 `LoopState`/`RepeatState`；
//! 已完成未结算的项按记录的结果结算，未知在飞项按能力契约分流，剩下的交给
//! 正常调度（`schedule_loop` / repeat 轮次）。

use super::*;
use crate::kernel::contract::Effect;
use crate::orchestrate::model::RecoveryPolicy;

impl ActiveRun {
    /// 从重放状态重建 loop step，并按 §5 处理未知 item。
    #[allow(clippy::too_many_arguments)] // 恢复路径逐项传入，与 triage 一致
    pub(super) fn recover_loop_items(
        &mut self,
        id: &str,
        replay: LoopReplay,
        outcomes: &std::collections::BTreeMap<String, ChildOutcome>,
        now: Now,
        clock: &Clock,
        env: &mut RunEnv,
        calls: &mut dyn StepCalls,
    ) {
        let now_ms = clock.epoch_ms();
        let Some(loop_def) = self.flow.step(id).and_then(|step| step.loop_.as_ref()) else {
            return;
        };
        let over = match self.eval_value(&loop_def.over, None, None) {
            Ok(value) => value,
            Err(error) => {
                self.settle_failed(id, eval_failure(error), now_ms, clock, env);
                return;
            }
        };
        let Some(items) = over.as_array().cloned() else {
            self.settle_failed(
                id,
                Failure::new(
                    Class::ImplementationError,
                    Retry::Never,
                    "loop.over did not produce an array on recovery",
                ),
                now_ms,
                clock,
                env,
            );
            return;
        };
        let len = items.len();
        let parallel = loop_def.parallel;
        let mut status = vec![LoopItemStatus::Pending; len];
        let mut outputs: Vec<Option<Value>> = vec![None; len];
        let mut blobs: Vec<Option<String>> = vec![None; len];
        let mut attempts = vec![0u32; len];
        let mut filtered = 0;
        let mut succeeded = 0;
        let mut failed = 0;
        let mut failures = Vec::new();
        let mut completed = Vec::new();
        let mut dispatched = Vec::new();
        for (index, entry) in &replay.items {
            if *index >= len {
                continue;
            }
            attempts[*index] = replay.attempts.get(index).copied().unwrap_or(0);
            match entry {
                ItemReplay::SettledSucceeded { value, blob } => {
                    if value.is_none() && blob.is_some() {
                        self.settle_failed(
                            id,
                            Failure::new(
                                Class::ImplementationError,
                                Retry::Never,
                                format!("output_pruned: loop item {index} of step {id}"),
                            ),
                            now_ms,
                            clock,
                            env,
                        );
                        return;
                    }
                    status[*index] = LoopItemStatus::Done;
                    outputs[*index] = value.clone();
                    blobs[*index] = blob.clone();
                    succeeded += 1;
                }
                ItemReplay::SettledFailed { class, detail } => {
                    status[*index] = LoopItemStatus::Failed;
                    failed += 1;
                    if failures.len() < MAX_LOOP_FAILURES {
                        failures.push(LoopFailure {
                            index: *index as u32,
                            class: class.clone().unwrap_or_default(),
                            detail: detail.clone().unwrap_or_default(),
                        });
                    }
                }
                ItemReplay::SettledSkipped => {
                    status[*index] = LoopItemStatus::Filtered;
                    filtered += 1;
                }
                ItemReplay::SettledPending => {
                    status[*index] = LoopItemStatus::Pending;
                }
                ItemReplay::Completed {
                    state,
                    reply,
                    class,
                    detail,
                } => completed.push((*index, *state, reply.clone(), class.clone(), detail.clone())),
                ItemReplay::Dispatched => {
                    // 未知在飞：保留 Inflight，等下面按契约分流。
                    status[*index] = LoopItemStatus::Inflight;
                    dispatched.push(*index);
                }
            }
        }
        if let Some(step_run) = self.steps.get_mut(id) {
            step_run.loop_state = Some(LoopState {
                items,
                parallel,
                status,
                outputs,
                blobs,
                attempts,
                retry_at: vec![None; len],
                inflight: std::collections::BTreeSet::new(),
                deadlines: BTreeMap::new(),
                tokens: BTreeMap::new(),
                filtered,
                succeeded,
                failed,
                failures,
            });
        }

        // 已完成未结算：成功项按 output 映射结算，失败项走正常的 item 失败策略。
        for (index, state, reply, class, detail) in completed {
            if state == StepState::Succeeded {
                let reply = reply.unwrap_or(Value::Null);
                let item_value = self
                    .steps
                    .get(id)
                    .and_then(|step| step.loop_state.as_ref())
                    .and_then(|loop_state| loop_state.items.get(index))
                    .cloned();
                let mapped = match self.flow.step(id).and_then(|step| step.output.as_ref()) {
                    None => Ok(reply),
                    Some(mapping) => {
                        self.eval_output(mapping, &reply, item_value.as_ref(), Some(index))
                    }
                };
                match mapped {
                    Ok(output) => {
                        if let Some(loop_state) = self
                            .steps
                            .get_mut(id)
                            .and_then(|step| step.loop_state.as_mut())
                        {
                            loop_state.status[index] = LoopItemStatus::Done;
                            loop_state.outputs[index] = Some(output.clone());
                            loop_state.succeeded += 1;
                        }
                        if let Some(blob) = self.blob_for(&output, now_ms, env) {
                            if let Some(loop_state) = self
                                .steps
                                .get_mut(id)
                                .and_then(|step| step.loop_state.as_mut())
                            {
                                loop_state.blobs[index] = Some(blob.clone());
                            }
                            self.record_item_settled(
                                id,
                                index,
                                StepState::Succeeded,
                                Some(&blob),
                                None,
                                None,
                                now_ms,
                                env,
                            );
                        }
                    }
                    Err(error) => {
                        self.cancel_loop_inflight(id, env);
                        self.settle_failed(id, eval_failure(error), now_ms, clock, env);
                        return;
                    }
                }
            } else {
                let failure = recovered_failure(class, detail, "recovered a failed loop item");
                self.fail_loop_item(id, index, failure, now, clock, env);
                if self.finished {
                    return;
                }
            }
        }

        // 未知在飞 item：Read / 幂等写自动重试，其余按 recovery 策略。
        let Some(step_def) = self.flow.step(id) else {
            return;
        };
        let Some(target) = step_def.target.as_ref() else {
            return;
        };
        let facts = calls.target(&target.service, &target.capability);
        let retryable = facts.is_some_and(|facts| facts.effect == Effect::Read || facts.idempotent);
        let composite = calls.is_composite(&target.service)
            || self
                .steps
                .get(id)
                .is_some_and(|step| !step.children.is_empty());
        let mut pause: Option<String> = None;
        for index in dispatched {
            let key = ChildKey::Item(index as u64);
            if composite {
                // #700：逐项按自己的 child 绑定结算，不再整步暂停。
                let child = self
                    .steps
                    .get(id)
                    .and_then(|step| step.children.get(&key))
                    .cloned();
                match child {
                    Some(child) => match outcomes.get(&child) {
                        Some(outcome) => {
                            match self.settle_child(id, key, &child, outcome, now, clock, env) {
                                ChildSettle::Alive => {
                                    // 还在飞：计入 inflight，防止并发槽被重复占用。
                                    if let Some(state) = self
                                        .steps
                                        .get_mut(id)
                                        .and_then(|step| step.loop_state.as_mut())
                                    {
                                        state.inflight.insert(index);
                                    }
                                }
                                ChildSettle::Blocked(detail) => pause = Some(detail),
                                ChildSettle::Done => {}
                            }
                        }
                        None => {
                            // 这一项的 child 从未创建：复用同一个 id 重派。
                            if let Some(state) = self.steps.get_mut(id) {
                                state.children.remove(&key);
                                state.forced_children.insert(key, child.clone());
                            }
                            if let Some(state) = self
                                .steps
                                .get_mut(id)
                                .and_then(|step| step.loop_state.as_mut())
                            {
                                state.status[index] = LoopItemStatus::Pending;
                                state.attempts[index] = state.attempts[index].saturating_sub(1);
                            }
                            log_line(
                                env.log,
                                clock.epoch_ms(),
                                Level::Warn,
                                &format!(
                                    "run {} loop item {index} of step {id} dispatched child {child} but it was never created: redispatching",
                                    self.record.id
                                ),
                            );
                        }
                    },
                    None => {
                        pause = Some(format!(
                            "loop item {index} of step {id} was dispatched before subflow child binding existed; resolve it with flow.recover"
                        ));
                    }
                }
                if self.finished {
                    return;
                }
                continue;
            }
            let allow = match self.flow.recovery {
                RecoveryPolicy::Auto => facts.is_some(),
                RecoveryPolicy::Pause => retryable,
                RecoveryPolicy::Fail => {
                    let failure = Failure::new(
                        Class::ImplementationError,
                        Retry::Never,
                        format!(
                            "loop item {index} has an unknown in-flight call and flow.recovery = fail"
                        ),
                    );
                    self.fail_run(failure, now_ms, env);
                    return;
                }
            };
            if allow {
                if let Some(loop_state) = self
                    .steps
                    .get_mut(id)
                    .and_then(|step| step.loop_state.as_mut())
                {
                    loop_state.status[index] = LoopItemStatus::Pending;
                    loop_state.attempts[index] = loop_state.attempts[index].saturating_sub(1);
                }
            } else if pause.is_none() {
                pause = Some(match facts {
                    None => format!("loop item {index}: target contract is gone"),
                    Some(_) => format!("loop item {index}: the write is not idempotent"),
                });
            }
        }
        if let Some(detail) = pause {
            self.pause_interrupted(id, &detail, now, clock, env);
            return;
        }
        if let Some(step_run) = self.steps.get_mut(id) {
            step_run.facts = facts;
            step_run.state = StepState::Running;
            step_run.current_index = None;
            step_run.retry_at_ms = None;
        }
    }

    /// 从重放状态接上 repeat：已完成未结算的那一轮重新判定，未知轮按 §5 分流。
    #[allow(clippy::too_many_arguments)] // 恢复路径逐项传入，与 triage 一致
    pub(super) fn recover_repeat(
        &mut self,
        id: &str,
        replay: RepeatReplay,
        outcomes: &std::collections::BTreeMap<String, ChildOutcome>,
        now: Now,
        clock: &Clock,
        env: &mut RunEnv,
        calls: &mut dyn StepCalls,
    ) {
        let now_ms = clock.epoch_ms();
        if self
            .steps
            .get(id)
            .is_some_and(|step| step.state.is_settled())
        {
            // 最终 step.settled 已经恢复出来了：不需要接轮次。
            return;
        }
        let Some(step_def) = self.flow.step(id) else {
            return;
        };
        if let Some(round) = replay.dispatched_round {
            let facts = step_def
                .target
                .as_ref()
                .and_then(|target| calls.target(&target.service, &target.capability));
            // #700：复合目标按这一轮记下的 child id 结算，不再按 step 反查。
            let composite = step_def
                .target
                .as_ref()
                .is_some_and(|target| calls.is_composite(&target.service))
                || self
                    .steps
                    .get(id)
                    .is_some_and(|step| !step.children.is_empty());
            if composite {
                let key = ChildKey::Round(round);
                let child = self
                    .steps
                    .get(id)
                    .and_then(|step| step.children.get(&key))
                    .cloned();
                match child {
                    Some(child) => match outcomes.get(&child) {
                        Some(outcome) => {
                            match self.settle_child(id, key, &child, outcome, now, clock, env) {
                                ChildSettle::Alive => {
                                    if let Some(step_run) = self.steps.get_mut(id) {
                                        step_run.repeat_state = Some(RepeatState {
                                            rounds: round.saturating_sub(1) as u32,
                                            next_at_ms: None,
                                        });
                                        step_run.facts = facts;
                                    }
                                }
                                ChildSettle::Blocked(detail) => {
                                    if let Some(step_run) = self.steps.get_mut(id) {
                                        step_run.recovered_round = Some(round);
                                        step_run.facts = facts;
                                    }
                                    self.pause_interrupted(id, &detail, now, clock, env);
                                }
                                ChildSettle::Done => {}
                            }
                        }
                        None => {
                            // 这一轮的 child 从未创建：复用同一个 id 重派。
                            if let Some(step_run) = self.steps.get_mut(id) {
                                step_run.repeat_state = Some(RepeatState {
                                    rounds: round.saturating_sub(1) as u32,
                                    next_at_ms: None,
                                });
                                step_run.state = StepState::Pending;
                                step_run.attempts = step_run.attempts.saturating_sub(1);
                                step_run.facts = facts;
                                step_run.retry_at_ms = None;
                                step_run.children.remove(&key);
                                step_run.forced_children.insert(key, child.clone());
                            }
                            log_line(
                                env.log,
                                clock.epoch_ms(),
                                Level::Warn,
                                &format!(
                                    "run {} repeat round {round} of step {id} dispatched child {child} but it was never created: redispatching",
                                    self.record.id
                                ),
                            );
                        }
                    },
                    None => {
                        let detail = format!(
                            "repeat round {round} of step {id} was dispatched before subflow child binding existed; resolve it with flow.recover"
                        );
                        if let Some(step_run) = self.steps.get_mut(id) {
                            step_run.recovered_round = Some(round);
                            step_run.facts = facts;
                        }
                        self.pause_interrupted(id, &detail, now, clock, env);
                    }
                }
                return;
            }
            let retryable =
                facts.is_some_and(|facts| facts.effect == Effect::Read || facts.idempotent);
            let allow = match self.flow.recovery {
                RecoveryPolicy::Auto => facts.is_some(),
                RecoveryPolicy::Pause => retryable,
                RecoveryPolicy::Fail => {
                    self.fail_run(
                        Failure::new(
                            Class::ImplementationError,
                            Retry::Never,
                            format!(
                                "repeat round {round} has an unknown in-flight call and flow.recovery = fail"
                            ),
                        ),
                        now_ms,
                        env,
                    );
                    return;
                }
            };
            if allow {
                if let Some(step_run) = self.steps.get_mut(id) {
                    step_run.repeat_state = Some(RepeatState {
                        rounds: round.saturating_sub(1) as u32,
                        next_at_ms: None,
                    });
                    step_run.state = StepState::Pending;
                    step_run.attempts = step_run.attempts.saturating_sub(1);
                    step_run.facts = facts;
                    step_run.retry_at_ms = None;
                    step_run.current_index = None;
                }
            } else {
                if let Some(step_run) = self.steps.get_mut(id) {
                    step_run.recovered_round = Some(round);
                    step_run.facts = facts;
                }
                let detail = match facts {
                    None => format!("repeat round {round}: target contract is gone"),
                    Some(_) => format!("repeat round {round}: the write is not idempotent"),
                };
                self.pause_interrupted(id, &detail, now, clock, env);
            }
            return;
        }
        let last = replay
            .completed
            .iter()
            .next_back()
            .map(|(round, state)| (*round, state.clone()));
        if let Some((round, done)) = last {
            if !replay.settled.contains(&round) {
                if let Some(step_run) = self.steps.get_mut(id) {
                    step_run.repeat_state = Some(RepeatState {
                        rounds: round.saturating_sub(1) as u32,
                        next_at_ms: None,
                    });
                }
                if done.state == StepState::Succeeded {
                    let reply = done.reply.unwrap_or(Value::Null);
                    self.repeat_round_done(id, reply, now, clock, env);
                } else {
                    let failure = recovered_failure(
                        done.class,
                        done.detail,
                        "recovered a failed repeat round",
                    );
                    self.fail_step(id, failure, now, clock, env);
                }
                return;
            }
            // 这一轮已经结算并继续：从下一轮开始。
            if let Some(step_run) = self.steps.get_mut(id) {
                step_run.repeat_state = Some(RepeatState {
                    rounds: round as u32,
                    next_at_ms: None,
                });
                step_run.state = StepState::Pending;
                step_run.retry_at_ms = None;
                step_run.facts = step_def
                    .target
                    .as_ref()
                    .and_then(|target| calls.target(&target.service, &target.capability));
            }
        }
    }

    /// 这一步是不是 loop step（#693）。
    pub(crate) fn is_loop_step(&self, id: &str) -> bool {
        self.flow.step(id).is_some_and(|step| step.loop_.is_some())
    }

    /// 暂停在哪个未知 repeat 轮次上（#693）。
    pub(crate) fn recovered_round(&self, id: &str) -> Option<u64> {
        self.steps.get(id).and_then(|step| step.recovered_round)
    }

    pub(crate) fn clear_recovered_round(&mut self, id: &str) {
        if let Some(step) = self.steps.get_mut(id) {
            step.recovered_round = None;
        }
    }

    /// flow.recover --retry 的 repeat 分支：退回上一轮，下一轮重新派发。
    pub(crate) fn reset_repeat_round(&mut self, id: &str, round: u64) {
        if let Some(step) = self.steps.get_mut(id) {
            step.recovered_round = None;
            step.repeat_state = Some(RepeatState {
                rounds: round.saturating_sub(1) as u32,
                next_at_ms: None,
            });
            step.state = StepState::Pending;
            step.attempts = step.attempts.saturating_sub(1);
            step.retry_at_ms = None;
            step.current_index = None;
        }
    }

    /// flow.recover --success 的 loop item：这一项按操作员给的 mapped output 结算。
    pub(crate) fn mark_loop_item_done(
        &mut self,
        id: &str,
        index: usize,
        output: Value,
        blob: Option<String>,
    ) {
        if let Some(loop_state) = self
            .steps
            .get_mut(id)
            .and_then(|step| step.loop_state.as_mut())
        {
            loop_state.status[index] = LoopItemStatus::Done;
            loop_state.outputs[index] = Some(output);
            loop_state.succeeded += 1;
            loop_state.blobs[index] = blob;
            loop_state.retry_at[index] = None;
        }
    }

    pub(crate) fn reset_loop_item(&mut self, id: &str, index: usize) {
        if let Some(loop_state) = self
            .steps
            .get_mut(id)
            .and_then(|step| step.loop_state.as_mut())
        {
            loop_state.status[index] = LoopItemStatus::Pending;
            loop_state.attempts[index] = loop_state.attempts[index].saturating_sub(1);
            loop_state.retry_at[index] = None;
        }
        // 这一步重新变成可调度：否则 unknown_steps_remain 会一直认为它还是未知。
        if let Some(step) = self.steps.get_mut(id) {
            step.state = StepState::Pending;
            step.current_index = None;
            step.retry_at_ms = None;
        }
    }

    /// loop step 里还处于「未知在飞」的 item 下标。
    pub(crate) fn unknown_loop_items(&self, id: &str) -> Vec<usize> {
        self.steps
            .get(id)
            .and_then(|step| step.loop_state.as_ref())
            .map(|loop_state| {
                loop_state
                    .status
                    .iter()
                    .enumerate()
                    .filter(|(_, status)| **status == LoopItemStatus::Inflight)
                    .map(|(index, _)| index)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// 所有 item 都已 settle 时，把 loop step 收口（成功数组或已有失败）。
    pub(crate) fn settle_loop_if_ready(
        &mut self,
        id: &str,
        now: Now,
        clock: &Clock,
        env: &mut RunEnv,
    ) {
        let ready = self
            .steps
            .get(id)
            .and_then(|step| step.loop_state.as_ref())
            .is_some_and(|loop_state| {
                loop_state.inflight.is_empty()
                    && !loop_state.status.contains(&LoopItemStatus::Pending)
                    && !loop_state.status.contains(&LoopItemStatus::Inflight)
            });
        if ready {
            self.finish_loop_if_settled(id, now, clock, env);
        }
    }
}

fn recovered_failure(class: Option<String>, detail: Option<String>, fallback: &str) -> Failure {
    Failure::new(
        class
            .as_deref()
            .and_then(Class::from_str)
            .unwrap_or(Class::ImplementationError),
        Retry::Never,
        detail.unwrap_or_else(|| fallback.to_string()),
    )
}
