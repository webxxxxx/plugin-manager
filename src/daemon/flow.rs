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

use crate::kernel::contract::{
    CancelToken, CapabilityName, Effect, EventSink, Invocation, Reply, ReplySink,
};
use crate::kernel::failure::{Class, Failure, Retry};
use crate::kernel::registry::COMPOSITE_TAG;
use crate::orchestrate::ops::calls::{CallError, StepCalls, TargetFacts};
use crate::supervise::ops::host::Supervisor;
use crate::supervise::ops::invoke::{self, Outcome};
use crate::wire::control::management::{self, ToolEffect};
use crate::wire::message::tool::{tools_call_result, ToolReply};

/// One `svcd.*` step call waiting for the daemon's control queue.
///
/// The daemon never executes a management tool inline while the engine tick is
/// running: the call is moved out of the tick and dispatched by
/// `Daemon::dispatch_control`, which reuses the one control-surface path
/// (including the User/Admin endpoint split) and answers this completion later.
pub(super) struct ControlCall {
    pub(super) method: &'static str,
    pub(super) params: Value,
    pub(super) done: ReplySink,
    pub(super) cancel: CancelToken,
}

/// A control call that has been handed to `Daemon::handle` and is waiting for
/// its JSON-RPC reply line. The receiver is polled from the event loop; no
/// worker thread is tied up.
pub(super) struct ControlWaiter {
    pub(super) rx: std::sync::mpsc::Receiver<String>,
    pub(super) done: Option<ReplySink>,
    pub(super) cancel: CancelToken,
}

pub(super) struct HostCalls<'a> {
    pub host: &'a mut Supervisor,
    pub paths: &'a crate::platform::paths::Paths,
    /// The host's bounded blocking pool: a tool-only step's hook runs there
    /// (#624), never on the event loop.
    pub blocking: &'a super::blocking::BoundedPool<super::blocking::HostTask>,
    /// `svcd.*` calls collected during this engine tick; drained by the daemon
    /// after the tick returns, so the engine never borrows daemon state.
    pub control: Vec<ControlCall>,
}

impl HostCalls<'_> {
    pub(super) fn take_control(&mut self) -> Vec<ControlCall> {
        std::mem::take(&mut self.control)
    }
}

impl StepCalls for HostCalls<'_> {
    fn target(&self, service: &str, capability: &str) -> Option<TargetFacts> {
        if service == management::SERVICE {
            let tool = management::find(capability)?;
            return Some(TargetFacts {
                effect: match tool.effect {
                    ToolEffect::Read => Effect::Read,
                    ToolEffect::Write => Effect::Write,
                },
                idempotent: tool.idempotent,
                default_timeout: Duration::from_secs(tool.timeout_secs),
            });
        }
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

    fn version(&self, service: &str) -> Option<String> {
        self.host
            .registry
            .get(service)
            .map(|service| service.contract.version.clone())
    }

    fn binding(&self, service: &str) -> Option<Value> {
        self.host
            .registry
            .get(service)
            .and_then(|service| service.impl_ref.as_ref())
            .filter(|reference| reference.tag == COMPOSITE_TAG)
            .map(|reference| reference.binding.clone())
    }

    fn is_composite(&self, service: &str) -> bool {
        self.binding(service).is_some()
    }

    #[allow(clippy::too_many_arguments)]
    fn invoke(
        &mut self,
        flow: &str,
        service: &str,
        capability: &str,
        arguments: Value,
        timeout: Duration,
        events: Option<EventSink>,
        parent: Option<crate::kernel::contract::ParentRef>,
        idempotency: Option<&str>,
        done: ReplySink,
    ) -> Result<CancelToken, CallError> {
        let mut arguments = arguments;
        if let Err(error) = crate::platform::storage::resolve_args(self.paths, &mut arguments) {
            return Err(CallError::Failure(Failure::new(
                Class::ImplementationError,
                Retry::Never,
                format!("cannot resolve step argument: {error}"),
            )));
        }
        if service == management::SERVICE {
            let Some(tool) = management::find(capability) else {
                return Err(CallError::Failure(Failure::new(
                    Class::ImplementationError,
                    Retry::Never,
                    format!("unknown management tool \"svcd.{capability}\""),
                )));
            };
            let cancel = CancelToken::default();
            self.control.push(ControlCall {
                method: tool.method,
                params: arguments,
                done,
                cancel: cancel.clone(),
            });
            return Ok(cancel);
        }
        let Some(target) = self.host.registry.get(service).cloned() else {
            return Err(CallError::Failure(Failure::new(
                Class::NotRunning,
                Retry::After(Duration::from_secs(1)),
                format!("target service \"{service}\" is gone"),
            )));
        };
        let mut invocation = Invocation::new(capability, arguments, timeout)
            .with_caller(crate::kernel::contract::Caller::Flow(flow.to_string()));
        // ADR-0013 的信封字段：恢复重试沿用同一把键（#692）。
        invocation.idempotency = idempotency.map(str::to_string);
        if let Some(parent) = parent {
            invocation = invocation.with_parent(parent);
        }
        let token = invocation.cancel.clone();
        // A slot is a plugin: its reply is an MCP tools/call result, not the
        // capability value. Launchers (builtin svc, composite entrance) already
        // reply with a value, so they are left alone.
        let done: ReplySink = if target.impl_ref.is_none() {
            let inner = done;
            Box::new(move |outcome| {
                inner(match outcome {
                    Ok(Reply::Value(value)) => step_value(value).map(Reply::Value),
                    Err(failure) => Err(failure),
                })
            })
        } else {
            done
        };
        match invoke::call(self.host, &target, invocation, None, events, done) {
            Outcome::Started => Ok(token),
            // #624: a tool-only target answers from a one-shot hook. The call is
            // accepted either way; a refused task answers the step sink with a
            // classified Busy failure.
            Outcome::ToolHook(task) => {
                super::blocking::submit_hook(self.blocking, task);
                Ok(token)
            }
            Outcome::NoRuntime => Err(CallError::Failure(Failure::new(
                Class::NotRunning,
                Retry::After(Duration::from_secs(1)),
                format!("service \"{service}\" has no runtime"),
            ))),
            Outcome::BuiltinFailed(failure) | Outcome::SlotFailed(failure) => {
                Err(CallError::Failure(failure))
            }
            Outcome::Rejected(rejection) => Err(CallError::Rejected(rejection)),
        }
    }
}

/// Project a slot reply, which is an MCP tools/call result, to the capability
/// value. Only slots take this path: a launcher already answers with a value.
/// The projection rule itself lives in `wire::message::tool`; only the failure
/// mapping is the flow boundary's (#620).
pub(in crate::daemon) fn step_value(value: Value) -> Result<Value, Failure> {
    match tools_call_result(&value) {
        ToolReply::Value(projected) => Ok(projected),
        ToolReply::Raw => Ok(value),
        ToolReply::Error(detail) => Err(Failure::new(
            Class::ImplementationError,
            Retry::Never,
            detail.unwrap_or_else(|| "the plugin reported an error".into()),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_projected_value_is_the_step_value() {
        assert_eq!(
            step_value(json!({
                "content": [{"type":"text","text":"{\"ok\":true}"}],
                "isError": false
            }))
            .expect("value"),
            json!({"ok":true})
        );
    }

    #[test]
    fn an_error_result_is_a_step_failure() {
        let failure = step_value(json!({
            "content": [{"type":"text","text":"disk full"}],
            "isError": true
        }))
        .expect_err("failure");
        assert_eq!(failure.class, Class::ImplementationError);
        assert_eq!(failure.retry, Retry::Never);
        assert!(failure.detail.contains("disk full"), "{}", failure.detail);
    }

    #[test]
    fn a_plain_value_passes_through() {
        assert_eq!(
            step_value(json!({"version":"0.1"})).expect("value"),
            json!({"version":"0.1"})
        );
    }
}
