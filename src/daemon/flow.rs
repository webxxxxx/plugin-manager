//! The bridge between the flow engine and the supervisor (#498).
//!
//! The engine (orchestrate domain) must not import `supervise`: the loader
//! already calls into orchestrate, and a second edge would make the module graph
//! cyclic. This adapter lives in `daemon` (compose) and is the only place a step
//! call reaches `invoke::call`.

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

// ---------------------------------------------------------------------------
// Daemon-side flow lifecycle (#499)
// ---------------------------------------------------------------------------

use std::collections::BTreeSet;

use crate::kernel::failure::{Problem, ProblemError};
use crate::kernel::projection::{Status, TriggerStatus};
use crate::orchestrate::model::Flow;
use crate::platform::clock::{Clock, Now};

use super::Daemon;

/// What one sync pass must do to a flow service.
enum FlowAction {
    Start(String),
    Rearm(String),
    Stop(String),
}

impl Daemon {
    /// The raw flow definition of a composite service.
    fn composite_binding(&self, id: &str) -> Option<Value> {
        let service = self.host.registry.get(id)?;
        let reference = service.impl_ref.as_ref()?;
        if reference.tag != COMPOSITE_TAG {
            return None;
        }
        Some(reference.binding.clone())
    }

    pub(super) fn is_flow_service(&self, id: &str) -> bool {
        self.composite_binding(id).is_some()
    }

    fn flow_plan(&self, id: &str) -> Option<(Flow, Value)> {
        let binding = self.composite_binding(id)?;
        let flow = crate::orchestrate::parse(&binding, &self.config.limits).ok()?;
        Some((flow, binding))
    }

    fn unknown_flow(id: &str) -> ProblemError {
        Problem::UnknownService.error(format!("unknown flow: {id}"))
    }

    /// Install the triggers and mark the composite service Running.
    pub(super) fn flow_start(&mut self, id: &str, clock: &Clock) -> Result<Status, ProblemError> {
        let Some((flow, binding)) = self.flow_plan(id) else {
            return Err(Self::unknown_flow(id));
        };
        // A start on an already running, unchanged flow is a no-op: it must not
        // reset the plan's first fire just because the operator asked.
        if !(self.host.marked_running(id) && self.engine.armed_binding(id) == Some(&binding)) {
            let now = clock.now();
            self.engine.arm(id, flow, binding, now, clock);
            self.host.set_flow_state(id, true, clock.epoch_ms() / 1000);
        }
        self.flow_status(id, clock.now())
            .ok_or_else(|| Self::unknown_flow(id))
    }

    /// Remove the triggers and cancel the flow's active runs.
    pub(super) fn flow_stop(&mut self, id: &str, clock: &Clock) -> Result<Status, ProblemError> {
        if self.host.registry.get(id).is_none() {
            return Err(Self::unknown_flow(id));
        }
        self.engine.disarm(id, clock);
        self.mark_flow_stopped(id);
        self.flow_status(id, clock.now())
            .ok_or_else(|| Self::unknown_flow(id))
    }

    pub(super) fn flow_restart(&mut self, id: &str, clock: &Clock) -> Result<Status, ProblemError> {
        self.flow_stop(id, clock)?;
        self.flow_start(id, clock)
    }

    pub(super) fn flow_trigger(
        &mut self,
        id: &str,
        input: Value,
        clock: &Clock,
    ) -> Result<Value, ProblemError> {
        let Some((flow, binding)) = self.flow_plan(id) else {
            return Err(Self::unknown_flow(id));
        };
        match self.engine.submit_manual(id, flow, binding, input, clock) {
            Ok(run) => Ok(serde_json::json!({
                "run_id": run,
                "state": crate::orchestrate::model::RunState::Queued.as_str(),
            })),
            Err(failure) if failure.class == Class::Busy => {
                Err(Problem::Conflict.error("run queue full"))
            }
            Err(failure) => Err(Problem::Internal.error(failure.detail)),
        }
    }

    /// Project the armed triggers into one status value. A stopped flow carries
    /// no triggers and no next_at.
    pub(super) fn overlay_flow_status(&self, status: &mut Status, now: Now) {
        let Some(views) = self.engine.trigger_views(&status.summary.id, now) else {
            return;
        };
        status.details.next_at = views.iter().filter_map(|view| view.next_at).min();
        status.details.triggers = views
            .into_iter()
            .map(|view| TriggerStatus {
                id: view.id,
                kind: view.kind.to_string(),
                next_at: view.next_at,
                last_run: view.last_run,
            })
            .collect();
    }

    fn flow_status(&self, id: &str, now: Now) -> Option<Status> {
        let mut status = self.host.status_for_id(id, now)?;
        self.overlay_flow_status(&mut status, now);
        Some(status)
    }

    fn mark_flow_stopped(&mut self, id: &str) {
        self.host.set_flow_state(id, false, 0);
    }

    fn flow_rearm(&mut self, id: &str, clock: &Clock) {
        let Some((flow, binding)) = self.flow_plan(id) else {
            return;
        };
        self.engine.arm(id, flow, binding, clock.now(), clock);
    }

    /// Boot and reload reconciliation: start flows that are enabled and new,
    /// keep a manually stopped flow stopped, reinstall changed definitions of
    /// running flows, and uninstall definitions that disappeared.
    pub(super) fn sync_flows(&mut self, clock: &Clock) {
        let mut actions = Vec::new();
        let mut present = BTreeSet::new();
        {
            let engine = &self.engine;
            for service in self.host.registry.managed_values() {
                let Some(reference) = service.impl_ref.as_ref() else {
                    continue;
                };
                if reference.tag != COMPOSITE_TAG {
                    continue;
                }
                present.insert(service.id.clone());
                let armed = engine.armed_binding(&service.id);
                if self.host.marked_running(&service.id) {
                    match armed {
                        None => actions.push(FlowAction::Start(service.id.clone())),
                        Some(binding) if binding != &reference.binding => {
                            actions.push(FlowAction::Rearm(service.id.clone()));
                        }
                        Some(_) => {}
                    }
                } else if armed.is_some() {
                    actions.push(FlowAction::Stop(service.id.clone()));
                } else if !self.flow_known.contains(&service.id) && service.enabled {
                    actions.push(FlowAction::Start(service.id.clone()));
                }
            }
        }
        for id in self.engine.armed_ids() {
            if !present.contains(&id) {
                actions.push(FlowAction::Stop(id));
            }
        }
        self.flow_known.retain(|id| present.contains(id));
        for action in actions {
            match action {
                FlowAction::Start(id) => {
                    let _ = self.flow_start(&id, clock);
                }
                FlowAction::Rearm(id) => self.flow_rearm(&id, clock),
                FlowAction::Stop(id) => {
                    self.engine.disarm(&id, clock);
                    self.mark_flow_stopped(&id);
                }
            }
        }
        self.flow_known.extend(present);
    }
}
