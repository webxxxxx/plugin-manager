//! Flow lifecycle: start, stop, manual trigger, status and reconciliation
//! (#499).
//!
//! A flow is a composite service: it has no slot and no process, so the
//! supervisor's slot machine does not drive it. The orchestrate engine owns its
//! timers and the registry's state field is what `svc status` projects; this
//! file is the one place that keeps the two in step. The composition root only
//! calls in.

use std::collections::BTreeSet;

use serde_json::Value;

use crate::kernel::failure::{Class, Problem, ProblemError};
use crate::kernel::projection::Status;
use crate::kernel::registry::COMPOSITE_TAG;
use crate::orchestrate::model::{Flow, RunState};
use crate::orchestrate::ops::engine::Engine;
use crate::platform::clock::{Clock, Now};

use super::host::Supervisor;

/// What one reconciliation pass must do to a flow service.
enum Action {
    Start(String),
    Rearm(String),
    Stop(String),
}

/// The raw flow definition of a composite service.
fn binding(host: &Supervisor, id: &str) -> Option<Value> {
    let service = host.registry.get(id)?;
    let reference = service.impl_ref.as_ref()?;
    if reference.tag != COMPOSITE_TAG {
        return None;
    }
    Some(reference.binding.clone())
}

/// Whether this id is a composite (flow) service rather than a slot-backed one.
pub(crate) fn is_flow(host: &Supervisor, id: &str) -> bool {
    binding(host, id).is_some()
}

fn unknown(id: &str) -> ProblemError {
    Problem::UnknownService.error(format!("unknown flow: {id}"))
}

/// 启动恢复用的 flow 定义来源（#692）：引擎只认这个 trait，不 import supervise。
pub(crate) struct PlanSource<'a> {
    pub host: &'a Supervisor,
}

impl crate::orchestrate::ops::engine::FlowSource for PlanSource<'_> {
    fn plan(&self, service: &str) -> Option<(Flow, Value)> {
        plan(self.host, service).ok()
    }
}

fn plan(host: &Supervisor, id: &str) -> Result<(Flow, Value), ProblemError> {
    let binding = binding(host, id).ok_or_else(|| unknown(id))?;
    let flow = crate::orchestrate::parse(&binding, &host.config.limits)
        .map_err(|error| Problem::Invalid.error(format!("invalid flow {id}: {error}")))?;
    Ok((flow, binding))
}

/// Install the triggers and mark the composite service Running.
pub(crate) fn start(
    host: &mut Supervisor,
    engine: &mut Engine,
    id: &str,
    clock: &Clock,
) -> Result<Status, ProblemError> {
    let (flow, binding) = plan(host, id)?;
    // A start on an already running, unchanged flow is a no-op: it must not
    // reset the plan's first fire just because the operator asked.
    if !(host.marked_running(id) && engine.armed_binding(id) == Some(&binding)) {
        let now = clock.now();
        engine.arm(id, flow, binding, now, clock);
        host.set_flow_state(id, true, clock.epoch_ms() / 1000);
    }
    status_of(host, engine, id, clock.now()).ok_or_else(|| unknown(id))
}

/// Remove the triggers and cancel the flow's active runs.
pub(crate) fn stop(
    host: &mut Supervisor,
    engine: &mut Engine,
    id: &str,
    clock: &Clock,
) -> Result<Status, ProblemError> {
    if host.registry.get(id).is_none() {
        return Err(unknown(id));
    }
    disarm(host, engine, id, clock);
    status_of(host, engine, id, clock.now()).ok_or_else(|| unknown(id))
}

pub(crate) fn restart(
    host: &mut Supervisor,
    engine: &mut Engine,
    id: &str,
    clock: &Clock,
) -> Result<Status, ProblemError> {
    stop(host, engine, id, clock)?;
    start(host, engine, id, clock)
}

/// Queue one manual run. The engine admits it on a later tick, so the reply is
/// "queued"; a full queue is a management conflict.
pub(crate) fn trigger(
    host: &mut Supervisor,
    engine: &mut Engine,
    id: &str,
    input: Value,
    clock: &Clock,
) -> Result<Value, ProblemError> {
    let (flow, binding) = plan(host, id)?;
    match engine.submit_manual(id, flow, binding, input, clock) {
        Ok(run) => Ok(serde_json::json!({
            "run_id": run,
            "state": RunState::Queued.as_str(),
        })),
        Err(failure) if failure.class == Class::Busy => {
            Err(Problem::Conflict.error("run queue full"))
        }
        Err(failure) => Err(Problem::Internal.error(failure.detail)),
    }
}

/// The orchestration roster (#501): every composite service with the facts the
/// console's 编排 page lists. The rows come from the registry and the armed
/// triggers from the engine, so the page shows what the daemon is running
/// instead of re-reading `services.d` from another process.
pub(crate) fn list(host: &Supervisor, engine: &Engine, now: Now) -> Value {
    let mut flows = Vec::new();
    for service in host.registry.managed_values() {
        let Some(reference) = service.impl_ref.as_ref() else {
            continue;
        };
        if reference.tag != COMPOSITE_TAG {
            continue;
        }
        let triggers = engine.trigger_views(&service.id, now).unwrap_or_default();
        let next_at = triggers.iter().filter_map(|trigger| trigger.next_at).min();
        // A stopped flow has no armed triggers, but the console still needs the
        // declared list to edit them; it is part of the same definition.
        let declared = reference
            .binding
            .get("triggers")
            .filter(|value| value.is_array())
            .cloned()
            .unwrap_or_else(|| serde_json::json!([]));
        // A flow has at most one capability: its entrance. Zero entries means
        // the flow is only started by a trigger or by hand.
        let entry = service.contract.surface().first().map(|capability| {
            serde_json::json!({
                "name": capability.name.as_str(),
                "inputSchema": capability.input_schema,
            })
        });
        flows.push((
            service.id.clone(),
            serde_json::json!({
                "id": service.id,
                "desc": service.desc,
                "state": service.state.as_str(),
                "enabled": service.enabled,
                // `services.d` here means the legacy layout: the flow still
                // loads, but its file should move to `data/flows` (ADR-0050).
                "source": host
                    .definition_origin(&service.id)
                    .map(|origin| origin.directory.as_str())
                    .unwrap_or("-"),
                "entry": entry,
                "next_at": next_at,
                "triggers": triggers,
                "declared_triggers": declared,
            }),
        ));
    }
    flows.sort_by(|left, right| left.0.cmp(&right.0));
    serde_json::json!({
        "flows": flows.into_iter().map(|(_, row)| row).collect::<Vec<_>>(),
    })
}

/// Project the armed triggers into one status value. A stopped flow carries no
/// triggers and no next_at.
pub(crate) fn overlay(engine: &Engine, status: &mut Status, now: Now) {
    let Some(views) = engine.trigger_views(&status.summary.id, now) else {
        return;
    };
    status.details.next_at = views.iter().filter_map(|view| view.next_at).min();
    status.details.triggers = views;
}

fn status_of(host: &Supervisor, engine: &Engine, id: &str, now: Now) -> Option<Status> {
    let mut status = host.status_for_id(id, now)?;
    overlay(engine, &mut status, now);
    Some(status)
}

fn disarm(host: &mut Supervisor, engine: &mut Engine, id: &str, clock: &Clock) {
    engine.disarm(id, clock);
    host.set_flow_state(id, false, 0);
}

fn rearm(host: &mut Supervisor, engine: &mut Engine, id: &str, clock: &Clock) {
    let Ok((flow, binding)) = plan(host, id) else {
        return;
    };
    engine.arm(id, flow, binding, clock.now(), clock);
}

/// Boot/reload/rescan reconciliation: start flows that are enabled and new,
/// keep a manually stopped flow stopped, reinstall changed definitions of
/// running flows, and uninstall definitions that disappeared.
pub(crate) fn sync(host: &mut Supervisor, engine: &mut Engine, clock: &Clock) {
    let mut actions = Vec::new();
    let mut present = BTreeSet::new();
    for service in host.registry.managed_values() {
        let Some(reference) = service.impl_ref.as_ref() else {
            continue;
        };
        if reference.tag != COMPOSITE_TAG {
            continue;
        }
        present.insert(service.id.clone());
        let armed = engine.armed_binding(&service.id);
        if host.marked_running(&service.id) {
            match armed {
                None => actions.push(Action::Start(service.id.clone())),
                Some(binding) if binding != &reference.binding => {
                    actions.push(Action::Rearm(service.id.clone()));
                }
                Some(_) => {}
            }
        } else if armed.is_some() {
            actions.push(Action::Stop(service.id.clone()));
        } else if !host.flow_known.contains(&service.id) && service.enabled {
            actions.push(Action::Start(service.id.clone()));
        }
    }
    for id in engine.armed_ids() {
        if !present.contains(&id) {
            actions.push(Action::Stop(id));
        }
    }
    // One assignment, not a retain followed by an extend: the pass is the new
    // "known" set.
    host.flow_known = present;
    for action in actions {
        match action {
            Action::Start(id) => {
                // A definition that no longer parses leaves the flow stopped;
                // reconcile must not panic or spin on it.
                if let Err(error) = start(host, engine, &id, clock) {
                    warn!("flow {} could not be started: {}", id, error.detail());
                }
            }
            Action::Rearm(id) => rearm(host, engine, &id, clock),
            Action::Stop(id) => disarm(host, engine, &id, clock),
        }
    }
}
