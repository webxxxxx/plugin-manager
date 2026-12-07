//! Engine-side checkpoint operations: meta, GC and resume (#518).

#[cfg(test)]
use std::path::Path;
#[cfg(test)]
use std::sync::atomic::Ordering;
#[cfg(test)]
use std::sync::Arc;
#[cfg(test)]
use std::time::Duration;

use serde_json::Value;

#[cfg(test)]
use crate::kernel::failure::{Class, Failure, Retry};
#[cfg(test)]
use crate::orchestrate::model::run::Trigger;
#[cfg(test)]
use crate::orchestrate::model::Flow;
use crate::orchestrate::ops::checkpoint::{Checkpoint, CheckpointMeta, StepCheckpoint};
use crate::orchestrate::ops::log_line;
use crate::orchestrate::ops::run::ActiveRun;
use crate::platform::clock::Clock;
use crate::platform::log::Level;

use super::Engine;

impl Engine {
    /// Write one run's resume marker. Best-effort: a failed checkpoint write
    /// never fails a run.
    pub(super) fn save_checkpoint_meta(&mut self, run: &ActiveRun, mode: &str, clock: &Clock) {
        let meta = CheckpointMeta {
            schema: 1,
            run: run.record.id.clone(),
            flow: run.service.clone(),
            binding: (*run.binding).clone(),
            input: run.input.clone(),
            mode: mode.to_string(),
            resumed_from: run.record.resumed_from.clone(),
            resumed_step: run.resumed_step.clone(),
            resumed_force: run.record.resumed_force,
            queued_at: run.record.queued_at.clone(),
            finished_at: None,
        };
        if let Err(error) = self.checkpoints.save_meta(&meta) {
            log_line(
                &mut self.log,
                clock.epoch_ms(),
                Level::Error,
                &format!(
                    "run {} checkpoint meta write failed: {error}",
                    run.record.id
                ),
            );
        }
    }

    /// flow.delete cascade: drop every checkpoint owned by one flow.
    pub fn remove_flow_checkpoints(&self, flow: &str) -> usize {
        usize::from(self.checkpoints.remove_flow(flow).is_ok())
    }

    #[cfg(test)]
    pub(crate) fn checkpoints_root(&self) -> &Path {
        self.checkpoints.root()
    }

    /// Read one run's checkpoint; the control surface uses it for resume.
    pub fn load_checkpoint(&self, flow: &str, run: &str) -> Option<Checkpoint> {
        self.checkpoints.load(flow, run).ok()
    }

    /// 从 journal 重建一份 step 视图，供控制台的 retry 投影使用（#693）。
    /// 这不是恢复源：恢复读 journal；这里只是让 v2 的 retry_plan 投影不再依赖
    /// checkpoint 文件（#695 会把它整体换掉）。
    pub fn journal_checkpoint(&self, run: &str) -> Option<Checkpoint> {
        let read = self.journal.read(run).ok()?;
        let queued = super::recover::queued_fields(&read)?;
        let input = queued
            .input
            .as_deref()
            .and_then(|blob| crate::orchestrate::ops::run::read_blob(&self.store, blob))
            .unwrap_or(Value::Null);
        let binding = queued
            .binding
            .as_deref()
            .and_then(|blob| crate::orchestrate::ops::run::read_blob(&self.store, blob))
            .unwrap_or(Value::Null);
        let meta = CheckpointMeta {
            schema: 1,
            run: run.to_string(),
            flow: queued.flow.clone(),
            binding,
            input,
            mode: "each".to_string(),
            resumed_from: None,
            resumed_step: None,
            resumed_force: false,
            queued_at: read
                .events
                .first()
                .map(|event| event.at.clone())
                .unwrap_or_default(),
            finished_at: None,
        };
        let mut steps: std::collections::BTreeMap<String, StepCheckpoint> =
            std::collections::BTreeMap::new();
        let mut inputs: std::collections::BTreeMap<String, Value> =
            std::collections::BTreeMap::new();
        for event in read.events_after_snapshot() {
            match &event.kind {
                crate::orchestrate::ops::journal::EventKind::StepDispatched {
                    step,
                    item: None,
                    input,
                    ..
                } => {
                    if let Some(value) = input
                        .as_deref()
                        .and_then(|blob| crate::orchestrate::ops::run::read_blob(&self.store, blob))
                    {
                        inputs.insert(step.clone(), value);
                    }
                }
                crate::orchestrate::ops::journal::EventKind::StepSettled {
                    step,
                    state,
                    item: None,
                    output,
                    ..
                } => {
                    let output = output.as_deref().and_then(|blob| {
                        crate::orchestrate::ops::run::read_blob(&self.store, blob)
                    });
                    steps.insert(
                        step.clone(),
                        StepCheckpoint {
                            id: step.clone(),
                            state: *state,
                            input: inputs.get(step).cloned().unwrap_or(Value::Null),
                            output,
                            error: None,
                            loop_: None,
                        },
                    );
                }
                _ => {}
            }
        }
        Some(Checkpoint { meta, steps })
    }

    /// Continue a finished run from a checkpoint. The caller validates the
    /// binding, the resume step and the effect gate before this call.
    ///
    /// #693 起生产路径的 flow.resume 改读 journal；这条 v2 路径只剩单元测试
    /// 在用，#695 会连同 checkpoint store 一起删掉。
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub fn resume(
        &mut self,
        service: String,
        flow: Flow,
        binding: Value,
        checkpoint: Checkpoint,
        from: &str,
        force: bool,
        clock: &Clock,
    ) -> Result<String, Failure> {
        if self.queue.len() >= self.settings.queue {
            return Err(Failure::new(
                Class::Busy,
                Retry::After(Duration::from_millis(100)),
                "the flow run queue is full",
            ));
        }
        let id = self.next_id();
        let each = checkpoint.meta.mode == "each";
        let source = checkpoint.meta.run.clone();
        let captured = crate::orchestrate::ops::run::capture_input(
            &self.store,
            &mut self.log,
            clock.epoch_ms(),
            &id,
            &checkpoint.meta.input,
        );
        let mut run = ActiveRun::new(
            id.clone(),
            service,
            Arc::new(flow),
            Arc::new(binding),
            checkpoint.meta.input.clone(),
            Trigger::Manual {
                source: format!("resume:{source}"),
            },
            None,
            clock.epoch_ms(),
            self.settings.parallel_steps,
            each,
            self.retention,
            self.budget.eval,
            None,
            None,
        );
        captured.apply(&mut run.record);
        run.record.resumed_from = Some(source.clone());
        run.record.resumed_step = Some(from.to_string());
        run.record.resumed_force = force;
        run.seed_resume(&checkpoint, from);
        if each {
            self.save_checkpoint_meta(&run, "each", clock);
        }
        if let Err(error) = self.store.save(&run.record) {
            log_line(
                &mut self.log,
                clock.epoch_ms(),
                Level::Error,
                &format!("run {id} record write failed: {error}"),
            );
        }
        log_line(
            &mut self.log,
            clock.epoch_ms(),
            Level::Info,
            &format!(
                "run {id} resumed from {source} at {from}{}",
                if force { " (forced)" } else { "" }
            ),
        );
        self.runs.insert(id.clone(), run);
        self.queue.push_back(id.clone());
        self.queued.fetch_add(1, Ordering::SeqCst);
        Ok(id)
    }
}
