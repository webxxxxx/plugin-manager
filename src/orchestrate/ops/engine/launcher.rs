//! The composite launcher: a flow run exposed as a service.

use std::time::Duration;

use serde_json::Value;

use crate::kernel::contract::{
    Contract, Control, ImplRef, Invocation, Launcher, ReplySink, Settled, Wire,
};
use crate::kernel::failure::{Class, Failure, Rejection, Retry};
use crate::orchestrate::model::run::Trigger;

use super::{EngineHandle, Enqueue};

pub(super) struct CompositeLauncher {
    pub(super) handle: EngineHandle,
}

impl Launcher for CompositeLauncher {
    fn launch(&self, contract: &Contract, spec: &ImplRef) -> Result<Box<dyn Wire>, Failure> {
        Ok(Box::new(CompositeWire {
            handle: self.handle.clone(),
            service: contract.id.as_str().to_string(),
            binding: spec.binding.clone(),
        }))
    }
}

struct CompositeWire {
    handle: EngineHandle,
    service: String,
    binding: Value,
}

impl Wire for CompositeWire {
    fn call(
        &mut self,
        invocation: Invocation,
        _events: Option<crate::kernel::contract::EventSink>,
        done: ReplySink,
    ) -> Result<(), Rejection> {
        if invocation.cancel.is_cancelled() {
            done(Err(Failure::new(
                Class::Cancelled,
                Retry::Never,
                "call was cancelled before the run was queued",
            )));
            return Ok(());
        }
        let flow = match crate::orchestrate::parse(&self.binding, &self.handle.platform) {
            Ok(flow) => flow,
            Err(error) => {
                done(Err(Failure::new(
                    Class::ImplementationError,
                    Retry::Never,
                    error.to_string(),
                )));
                return Ok(());
            }
        };
        if !self.handle.admit() {
            done(Err(Failure::new(
                Class::Busy,
                Retry::After(Duration::from_millis(100)),
                "the flow run queue is full",
            )));
            return Ok(());
        }
        let call = invocation
            .trace
            .as_deref()
            .and_then(|trace| trace.parse::<u64>().ok());
        let enqueue = Enqueue {
            service: self.service.clone(),
            flow,
            binding: self.binding.clone(),
            input: invocation.arguments,
            trigger: Trigger::Capability { call },
            done: Some(done),
            parent: invocation.parent.clone(),
            cancel: invocation
                .parent
                .as_ref()
                .map(|_| invocation.cancel.clone()),
        };
        match self.handle.tx.send(enqueue) {
            Ok(()) => {}
            Err(error) => {
                self.handle.release();
                if let Some(done) = error.0.done {
                    done(Err(Failure::new(
                        Class::NotRunning,
                        Retry::After(Duration::from_secs(1)),
                        "the flow engine is gone",
                    )));
                }
            }
        }
        Ok(())
    }

    fn lifecycle(&mut self, _control: Control) -> Result<Settled, Failure> {
        Err(Failure::new(
            Class::ImplementationError,
            Retry::Never,
            "a composite service has no separate lifecycle",
        ))
    }
}
