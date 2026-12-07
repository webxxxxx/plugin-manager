//! Flow admission: the public submit and the composite enqueue (#518 split).

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;

use crate::kernel::contract::ReplySink;
use crate::kernel::failure::{Class, Failure, Retry};
use crate::orchestrate::model::run::Trigger;
use crate::orchestrate::model::Flow;
use crate::orchestrate::ops::log_line;
use crate::orchestrate::ops::run::ActiveRun;
use crate::platform::clock::Clock;
use crate::platform::log::Level;

use super::{Engine, Enqueue};

impl Engine {
    pub(super) fn admit_enqueued(&mut self, enqueue: Enqueue, clock: &Clock) {
        if self.queue.len() >= self.settings.queue {
            self.queued.fetch_sub(1, Ordering::SeqCst);
            if let Some(done) = enqueue.done {
                done(Err(Failure::new(
                    Class::Busy,
                    Retry::After(Duration::from_millis(100)),
                    "the flow run queue is full",
                )));
            }
            return;
        }
        let id = self.next_id();
        let checkpoint = enqueue.flow.checkpoint.unwrap_or(self.settings.checkpoint);
        let captured = crate::orchestrate::ops::run::capture_input(
            &self.store,
            &mut self.log,
            clock.epoch_ms(),
            &id,
            &enqueue.input,
        );
        let mut run = ActiveRun::new(
            id.clone(),
            enqueue.service,
            enqueue.flow,
            enqueue.binding,
            enqueue.input,
            enqueue.trigger,
            enqueue.done,
            clock.epoch_ms(),
            self.settings.parallel_steps,
            checkpoint,
            self.retention,
            self.budget.eval,
            enqueue.parent,
            enqueue.cancel,
        );
        captured.apply(&mut run.record);
        if let Err(detail) = run.start_journal(&self.journal, &self.store, clock.epoch_ms()) {
            // journal 写不进去就 fail closed：不入队、不返回 run id。
            log_line(
                &mut self.log,
                clock.epoch_ms(),
                Level::Error,
                &format!("run {id} journal write failed: {detail}"),
            );
            if let Some(done) = run.reply.take() {
                done(Err(Failure::new(
                    Class::ImplementationError,
                    Retry::Never,
                    format!("run journal unavailable: {detail}"),
                )));
            }
            return;
        }
        if checkpoint {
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
            &format!("run {id} queued"),
        );
        self.runs.insert(id.clone(), run);
        self.queue.push_back(id);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn submit(
        &mut self,
        service: String,
        flow: Flow,
        binding: Value,
        input: Value,
        trigger: Trigger,
        reply: Option<ReplySink>,
        clock: &Clock,
    ) -> Result<String, Failure> {
        self.submit_shared(
            service,
            Arc::new(flow),
            Arc::new(binding),
            input,
            trigger,
            reply,
            clock,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn submit_shared(
        &mut self,
        service: String,
        flow: Arc<Flow>,
        binding: Arc<Value>,
        input: Value,
        trigger: Trigger,
        reply: Option<ReplySink>,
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
        let checkpoint = flow.checkpoint.unwrap_or(self.settings.checkpoint);
        let captured = crate::orchestrate::ops::run::capture_input(
            &self.store,
            &mut self.log,
            clock.epoch_ms(),
            &id,
            &input,
        );
        let mut run = ActiveRun::new(
            id.clone(),
            service,
            flow,
            binding,
            input,
            trigger,
            reply,
            clock.epoch_ms(),
            self.settings.parallel_steps,
            checkpoint,
            self.retention,
            self.budget.eval,
            None,
            None,
        );
        captured.apply(&mut run.record);
        if let Err(detail) = run.start_journal(&self.journal, &self.store, clock.epoch_ms()) {
            // journal 写不进去就 fail closed：不入队、不返回 run id。
            log_line(
                &mut self.log,
                clock.epoch_ms(),
                Level::Error,
                &format!("run {id} journal write failed: {detail}"),
            );
            return Err(Failure::new(
                Class::ImplementationError,
                Retry::Never,
                format!("run journal unavailable: {detail}"),
            ));
        }
        if checkpoint {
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
            &format!("run {id} queued"),
        );
        self.runs.insert(id.clone(), run);
        self.queue.push_back(id.clone());
        // Keep the admission counter (used by composite Wire::call) counting this
        // queued run too; admit/cancel decrement it.
        self.queued.fetch_add(1, Ordering::SeqCst);
        Ok(id)
    }
}
