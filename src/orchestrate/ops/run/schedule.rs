//! 派发与调度：从 `run.rs` 拆出。

use super::*;

impl ActiveRun {
    pub(super) fn parallel_limit(&self) -> usize {
        // The per-flow run limit is applied by the engine; this is the per-run
        // step cap (flow.limits.max_parallel_steps or the configured default).
        self.parallel_steps
    }

    pub(super) fn needs_settled(&self, id: &str) -> bool {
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
    pub(super) fn schedule(
        &mut self,
        id: &str,
        now: Now,
        clock: &Clock,
        env: &mut RunEnv,
        calls: &mut dyn StepCalls,
    ) -> bool {
        let join = match self.flow.step(id) {
            Some(step) => self.join_admits(step),
            None => return false,
        };
        if !join {
            self.settle_skipped(id, SkipReason::Join, clock.epoch_ms(), env);
            return true;
        }
        if !self.when_checked(id) {
            let checked = match self.flow.step(id).and_then(|step| step.when.as_ref()) {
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
        // 值节点（#601）：没有调用，也就没有 facts、超时、名额、重试与事件。
        let is_value = self.flow.step(id).is_some_and(|step| step.target.is_none());
        if is_value {
            self.schedule_value(id, clock, env);
            return true;
        }
        let Some((service, capability)) = self
            .flow
            .step(id)
            .and_then(|step| step.target.as_ref())
            .map(|target| (target.service.clone(), target.capability.clone()))
        else {
            return false;
        };
        let Some(facts) = calls.target(&service, &capability) else {
            let failure = Failure::new(
                Class::MissingDependency,
                Retry::After(Duration::from_secs(5)),
                format!("target {service}.{capability} is gone"),
            );
            self.settle_failed(id, failure, clock.epoch_ms(), clock, env);
            return true;
        };
        if let Some(step) = self.steps.get_mut(id) {
            step.facts = Some(facts);
        }
        // 人工闸门（#591）：派发这一步之前暂停整条 run，批准后只放过一次。
        let approved = self.steps.get(id).is_some_and(|state| state.gate_approved);
        let gate = self.flow.step(id).is_some_and(|step| step.gate);
        if gate && !approved {
            self.pause(id, now, clock, env);
            return true;
        }
        let has_loop = self.flow.step(id).is_some_and(|step| step.loop_.is_some());
        if has_loop {
            self.schedule_loop(id, facts, now, clock, env, calls);
            return true;
        }
        let has_repeat = self.flow.step(id).is_some_and(|step| step.repeat.is_some());
        if has_repeat {
            let ready = self
                .steps
                .get(id)
                .and_then(|state| state.repeat_state.as_ref())
                .is_none_or(|state| state.next_at_ms.is_none_or(|at| at <= now.mono_ms));
            if !ready {
                return false;
            }
        }
        self.dispatch(id, facts, None, None, now, clock, env, calls)
    }

    /// 值节点（#601）：不派发调用，只求值 `output`；结果就是这一步的值。
    fn schedule_value(&mut self, id: &str, clock: &Clock, env: &mut RunEnv) {
        let evaluated = self
            .flow
            .step(id)
            .and_then(|step| step.output.as_ref())
            .map(|expr| self.eval_value(expr, None, None));
        match evaluated {
            Some(Ok(value)) => self.succeed_step(id, value, clock.epoch_ms(), clock, env),
            Some(Err(error)) => {
                self.settle_failed(id, eval_failure(error), clock.epoch_ms(), clock, env)
            }
            None => self.settle_failed(
                id,
                Failure::new(
                    Class::ImplementationError,
                    Retry::Never,
                    format!("value step \"{id}\" has no output expression"),
                ),
                clock.epoch_ms(),
                clock,
                env,
            ),
        }
    }

    pub(super) fn join_admits(&self, step: &Step) -> bool {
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

    pub(super) fn when_checked(&self, id: &str) -> bool {
        self.steps.get(id).is_some_and(|step| step.when_checked)
    }
}
