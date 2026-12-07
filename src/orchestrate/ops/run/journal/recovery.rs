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
        children: &std::collections::BTreeMap<String, String>,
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
                let child = children.get(&id).map(String::as_str);
                self.recover_loop_items(&id, replay, child, now, clock, env, calls);
                item_decision |= self.record.state == RunState::Paused || self.finished;
                continue;
            }
            let replay = self
                .steps
                .get_mut(&id)
                .and_then(|step| step.repeat_replay.take());
            if let Some(replay) = replay {
                let child = children.get(&id).map(String::as_str);
                self.recover_repeat(&id, replay, child, now, clock, env, calls);
                item_decision |= self.record.state == RunState::Paused || self.finished;
                continue;
            }
            // 子流：这一步的 child run 还活着，重派会再建一条 child。
            // completion / loop / repeat 分支已经先处理完，不会扣住可结算的结果。
            if let Some(child) = children.get(&id) {
                pause = Some((
                    id.clone(),
                    format!(
                        "step {id} has child run {child}; retrying would create a duplicate child run"
                    ),
                ));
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
