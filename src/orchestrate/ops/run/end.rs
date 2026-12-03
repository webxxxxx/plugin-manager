//! Run termination: budget failure, final classification and cancellation.

use super::*;

impl ActiveRun {
    pub(crate) fn is_finished(&self) -> bool {
        self.finished
    }

    /// Take the terminal outcome of a run that finished inside `apply_done`
    /// (budget failure); the engine finishes it without another `advance`.
    pub(crate) fn take_end(&mut self) -> RunEnd {
        match self.end_outcome.take() {
            Some(outcome) => RunEnd::Finished(outcome),
            None => RunEnd::Continue,
        }
    }

    /// Milliseconds until the next step deadline or retry, capped at the loop's
    /// poll interval so an idle engine does not spin.
    pub(crate) fn next_delay_ms(&self, now_ms: u64) -> u64 {
        let mut delay = 50u64;
        for step in self.steps.values() {
            if step.state == StepState::Running {
                if let Some(deadline) = step.deadline_ms {
                    delay = delay.min(deadline.saturating_sub(now_ms));
                }
            }
            if step.state == StepState::Pending {
                if let Some(retry) = step.retry_at_ms {
                    delay = delay.min(retry.saturating_sub(now_ms));
                }
            }
        }
        delay
    }

    pub(crate) fn failed_budget(&mut self, env: &mut RunEnv, now_ms: u64, detail: &str) {
        let failure = Failure::new(Class::ImplementationError, Retry::Never, detail.to_string());
        self.fail_run_with(failure, now_ms, env);
    }

    pub(crate) fn fail_run(&mut self, failure: Failure, now_ms: u64, env: &mut RunEnv) {
        self.fail_run_with(failure, now_ms, env);
    }

    fn fail_run_with(&mut self, failure: Failure, now_ms: u64, env: &mut RunEnv) {
        if self.finished {
            return;
        }
        for step in self.steps.values_mut() {
            match step.state {
                StepState::Running => {
                    if let Some(token) = step.token.take() {
                        token.cancel();
                    }
                    step.state = StepState::Cancelled;
                    step.deadline_ms = None;
                }
                StepState::Pending => {
                    step.state = StepState::Cancelled;
                    step.deadline_ms = None;
                }
                StepState::Succeeded
                | StepState::Failed
                | StepState::Skipped
                | StepState::Cancelled => {}
            }
        }
        for record in &mut self.record.steps {
            if !record.state.is_settled() {
                record.state = StepState::Cancelled;
                record.skip_reason = Some(SkipReason::Cancel);
                record.finished_at = Some(iso8601(now_ms));
            }
        }
        self.record.state = RunState::Failed;
        self.record.error = Some(RunError {
            class: failure.class.as_str().to_string(),
            detail: failure.detail.clone(),
        });
        self.record.finished_at = Some(iso8601(now_ms));
        self.record.partial = self
            .steps
            .values()
            .any(|step| matches!(step.state, StepState::Failed | StepState::Skipped));
        self.finished = true;
        self.end_outcome = Some(Err(failure.clone()));
        self.record.notification = Some(Notification {
            state: NotificationState::Pending,
        });
        save(&self.record, env);
        log_line(
            env.log,
            now_ms,
            &format!(
                "run {} failed class={} detail={}",
                self.record.id,
                failure.class.as_str(),
                failure.detail
            ),
        );
    }

    pub(crate) fn finalize(&mut self, _now: Now, clock: &Clock, env: &mut RunEnv) -> RunEnd {
        let now_ms = clock.epoch_ms();
        let entry = self
            .flow
            .capability
            .as_ref()
            .map(|entry| entry.output.clone());
        let mut outcome: Result<Reply, Failure> = Ok(Reply::Value(Value::Null));
        let partial: bool;
        let state = match &entry {
            Some(entry_id) => {
                let step = self.steps.get(entry_id);
                let entry_state = step.map(|step| step.state).unwrap_or(StepState::Skipped);
                partial = self.flow.steps.iter().any(|step| {
                    step.id != *entry_id
                        && self.steps.get(&step.id).is_some_and(|state| {
                            matches!(state.state, StepState::Failed | StepState::Skipped)
                        })
                });
                match entry_state {
                    StepState::Succeeded => {
                        let output = step
                            .and_then(|step| step.output.clone())
                            .unwrap_or(Value::Null);
                        outcome = Ok(Reply::Value(output));
                        RunState::Succeeded
                    }
                    StepState::Skipped => {
                        let failure = Failure::new(
                            Class::ImplementationError,
                            Retry::Never,
                            format!("entry step \"{entry_id}\" was skipped"),
                        );
                        outcome = Err(failure.clone());
                        self.record.error = Some(RunError {
                            class: failure.class.as_str().to_string(),
                            detail: failure.detail.clone(),
                        });
                        RunState::Failed
                    }
                    StepState::Cancelled => {
                        outcome = Err(Failure::new(
                            Class::Cancelled,
                            Retry::Never,
                            "run cancelled",
                        ));
                        RunState::Cancelled
                    }
                    _ => {
                        let failure = step
                            .and_then(|step| step.last_failure.clone())
                            .unwrap_or_else(|| {
                                Failure::new(
                                    Class::ImplementationError,
                                    Retry::Never,
                                    format!("entry step \"{entry_id}\" failed"),
                                )
                            });
                        outcome = Err(failure.clone());
                        self.record.error = Some(RunError {
                            class: failure.class.as_str().to_string(),
                            detail: failure.detail.clone(),
                        });
                        RunState::Failed
                    }
                }
            }
            None => {
                partial = self
                    .steps
                    .values()
                    .any(|step| step.state == StepState::Skipped);
                match self
                    .steps
                    .values()
                    .find(|step| step.state == StepState::Failed)
                {
                    Some(step) => {
                        let failure = step.last_failure.clone().unwrap_or_else(|| {
                            Failure::new(Class::ImplementationError, Retry::Never, "step failed")
                        });
                        outcome = Err(failure.clone());
                        self.record.error = Some(RunError {
                            class: failure.class.as_str().to_string(),
                            detail: failure.detail.clone(),
                        });
                        RunState::Failed
                    }
                    None => RunState::Succeeded,
                }
            }
        };
        self.record.state = state;
        self.record.partial = partial;
        self.record.finished_at = Some(iso8601(now_ms));
        self.record.notification = Some(Notification {
            state: NotificationState::Pending,
        });
        self.finished = true;
        save(&self.record, env);
        log_line(
            env.log,
            now_ms,
            &format!(
                "run {} {} partial={}",
                self.record.id,
                state.as_str(),
                partial
            ),
        );
        RunEnd::Finished(outcome)
    }

    pub(crate) fn cancel(&mut self, now_ms: u64, env: &mut RunEnv, detail: &str) -> RunEnd {
        if self.finished {
            return RunEnd::Continue;
        }
        for step in self.steps.values_mut() {
            if matches!(step.state, StepState::Running | StepState::Pending) {
                if let Some(token) = step.token.take() {
                    token.cancel();
                }
                step.state = StepState::Cancelled;
                step.deadline_ms = None;
            }
        }
        for record in &mut self.record.steps {
            if !record.state.is_settled() {
                record.state = StepState::Cancelled;
                record.skip_reason = Some(SkipReason::Cancel);
                record.finished_at = Some(iso8601(now_ms));
            }
        }
        self.record.state = RunState::Cancelled;
        self.record.finished_at = Some(iso8601(now_ms));
        self.record.notification = Some(Notification {
            state: NotificationState::Pending,
        });
        self.finished = true;
        self.cancelled = true;
        save(&self.record, env);
        log_line(
            env.log,
            now_ms,
            &format!("run {} cancelled: {}", self.record.id, detail),
        );
        RunEnd::Finished(Err(Failure::new(
            Class::Cancelled,
            Retry::Never,
            detail.to_string(),
        )))
    }
}
