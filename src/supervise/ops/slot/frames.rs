//! The stdout protocol channel of one slot: the bounded frame queue a plugin's
//! reader fills, the negotiated protocol version, and whether stdout must stay
//! protocol-only.
//!
//! `Slot` owns process lifetime; this type owns the channel that carries the
//! JSON-RPC frames, so the queue and the version cannot drift apart.

use std::sync::mpsc::Receiver;

use crate::kernel::contract::{Event as CallEvent, EventKind};
use crate::wire::message::ipc::{FrameError, FrameEvent};

use super::*;

/// One JSON-RPC error frame for a refused `svcd.call` (#618). The slot answers
/// on its own pipe, so the plugin sees an ordinary error, not a dead stream.
fn error_frame(id: Value, code: i32, message: &str) -> String {
    rpc::to_line(&rpc::err(Some(id), code, message))
}

/// `service.capability` from the params, for the denial log. The request may be
/// malformed, so it degrades to `<unknown>` rather than skipping the target.
fn target_name(params: &Value) -> String {
    match (
        params.get("service").and_then(Value::as_str),
        params.get("capability").and_then(Value::as_str),
    ) {
        (Some(service), Some(capability)) => format!("{}.{}", service, capability),
        _ => "<unknown>".to_string(),
    }
}

pub(super) struct Frames {
    /// `None` when no reader is attached (exec-ready, raw transport, stopped).
    rx: Option<Receiver<FrameEvent>>,
    /// JSON-RPC framing version: `>= 2` uses length-prefixed frames.
    protocol: u32,
    /// Plugins must keep stdout protocol-only; core scripts may still print
    /// human-readable output, which is logged for diagnosis.
    protocol_only: bool,
}

impl Frames {
    pub(super) fn new() -> Frames {
        Frames {
            rx: None,
            protocol: 1,
            protocol_only: false,
        }
    }

    pub(super) fn protocol(&self) -> u32 {
        self.protocol
    }

    pub(super) fn set_protocol(&mut self, protocol: u32) {
        self.protocol = protocol;
    }

    pub(super) fn protocol_only(&self) -> bool {
        self.protocol_only
    }

    pub(super) fn set_protocol_only(&mut self, protocol_only: bool) {
        self.protocol_only = protocol_only;
    }

    /// The reader thread handed us the receive end of its bounded queue.
    pub(super) fn attach(&mut self, rx: Receiver<FrameEvent>) {
        self.rx = Some(rx);
    }

    /// Drop the queue: the process is gone or its stdout moved to another path.
    pub(super) fn detach(&mut self) {
        self.rx = None;
    }

    pub(super) fn attached(&self) -> bool {
        self.rx.is_some()
    }

    /// Take every queued event without blocking. Collected first so the
    /// handlers can borrow the rest of the slot mutably while they run.
    pub(super) fn drain(&self) -> Vec<FrameEvent> {
        let mut events = Vec::new();
        if let Some(rx) = &self.rx {
            while let Ok(event) = rx.try_recv() {
                events.push(event);
            }
        }
        events
    }
}

impl Slot {
    /// One line of readiness-handshake state for the start-timeout log.
    ///
    /// Read-only: the start wait calls it just before reporting a timeout, so a
    /// failure names which hop stalled instead of only saying "timed out".
    pub(crate) fn handshake_snapshot(&self) -> String {
        format!(
            "state={:?} pid={:?} ping_id={} stdin={} frames={} start_deadline={:?}",
            self.machine.state,
            self.machine.pid,
            self.ping_id,
            if self.stdin.is_some() {
                "open"
            } else {
                "closed"
            },
            if self.frames.attached() {
                "attached"
            } else {
                "none"
            },
            self.start_deadline,
        )
    }

    pub(super) fn write_json_frame(&mut self, frame: &str, max: usize) -> std::io::Result<()> {
        let protocol = self.frames.protocol();
        if protocol == RAW_PROTOCOL {
            if frame.len() > max {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("JSON frame exceeds {} bytes", max),
                ));
            }
            let hub = self.raw_hub.clone().ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::NotConnected,
                    "raw transport is unavailable",
                )
            })?;
            return hub
                .send_json(&self.id, frame.as_bytes())
                .map_err(std::io::Error::other);
        }
        let Some(stdin) = self.stdin.as_mut() else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotConnected,
                "plugin stdin is closed",
            ));
        };
        if protocol >= 2 {
            ipc::write_length_frame_limit(stdin, frame, max)
        } else {
            ipc::write_frame_limit(stdin, frame, max)
        }
    }

    /// Hand this instance's pipes to the raw hub and, for a notify instance,
    /// attach the stream-0 JSON channel. The slot keeps no stdin: every write,
    /// JSON or raw, goes through the hub.
    pub(super) fn start_raw_transport(
        &mut self,
        stdin: crate::wire::contract::stdio::WriteEnd,
        stdout: crate::wire::contract::stdio::ReadEnd,
        stderr: crate::wire::contract::stdio::ReadEnd,
        log: Option<Arc<Mutex<LogWriter>>>,
    ) -> Result<(), String> {
        let Some(hub) = self.raw_hub.clone() else {
            return Err("raw transport is unavailable".to_string());
        };
        // A notify instance gets the JSON channel; an exec-ready one keeps only
        // the raw streams.
        let (json_tx, json_rx) = match self.exec.ready {
            Ready::Notify => {
                let (tx, rx) = mpsc::sync_channel(FRAME_QUEUE);
                (Some(tx), Some(rx))
            }
            // A port-ready instance keeps only the raw streams too: readiness
            // is a connection, not a message.
            Ready::Exec | Ready::Port(_) => (None, None),
        };
        hub.register(
            self.id.clone(),
            Streams {
                stdin: Some(stdin),
                stdout: Some(stdout),
                stderr: Some(stderr),
            },
            crate::wire::contract::rawhub::Observers { log, json: json_tx },
        )?;
        match json_rx {
            Some(receiver) => {
                self.frames.attach(receiver);
                self.pending.reset();
                self.ping_id = 1;
            }
            None => self.frames.detach(),
        }
        Ok(())
    }

    pub(super) fn drain_frames(&mut self, now: u64) {
        let events = self.frames.drain();
        for event in events {
            match event {
                FrameEvent::Frame(Ok(line)) => self.handle_frame(&line, now),
                FrameEvent::Frame(Err(FrameError::TooLarge { max })) => {
                    self.protocol_violation(&format!("frame exceeds {} bytes", max), now);
                    break;
                }
                FrameEvent::Frame(Err(FrameError::InvalidUtf8)) => {
                    self.protocol_violation("frame is not valid UTF-8", now);
                    break;
                }
                FrameEvent::Frame(Err(FrameError::Io(_))) | FrameEvent::Closed => {
                    self.stdout_closed()
                }
            }
        }
    }

    pub(super) fn handle_frame(&mut self, line: &str, now: u64) {
        let message = match serde_json::from_str::<Value>(line) {
            Ok(Value::Object(message)) => message,
            _ => {
                if self.frames.protocol_only() {
                    self.protocol_violation("stdout frame is not a JSON object", now);
                } else {
                    // Core scripts may print to stdout; keep those lines in the
                    // service log for diagnosis.
                    self.note_frame_during_start("not a JSON object", line);
                    self.log_service(line);
                }
                return;
            }
        };
        let method = message.get("method").and_then(Value::as_str);
        let id = message.get("id");
        if let Some(method) = method {
            // #618: one inbound method is allowed. Everything else keeps the
            // old rule — a plugin that sends a request is a protocol violation.
            if method == "svcd.call" {
                if let Some(id) = id {
                    self.handle_call(id, message.get("params"));
                    return;
                }
            }
            if id.is_some() {
                self.protocol_violation(
                    "plugin sent a request; only responses and notifications are allowed",
                    now,
                );
                return;
            }
            self.handle_notification(method, message.get("params"));
            return;
        }
        let Some(id) = id.and_then(Value::as_u64) else {
            if self.frames.protocol_only() {
                self.protocol_violation("stdout frame has no method or response id", now);
            } else {
                self.note_frame_during_start("no method or response id", line);
                self.log_service(line);
            }
            return;
        };
        if self.machine.state == State::Starting {
            if id == self.ping_id {
                match self.machine.pid {
                    Some(pid) => {
                        debug!("{}: ready ping {} answered by pid {}", self.id, id, pid);
                        self.apply(Event::Ready { pid }, now);
                    }
                    None => warn!(
                        "{}: ready ping {} answered before the pid was known; dropped",
                        self.id, id
                    ),
                }
                return;
            }
            // Not the ready reply; the pending-call path below keeps its own log.
            warn!(
                "{}: frame id {} during Starting is not the ready ping {}",
                self.id, id, self.ping_id
            );
        }
        self.complete_pending(id, &message, now);
    }

    /// `svcd.call` from the plugin (#618): check the token the host issued at
    /// spawn, then hand the call to the daemon.
    ///
    /// A refusal here is a well-formed JSON-RPC error, not a protocol
    /// violation: the plugin asked for something it may not have, and killing
    /// it would turn a bad argument into an outage.
    pub(super) fn handle_call(&mut self, id: &Value, params: Option<&Value>) {
        let Some(request) = id.as_u64() else {
            self.reply_error(Value::Null, -32600, "svcd.call requires a numeric id");
            return;
        };
        let id = json!(request);
        match self.bridge_request(request, id.clone(), params) {
            Ok(call) => {
                let Some(bridge) = self.bridge.clone() else {
                    self.reply_error(id, -32603, "svcd.call is not available on this host");
                    return;
                };
                match bridge.try_send(call) {
                    Ok(()) => {}
                    Err(mpsc::TrySendError::Full(_)) => self.reply_error_class(
                        id,
                        -32000,
                        "too many svcd.call requests in flight; retry",
                        "busy",
                    ),
                    Err(mpsc::TrySendError::Disconnected(_)) => {
                        self.reply_error(id, -32603, "the host cannot accept svcd.call")
                    }
                }
            }
            // The refusal is a complete frame so the plugin sees a normal
            // JSON-RPC error instead of a dead pipe.
            Err(frame) => self.reply_frame(frame),
        }
    }

    /// Validate one `svcd.call` without touching the pipe: the tests drive this
    /// directly, and `handle_call` only adds the queue hand-off.
    pub(super) fn bridge_request(
        &self,
        request: u64,
        id: Value,
        params: Option<&Value>,
    ) -> Result<BridgeCall, String> {
        if self.service_token.is_none() {
            return Err(error_frame(
                id,
                -32601,
                "svcd.call is only available to plugins",
            ));
        }
        let params = params.cloned().unwrap_or(Value::Null);
        if !self.token_matches(params.get("token").and_then(Value::as_str)) {
            warn!(
                "{}: svcd.call without a valid token; denied (target {})",
                self.id,
                target_name(&params)
            );
            self.log_service("svcd.call denied: invalid service token");
            return Err(error_frame(id, -32001, "unauthorized"));
        }
        if self.bridge.is_none() {
            return Err(error_frame(
                id,
                -32603,
                "svcd.call is not available on this host",
            ));
        }
        let (Some(service), Some(capability)) = (
            params.get("service").and_then(Value::as_str),
            params.get("capability").and_then(Value::as_str),
        ) else {
            return Err(error_frame(
                id,
                -32602,
                "svcd.call requires service and capability",
            ));
        };
        let arguments = match params.get("arguments") {
            None | Some(Value::Null) => json!({}),
            Some(value) if value.is_object() => value.clone(),
            Some(_) => {
                return Err(error_frame(
                    id,
                    -32602,
                    "svcd.call arguments must be an object",
                ))
            }
        };
        let timeout_ms = match params.get("timeout_ms") {
            None | Some(Value::Null) => None,
            Some(value) => match value.as_u64() {
                Some(ms) if ms > 0 => Some(ms),
                _ => {
                    return Err(error_frame(
                        id,
                        -32602,
                        "svcd.call timeout_ms must be a positive integer",
                    ))
                }
            },
        };
        Ok(BridgeCall {
            plugin: self.id.clone(),
            request,
            service: service.to_string(),
            capability: capability.to_string(),
            arguments,
            timeout_ms,
            reply: self.bridge_reply_tx.clone(),
        })
    }

    /// Constant-time comparison of the presented token with the one issued to
    /// this slot. Length is allowed to leak; the bytes are not.
    fn token_matches(&self, presented: Option<&str>) -> bool {
        let (Some(presented), Some(expected)) = (presented, self.service_token.as_deref()) else {
            return false;
        };
        if presented.len() != expected.len() {
            return false;
        }
        presented
            .bytes()
            .zip(expected.bytes())
            .fold(0u8, |acc, (left, right)| acc | (left ^ right))
            == 0
    }

    fn reply_error(&mut self, id: Value, code: i32, message: &str) {
        let frame = error_frame(id, code, message);
        self.reply_frame(frame);
    }

    /// An error the plugin can branch on: `data.failure` carries the class the
    /// rest of the host uses for the same condition.
    fn reply_error_class(&mut self, id: Value, code: i32, message: &str, class: &str) {
        let frame = rpc::to_line(&rpc::err_data(
            Some(id),
            code,
            message,
            json!({ "failure": class }),
        ));
        self.reply_frame(frame);
    }

    fn reply_frame(&mut self, frame: String) {
        // A bridge reply is a tool-call response, not a control message: it
        // gets the call-frame budget the daemon already sized the result for.
        if let Err(error) = self.write_json_frame(&frame, ipc::CALL_FRAME_MAX) {
            warn!("{}: cannot answer svcd.call: {}", self.id, error);
        }
    }

    /// Write every frame the daemon produced for this plugin's `svcd.call`
    /// requests. The reply queue is bounded: a full queue drops the reply on
    /// the daemon side and the plugin's own timeout fires.
    pub(super) fn drain_bridge_replies(&mut self) {
        let mut replies = Vec::new();
        while let Ok(frame) = self.bridge_reply_rx.try_recv() {
            replies.push(frame);
        }
        for frame in replies {
            if let Err(error) = self.write_json_frame(&frame, ipc::CALL_FRAME_MAX) {
                warn!("{}: cannot answer svcd.call: {}", self.id, error);
            }
        }
    }

    /// 把 daemon 排队的宿主通知写给插件。进程不处于 Running 时直接丢弃；
    /// 订阅在插件停止后已失效，重启的进程必须重新订阅。
    pub(super) fn drain_notifications(&mut self) {
        if self.machine.state != State::Running {
            while self.notification_rx.try_recv().is_ok() {}
            return;
        }
        while let Ok(notification) = self.notification_rx.try_recv() {
            self.write_notification(&notification.method, notification.params);
        }
    }

    pub(super) fn handle_notification(&mut self, method: &str, params: Option<&Value>) {
        if method == "notifications/progress" {
            if let Some(token) = params
                .and_then(|params| params.get("progressToken"))
                .and_then(Value::as_str)
            {
                let line = json!({
                    "jsonrpc": "2.0",
                    "method": method,
                    "params": params.cloned().unwrap_or(Value::Null),
                })
                .to_string();
                for pending in self
                    .pending
                    .values()
                    .filter(|pending| pending.progress_token.as_deref() == Some(token))
                {
                    if let Some(client) = &pending.client {
                        client.send(line.clone());
                    }
                    if let Some(events) = &pending.events {
                        events(CallEvent {
                            kind: EventKind::Progress,
                            data: params.cloned().unwrap_or(Value::Null),
                        });
                    }
                }
            }
        }
        let text = match method {
            "notifications/message" => params
                .and_then(|params| params.get("data"))
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| params.map(Value::to_string).unwrap_or_default()),
            "notifications/cancelled" => format!(
                "cancelled: {}",
                params.map(Value::to_string).unwrap_or_default()
            ),
            other => format!(
                "notification {}: {}",
                other,
                params.map(Value::to_string).unwrap_or_default()
            ),
        };
        self.log_service(&text);
        if let Some(notify) = &self.notify_sink {
            notify(method, &params.cloned().unwrap_or(Value::Null));
        }
    }

    pub(super) fn write_notification(&mut self, method: &str, params: Value) {
        let frame = rpc::notification(method, params);
        let _ = self.write_json_frame(&frame, ipc::CONTROL_FRAME_MAX);
    }

    /// stdout EOF means the plugin can no longer answer. Treat it as an exit:
    /// force the process down and let the supervisor withdraw its capabilities.
    pub(super) fn stdout_closed(&mut self) {
        if matches!(self.machine.state, State::Starting | State::Running) {
            info!("{}: stdout closed; treating the plugin as exited", self.id);
            self.signal_force("stdout closed");
        }
    }

    pub(super) fn protocol_violation(&mut self, reason: &str, now: u64) {
        error!(
            "{}: protocol violation: {}; killing process",
            self.id, reason
        );
        self.log_service(&format!("protocol violation: {}", reason));
        self.fail_pending("plugin protocol violation", Some(now));
        self.signal_force("protocol violation");
    }

    /// Readiness window only: note a stdout line that cannot become Ready.
    ///
    /// Bounded to `Starting` on purpose: the steady-state call path must stay
    /// silent, and this is the only window where a stray line blocks a start.
    pub(super) fn note_frame_during_start(&self, reason: &str, line: &str) {
        if self.machine.state != State::Starting {
            return;
        }
        let excerpt: String = line.chars().take(200).collect();
        warn!(
            "{}: stdout during Starting is not usable for ready ({}): {}",
            self.id, reason, excerpt
        );
    }

    pub(super) fn log_service(&self, line: &str) {
        if let Some(writer) = &self.log {
            if let Ok(mut writer) = writer.lock() {
                let _ = writer.record(crate::platform::log::Level::Info, line);
            }
        }
    }
}
