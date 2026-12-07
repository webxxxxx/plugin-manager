//! Step settlement: success, failure, skip and the record update.

use super::*;

impl ActiveRun {
    /// Mirror one step's drop tally into its record. Called at every settle so
    /// dropped events are visible even when the record itself is truncated.
    pub(super) fn copy_event_tally(&mut self, id: &str) {
        if let Some(step) = self.steps.get(id) {
            let record = &mut self.record.steps[step.record_index];
            record.events_truncated = step.tally.truncated();
            record.events_dropped = step.tally.dropped();
        }
    }
    pub(crate) fn settle_failed(
        &mut self,
        id: &str,
        failure: Failure,
        now_ms: u64,
        clock: &Clock,
        env: &mut RunEnv,
    ) {
        let (record_index, attempts, started_ms, started_at, loop_summary, repeat_summary, detail) = {
            let Some(step) = self.steps.get_mut(id) else {
                return;
            };
            step.state = StepState::Failed;
            step.class = Some(failure.class.as_str().to_string());
            step.detail = Some(match step.current_index {
                Some(index) => format!("item {index}: {}", failure.detail),
                None => failure.detail.clone(),
            });
            step.last_failure = Some(failure.clone());
            step.deadline_ms = None;
            step.token = None;
            if let Some(state) = step.loop_state.as_mut() {
                state.failed += 1;
                if let Some(index) = step.current_index {
                    if state.failures.len() < MAX_LOOP_FAILURES {
                        state.failures.push(LoopFailure {
                            index: index as u32,
                            class: failure.class.as_str().to_string(),
                            detail: failure.detail.clone(),
                        });
                    }
                }
            }
            (
                step.record_index,
                step.attempts,
                step.started_ms,
                step.started_at.clone(),
                step.loop_state.as_ref().map(loop_record),
                step.repeat_state.as_ref().map(repeat_record),
                step.detail.clone(),
            )
        };
        let record = &mut self.record.steps[record_index];
        record.state = StepState::Failed;
        record.attempts = attempts;
        record.started_at = started_at;
        record.finished_at = Some(iso8601(now_ms));
        if let Some(start) = started_ms {
            record.duration_ms = Some(now_ms.saturating_sub(start));
        }
        record.class = Some(failure.class.as_str().to_string());
        record.detail = detail;
        record.loop_ = loop_summary;
        record.repeat_ = repeat_summary;
        record.cached = false;
        self.copy_event_tally(id);
        let error = RunError {
            class: failure.class.as_str().to_string(),
            detail: failure.detail.clone(),
        };
        if self.checkpoint {
            self.persist_step(id, StepState::Failed, Some(error), now_ms, env);
        } else {
            self.persist_failure(Some((id, &error)), now_ms, env);
        }
        self.record_settled(
            id, None, None, None, None, None, None, false, false, now_ms, env,
        );
        self.journal_boundary(clock, env);
    }

    pub(crate) fn loop_item_succeeded(
        &mut self,
        id: &str,
        index: usize,
        reply: Value,
        _now: Now,
        clock: &Clock,
        env: &mut RunEnv,
    ) {
        let Some(step) = self.flow.step(id) else {
            return;
        };
        let item = self
            .steps
            .get(id)
            .and_then(|step| step.loop_state.as_ref())
            .and_then(|state| state.items.get(index));
        let output = match step.output.as_ref() {
            None => reply,
            Some(mapping) => match self.eval_output(mapping, &reply, item, Some(index)) {
                Ok(value) => value,
                Err(error) => {
                    self.cancel_loop_inflight(id, env);
                    if let Some(state) = self.steps.get_mut(id) {
                        state.current_index = Some(index);
                    }
                    self.settle_failed(id, eval_failure(error), clock.epoch_ms(), clock, env);
                    return;
                }
            },
        };
        // #693：这一项的 mapped output 落 blob，并写 item 级 settled；恢复时
        // 已成功项直接复用，不再重新调用。
        let blob = self.blob_for(&output, clock.epoch_ms(), env);
        if let Some(state) = self
            .steps
            .get_mut(id)
            .and_then(|step| step.loop_state.as_mut())
        {
            state.status[index] = LoopItemStatus::Done;
            state.outputs[index] = Some(output);
            state.succeeded += 1;
            state.blobs[index] = blob.clone();
        }
        if let Some(blob) = blob {
            self.record_item_settled(
                id,
                index,
                StepState::Succeeded,
                Some(&blob),
                None,
                None,
                clock.epoch_ms(),
                env,
            );
        }
        // 大 loop 的 compact 需要在 item 边界触发（ADR-0055 §10，#693）。
        self.journal_boundary(clock, env);
    }

    pub(crate) fn succeed_step(
        &mut self,
        id: &str,
        output: Value,
        now_ms: u64,
        clock: &Clock,
        env: &mut RunEnv,
    ) {
        let bytes = crate::orchestrate::ops::json_bytes(&output);
        self.bytes = self.bytes.saturating_add(bytes);
        // #692：mapped output 先写 blob，journal 只留引用。
        let Some(output_blob) = self.blob_for(&output, now_ms, env) else {
            return;
        };
        let (record_index, attempts, started_ms, started_at, loop_summary, repeat_summary, cached) = {
            let Some(step) = self.steps.get_mut(id) else {
                return;
            };
            step.state = StepState::Succeeded;
            step.output = Some(output.clone());
            step.journal_output = Some(output_blob.clone());
            step.current_index = None;
            step.retry_at_ms = None;
            step.deadline_ms = None;
            step.token = None;
            step.current_index = None;
            let loop_summary = step.loop_state.as_ref().map(loop_record);
            let repeat_summary = step.repeat_state.as_ref().map(repeat_record);
            (
                step.record_index,
                step.attempts,
                step.started_ms,
                step.started_at.clone(),
                loop_summary,
                repeat_summary,
                step.cached && !step.cache_missed,
            )
        };
        let (preview, truncated, blob) = preview(&output);
        let record = &mut self.record.steps[record_index];
        record.state = StepState::Succeeded;
        record.attempts = attempts;
        record.started_at = started_at;
        record.finished_at = Some(iso8601(now_ms));
        if let Some(start) = started_ms {
            record.duration_ms = Some(now_ms.saturating_sub(start));
        }
        record.output_bytes = Some(bytes);
        record.output_preview = Some(preview);
        record.truncated = truncated;
        record.blob = blob;
        record.detail = None;
        record.loop_ = loop_summary;
        record.repeat_ = repeat_summary;
        record.cached = cached;
        self.copy_event_tally(id);
        self.persist_step(id, StepState::Succeeded, None, now_ms, env);
        self.record_settled(
            id,
            None,
            None,
            None,
            Some(&output_blob),
            None,
            None,
            cached,
            false,
            now_ms,
            env,
        );
        self.journal_boundary(clock, env);
        if self.bytes > env.budget.max_bytes {
            self.failed_budget(
                env,
                clock.epoch_ms(),
                &format!(
                    "run output bytes budget exceeded: flow_max_bytes_per_run = {} bytes",
                    env.budget.max_bytes
                ),
            );
        }
    }

    pub(crate) fn settle_skipped(
        &mut self,
        id: &str,
        reason: SkipReason,
        now_ms: u64,
        env: &mut RunEnv,
    ) {
        let (record_index, started_at, started_ms, attempts) = {
            let Some(step) = self.steps.get_mut(id) else {
                return;
            };
            step.state = StepState::Skipped;
            step.deadline_ms = None;
            step.token = None;
            (
                step.record_index,
                step.started_at.clone(),
                step.started_ms,
                step.attempts,
            )
        };
        let record = &mut self.record.steps[record_index];
        record.state = StepState::Skipped;
        record.skip_reason = Some(reason);
        record.detail = None;
        record.attempts = attempts;
        record.started_at = started_at;
        record.finished_at = Some(iso8601(now_ms));
        if let Some(start) = started_ms {
            record.duration_ms = Some(now_ms.saturating_sub(start));
        }
        self.record_settled(
            id, None, None, None, None, None, None, false, false, now_ms, env,
        );
    }
}

pub(super) fn repeat_record(state: &RepeatState) -> RepeatRecord {
    RepeatRecord {
        rounds: state.rounds,
    }
}

pub(super) fn loop_record(state: &LoopState) -> LoopRecord {
    LoopRecord {
        total: state.items.len() as u32,
        filtered: state.filtered,
        succeeded: state.succeeded,
        failed: state.failed,
        parallel: state.parallel,
        failures: state.failures.clone(),
    }
}

pub(crate) fn preview(value: &Value) -> (String, bool, Option<String>) {
    let (preview, truncated, _) = preview_parts(value);
    let blob = value
        .as_object()
        .and_then(|object| object.get("$blob"))
        .and_then(Value::as_str)
        .map(str::to_string);
    (preview, truncated, blob)
}

/// 预览与完整序列化文本一次算好，避免预览与截断判断各序列化一遍（#579）。
pub(crate) fn preview_parts(value: &Value) -> (String, bool, String) {
    let text = serde_json::to_string(value).unwrap_or_else(|_| "null".into());
    let truncated = text.len() > PREVIEW_BYTES;
    (preview_text(&text), truncated, text)
}

/// The first 8 KiB of a UTF-8 text, cut on a char boundary. Shared by the step
/// output preview and the event record (#523), so both truncate the same way.
pub(crate) fn preview_text(text: &str) -> String {
    if text.len() <= PREVIEW_BYTES {
        return text.to_string();
    }
    let mut end = PREVIEW_BYTES;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_string()
}
