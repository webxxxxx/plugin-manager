//! 超时、重试与失败：从 `run.rs` 拆出。

use super::*;

impl ActiveRun {
    /// 冻结一个 step 的超时（子 run 暂停期间，父 step 不该超时）：取出剩余
    /// 毫秒，等子 run 恢复时再按剩余时间续上（#589 × #591）。
    pub(crate) fn suspend_deadlines(&mut self, id: &str, now_ms: u64) -> Vec<(Option<usize>, u64)> {
        self.suspended_steps.insert(id.to_string());
        let Some(step) = self.steps.get_mut(id) else {
            return Vec::new();
        };
        let mut frozen = Vec::new();
        match step.loop_state.as_mut() {
            Some(state) => {
                for (index, deadline) in std::mem::take(&mut state.deadlines) {
                    frozen.push((Some(index), deadline.saturating_sub(now_ms)));
                }
            }
            None => {
                if let Some(deadline) = step.deadline_ms.take() {
                    frozen.push((None, deadline.saturating_sub(now_ms)));
                }
            }
        }
        frozen
    }

    /// 子 run 恢复/结束后把冻结的剩余时间续上；step 已结算则什么都不做。
    pub(crate) fn restore_deadlines(
        &mut self,
        id: &str,
        now_ms: u64,
        frozen: Vec<(Option<usize>, u64)>,
    ) {
        self.suspended_steps.remove(id);
        let Some(step) = self.steps.get_mut(id) else {
            return;
        };
        if step.state != StepState::Running {
            return;
        }
        match step.loop_state.as_mut() {
            Some(state) => {
                for (index, remaining) in frozen {
                    let Some(index) = index else { continue };
                    if matches!(state.status.get(index), Some(LoopItemStatus::Inflight)) {
                        state
                            .deadlines
                            .insert(index, now_ms.saturating_add(remaining));
                    }
                }
            }
            None => {
                for (index, remaining) in frozen {
                    if index.is_none() {
                        step.deadline_ms = Some(now_ms.saturating_add(remaining));
                    }
                }
            }
        }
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
            if step.state != StepState::Running || self.suspended_steps.contains(id) {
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
            let service = self
                .flow
                .step(&id)
                .and_then(|step| step.target.as_ref())
                .map(|target| target.service.clone());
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

    pub(super) fn wake_retries(&mut self, now_ms: u64) {
        for step in self.steps.values_mut() {
            if step.state == StepState::Pending && step.retry_at_ms.is_some_and(|at| at <= now_ms) {
                step.retry_at_ms = None;
            }
        }
    }

    pub(super) fn fail_step(
        &mut self,
        id: &str,
        failure: Failure,
        now: Now,
        clock: &Clock,
        env: &mut RunEnv,
    ) {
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
    pub(super) fn repeat_round_done(
        &mut self,
        id: &str,
        reply: Value,
        now: Now,
        clock: &Clock,
        env: &mut RunEnv,
    ) {
        let (done, max_rounds, interval_ms) = {
            let Some(repeat) = self.flow.step(id).and_then(|step| step.repeat.as_ref()) else {
                return;
            };
            (
                self.eval_reply_bool(&repeat.until, &reply),
                repeat.max,
                repeat.interval_ms,
            )
        };
        let done = match done {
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
            let output = match self.flow.step(id).and_then(|step| step.output.as_ref()) {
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
        if rounds >= max_rounds {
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
                repeat_state.next_at_ms = Some(now.mono_ms + interval_ms);
            }
        }
        // #693：这一轮结算并继续；重放时从这里接下一轮。
        self.record_settled(
            id,
            None,
            Some(u64::from(rounds)),
            Some(StepState::Pending),
            None,
            None,
            None,
            false,
            false,
            clock.epoch_ms(),
            env,
        );
        self.journal_boundary(clock, env);
    }
}
