//! In-flight `tools/call` bookkeeping: the pending map and the JSON-RPC id
//! space it shares with the readiness ping.

use std::collections::BTreeMap;

use super::*;

/// The calls a slot is waiting on. Ids come from one JSON-RPC request space
/// shared with the readiness ping, so a late ping answer cannot be mistaken
/// for the answer to a call.
pub(super) struct PendingCalls {
    calls: BTreeMap<u64, PendingCall>,
    next_id: u64,
}

/// The timeout line's text. A named call leads with `call=7` so the line can
/// be found from the number the caller was told (#348); an unnamed call keeps
/// the shape it had before.
fn timeout_line(service: &str, id: u64, capability: &str, trace: Option<&str>) -> String {
    match trace {
        Some(trace) => format!(
            "call={} {}: tools/call #{} {} timed out",
            trace, service, id, capability
        ),
        None => format!("{}: tools/call #{} {} timed out", service, id, capability),
    }
}

impl PendingCalls {
    pub(super) fn new() -> PendingCalls {
        PendingCalls {
            calls: BTreeMap::new(),
            next_id: 1,
        }
    }

    pub(super) fn len(&self) -> usize {
        self.calls.len()
    }

    #[cfg(test)]
    pub(super) fn is_empty(&self) -> bool {
        self.calls.is_empty()
    }

    pub(super) fn values(&self) -> impl Iterator<Item = &PendingCall> + '_ {
        self.calls.values()
    }

    pub(super) fn insert(&mut self, id: u64, call: PendingCall) {
        self.calls.insert(id, call);
    }

    pub(super) fn remove(&mut self, id: u64) -> Option<PendingCall> {
        self.calls.remove(&id)
    }

    /// Allocate the next request id.
    pub(super) fn allocate(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        id
    }

    /// A fresh process restarts the id space at 1.
    pub(super) fn reset(&mut self) {
        self.next_id = 1;
    }

    /// Ids of the calls that passed their deadline.
    pub(super) fn expired(&self, now: u64) -> Vec<u64> {
        self.calls
            .iter()
            .filter(|(_, call)| call.deadline <= now)
            .map(|(id, _)| *id)
            .collect()
    }

    /// 已被调用方取消的调用。
    pub(super) fn cancelled(&self) -> Vec<u64> {
        self.calls
            .iter()
            .filter(|(_, call)| call.cancel.is_cancelled())
            .map(|(id, _)| *id)
            .collect()
    }

    /// Every pending call, for failing them all with one reason.
    pub(super) fn take_all(&mut self) -> BTreeMap<u64, PendingCall> {
        std::mem::take(&mut self.calls)
    }
}

impl Slot {
    pub(super) fn drain_requests(&mut self, now: u64) {
        while let Ok(request) = self.request_rx.try_recv() {
            let mut sink = Some(request.done);
            if let Err(error) = self.request_invocation_sink(
                request.invocation,
                now,
                request.client,
                request.events,
                &mut sink,
            ) {
                if let Some(sink) = sink.take() {
                    self.finish_sink(sink, Err(call_error_failure(error)));
                }
            }
        }
    }

    /// Send one tools/call frame and remember the caller until the plugin
    /// answers, times out, or the service goes away.
    #[cfg(test)]
    pub(crate) fn request_capability(
        &mut self,
        capability: &str,
        arguments: Value,
        external_id: Option<Value>,
        now: u64,
        progress_token: Option<Value>,
        reply: crate::wire::control::channel::Reply,
    ) -> Result<(), CallError> {
        let mut invocation = Invocation::new(capability, arguments, self.call_timeout);
        invocation.progress = progress_token.and_then(|token| match token {
            Value::String(token) => Some(ProgressToken::new(token)),
            Value::Number(token) => Some(ProgressToken::new(token.to_string())),
            _ => None,
        });
        self.request_invocation(invocation, external_id, now, reply)
    }

    /// Contract-aware call entry: validation, inline limit, timeout ceiling and
    /// failure classification all go through `kernel`.
    #[cfg(test)]
    pub(crate) fn request_invocation(
        &mut self,
        invocation: Invocation,
        external_id: Option<Value>,
        now: u64,
        reply: crate::wire::control::channel::Reply,
    ) -> Result<(), CallError> {
        let client = Some(reply.clone());
        let mut sink = Some(test_reply_sink(reply, external_id));
        self.request_invocation_sink(invocation, now, client, None, &mut sink)
    }

    pub(super) fn request_invocation_sink(
        &mut self,
        invocation: Invocation,
        now: u64,
        client: Option<crate::wire::control::channel::Reply>,
        events: Option<EventSink>,
        sink: &mut Option<ReplySink>,
    ) -> Result<(), CallError> {
        let capability = invocation.capability.as_str().to_string();
        match self.try_request_invocation_sink(invocation, now, client, events, sink) {
            Ok(()) => Ok(()),
            Err(error) => {
                // 派发前就失败的调用也要进统计（#886 / #180）：ADR-0024 要求按
                // 内核失败类别计数，否则 unknown capability / not_running / busy /
                // frame_too_large / write_failed 全都不进 calls 与 errors。
                // 耗时记 0：没有发出的调用没有「从写帧到完成」的耗时。
                self.note_rejected(&capability, error.stats_class(), now);
                Err(error)
            }
        }
    }

    fn try_request_invocation_sink(
        &mut self,
        invocation: Invocation,
        now: u64,
        client: Option<crate::wire::control::channel::Reply>,
        events: Option<EventSink>,
        sink: &mut Option<ReplySink>,
    ) -> Result<(), CallError> {
        if let Some(contract) = &self.contract {
            if contract.capability(&invocation.capability).is_none() {
                return Err(CallError::Rejected(Rejection::UnknownCapability {
                    capability: invocation.capability.as_str().to_string(),
                }));
            }
            if crate::kernel::contract::inline_len(&invocation.arguments)
                > contract.limits.max_inline
            {
                return Err(CallError::Rejected(Rejection::BadArguments {
                    detail: "arguments exceed the contract inline limit".into(),
                }));
            }
        }
        if invocation.timeout.is_zero() {
            return Err(CallError::Rejected(Rejection::BadArguments {
                detail: "timeout must be greater than zero".into(),
            }));
        }
        if invocation.cancel.is_cancelled() {
            return Err(CallError::Failed(Failure::new(
                Class::Cancelled,
                Retry::Never,
                "the call was cancelled",
            )));
        }
        let timeout = match &self.contract {
            Some(contract) => invocation.timeout.min(contract.limits.max_timeout),
            None => invocation.timeout,
        };
        // A capability with a hook can be answered by one short-lived process
        // (#342). When it is, the caller's sink runs on that worker exactly as
        // on the channel path.
        //
        // #624: a `tool` package may call without `start`, so its hook answers
        // whenever the channel is not live. A running channel peer keeps the
        // channel authoritative; a package without `tool` keeps today's rule
        // (the hook is its only delivery path, so it still needs the slot
        // running).
        if let Some(hook) = self.capability_hook(invocation.capability.as_str()) {
            let live_channel = self.machine.state == State::Running && self.is_channel_peer();
            let hook_answers = if self.exec.modes.tool {
                !live_channel
            } else {
                self.machine.state == State::Running
            };
            if hook_answers {
                let capability = invocation.capability.as_str().to_string();
                let sink = sink.take().expect("call sink must be present");
                self.spawn_hook_call(&capability, hook, invocation, timeout, sink);
                return Ok(());
            }
        }
        if self.machine.state != State::Running {
            return Err(CallError::Failed(Failure::new(
                Class::NotRunning,
                Retry::After(std::time::Duration::from_secs(1)),
                format!(
                    "plugin {} is not running; call {}.start first",
                    self.id, self.id
                ),
            )));
        }
        if self.pending.len() >= self.limits.max_in_flight {
            return Err(CallError::Failed(Failure::new(
                Class::Busy,
                Retry::After(std::time::Duration::from_millis(100)),
                "too many in-flight tool calls",
            )));
        }
        let id = self.pending.allocate();
        let mut params = json!({
            "name": invocation.capability.as_str(),
            "arguments": invocation.arguments,
        });
        if let Some(token) = &invocation.progress {
            params["_meta"] = json!({ "progressToken": token.as_str() });
        }
        let frame = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": params,
        })
        .to_string();
        if frame.len() > ipc::CALL_FRAME_MAX {
            return Err(CallError::Rejected(Rejection::BadArguments {
                detail: "tools/call request exceeds the 1 MiB frame limit".into(),
            }));
        }
        if let Err(error) = self.write_json_frame(&frame, ipc::CALL_FRAME_MAX) {
            return Err(CallError::Failed(Failure::new(
                Class::WriteFailed,
                Retry::Never,
                format!("cannot write to plugin: {error}"),
            )));
        }
        // 帧已经交给服务：计数从这一刻起算（ADR-0024），耗时不含此前的排队。
        self.note_dispatched(invocation.capability.as_str(), now);
        let deadline = now.saturating_add(timeout.as_millis().min(u64::MAX as u128) as u64);
        self.pending.insert(
            id,
            PendingCall {
                capability: invocation.capability.as_str().to_string(),
                started_at_ms: now,
                deadline,
                progress_token: invocation
                    .progress
                    .as_ref()
                    .map(|token| token.as_str().to_string()),
                trace: invocation.trace,
                cancel: invocation.cancel,
                client,
                events,
                sink: sink.take().expect("call sink must be present"),
            },
        );
        Ok(())
    }

    pub(super) fn complete_pending(
        &mut self,
        id: u64,
        message: &serde_json::Map<String, Value>,
        now: u64,
    ) {
        let Some(pending) = self.pending.remove(id) else {
            warn!("{}: ignoring response for unknown request {}", self.id, id);
            return;
        };
        let outcome = if let Some(error) = message.get("error") {
            Err(Failure::from_plugin_error(error))
        } else if let Some(result) = message.get("result") {
            let mut result = result.clone();
            match crate::platform::storage::materialize_result(&self.paths, &mut result) {
                Ok(()) => Ok(result),
                Err(error) => Err(Failure::new(
                    Class::ImplementationError,
                    Retry::Never,
                    error.detail,
                )),
            }
        } else {
            Err(Failure::new(
                Class::ImplementationError,
                Retry::Never,
                "plugin returned neither result nor error",
            ))
        };
        self.mark_degraded(&outcome);
        self.finish_pending(pending, outcome, now);
    }

    pub(super) fn finish_pending(
        &mut self,
        pending: PendingCall,
        outcome: Result<Value, Failure>,
        now: u64,
    ) {
        self.note_completed(pending.started_at_ms, now, outcome.as_ref().err());
        self.finish_sink(pending.sink, outcome);
    }

    /// One completion point: the slot turns the call outcome into a [`Reply`]
    /// and hands it to the sink the caller supplied. It does not encode
    /// anything — the face that owns the protocol supplied the sink.
    pub(super) fn finish_sink(&self, sink: ReplySink, outcome: Result<Value, Failure>) {
        sink(outcome.map(Reply::Value));
    }

    pub(super) fn mark_degraded(&mut self, outcome: &Result<Value, Failure>) {
        if let Err(failure) = outcome {
            if matches!(
                failure.class,
                Class::ImplementationError | Class::Timeout | Class::WriteFailed
            ) {
                self.machine.mark_degraded(failure.detail.clone());
            }
        }
    }

    pub(super) fn expire_pending(&mut self, now: u64) {
        // 作业被显式取消/执行预算到期时，取消令牌置位：发通知并丢弃迟到结果。
        let cancelled = self.pending.cancelled();
        for id in cancelled {
            self.write_notification(
                "notifications/cancelled",
                json!({ "requestId": id, "reason": "cancelled" }),
            );
            let Some(pending) = self.pending.remove(id) else {
                continue;
            };
            let failure = Failure::new(Class::Cancelled, Retry::Never, "the call was cancelled");
            self.finish_pending(pending, Err(failure), now);
        }
        let expired = self.pending.expired(now);
        for id in expired {
            self.write_notification(
                "notifications/cancelled",
                json!({ "requestId": id, "reason": "timeout" }),
            );
            let Some(pending) = self.pending.remove(id) else {
                continue;
            };
            error!(
                "{}",
                timeout_line(&self.id, id, &pending.capability, pending.trace.as_deref())
            );
            let failure = Failure::new(
                Class::Timeout,
                Retry::After(std::time::Duration::from_secs(1)),
                "tools/call timed out",
            );
            let outcome = Err(failure);
            self.mark_degraded(&outcome);
            self.finish_pending(pending, outcome, now);
        }
    }

    /// 让所有在途调用以 `reason` 失败。`now` 为 `None` 时槽正在被销毁：不会
    /// 再有发线，统计随槽一起消失，所以这里只兑现调用方的完成回调。
    pub(super) fn fail_pending(&mut self, reason: &str, now: Option<u64>) {
        let pending = self.pending.take_all();
        for (_, call) in pending {
            let failure = Failure::new(
                Class::NotRunning,
                Retry::After(std::time::Duration::from_secs(1)),
                reason,
            );
            self.machine.mark_degraded(reason.to_string());
            match now {
                Some(now) => self.finish_pending(call, Err(failure), now),
                None => self.finish_sink(call.sink, Err(failure)),
            }
        }
    }
}

pub(super) struct PendingCall {
    pub(super) capability: String,
    /// 帧写给服务的时刻（单调毫秒）；完成时用它算耗时。
    pub(super) started_at_ms: u64,
    pub(super) deadline: u64,
    pub(super) progress_token: Option<String>,
    /// The management request this call belongs to (`call=N`), when the caller
    /// named one: the timeout line points back at `svcd.log` with it.
    pub(super) trace: Option<String>,
    /// 作业取消令牌（ADR-0070）：置位后槽发 `notifications/cancelled` 并丢弃迟到结果。
    pub(super) cancel: CancelToken,
    /// Progress notifications go here while the call is in flight.
    pub(super) client: Option<crate::wire::control::channel::Reply>,
    /// The same progress notifications as typed events, for a caller that does
    /// not own a control-channel reply (a flow step).
    pub(super) events: Option<EventSink>,
    /// Final result, delivered to the caller's completion sink. The slot does
    /// not encode it: the face that owns the protocol supplied the sink.
    pub(super) sink: ReplySink,
}

#[derive(Debug)]
pub(crate) enum CallError {
    Rejected(Rejection),
    Failed(Failure),
}

impl CallError {
    /// 统计口径的失败类别，与 [`call_error_failure`] 的回复投影保持一致。
    ///
    /// `Rejection` 在设计上没有 [`Class`]（调用没被尝试），但 ADR-0024 要求
    /// 统计按内核失败类别分桶，所以被拒的调用沿用它在回复里会投影成的类别：
    /// `BadArguments` → `FrameTooLarge`、`UnknownCapability` →
    /// `ImplementationError`（#886）。
    fn stats_class(&self) -> Class {
        match self {
            CallError::Failed(failure) => failure.class,
            CallError::Rejected(Rejection::BadArguments { .. }) => Class::FrameTooLarge,
            CallError::Rejected(Rejection::UnknownCapability { .. }) => Class::ImplementationError,
        }
    }
}

pub(crate) fn call_error_failure(error: CallError) -> Failure {
    match error {
        CallError::Failed(failure) => failure,
        CallError::Rejected(Rejection::BadArguments { detail }) => {
            Failure::new(Class::FrameTooLarge, Retry::Never, detail)
        }
        CallError::Rejected(Rejection::UnknownCapability { capability }) => Failure::new(
            Class::ImplementationError,
            Retry::Never,
            format!("unknown capability {capability}"),
        ),
    }
}

/// Test-only sink factory: it encodes a completed call exactly the way the old
/// injected projector did, so the slot tests can still assert on the JSON line
/// while the slot itself holds no protocol knowledge.
#[cfg(test)]
pub(super) fn test_reply_sink(
    reply: crate::wire::control::channel::Reply,
    external_id: Option<Value>,
) -> ReplySink {
    Box::new(move |outcome| {
        let line = match outcome {
            Ok(Reply::Value(value)) => rpc::to_line(&rpc::ok(external_id, value)),
            Err(failure) => json!({
                "jsonrpc": "2.0",
                "id": external_id,
                "result": {
                    "content": [{ "type": "text", "text": failure.detail }],
                    "isError": true,
                },
            })
            .to_string(),
        };
        reply.send(line);
    })
}

#[cfg(test)]
mod tests {
    use super::{call_error_failure, timeout_line, CallError};
    use crate::kernel::failure::Rejection;

    /// 统计口径与回复投影不能各说一套（#886）：被拒的调用在 stats 里记的
    /// `Class` 必须等于它回复给调用方的失败类别。
    #[test]
    fn the_stats_class_matches_the_failure_projection() {
        for error in [
            CallError::Rejected(Rejection::BadArguments {
                detail: "too big".into(),
            }),
            CallError::Rejected(Rejection::UnknownCapability {
                capability: "nope".into(),
            }),
        ] {
            let class = error.stats_class();
            assert_eq!(call_error_failure(error).class, class);
        }
    }

    #[test]
    fn a_named_call_leads_the_timeout_line_with_its_number() {
        assert_eq!(
            timeout_line("demo", 3, "read", Some("7")),
            "call=7 demo: tools/call #3 read timed out"
        );
    }

    #[test]
    fn an_unnamed_call_keeps_the_old_timeout_line() {
        assert_eq!(
            timeout_line("demo", 3, "read", None),
            "demo: tools/call #3 read timed out"
        );
    }
}
