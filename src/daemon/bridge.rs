//! Inbound `svcd.call`: a plugin asking the host for a shared capability (#618).
//!
//! The slot has already proven the caller's token (it holds the one it issued
//! at spawn), so this module only routes: look the target up, run it through the
//! same invocation path as every other caller, and answer on the plugin's own
//! pipe.
//!
//! Budgets: one execution timeout (`timeout_ms` optional, default
//! `default_timeout`, clamped to the contract ceiling), the slot's own queue
//! for concurrency, and a result over [`RESULT_MAX`] becomes a `$blob` instead
//! of an oversized frame.
//!
//! 宿主内置 `svcd` 只向插件开放 `job_*` 五个调用作业能力（ADR-0070）；其它
//! 管理工具不允许经桥调用，插件始终以 `JobOwner::Plugin` 作为 owner。

use std::time::Duration;

use serde_json::{json, Value};

use crate::face::control::{parse_job_command, JobCommand};
use crate::kernel::contract::{Caller, CapabilityName, Invocation, ReplySink};
use crate::kernel::failure::{Class, Failure, Retry};
use crate::kernel::job::JobOwner;
use crate::supervise::ops::invoke::{self, Outcome};
use crate::supervise::ops::slot::BridgeCall;
use crate::wire::message::rpc;

use super::job_api::{job_json, projector_for};
use super::jobs::JobSpec;
use super::Daemon;

/// A result above this many bytes leaves the frame and becomes a `$blob`. The
/// budget is the tool-call frame limit minus room for the JSON-RPC envelope, so
/// a result that fits here always fits the frame the slot writes.
const RESULT_MAX: usize = crate::wire::message::ipc::CALL_FRAME_MAX - 1024;

impl Daemon {
    /// Serve every `svcd.call` a slot queued since the last pump. Returns true
    /// when at least one call was handled, so the caller can flush the answers
    /// back into the slots before the loop sleeps.
    pub(super) fn drain_bridge(&mut self) -> bool {
        let mut handled = false;
        while let Some(call) = self.host.next_bridge_call() {
            self.handle_bridge(call);
            handled = true;
        }
        handled
    }

    pub(super) fn handle_bridge(&mut self, call: BridgeCall) {
        let BridgeCall {
            plugin,
            request,
            service,
            capability,
            arguments,
            timeout_ms,
            reply,
        } = call;
        let id = json!(request);
        // A plugin has no reason to reach itself through the bridge, and the
        // call would queue behind the very process that is waiting for the
        // answer.
        if service == plugin {
            reply_error(
                reply,
                id,
                -32602,
                "a plugin cannot call its own capabilities through svcd.call",
                None,
            );
            return;
        }
        if service == crate::wire::control::management::SERVICE {
            self.handle_svcd_bridge(plugin, request, capability, arguments, timeout_ms, reply);
            return;
        }
        let Some(target) = self.host.service(&service).cloned() else {
            warn!(
                "{}: svcd.call target service {} does not exist",
                plugin, service
            );
            reply_error(
                reply,
                id,
                -32001,
                &format!("unknown service {}", service),
                None,
            );
            return;
        };
        if target
            .contract
            .capability(&CapabilityName::new(&capability))
            .is_none()
        {
            warn!(
                "{}: svcd.call target {}.{} does not exist",
                plugin, service, capability
            );
            reply_error(
                reply,
                id,
                -32601,
                &format!("unknown capability {}.{}", service, capability),
                None,
            );
            return;
        }
        let requested = timeout_ms
            .map(Duration::from_millis)
            .unwrap_or(self.config.limits.default_timeout);
        let timeout = requested.min(target.contract.limits.max_timeout);
        let mut invocation = Invocation::new(capability.clone(), arguments, timeout);
        // The builtin carrier picks its default data root from the caller; a
        // bridge call is always a plugin asking, never a flow.
        invocation.caller = Some(Caller::Plugin(plugin.clone()));
        if let Err(rejection) = target.contract.prepare(&mut invocation) {
            warn!(
                "{}: svcd.call {}.{} rejected: {}",
                plugin,
                service,
                capability,
                rejection.as_str()
            );
            reply_error(
                reply,
                id,
                -32602,
                rejection.as_str(),
                Some(rejection.as_str()),
            );
            return;
        }
        let paths = self.config.paths.clone();
        let caller_reply = reply.clone();
        let caller = plugin.clone();
        let done_id = id.clone();
        let done: ReplySink = Box::new(move |outcome| {
            let frame = match outcome {
                Ok(crate::kernel::contract::Reply::Value(value)) => {
                    match fit_result(&paths, value) {
                        Ok(value) => rpc::to_line(&rpc::ok(Some(done_id.clone()), value)),
                        Err(message) => error_frame(done_id.clone(), -32603, &message, None),
                    }
                }
                Err(failure) => failure_frame(done_id.clone(), &failure),
            };
            send_reply(&caller_reply, frame, &caller);
        });
        let spec = JobSpec {
            owner: JobOwner::Plugin(plugin.clone()),
            service: service.clone(),
            capability: capability.clone(),
            timeout: invocation.timeout,
            persist: false,
            projector: projector_for(&target),
        };
        let handle = self.jobs.start_sync(spec, done);
        invocation.cancel = handle.cancel.clone();
        let tracked = self.jobs.track(&handle.id);
        match invoke::call(&mut self.host, &target, invocation, None, None, tracked) {
            Outcome::Started => {}
            Outcome::ToolHook(hook) => self.submit_hook(&hook.id, hook.concurrent, hook.task),
            Outcome::BuiltinFailed(failure) | Outcome::SlotFailed(failure) => {
                self.jobs.track(&handle.id)(Err(failure));
            }
            Outcome::Disabled(failure) => {
                self.jobs.track(&handle.id)(Err(failure));
            }
            Outcome::NoRuntime => {
                self.jobs.reject(
                    &handle.id,
                    Failure::new(
                        Class::NotRunning,
                        Retry::After(Duration::from_secs(1)),
                        format!("service {} has no runtime", service),
                    ),
                );
                reply_error(
                    reply,
                    id,
                    -32001,
                    &format!("service {} has no runtime", service),
                    None,
                );
            }
            Outcome::Rejected(rejection) => {
                let failure = match rejection.clone() {
                    crate::kernel::failure::Rejection::BadArguments { detail } => {
                        Failure::new(Class::FrameTooLarge, Retry::Never, detail)
                    }
                    crate::kernel::failure::Rejection::UnknownCapability { capability } => {
                        Failure::new(
                            Class::ImplementationError,
                            Retry::Never,
                            format!("unknown capability {capability}"),
                        )
                    }
                };
                self.jobs.reject(&handle.id, failure);
                reply_error(
                    reply,
                    id,
                    -32602,
                    rejection.as_str(),
                    Some(rejection.as_str()),
                );
            }
        }
    }

    /// The `svcd.call` bridge keeps the management surface closed except for
    /// the five call-job capabilities; everything else is an unknown capability.
    fn handle_svcd_bridge(
        &mut self,
        plugin: String,
        request: u64,
        capability: String,
        arguments: Value,
        timeout_ms: Option<u64>,
        reply: std::sync::mpsc::SyncSender<String>,
    ) {
        let id = json!(request);
        let command = match capability.as_str() {
            "job_start" | "job_wait" | "job_get" | "job_cancel" | "job_list" => {
                match parse_job_command(&capability, &arguments) {
                    Ok(command) => command,
                    Err(error) => {
                        reply_error(reply, id, -32602, error.detail(), None);
                        return;
                    }
                }
            }
            _ => {
                reply_error(
                    reply,
                    id,
                    -32601,
                    &format!(
                        "the svcd.call bridge only exposes job_* capabilities, not svcd.{capability}"
                    ),
                    None,
                );
                return;
            }
        };
        let owner = JobOwner::Plugin(plugin.clone());
        match command {
            JobCommand::Start {
                service,
                capability,
                arguments,
                timeout_ms: job_timeout,
            } => {
                let result = self
                    .start_job(&service, &capability, arguments, job_timeout, &owner)
                    .map(job_json);
                send_bridge_result(reply, request, result);
            }
            JobCommand::Wait { id: job, wait_ms } => {
                let budget = self.job_wait_budget(timeout_ms);
                let reply_for_wait = reply.clone();
                let plugin_for_wait = plugin.clone();
                let done = Box::new(move |view| {
                    let frame = rpc::to_line(&rpc::ok(Some(json!(request)), job_json(view)));
                    send_reply(&reply_for_wait, frame, &plugin_for_wait);
                });
                if let Err(error) = self.jobs.wait(&owner, &job, wait_ms, Some(budget), done) {
                    reply_error(reply, id, -32602, error.detail(), None);
                }
            }
            JobCommand::Get { id: job } => {
                let result = self.jobs.get(&owner, &job).map(job_json);
                send_bridge_result(reply, request, result);
            }
            JobCommand::Cancel { id: job } => {
                let result = self.jobs.cancel(&owner, &job).map(job_json);
                send_bridge_result(reply, request, result);
            }
            JobCommand::List {
                state,
                service,
                limit,
            } => {
                let jobs = self
                    .jobs
                    .list(&owner, state, service.as_deref(), limit.unwrap_or(100));
                let jobs: Vec<Value> = jobs.into_iter().map(job_json).collect();
                send_bridge_result(reply, request, Ok(json!({ "jobs": jobs })));
            }
        }
    }
}

fn send_bridge_result(
    reply: std::sync::mpsc::SyncSender<String>,
    request: u64,
    result: Result<Value, crate::kernel::failure::ProblemError>,
) {
    let frame = match result {
        Ok(value) => rpc::to_line(&rpc::ok(Some(json!(request)), value)),
        Err(error) => error_frame(json!(request), -32602, error.detail(), None),
    };
    if reply.try_send(frame).is_err() {
        warn!("svcd.call reply dropped: the slot is gone");
    }
}

/// Move an oversized answer out of the frame. Everything else passes through.
pub(super) fn fit_result(
    paths: &crate::platform::paths::Paths,
    value: Value,
) -> Result<Value, String> {
    let text = serde_json::to_string(&value)
        .map_err(|error| format!("result is not serializable: {}", error))?;
    if text.len() <= RESULT_MAX {
        return Ok(value);
    }
    let meta = crate::platform::storage::put_bytes(paths, text.as_bytes()).map_err(|error| {
        format!(
            "result is {} bytes and the blob store failed: {}",
            text.len(),
            error
        )
    })?;
    Ok(json!({ "$blob": meta.id, "size": meta.size }))
}

fn failure_frame(id: Value, failure: &Failure) -> String {
    error_frame(id, -32000, &failure.detail, Some(failure.class.as_str()))
}

fn error_frame(id: Value, code: i32, message: &str, class: Option<&str>) -> String {
    match class {
        Some(class) => rpc::to_line(&rpc::err_data(
            Some(id),
            code,
            message,
            json!({ "failure": class }),
        )),
        None => rpc::to_line(&rpc::err(Some(id), code, message)),
    }
}

fn reply_error(
    reply: std::sync::mpsc::SyncSender<String>,
    id: Value,
    code: i32,
    message: &str,
    class: Option<&str>,
) {
    let frame = error_frame(id, code, message, class);
    if reply.try_send(frame).is_err() {
        warn!("svcd.call reply dropped: the slot is gone");
    }
}

fn send_reply(reply: &std::sync::mpsc::SyncSender<String>, frame: String, plugin: &str) {
    if reply.try_send(frame).is_err() {
        // The slot already timed out or exited; the plugin never sees this
        // answer. The invocation itself still completed, so this is a log line,
        // not a failed call.
        warn!("{}: svcd.call reply dropped: the slot is gone", plugin);
    }
}
