//! Loop scheduling: serial for-each, per-item filter, fail-fast (488 §3).

use super::*;

impl ActiveRun {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn schedule_loop(
        &mut self,
        id: &str,
        step: &Step,
        facts: TargetFacts,
        now: Now,
        clock: &Clock,
        env: &mut RunEnv,
        calls: &mut dyn StepCalls,
    ) {
        let Some(loop_def) = step.loop_.as_ref() else {
            return;
        };
        let needs_init = self
            .steps
            .get(id)
            .and_then(|step| step.loop_state.as_ref())
            .is_none();
        if needs_init {
            let over = match self.eval_value(&loop_def.over, None, None) {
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
            if items.len() > loop_def.max as usize {
                self.settle_failed(
                    id,
                    Failure::new(
                        Class::ImplementationError,
                        Retry::Never,
                        format!(
                            "loop.over produced {} items, above loop.max {}",
                            items.len(),
                            loop_def.max
                        ),
                    ),
                    clock.epoch_ms(),
                    clock,
                    env,
                );
                return;
            }
            if let Some(state) = self.steps.get_mut(id) {
                state.loop_state = Some(LoopState {
                    items: items.clone(),
                    next: 0,
                    filtered: 0,
                    succeeded: 0,
                    failed: 0,
                    failures: Vec::new(),
                    outputs: Vec::new(),
                });
            }
        }
        loop {
            let (index, item) = {
                let Some(step) = self.steps.get(id) else {
                    return;
                };
                let Some(state) = step.loop_state.as_ref() else {
                    return;
                };
                if state.next >= state.items.len() {
                    let outputs = self
                        .steps
                        .get(id)
                        .and_then(|step| step.loop_state.as_ref())
                        .map(|state| state.outputs.clone())
                        .unwrap_or_default();
                    self.succeed_step(id, Value::Array(outputs), now.mono_ms, clock, env);
                    return;
                }
                (state.next, state.items[state.next].clone())
            };
            if let Some(filter) = loop_def.filter.as_ref() {
                match self.eval_bool(filter, Some(&item), Some(index)) {
                    Ok(true) => {}
                    Ok(false) => {
                        if let Some(step) = self.steps.get_mut(id) {
                            if let Some(state) = step.loop_state.as_mut() {
                                state.filtered += 1;
                                state.next += 1;
                            }
                        }
                        continue;
                    }
                    Err(error) => {
                        self.settle_failed(id, eval_failure(error), clock.epoch_ms(), clock, env);
                        return;
                    }
                }
            }
            self.dispatch(
                id,
                step,
                facts,
                Some(item),
                Some(index),
                now,
                clock,
                env,
                calls,
            );
            return;
        }
    }
}
