//! Inbound `svcd.call`: a plugin asking the host for a shared capability (#618).
//!
//! The slot has already proven the caller's token (it holds the one it issued
//! at spawn), so this module only routes: look the target up, run it through the
//! same invocation path as every other caller, and answer on the plugin's own
//! pipe.
//!
//! Budgets are the existing ones: one invocation timeout, the slot's own queue
//! for concurrency, and a result over [`RESULT_MAX`] becomes a `$blob` instead of
//! an oversized frame.

use serde_json::{json, Value};

use crate::kernel::contract::{Caller, CapabilityName, Invocation, ReplySink};
use crate::kernel::failure::Failure;
use crate::supervise::ops::invoke::{self, Outcome};
use crate::supervise::ops::slot::BridgeCall;
use crate::wire::message::rpc;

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
        // The bridge exists so a plugin can use a shared capability, and
        // ADR-0050 keeps user plugins from calling each other: only the core
        // domain is reachable, with one narrow exception: webxui 预览图在
        // 没有桌面 WebView2 时回退到 Obscura 截图。
        if target.kind != crate::kernel::registry::Kind::Core
            && !plugin_fallback_allowed(&service, &capability)
        {
            warn!(
                "{}: svcd.call target {}.{} is not a core capability; denied",
                plugin, service, capability
            );
            reply_error(
                reply,
                id,
                -32601,
                &format!(
                    "{}.{} is not a shared (core) capability",
                    service, capability
                ),
                None,
            );
            return;
        }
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
        let mut invocation = Invocation::new(
            capability.clone(),
            arguments,
            self.config.limits.default_timeout,
        );
        // The builtin carrier picks its default data root from the caller; a
        // bridge call is always a plugin asking, never a flow.
        invocation.caller = Some(Caller::Plugin(plugin.clone()));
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
        match invoke::call(&mut self.host, &target, invocation, None, None, done) {
            Outcome::Started => {}
            Outcome::NoRuntime => {
                warn!(
                    "{}: svcd.call {}.{} has no runtime",
                    plugin, service, capability
                );
                reply_error(
                    reply,
                    id,
                    -32001,
                    &format!("service {} has no runtime", service),
                    None,
                );
            }
            // A launcher and a slot fail in the same shape here; only the
            // carrier differs, and the plugin sees the same frame either way.
            Outcome::BuiltinFailed(failure) | Outcome::SlotFailed(failure) => {
                warn!(
                    "{}: svcd.call {}.{} failed: {}",
                    plugin, service, capability, failure.detail
                );
                reply_error(
                    reply,
                    id,
                    -32000,
                    &failure.detail,
                    Some(failure.class.as_str()),
                );
            }
            Outcome::ToolHook(hook) => self.submit_hook(&hook.id, hook.concurrent, hook.task),
            Outcome::Disabled(failure) => {
                warn!(
                    "{}: svcd.call {}.{} refused: {}",
                    plugin, service, capability, failure.detail
                );
                reply_error(
                    reply,
                    id,
                    -32000,
                    &failure.detail,
                    Some(failure.class.as_str()),
                );
            }
            Outcome::Rejected(rejection) => {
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
            }
        }
    }
}

/// 允许的插件→插件只读回退：webxui 预览图在无桌面 WebView2 时调用 Obscura 截图。
pub(super) fn plugin_fallback_allowed(service: &str, capability: &str) -> bool {
    service == "obscura" && capability == "screenshot"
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
