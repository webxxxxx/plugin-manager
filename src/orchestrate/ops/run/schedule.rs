//! 派发与调度：从 `run.rs` 拆出。

use super::*;
use crate::orchestrate::model::run::AdmissionRecord;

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
        // 一次快照取齐：join/target 快照/gate/loop/repeat；后面只在求值
        // `when` 时再查一次，避免同一函数里反复 `flow.step(id)`。
        let (join, is_value, plan, gate, has_loop, has_repeat) = {
            let Some(step) = self.flow.step(id) else {
                return false;
            };
            (
                self.join_admits(step),
                step.target.is_none(),
                self.plan_for(step),
                step.gate,
                step.loop_.is_some(),
                step.repeat.is_some(),
            )
        };
        if !join {
            self.record_admission(id, false, None, clock, env);
            self.settle_skipped(id, SkipReason::Join, clock.epoch_ms(), env);
            return true;
        }
        if !self.when_checked(id) {
            let declared_when = self.flow.step(id).is_some_and(|step| step.when.is_some());
            let checked = self
                .flow
                .step(id)
                .and_then(|step| step.when.as_ref())
                .map(|when| self.eval_when(when))
                .unwrap_or(Ok(true));
            match checked {
                Ok(true) => {
                    self.record_admission(id, true, declared_when.then_some(true), clock, env);
                    if let Some(step) = self.steps.get_mut(id) {
                        step.when_checked = true;
                    }
                }
                Ok(false) => {
                    self.record_admission(id, true, Some(false), clock, env);
                    self.settle_skipped(id, SkipReason::When, clock.epoch_ms(), env);
                    return true;
                }
                Err(error) => {
                    self.record_admission(id, true, None, clock, env);
                    self.settle_failed(id, eval_failure(error), clock.epoch_ms(), clock, env);
                    return true;
                }
            }
        }
        // 值节点（#601）：没有调用，也就没有 facts、超时、名额、重试与事件。
        if is_value {
            self.schedule_value(id, clock, env);
            return true;
        }
        let Some(plan) = plan else {
            return false;
        };
        let Some(facts) = calls.target(&plan.target.service, &plan.target.capability) else {
            let failure = Failure::new(
                Class::MissingDependency,
                Retry::After(Duration::from_secs(5)),
                format!(
                    "target {}.{} is gone",
                    plan.target.service, plan.target.capability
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
        if gate && !approved {
            self.pause(id, now, clock, env);
            return true;
        }
        if has_loop {
            self.schedule_loop(id, &plan, facts, now, clock, env, calls);
            return true;
        }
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
        self.dispatch(id, &plan, facts, None, None, now, clock, env, calls)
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
            // `succeeded` 或 `skipped` 都算通过；失败/取消拒绝。它就是
            // skip-tolerant 的 all_success（#625）。
            Join::NoFailure => step.needs.iter().all(|need| {
                self.steps.get(need).is_some_and(|state| {
                    matches!(state.state, StepState::Succeeded | StepState::Skipped)
                })
            }),
        }
    }

    pub(super) fn when_checked(&self, id: &str) -> bool {
        self.steps.get(id).is_some_and(|step| step.when_checked)
    }

    /// #625：把这次准入判定写进 step 记录。只在判定确实发生时调用；
    /// 从未就绪（取消/未跑到）的步骤没有这个字段。
    fn record_admission(
        &mut self,
        id: &str,
        admitted: bool,
        when: Option<bool>,
        clock: &Clock,
        env: &mut RunEnv,
    ) {
        let (record_index, admission) = {
            let Some(step) = self.flow.step(id) else {
                return;
            };
            let Some(state) = self.steps.get(id) else {
                return;
            };
            let needs: std::collections::BTreeMap<String, String> = step
                .needs
                .iter()
                .filter_map(|need| {
                    self.steps
                        .get(need)
                        .map(|need_state| (need.clone(), need_state.state.as_str().to_string()))
                })
                .collect();
            let count = match step.join {
                Join::Quorum(count) => Some(count),
                _ => None,
            };
            (
                state.record_index,
                AdmissionRecord {
                    join: step.join.mode().to_string(),
                    count,
                    admitted,
                    needs,
                    when,
                },
            )
        };
        self.record.steps[record_index].admission = Some(admission);
        self.record_admitted(id, clock.epoch_ms(), env);
    }
}
