//! Run termination: budget failure, final classification and cancellation.

use serde_json::{json, Map};

use crate::platform::log::Level;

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

    /// Milliseconds until the next step (or loop item) deadline or retry,
    /// capped at the loop's poll interval so an idle engine does not spin.
    pub(crate) fn next_delay_ms(&self, now_ms: u64) -> u64 {
        let mut delay = 50u64;
        for step in self.steps.values() {
            if step.state == StepState::Running {
                if let Some(deadline) = step.deadline_ms {
                    delay = delay.min(deadline.saturating_sub(now_ms));
                }
                if let Some(state) = step.loop_state.as_ref() {
                    for deadline in state.deadlines.values() {
                        delay = delay.min(deadline.saturating_sub(now_ms));
                    }
                    for retry in state.retry_at.iter().flatten() {
                        delay = delay.min(retry.saturating_sub(now_ms));
                    }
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

    /// #625：`partial` 只表示“有失败被容忍”，条件跳过不算。
    ///
    /// 容忍有两种：`on_error: "continue"` 的步骤失败（step 仍 Failed），或 loop
    /// 在 `max_failures` 内失败的 item（step 最终 Succeeded，output 里是 null 位）。
    fn tolerated_failure(&self) -> bool {
        self.steps.iter().any(|(id, step)| {
            if step.state == StepState::Failed
                && self
                    .flow
                    .step(id)
                    .is_some_and(|definition| definition.on_error == OnError::Continue)
            {
                return true;
            }
            step.state == StepState::Succeeded
                && (step.tolerated_failures > 0
                    || step
                        .loop_state
                        .as_ref()
                        .is_some_and(|state| state.failed > 0)
                    // 重启后已结算 loop 的运行时 loop_state 不再重建，但记录里的
                    // loop 摘要仍在；partial 不能因此丢失（#696 review）。
                    || self
                        .record
                        .steps
                        .get(step.record_index)
                        .and_then(|record| record.loop_.as_ref())
                        .is_some_and(|summary| summary.failed > 0))
        })
    }

    fn fail_run_with(&mut self, failure: Failure, now_ms: u64, env: &mut RunEnv) {
        if self.finished {
            return;
        }
        let running: Vec<String> = self
            .steps
            .iter()
            .filter(|(_, step)| step.state == StepState::Running)
            .map(|(id, _)| id.clone())
            .collect();
        for id in running {
            self.cancel_step_calls(&id, env);
            if let Some(step) = self.steps.get_mut(&id) {
                step.state = StepState::Cancelled;
                step.deadline_ms = None;
            }
        }
        for step in self.steps.values_mut() {
            if step.state == StepState::Pending {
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
        self.record.state = RunState::Failed;
        self.record.error = Some(RunError {
            class: failure.class.as_str().to_string(),
            detail: failure.detail.clone(),
        });
        self.record.finished_at = Some(iso8601(now_ms));
        self.copy_event_tallies();
        self.record.partial = self.tolerated_failure();
        self.finished = true;
        self.end_outcome = Some(Err(failure.clone()));
        self.set_notification(now_ms);
        let error = self.record.error.clone();
        self.record_finished(RunState::Failed, error.as_ref(), None, now_ms, env);
        save(&self.record, env);
        log_line(
            env.log,
            now_ms,
            Level::Error,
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
        // `on_error` 是唯一的失败开关（#601）：作者标了 `fail` 的步骤失败就让 run
        // 失败，入口成功与否都一样。入口只决定返回值是哪个步骤的输出，不能赦免
        // 一个被声明成 `fail` 的步骤。
        let hard_failure = self
            .steps
            .iter()
            .find(|(id, step)| {
                step.state == StepState::Failed
                    && self
                        .flow
                        .step(id)
                        .is_none_or(|definition| definition.on_error == OnError::Fail)
            })
            .map(|(_, step)| {
                step.last_failure.clone().unwrap_or_else(|| {
                    // 防御：正常路径下 settle_failed 一定写了 last_failure；
                    // 真出现没有失败记录的 Failed，也要让 run 失败而不是静默成功。
                    Failure::new(
                        Class::ImplementationError,
                        Retry::Never,
                        "step failed without a recorded failure",
                    )
                })
            });
        // 被容忍的失败才把 run 标成 partial（#587、#625）；条件跳过不算。
        let partial = self.tolerated_failure();
        let state = if let Some(failure) = hard_failure {
            outcome = Err(failure.clone());
            self.record.error = Some(RunError {
                class: failure.class.as_str().to_string(),
                detail: failure.detail.clone(),
            });
            RunState::Failed
        } else {
            match &entry {
                Some(entry_id) => {
                    let step = self.steps.get(entry_id);
                    let entry_state = step.map(|step| step.state).unwrap_or(StepState::Skipped);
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
                                self.entry_skipped_detail(entry_id),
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
                None => RunState::Succeeded,
            }
        };
        self.record.state = state;
        self.record.partial = partial;
        self.record.finished_at = Some(iso8601(now_ms));
        self.set_notification(now_ms);
        self.finished = true;
        // #700：把终态 reply 也写进 blob。父 step 恢复时靠它重接子流 reply；
        // 写不进去只记错误（父侧会 fail closed），不改这条 run 的终态。
        let reply_blob = match &outcome {
            Ok(Reply::Value(value)) => match put_blob(env.store, value) {
                Ok(blob) => Some(blob),
                Err(detail) => {
                    log_line(
                        env.log,
                        now_ms,
                        Level::Error,
                        &format!("run {} reply blob write failed: {detail}", self.record.id),
                    );
                    None
                }
            },
            Err(_) => None,
        };
        self.record.reply_blob = reply_blob.clone();
        let error = self.record.error.clone();
        self.record_finished(state, error.as_ref(), reply_blob.as_deref(), now_ms, env);
        save(&self.record, env);
        let level = if state == RunState::Failed {
            Level::Error
        } else {
            Level::Info
        };
        log_line(
            env.log,
            now_ms,
            level,
            &format!(
                "run {} {} partial={}",
                self.record.id,
                state.as_str(),
                partial
            ),
        );
        RunEnd::Finished(outcome)
    }

    /// 某一步被跳过的原因（来自记录；值节点与调用步骤都有）。
    fn step_skip_reason(&self, id: &str) -> Option<SkipReason> {
        let index = self.steps.get(id)?.record_index;
        self.record.steps.get(index)?.skip_reason
    }

    /// 入口被跳过时的失败说明（#601）：不再只写「entry step was skipped」，而是
    /// 说清是哪条 `when` 挡住的、或者它的 `needs` 各自是什么结局。
    fn entry_skipped_detail(&self, entry_id: &str) -> String {
        let Some(step) = self.flow.step(entry_id) else {
            return format!("entry step \"{entry_id}\" was skipped");
        };
        if self.step_skip_reason(entry_id) == Some(SkipReason::When) {
            return format!(
                "entry step \"{entry_id}\" was skipped: its when condition evaluated to false"
            );
        }
        if step.needs.is_empty() {
            return format!("entry step \"{entry_id}\" was skipped");
        }
        const MAX_NAMED: usize = 8;
        let mut parts = Vec::new();
        for need in step.needs.iter().take(MAX_NAMED) {
            let state = self.steps.get(need);
            let label = match state.map(|state| state.state) {
                Some(StepState::Succeeded) => "succeeded".to_string(),
                Some(StepState::Failed) => format!(
                    "failed({})",
                    state
                        .and_then(|state| state.class.as_deref())
                        .unwrap_or("failed")
                ),
                Some(StepState::Skipped) => self
                    .step_skip_reason(need)
                    .map(|reason| {
                        let why = match reason {
                            SkipReason::When => "when",
                            SkipReason::Join => "join",
                            SkipReason::Cancel => "cancel",
                        };
                        format!("skipped({why})")
                    })
                    .unwrap_or_else(|| "skipped".to_string()),
                Some(StepState::Cancelled) => "cancelled".to_string(),
                _ => "unsettled".to_string(),
            };
            parts.push(format!("{need}={label}"));
        }
        let mut detail = format!(
            "entry step \"{entry_id}\" was not admitted by its join: {}",
            parts.join(", ")
        );
        if step.needs.len() > MAX_NAMED {
            detail.push_str(&format!(" and {} more", step.needs.len() - MAX_NAMED));
        }
        detail
    }

    /// The notification record for a terminal run: `pending` when the flow
    /// declares the matching hook, absent otherwise (#486).
    fn set_notification(&mut self, now_ms: u64) {
        let Some((notify, kind)) = self.flow.notify_for(self.record.state) else {
            self.record.notification = None;
            return;
        };
        self.record.notification = Some(Notification {
            kind,
            target: format!("{}.{}", notify.target.service, notify.target.capability),
            state: NotificationState::Pending,
            attempts: 0,
            class: None,
            rejection: None,
            detail: None,
            started_at: iso8601(now_ms),
            finished_at: None,
            output_bytes: None,
        });
    }

    /// Evaluate the hook's input after the terminal state is set. The run still
    /// holds every full step output here; the file record only has previews.
    pub(crate) fn notification_args(&self, now_ms: u64) -> Option<Result<Value, EvalError>> {
        let (notify, _) = self.flow.notify_for(self.record.state)?;
        let run = self.run_scope(now_ms);
        let lookup = self.lookup();
        let scope = Scope {
            input: &self.input,
            consts: &self.flow.consts,
            steps: &lookup,
            run: Some(&run),
            reply: None,
            item: None,
            index: None,
            acc: None,
            chunk: None,
        };
        Some(evaluate_in(
            &notify.input,
            &scope,
            &self.eval_work,
            self.eval_caps,
        ))
    }

    /// The `/run` value the notification mapping reads (#486 §4). Times are
    /// epoch seconds; the result is the full entry output, with its 8 KiB
    /// preview and byte count next to it.
    fn run_scope(&self, now_ms: u64) -> Value {
        let mut run = Map::new();
        run.insert("id".into(), Value::String(self.record.id.clone()));
        run.insert("flow".into(), Value::String(self.record.flow.clone()));
        run.insert(
            "state".into(),
            Value::String(self.record.state.as_str().into()),
        );
        run.insert("partial".into(), Value::Bool(self.record.partial));
        if let Ok(trigger) = serde_json::to_value(&self.record.trigger) {
            run.insert("trigger".into(), trigger);
        }
        run.insert("queued_at".into(), json!(self.queued_ms / 1000));
        if let Some(started) = self.started_ms {
            run.insert("started_at".into(), json!(started / 1000));
        }
        run.insert("finished_at".into(), json!(now_ms / 1000));
        if let Some(entry) = self.flow.capability.as_ref() {
            if let Some(step) = self.steps.get(&entry.output) {
                if let Some(output) = step
                    .output
                    .as_ref()
                    .filter(|_| step.state == StepState::Succeeded)
                {
                    let (preview, _, _) = super::settle::preview(output);
                    run.insert("result".into(), output.clone());
                    run.insert(
                        "result_bytes".into(),
                        json!(serde_json::to_vec(output)
                            .map(|bytes| bytes.len())
                            .unwrap_or(0)),
                    );
                    run.insert("result_preview".into(), Value::String(preview));
                }
            }
        }
        // A cancelled run has no record error (#490) but the hook still sees
        // `/run/error.class = cancelled` (#486 §1).
        let error = match self.record.error.as_ref() {
            Some(error) => Some((error.class.as_str(), error.detail.as_str())),
            None if self.record.state == RunState::Cancelled => {
                Some(("cancelled", "run cancelled"))
            }
            None => None,
        };
        if let Some((class, detail)) = error {
            run.insert("error".into(), json!({"class": class, "detail": detail}));
        }
        let steps: Vec<Value> = self
            .record
            .steps
            .iter()
            .map(|step| {
                let mut object = Map::new();
                object.insert("id".into(), Value::String(step.id.clone()));
                object.insert("state".into(), Value::String(step.state.as_str().into()));
                if let Some(class) = step.class.as_ref() {
                    object.insert("class".into(), Value::String(class.clone()));
                }
                object.insert("attempts".into(), json!(step.attempts));
                if let Some(duration) = step.duration_ms {
                    object.insert("duration_ms".into(), json!(duration));
                }
                Value::Object(object)
            })
            .collect();
        run.insert("steps".into(), Value::Array(steps));
        Value::Object(run)
    }

    /// Copy each step's drop tally into its record. Called on every termination
    /// path, including cancellation, so a dropped event is never silently lost
    /// from the record's accounting.
    fn copy_event_tallies(&mut self) {
        for step in self.steps.values() {
            let record = &mut self.record.steps[step.record_index];
            record.events_truncated = step.tally.truncated();
            record.events_dropped = step.tally.dropped();
        }
    }

    pub(crate) fn cancel(&mut self, now_ms: u64, env: &mut RunEnv, detail: &str) -> RunEnd {
        if self.finished {
            return RunEnd::Continue;
        }
        let targets: Vec<String> = self
            .steps
            .iter()
            .filter(|(_, step)| matches!(step.state, StepState::Running | StepState::Pending))
            .map(|(id, _)| id.clone())
            .collect();
        for id in targets {
            self.cancel_step_calls(&id, env);
            if let Some(step) = self.steps.get_mut(&id) {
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
        self.record.partial = self.tolerated_failure();
        self.record.finished_at = Some(iso8601(now_ms));
        self.copy_event_tallies();
        self.set_notification(now_ms);
        self.finished = true;
        self.cancelled = true;
        self.record_finished(RunState::Cancelled, None, None, now_ms, env);
        save(&self.record, env);
        log_line(
            env.log,
            now_ms,
            Level::Info,
            &format!("run {} cancelled: {}", self.record.id, detail),
        );
        RunEnd::Finished(Err(Failure::new(
            Class::Cancelled,
            Retry::Never,
            detail.to_string(),
        )))
    }
}
