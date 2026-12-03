//! The bridge between the flow engine and the supervisor (#498).
//!
//! The engine (orchestrate domain) must not import `supervise`: the loader
//! already calls into orchestrate, and a second edge would make the module graph
//! cyclic. This adapter lives in `daemon` (compose) and is the only place a step
//! call reaches `invoke::call`.
//!
//! The flow lifecycle (arm, start/stop, manual trigger, reconcile) lives in
//! `supervise::ops::flow` (#499); this file only carries step calls.

use std::time::Duration;

use serde_json::Value;

use crate::kernel::contract::{CancelToken, CapabilityName, Invocation, ReplySink};
use crate::kernel::failure::{Class, Failure, Retry};
use crate::kernel::registry::COMPOSITE_TAG;
use crate::orchestrate::ops::calls::{StepCalls, TargetFacts};
use crate::supervise::ops::host::Supervisor;
use crate::supervise::ops::invoke::{self, Outcome};

pub(super) struct HostCalls<'a> {
    pub host: &'a mut Supervisor,
    pub paths: &'a crate::platform::paths::Paths,
}

impl StepCalls for HostCalls<'_> {
    fn target(&self, service: &str, capability: &str) -> Option<TargetFacts> {
        let service = self.host.registry.get(service)?;
        let capability = service
            .contract
            .capability(&CapabilityName::new(capability))?;
        Some(TargetFacts {
            effect: capability.effect,
            idempotent: capability.idempotent,
            default_timeout: service.contract.limits.default_timeout,
        })
    }

    fn binding(&self, service: &str) -> Option<Value> {
        self.host
            .registry
            .get(service)
            .and_then(|service| service.impl_ref.as_ref())
            .filter(|reference| reference.tag == COMPOSITE_TAG)
            .map(|reference| reference.binding.clone())
    }

    fn invoke(
        &mut self,
        service: &str,
        capability: &str,
        arguments: Value,
        timeout: Duration,
        done: ReplySink,
    ) -> Result<CancelToken, Failure> {
        let mut arguments = arguments;
        if let Err(error) = crate::platform::storage::resolve_args(self.paths, &mut arguments) {
            return Err(Failure::new(
                Class::ImplementationError,
                Retry::Never,
                format!("cannot resolve step argument: {error}"),
            ));
        }
        let Some(target) = self.host.registry.get(service).cloned() else {
            return Err(Failure::new(
                Class::NotRunning,
                Retry::After(Duration::from_secs(1)),
                format!("target service \"{service}\" is gone"),
            ));
        };
        let invocation = Invocation::new(capability, arguments, timeout);
        let token = invocation.cancel.clone();
        match invoke::call(self.host, &target, invocation, None, done) {
            Outcome::Started => Ok(token),
            Outcome::NoRuntime => Err(Failure::new(
                Class::NotRunning,
                Retry::After(Duration::from_secs(1)),
                format!("service \"{service}\" has no runtime"),
            )),
            Outcome::BuiltinFailed(failure) | Outcome::SlotFailed(failure) => Err(failure),
            Outcome::Rejected(rejection) => Err(Failure::new(
                Class::ImplementationError,
                Retry::Never,
                format!("target rejected the step: {}", rejection.as_str()),
            )),
        }
    }
}
