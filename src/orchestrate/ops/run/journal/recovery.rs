//! ActiveRun 的未知 step 分流与恢复动作。

use super::*;

impl ActiveRun {
    /// 崩溃在 step.completed 之后、settle 之前：按 journal 里记下的结果结算。
    /// output 映射重新求值（表达式封闭确定性，ADR-0055 §7），与正常完成同路。
    fn settle_recovered_completion(
        &mut self,
        id: &str,
        completion: RecoveredCompletion,
        clock: &Clock,
        env: &mut RunEnv,
    ) {
        let now_ms = clock.epoch_ms();
        log_line(
            env.log,
            now_ms,
            Level::Info,
            &format!(
                "run {} step {id} completed before the restart: settling from the journal",
                self.record.id
            ),
        );
        if completion.state == StepState::Succeeded {
            let reply = completion.output.unwrap_or(Value::Null);
            let mapped = match self.flow.step(id).and_then(|step| step.output.as_ref()) {
                None => Ok(reply),
                Some(mapping) => self.eval_output(mapping, &reply, None, None),
            };
            match mapped {
                Ok(output) => self.succeed_step(id, output, now_ms, clock, env),
                Err(error) => self.settle_failed(id, eval_failure(error), now_ms, clock, env),
            }
            return;
        }
        let class = completion
            .class
            .as_deref()
            .and_then(Class::from_str)
            .unwrap_or(Class::ImplementationError);
        let failure = Failure::new(
            class,
            Retry::Never,
            completion
                .detail
                .unwrap_or_else(|| "recovered an interrupted call result".into()),
        );
        self.settle_failed(id, failure, now_ms, clock, env);
    }

    /// 把一次 completion（调用结果）写进 journal；返回 false 表示已 fail closed。
    pub(crate) fn record_result(
        &mut self,
        done: &crate::orchestrate::ops::calls::StepDone,
        item: Option<u64>,
        now_ms: u64,
        env: &mut RunEnv,
    ) -> bool {
        let output = match &done.outcome {
            Ok(value) => self.blob_for(value, now_ms, env),
            Err(_) => None,
        };
        if self.finished {
            return false;
        }
        let (state, class, detail) = match &done.outcome {
            Ok(_) => (StepState::Succeeded, None, None),
            Err(failure) => (
                StepState::Failed,
                Some(failure.class.as_str().to_string()),
                Some(failure.detail.clone()),
            ),
        };
        self.record_completed(
            &done.step,
            done.attempt,
            item,
            state,
            output.as_deref(),
            class.as_deref(),
            detail.as_deref(),
            false,
            now_ms,
            env,
        )
    }
}

impl ActiveRun {
    /// 未知 in-flight step 的分流（ADR-0055 §5）：只读或幂等写自动重试；
    /// 非幂等写 / 契约缺失把同一条 run 停进 `paused(interrupted)`。
    pub(crate) fn triage(
        &mut self,
        now: Now,
        clock: &Clock,
        env: &mut RunEnv,
        calls: &mut dyn crate::orchestrate::ops::calls::StepCalls,
        outcomes: &std::collections::BTreeMap<String, ChildOutcome>,
    ) {
        if !std::mem::take(&mut self.pending_triage) {
            return;
        }
        let ids: Vec<String> = self
            .steps
            .iter()
            .filter(|(_, step)| {
                step.state == StepState::Running
                    || step.loop_replay.is_some()
                    || step.repeat_replay.is_some()
            })
            .map(|(id, _)| id.clone())
            .collect();
        let mut pause: Option<(String, String)> = None;
        let mut fail: Option<String> = None;
        // loop/repeat 分支已经自己决定停/继续；别再被末尾的「没有 pause 就恢复」
        // 覆盖掉（#693）。
        let mut item_decision = false;
        for id in ids {
            // 崩溃在 completion 之后：结果已经在 journal 里，直接结算，不重放。
            let completion = self
                .steps
                .get(&id)
                .and_then(|step| step.recovered_completion.clone());
            if let Some(completion) = completion {
                self.settle_recovered_completion(&id, completion, clock, env);
                continue;
            }
            let replay = self
                .steps
                .get_mut(&id)
                .and_then(|step| step.loop_replay.take());
            if let Some(replay) = replay {
                self.recover_loop_items(&id, replay, outcomes, now, clock, env, calls);
                item_decision |=
                    self.record.state == RunState::Paused || self.finished || self.has_children();
                continue;
            }
            let replay = self
                .steps
                .get_mut(&id)
                .and_then(|step| step.repeat_replay.take());
            if let Some(replay) = replay {
                self.recover_repeat(&id, replay, outcomes, now, clock, env, calls);
                item_decision |=
                    self.record.state == RunState::Paused || self.finished || self.has_children();
                continue;
            }
            // #700：复合目标按这次派发记下的 child id 结算，不再按 step 反查。
            let composite = self
                .flow
                .step(&id)
                .and_then(|step| step.target.as_ref())
                .map(|target| (target.service.clone(), target.capability.clone()))
                .filter(|(service, _)| {
                    // 当前定义可能已经变了；只要这次派发留下了 child 绑定，
                    // 就仍按 subflow 处理（旧 journal 没有绑定，只能看定义）。
                    calls.is_composite(service)
                        || self
                            .steps
                            .get(&id)
                            .is_some_and(|step| !step.children.is_empty())
                });
            if let Some((service, capability)) = composite {
                let child = self
                    .steps
                    .get(&id)
                    .and_then(|step| step.children.get(&ChildKey::Step))
                    .cloned();
                match child {
                    Some(child) => match outcomes.get(&child) {
                        Some(outcome) => match self.settle_child(
                            &id,
                            ChildKey::Step,
                            &child,
                            outcome,
                            now,
                            clock,
                            env,
                        ) {
                            ChildSettle::Alive => {}
                            ChildSettle::Blocked(detail) => pause = Some((id.clone(), detail)),
                            ChildSettle::Done => {}
                        },
                        None => {
                            // child 还从未创建出来（崩在 invoke 前后）：复用同一个
                            // id 重派，不新增 attempt。
                            let facts = calls.target(&service, &capability);
                            if let Some(state) = self.steps.get_mut(&id) {
                                state.state = StepState::Pending;
                                state.attempts = state.attempts.saturating_sub(1);
                                state.retry_at_ms = None;
                                state.facts = facts;
                                state.children.remove(&ChildKey::Step);
                                state.forced_children.insert(ChildKey::Step, child.clone());
                            }
                            if let Some(index) = self.record_index(&id) {
                                self.record.steps[index].state = StepState::Pending;
                            }
                            log_line(
                                env.log,
                                clock.epoch_ms(),
                                Level::Warn,
                                &format!(
                                    "run {} step {id} dispatched child {child} but it was never created: redispatching",
                                    self.record.id
                                ),
                            );
                        }
                    },
                    None => {
                        pause = Some((
                            id.clone(),
                            format!(
                                "step {id} was dispatched before subflow child binding existed; resolve it with flow.recover"
                            ),
                        ));
                    }
                }
                // reattach 或已结算都算「这一步有决定了」：别再记一条
                // “retried automatically” 的 run.resumed。
                item_decision = true;
                continue;
            }
            let Some(step) = self.flow.step(&id) else {
                continue;
            };
            let Some(target) = step.target.as_ref() else {
                if let Some(state) = self.steps.get_mut(&id) {
                    state.state = StepState::Pending;
                }
                continue;
            };
            let facts = calls.target(&target.service, &target.capability);
            let recoverable = facts.is_some_and(|facts| {
                facts.effect == crate::kernel::contract::Effect::Read || facts.idempotent
            });
            let retry = match self.flow.recovery {
                // auto：写不幂等也重试（至少一次，作者自担重复副作用）。
                RecoveryPolicy::Auto => facts.is_some(),
                RecoveryPolicy::Fail => {
                    fail = Some(format!(
                        "step {id}: unknown in-flight call and flow.recovery = fail"
                    ));
                    continue;
                }
                RecoveryPolicy::Pause => recoverable,
            };
            if retry {
                if let Some(state) = self.steps.get_mut(&id) {
                    state.state = StepState::Pending;
                    state.attempts = state.attempts.saturating_sub(1);
                    state.retry_at_ms = None;
                    state.facts = facts;
                }
                if let Some(index) = self.record_index(&id) {
                    self.record.steps[index].state = StepState::Pending;
                }
                log_line(
                    env.log,
                    clock.epoch_ms(),
                    Level::Warn,
                    &format!(
                        "run {} step {id} has an unknown in-flight call: retrying automatically",
                        self.record.id
                    ),
                );
            } else {
                let detail = match facts {
                    None => format!("step {id}: target contract is gone"),
                    Some(_) => format!("step {id}: the write is not idempotent"),
                };
                pause = Some((id, detail));
            }
        }
        if let Some(detail) = fail {
            let failure = Failure::new(Class::ImplementationError, Retry::Never, detail);
            self.fail_run(failure, clock.epoch_ms(), env);
            return;
        }
        match pause {
            Some((step, detail)) => self.pause_interrupted(&step, &detail, now, clock, env),
            None if item_decision || self.finished => {}
            None => {
                self.record.state = RunState::Running;
                self.record.pause_reason = None;
                self.record_resumed(
                    Some("interrupted in-flight retried automatically"),
                    None,
                    clock.epoch_ms(),
                    env,
                );
                save_projection(&self.record, clock.epoch_ms(), env);
            }
        }
    }

    pub(crate) fn pause_interrupted(
        &mut self,
        step: &str,
        detail: &str,
        now: Now,
        clock: &Clock,
        env: &mut RunEnv,
    ) {
        self.record.state = RunState::Paused;
        self.record.pause_reason = Some(PAUSE_INTERRUPTED.into());
        self.record.paused_at = Some(iso8601(clock.epoch_ms()));
        self.paused_mono_ms = Some(now.mono_ms);
        self.record_paused(PAUSE_INTERRUPTED, Some(step), clock.epoch_ms(), env);
        log_line(
            env.log,
            clock.epoch_ms(),
            Level::Warn,
            &format!(
                "run {} paused: unknown side effect at step {step} ({detail}); resolve with flow.recover",
                self.record.id
            ),
        );
        save_projection(&self.record, clock.epoch_ms(), env);
    }

    /// `flow.recover --retry`：把未知 step 退回 Pending，保留幂等键与事件。
    pub(crate) fn reset_interrupted_step(&mut self, id: &str) {
        if let Some(step) = self.steps.get_mut(id) {
            step.recovered_round = None;
            step.state = StepState::Pending;
            step.attempts = step.attempts.saturating_sub(1);
            step.retry_at_ms = None;
            step.deadline_ms = None;
            step.current_index = None;
        }
        if let Some(index) = self.record_index(id) {
            self.record.steps[index].state = StepState::Pending;
        }
    }

    /// `flow.recover --success`：记录标注这一步由操作员结算。
    pub(crate) fn mark_operator(&mut self, id: &str) {
        if let Some(index) = self.record_index(id) {
            self.record.steps[index].operator = true;
        }
    }

    pub(crate) fn resume_after_recovery(&mut self, now: Now, now_ms: u64, env: &mut RunEnv) {
        // 和 flow.approve 一样：暂停时长不占墙钟预算。
        if let (Some(start), Some(paused)) = (self.start_mono_ms, self.paused_mono_ms) {
            self.start_mono_ms = Some(start + now.mono_ms.saturating_sub(paused));
        }
        self.record.state = RunState::Running;
        self.record.pause_reason = None;
        self.record.paused_at = None;
        self.record_resumed(Some("recovered by operator"), None, now_ms, env);
        save_projection(&self.record, now_ms, env);
    }

    pub(crate) fn resume_after_compact(&mut self, now_ms: u64, env: &mut RunEnv) {
        self.record.state = RunState::Running;
        self.record.pause_reason = None;
        self.record.paused_at = None;
        self.record_resumed(Some("journal compacted"), None, now_ms, env);
        save_projection(&self.record, now_ms, env);
    }

    /// `flow.journal.compact`：写 snapshot、切段、删旧段。
    pub(crate) fn compact_journal(
        &mut self,
        state: &Value,
        now_ms: u64,
    ) -> Result<(u64, u64), String> {
        let Some(journal) = self.journal.as_mut() else {
            return Err("run has no journal writer".into());
        };
        journal
            .compact(state, now_ms)
            .map_err(|error| error.to_string())
    }
}

/// #700：子流 reply 重接与在飞 child 的结算。
impl ActiveRun {
    /// 这条 run 里所有已派发 subflow 的 child id（恢复时用来解析 child 状态）。
    pub(crate) fn child_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = self
            .steps
            .values()
            .flat_map(|step| step.children.values().cloned())
            .collect();
        ids.sort();
        ids.dedup();
        ids
    }

    pub(crate) fn has_children(&self) -> bool {
        self.steps.values().any(|step| !step.children.is_empty())
    }

    /// `flow.recover --retry` 的守卫（#700）：目标 step 还有本次派发的 child
    /// 绑定时拒绝重派，避免再建一条 child。旧 journal 没有绑定，不挡。
    pub(crate) fn child_blocking_retry(&self, step: Option<&str>) -> Option<(String, String)> {
        for (id, state) in &self.steps {
            if step.is_some_and(|target| target != id) {
                continue;
            }
            if let Some((_, child)) = state.children.iter().next() {
                return Some((id.clone(), child.clone()));
            }
        }
        None
    }

    /// (step, key, child id)：当前仍挂着、且没有内存 token 的 subflow 派发。
    /// 有 token 的派发还握着原来的 `ReplySink`，交给 `apply_done` 收尾；这里
    /// 再结算会把 target 并发槽漏掉（token 的 done 到场后也会被当陈旧结果丢掉）。
    pub(crate) fn unsettled_children(&self) -> Vec<(String, ChildKey, String)> {
        let mut out = Vec::new();
        for (id, step) in &self.steps {
            for (key, child) in &step.children {
                let live = match key {
                    ChildKey::Item(index) => step
                        .loop_state
                        .as_ref()
                        .is_some_and(|state| state.tokens.contains_key(&(*index as usize))),
                    ChildKey::Round(_) | ChildKey::Step => step.token.is_some(),
                };
                if live {
                    continue;
                }
                out.push((id.clone(), *key, child.clone()));
            }
        }
        out
    }

    /// 对仍在飞的 child 做一次结算（#700）：终态就写 `step.completed` 并按
    /// success/failed/cancelled 结算；活着就继续等；读不回来就 fail closed。
    pub(crate) fn settle_ready_children(
        &mut self,
        outcomes: &std::collections::BTreeMap<String, ChildOutcome>,
        now: Now,
        clock: &Clock,
        env: &mut RunEnv,
    ) {
        for (id, key, child) in self.unsettled_children() {
            // 同一 tick 刚派发、还没过准入的 child 还没有 run 记录：下一 tick
            // 再看。恢复路径里「从未创建」由 triage 负责重派，不在这里判死。
            let Some(outcome) = outcomes.get(&child) else {
                continue;
            };
            match self.settle_child(&id, key, &child, outcome, now, clock, env) {
                ChildSettle::Done | ChildSettle::Alive => {}
                ChildSettle::Blocked(detail) => {
                    self.pause_interrupted(&id, &detail, now, clock, env);
                    return;
                }
            }
            if self.finished {
                return;
            }
        }
    }

    /// 一个 child 的结算入口；调用方负责在 `Blocked` 时暂停 run。
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn settle_child(
        &mut self,
        id: &str,
        key: ChildKey,
        child: &str,
        outcome: &ChildOutcome,
        now: Now,
        clock: &Clock,
        env: &mut RunEnv,
    ) -> ChildSettle {
        match outcome {
            ChildOutcome::Alive => ChildSettle::Alive,
            ChildOutcome::Unreadable { detail } => ChildSettle::Blocked(detail.clone()),
            ChildOutcome::Succeeded(reply) => {
                self.settle_child_success(id, key, reply.clone(), now, clock, env);
                ChildSettle::Done
            }
            ChildOutcome::Failed { class, detail } => {
                // journal 只带 class/detail；重试形状按 class 的默认值还原，
                // 让父 step 的 retry 策略与正常失败路径一致。
                let class = Class::from_str(class).unwrap_or(Class::ImplementationError);
                let failure = Failure::new(class, class.default_retry(), detail.clone());
                self.settle_child_failure(id, key, failure, now, clock, env);
                ChildSettle::Done
            }
            ChildOutcome::Cancelled { detail } => {
                let failure = Failure::new(
                    Class::Cancelled,
                    Retry::Never,
                    format!("child run {child} cancelled: {detail}"),
                );
                self.settle_child_failure(id, key, failure, now, clock, env);
                ChildSettle::Done
            }
        }
    }

    fn child_attempt(&self, id: &str, key: ChildKey) -> u32 {
        match key {
            ChildKey::Item(index) => self
                .steps
                .get(id)
                .and_then(|step| step.loop_state.as_ref())
                .and_then(|state| state.attempts.get(index as usize))
                .copied()
                .unwrap_or(0),
            _ => self.steps.get(id).map(|step| step.attempts).unwrap_or(0),
        }
    }

    fn set_round_for_child(&mut self, id: &str, key: ChildKey) {
        if let ChildKey::Round(round) = key {
            if let Some(step) = self.steps.get_mut(id) {
                step.repeat_state = Some(RepeatState {
                    rounds: round.saturating_sub(1) as u32,
                    next_at_ms: None,
                });
            }
        }
    }

    fn settle_child_success(
        &mut self,
        id: &str,
        key: ChildKey,
        reply: Value,
        now: Now,
        clock: &Clock,
        env: &mut RunEnv,
    ) {
        let now_ms = clock.epoch_ms();
        let attempt = self.child_attempt(id, key);
        let Some(blob) = self.blob_for(&reply, now_ms, env) else {
            return;
        };
        self.set_round_for_child(id, key);
        let item = match key {
            ChildKey::Item(index) => Some(index),
            _ => None,
        };
        if !self.record_completed(
            id,
            attempt,
            item,
            StepState::Succeeded,
            Some(&blob),
            None,
            None,
            false,
            now_ms,
            env,
        ) {
            return;
        }
        if let Some(step) = self.steps.get_mut(id) {
            step.children.remove(&key);
        }
        self.clear_child_live(id, key);
        match key {
            ChildKey::Item(index) => {
                self.loop_item_succeeded(id, index as usize, reply, now, clock, env)
            }
            ChildKey::Round(_) => self.repeat_round_done(id, reply, now, clock, env),
            ChildKey::Step => {
                let output = match self.flow.step(id).and_then(|step| step.output.as_ref()) {
                    None => reply,
                    Some(mapping) => match self.eval_output(mapping, &reply, None, None) {
                        Ok(output) => output,
                        Err(error) => {
                            self.fail_step(id, eval_failure(error), now, clock, env);
                            return;
                        }
                    },
                };
                self.succeed_step(id, output, now_ms, clock, env);
            }
        }
    }

    fn settle_child_failure(
        &mut self,
        id: &str,
        key: ChildKey,
        failure: Failure,
        now: Now,
        clock: &Clock,
        env: &mut RunEnv,
    ) {
        let now_ms = clock.epoch_ms();
        let attempt = self.child_attempt(id, key);
        self.set_round_for_child(id, key);
        let item = match key {
            ChildKey::Item(index) => Some(index),
            _ => None,
        };
        let class = failure.class.as_str().to_string();
        let detail = failure.detail.clone();
        if !self.record_completed(
            id,
            attempt,
            item,
            StepState::Failed,
            None,
            Some(&class),
            Some(&detail),
            false,
            now_ms,
            env,
        ) {
            return;
        }
        if let Some(step) = self.steps.get_mut(id) {
            step.children.remove(&key);
        }
        self.clear_child_live(id, key);
        match key {
            ChildKey::Item(index) => {
                self.fail_loop_item(id, index as usize, failure, now, clock, env)
            }
            _ => self.fail_step(id, failure, now, clock, env),
        }
    }

    /// child 收尾后清掉内存里的在飞痕迹：loop item 的 inflight/token/deadline，
    /// 普通 step / repeat 的 token 与 deadline（#700）。
    fn clear_child_live(&mut self, id: &str, key: ChildKey) {
        let Some(step) = self.steps.get_mut(id) else {
            return;
        };
        match key {
            ChildKey::Item(index) => {
                if let Some(state) = step.loop_state.as_mut() {
                    let index = index as usize;
                    state.inflight.remove(&index);
                    state.tokens.remove(&index);
                    state.deadlines.remove(&index);
                    state.retry_at[index] = None;
                }
            }
            ChildKey::Round(_) | ChildKey::Step => {
                step.token = None;
                step.deadline_ms = None;
            }
        }
    }
}
