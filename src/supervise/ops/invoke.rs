//! Pick the carrier for one capability call.
//!
//! A service with an `impl_ref` is a launcher; a tool-only package is one
//! short-lived process per call (#624); everything else is a supervised slot.
//! One completion sink is passed to whichever carrier owns the call; the
//! external `tools/call` path chooses the projection by carrier before it calls,
//! and the flow engine passes `None` as the client so a step never carries the
//! caller's progress channel. Events travel beside both: a flow step supplies
//! an `EventSink`, the management face leaves it `None` and keeps its
//! control-channel progress projection.

use std::time::Duration;

use crate::kernel::contract::{normalize, EventSink, Instance, Invocation, ReplySink};
use crate::kernel::failure::Rejection;
use crate::kernel::failure::{Class, Failure, Retry};
use crate::kernel::registry::Service;
use crate::supervise::ops::host::Supervisor;
use crate::supervise::ops::slot::{HookCall, HookTask, SlotWire};
use crate::wire::control::channel::Reply;

/// What compose must do after `call` returns.
pub(crate) enum Outcome {
    /// The carrier owns the invocation; the completion sink will fire.
    Started,
    /// No carrier can answer: no launcher, no slot, and no tool hook.
    NoRuntime,
    BuiltinFailed(Failure),
    SlotFailed(Failure),
    /// A tool-only package's hook is prepared: the host's bounded blocking pool
    /// runs it and its completion sink answers the caller (#624). The id and
    /// concurrency policy ride along so the daemon can put it in that package's
    /// lane.
    ToolHook {
        id: String,
        concurrent: bool,
        task: Box<HookTask>,
    },
    /// A tool-only package was switched off by the operator. Its hook still
    /// exists, but the package is not available for calls; the failure names the
    /// switch instead of pretending the capability is missing.
    Disabled(Failure),
    /// The carrier refused the invocation before accepting it.
    Rejected(Rejection),
}

pub(crate) fn call(
    host: &mut Supervisor,
    service: &Service,
    invocation: Invocation,
    client: Option<Reply>,
    events: Option<EventSink>,
    done: ReplySink,
) -> Outcome {
    // `enabled` is the boot flag for a supervised service, but for a tool-only
    // package it is the package's on/off switch: there is no boot to arm, so the
    // only honest meaning left is "may this package be called at all".
    if service.is_tool_only() && !service.enabled {
        return Outcome::Disabled(Failure::new(
            Class::NotRunning,
            Retry::Never,
            format!(
                "plugin {} is disabled; enable it with svc.enable {}",
                service.id, service.id
            ),
        ));
    }

    if let Some(spec) = service.impl_ref.as_ref() {
        let mut instance = match host.launchers.launch(service.contract.clone(), spec) {
            Ok(instance) => instance,
            Err(error) => return Outcome::BuiltinFailed(error.into_failure()),
        };
        return match instance.call(invocation, events, done) {
            Ok(()) => Outcome::Started,
            Err(rejection) => Outcome::Rejected(rejection),
        };
    }

    if !host.slots.contains_key(&service.id) {
        return tool_call(host, service, invocation, done);
    }
    let slot = host
        .slots
        .get_mut(&service.id)
        .expect("the slot was checked above");
    let handle = slot.handle();
    let mut instance = match Instance::new(
        service.contract.clone(),
        Box::new(SlotWire::new(handle, client)),
    ) {
        Ok(instance) => instance,
        Err(error) => {
            return Outcome::SlotFailed(Failure::new(
                Class::ImplementationError,
                Retry::Never,
                error,
            ))
        }
    };
    match instance.call(invocation, events, done) {
        Ok(()) => Outcome::Started,
        Err(rejection) => Outcome::Rejected(rejection),
    }
}

/// #624: a tool-only package keeps `exec` for its one-shot calls but has no
/// supervised slot. The capability hook is the carrier, so it is prepared with
/// the same kernel checks and failure-class normalization a slot call gets and
/// returned as [`Outcome::ToolHook`] for the host's bounded blocking pool.
///
/// A service with a slot does not come through here: its stopped fallback is the
/// slot's own hook path (`request_invocation_sink`).
fn tool_call(
    host: &Supervisor,
    service: &Service,
    mut invocation: Invocation,
    done: ReplySink,
) -> Outcome {
    if !service.is_tool_only() {
        return Outcome::NoRuntime;
    }
    let Some(hook) = service
        .capability_hooks
        .get(invocation.capability.as_str())
        .cloned()
    else {
        return Outcome::NoRuntime;
    };
    if let Err(rejection) = service.contract.prepare(&mut invocation) {
        return Outcome::Rejected(rejection);
    }
    // The hook is one more implementation of the same contract, so its failure
    // classes are normalized exactly like the slot path's hook results.
    let failures = service.contract.failures.clone();
    let done: ReplySink = Box::new(move |outcome| done(normalize(&failures, outcome)));
    // The slot wire refuses a call cancelled before it was submitted without
    // spawning anything; a one-shot call keeps that shape.
    if invocation.cancel.is_cancelled() {
        done(Err(Failure::new(
            Class::Cancelled,
            Retry::Never,
            "call was cancelled before it reached the service",
        )));
        return Outcome::Started;
    }
    // Both budgets apply, exactly as on the slot hook path: the caller's
    // timeout (already clamped to the contract ceiling) and the hook's own.
    let timeout = invocation
        .timeout
        .min(Duration::from_millis(hook.timeout_ms));
    let hook_call = HookCall::new(
        &service.id,
        hook,
        invocation,
        timeout,
        host.config.paths.clone(),
        service.install_dir.as_ref().map(std::path::PathBuf::from),
        Some(crate::manage::ops::mcp_guard::host_bind(host.config.settings.bind).to_string()),
        // There is no spawn, so there is no per-process authorization to
        // inherit (#618); a hook has no stdio channel to present one on either.
        None,
        host.config.limits.clone(),
        service.contract.limits.max_inline,
    );
    let concurrent = service
        .exec
        .as_ref()
        .map(|exec| exec.modes.concurrent)
        .unwrap_or(true);
    Outcome::ToolHook {
        id: service.id.clone(),
        concurrent,
        task: Box::new(HookTask::new(hook_call, done)),
    }
}
