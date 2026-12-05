//! Engine-side checkpoint operations: meta, GC and resume (#518).

#[cfg(test)]
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;

use crate::kernel::failure::{Class, Failure, Retry};
use crate::orchestrate::model::run::Trigger;
use crate::orchestrate::model::Flow;
use crate::orchestrate::ops::checkpoint::{Checkpoint, CheckpointMeta};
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

    /// Continue a finished run from a checkpoint. The caller validates the
    /// binding, the resume step and the effect gate before this call.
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
