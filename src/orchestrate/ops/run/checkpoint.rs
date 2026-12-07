//! Checkpoint persistence and resume seeding for one run (#518).

use serde_json::Value;

use crate::orchestrate::model::run::{RunError, StepState};
#[cfg(test)]
use crate::orchestrate::ops::checkpoint::Checkpoint;
use crate::orchestrate::ops::checkpoint::{CheckpointMeta, StepCheckpoint};
use crate::orchestrate::ops::log_line;
#[cfg(test)]
use crate::orchestrate::ops::resume;
use crate::platform::log::Level;

use super::{settle, ActiveRun, RunEnv};

impl ActiveRun {
    /// Seed a resumed run: the failed/selected step keeps its stored input,
    /// completed steps outside the rerun set are inherited as succeeded, and
    /// every step in the shared rerun set starts pending again.
    /// v2 checkpoint 的恢复种子（#518）。#693 起生产 resume 用 journal 种子；
    /// 这条只剩单元测试在用，#695 删除。
    #[cfg(test)]
    pub(crate) fn seed_resume(&mut self, checkpoint: &Checkpoint, from: &str) {
        self.resumed_step = Some(from.to_string());
        let rerun = resume::rerun_steps(&self.flow, checkpoint, from);
        let order = self.order.clone();
        for id in order {
            let cp = checkpoint.steps.get(&id);
            if id == from {
                if let (Some(cp), Some(step)) = (cp, self.steps.get_mut(&id)) {
                    step.fixed_input = Some(cp.input.clone());
                }
                continue;
            }
            if rerun.contains(&id) {
                continue;
            }
            let Some(cp) = cp else {
                continue;
            };
            let output = cp.output.clone().unwrap_or(Value::Null);
            let bytes = serde_json::to_vec(&output)
                .map(|bytes| bytes.len())
                .unwrap_or(0);
            let (preview, truncated, blob) = settle::preview(&output);
            let (Some(step), record) = (self.steps.get_mut(&id), &mut self.record.steps) else {
                continue;
            };
            step.state = StepState::Succeeded;
            step.output = cp.output.clone();
            let record = &mut record[step.record_index];
            record.state = StepState::Succeeded;
            record.resumed = true;
            record.output_bytes = Some(bytes);
            record.output_preview = Some(preview);
            record.truncated = truncated;
            record.blob = blob;
            record.loop_ = cp.loop_.clone();
        }
    }

    /// Persist one step when the flow enabled per-step checkpointing. A failed
    /// write is logged and never fails the run.
    pub(super) fn persist_step(
        &mut self,
        id: &str,
        state: StepState,
        error: Option<RunError>,
        now_ms: u64,
        env: &mut RunEnv,
    ) {
        if !self.checkpoint {
            return;
        }
        let Some(step) = self.steps.get(id) else {
            return;
        };
        let checkpoint = StepCheckpoint {
            id: id.to_string(),
            state,
            input: step.current_input.clone().unwrap_or(Value::Null),
            output: step.output.clone(),
            error,
            loop_: step.loop_state.as_ref().map(settle::loop_record),
        };
        if let Err(error) = env
            .checkpoints
            .save_step(&self.service, &self.record.id, &checkpoint)
        {
            log_line(
                env.log,
                now_ms,
                Level::Error,
                &format!(
                    "run {} checkpoint {id} write failed: {error}",
                    self.record.id
                ),
            );
        }
        self.checkpoint_written = true;
    }

    /// Persist the failure checkpoint when the flow did not enable per-step
    /// checkpointing: every completed output plus the failed step's input.
    pub(super) fn persist_failure(
        &mut self,
        failed: Option<(&str, &RunError)>,
        now_ms: u64,
        env: &mut RunEnv,
    ) {
        if self.checkpoint || self.failure_checkpointed {
            return;
        }
        self.failure_checkpointed = true;
        let meta = self.checkpoint_meta("failure");
        if let Err(error) = env.checkpoints.save_meta(&meta) {
            log_line(
                env.log,
                now_ms,
                Level::Error,
                &format!(
                    "run {} checkpoint meta write failed: {error}",
                    self.record.id
                ),
            );
            return;
        }
        let failed_id = failed.map(|(id, _)| id.to_string());
        for (id, step) in &self.steps {
            if step.state != StepState::Succeeded && Some(id) != failed_id.as_ref() {
                continue;
            }
            let checkpoint = StepCheckpoint {
                id: id.clone(),
                state: step.state,
                input: step.current_input.clone().unwrap_or(Value::Null),
                output: step.output.clone(),
                error: failed.and_then(|(failed, error)| (failed == id).then(|| error.clone())),
                loop_: step.loop_state.as_ref().map(settle::loop_record),
            };
            if let Err(error) =
                env.checkpoints
                    .save_step(&self.service, &self.record.id, &checkpoint)
            {
                log_line(
                    env.log,
                    now_ms,
                    Level::Error,
                    &format!(
                        "run {} checkpoint {id} write failed: {error}",
                        self.record.id
                    ),
                );
            }
        }
        self.checkpoint_written = true;
    }

    fn checkpoint_meta(&self, mode: &str) -> CheckpointMeta {
        CheckpointMeta {
            schema: 1,
            run: self.record.id.clone(),
            flow: self.service.clone(),
            binding: (*self.binding).clone(),
            input: self.input.clone(),
            mode: mode.to_string(),
            resumed_from: self.record.resumed_from.clone(),
            resumed_step: self.resumed_step.clone(),
            resumed_force: self.record.resumed_force,
            queued_at: self.record.queued_at.clone(),
            finished_at: None,
        }
    }

    pub(crate) fn checkpoint_written(&self) -> bool {
        self.checkpoint_written
    }
}
