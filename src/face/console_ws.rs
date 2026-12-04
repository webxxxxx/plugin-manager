//! `/api/v1/ws`：控制台唯一的实时通道（#564）。
//!
//! 一条连接先把 `ConsoleHub` 的最新快照推给客户端，之后只在语义指纹变化时
//! 推一帧；协议是 JSON 信封 `{"type": …, …}`，后续的 run 详情、日志都挂在这里。
//!
//! 与 SSE 的关系：两者读同一个 `ConsoleHub`、共用同一份去重后的快照；WS 只是
//! 把 `event: snapshot` 的 SSE 帧换成 WebSocket text 帧，不做第二条发布路径。
//! 连接预算沿用 `StreamClass::EventBus`，不占 `max_streams`。

#![cfg(feature = "http")]

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use crate::face::console_events::Subscription;
use crate::face::ws_frame::{write_queued, PendingFrame, QueuedWrite};
use crate::server::http::{
    CloseReason, OutBuffer, StreamAction, StreamClass, StreamEvent, StreamHandler, StreamStep,
};
use crate::wire::ws::frame;

/// 服务端心跳；浏览器会自动回 pong，中间代理也能把空闲连接留住。
const PING_EVERY: Duration = Duration::from_secs(30);
/// 等一次发布的最长时间；发布时 hub 的 wake 会提前唤醒 loop。
const POLL: Duration = Duration::from_millis(100);
/// 输出缓冲剩不到这么多字节时先让 socket 排空，避免把一个完整帧拆得七零八落。
const WRITE_FLOOR: usize = 32;

/// 客户端一条消息能有多大。控制台只发订阅/心跳这类小 JSON，超过就按
/// 「帧太大」关掉连接，不让一个坏客户端把缓冲撑爆。
const MAX_CLIENT_MESSAGE: usize = 64 * 1024;

/// 一整条 `/api/v1/ws` 连接的状态机。
pub struct ConsoleWs {
    /// 101 响应头（含 `Sec-WebSocket-Accept`）。
    head: Vec<u8>,
    head_at: usize,
    /// 已组好、等输出缓冲容纳的服务器帧。
    frames: VecDeque<PendingFrame>,
    /// 关闭帧的负载；写好就关闭连接。
    close: Option<Vec<u8>>,
    closing: bool,
    /// 超限帧还要读掉多少字节才能安全发关闭帧。
    discard: usize,
    subscription: Subscription,
    /// 还没凑成完整帧的客户端字节。
    buffer: Vec<u8>,
    heartbeat: Instant,
    max_message: usize,
}

impl ConsoleWs {
    pub fn new(accept: String, subscription: Subscription) -> ConsoleWs {
        ConsoleWs::with_limit(accept, subscription, MAX_CLIENT_MESSAGE)
    }

    fn with_limit(accept: String, subscription: Subscription, max_message: usize) -> ConsoleWs {
        let head = format!(
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n\r\n",
            accept
        )
        .into_bytes();
        ConsoleWs {
            head,
            head_at: 0,
            frames: VecDeque::new(),
            close: None,
            closing: false,
            discard: 0,
            subscription,
            buffer: Vec::new(),
            heartbeat: Instant::now(),
            max_message,
        }
    }

    fn deadline(&self, now: Instant) -> Instant {
        let ping = self.heartbeat + PING_EVERY;
        let poll = now + POLL;
        let next = ping.min(poll);
        if next > now {
            next
        } else {
            now + Duration::from_millis(1)
        }
    }

    fn step(&self, action: StreamAction, now: Instant) -> StreamStep {
        StreamStep::wait(action).within(self.deadline(now))
    }

    fn queue_close(&mut self, code: u16, reason: &str) {
        self.closing = true;
        self.frames.clear();
        if self.close.is_none() {
            self.close = Some(frame::close_payload(code, reason));
        }
    }

    /// 把 101 头、排队的帧和关闭帧尽量写进输出缓冲。
    fn write_pending(&mut self, out: &mut OutBuffer<'_>) -> Option<StreamStep> {
        let now = Instant::now();
        match write_queued(
            &self.head,
            &mut self.head_at,
            &mut self.frames,
            &mut self.close,
            self.closing,
            self.discard,
            out,
        ) {
            QueuedWrite::NeedWrite => Some(self.step(StreamAction::NeedWrite, now)),
            QueuedWrite::NeedRead => Some(self.step(StreamAction::NeedRead, now)),
            QueuedWrite::Closed => Some(StreamStep::wait(StreamAction::Close(
                CloseReason::Completed,
            ))),
            QueuedWrite::Complete => None,
        }
    }

    fn on_writable(&mut self, out: &mut OutBuffer<'_>) -> StreamStep {
        let now = Instant::now();
        loop {
            if let Some(step) = self.write_pending(out) {
                return step;
            }
            if out.remaining() < WRITE_FLOOR {
                return self.step(StreamAction::NeedWrite, now);
            }
            if !self.closing {
                if let Some(snapshot) = self.subscription.poll() {
                    self.frames.push_back(PendingFrame::text(format!(
                        "{{\"type\":\"snapshot\",\"snapshot\":{}}}",
                        snapshot.json
                    )));
                    continue;
                }
                if now.saturating_duration_since(self.heartbeat) >= PING_EVERY {
                    self.heartbeat = now;
                    self.frames.push_back(PendingFrame::new(0x9, Vec::new()));
                    continue;
                }
            }
            break;
        }
        self.step(StreamAction::NeedRead, now)
    }

    /// 读客户端字节：逐帧解析，只认 text / ping / pong / close。
    fn on_data(&mut self, bytes: &[u8]) {
        if self.closing {
            let take = bytes.len().min(self.discard);
            self.discard -= take;
            return;
        }
        self.buffer.extend_from_slice(bytes);
        loop {
            match frame::parse_frame(&self.buffer, self.max_message) {
                Ok(Some((frame, used))) => {
                    self.buffer.drain(..used);
                    self.handle_frame(&frame);
                    if self.closing {
                        return;
                    }
                }
                Ok(None) => break,
                Err(frame::ParseError::TooLarge { total }) => {
                    // 把已经读到的和还要读的都丢掉，再发关闭帧；否则浏览器
                    // 可能先看到 TCP reset 而不是 1009。
                    self.discard = total.saturating_sub(self.buffer.len());
                    self.buffer.clear();
                    self.queue_close(1009, "message too large");
                    break;
                }
                Err(frame::ParseError::Protocol(reason)) => {
                    self.buffer.clear();
                    self.queue_close(1002, reason);
                    break;
                }
            }
        }
    }

    fn handle_frame(&mut self, frame: &frame::Frame) {
        match frame.opcode {
            // 文字帧：控制台协议。分片留给以后；现在只接受完整的一帧。
            0x1 => {
                if !frame.fin {
                    self.queue_close(1003, "fragmented messages are not supported");
                    return;
                }
                match std::str::from_utf8(&frame.payload) {
                    Ok(text) => self.handle_message(text),
                    Err(_) => self.queue_close(1007, "text frames must be UTF-8"),
                }
            }
            // ping：原样回 pong。
            0x9 => self
                .frames
                .push_back(PendingFrame::new(0xA, frame.payload.clone())),
            // pong：不需要回应，收到就说明链路还活着。
            0xA => {}
            // close：回同样的状态码，然后结束。
            0x8 => {
                let code = frame::close_code(&frame.payload)
                    .unwrap_or(None)
                    .unwrap_or(1000);
                self.queue_close(code, "");
            }
            0x0 => self.queue_close(1003, "fragmented messages are not supported"),
            _ => self.queue_close(1003, "only text frames are supported"),
        }
    }

    /// 解析一帧文本消息。未知 `type` 一律忽略，给后续 topic 留向前兼容。
    fn handle_message(&mut self, text: &str) {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(text) else {
            return;
        };
        match value.get("type").and_then(|value| value.as_str()) {
            Some("ping") => self
                .frames
                .push_back(PendingFrame::text("{\"type\":\"pong\"}".to_string())),
            // 列表快照本来就一直在推；`subscribe` 只是幂等确认，详情订阅在
            // 第二期加 topic 参数。
            Some("subscribe") => {}
            _ => {}
        }
    }
}

impl StreamHandler for ConsoleWs {
    fn stream_class(&self) -> StreamClass {
        StreamClass::EventBus
    }

    fn on_event(&mut self, event: StreamEvent<'_>, out: &mut OutBuffer<'_>) -> StreamStep {
        match event {
            StreamEvent::Writable => self.on_writable(out),
            StreamEvent::Data(bytes) => {
                self.on_data(bytes);
                self.on_writable(out)
            }
            StreamEvent::Tick(now) => {
                if !self.closing && now.saturating_duration_since(self.heartbeat) >= PING_EVERY {
                    self.heartbeat = now;
                    self.frames.push_back(PendingFrame::new(0x9, Vec::new()));
                }
                self.on_writable(out)
            }
            StreamEvent::BlockingDone(_) => self.on_writable(out),
            StreamEvent::Closed(reason) => StreamStep::wait(StreamAction::Close(reason)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::face::console_events::ConsoleHub;
    use crate::wire::ws::frame::server_frames;
    use serde_json::json;
    use std::sync::Arc;

    fn client_frame(opcode: u8, payload: &[u8]) -> Vec<u8> {
        let mask = [7u8, 11, 13, 17];
        let mut bytes = frame::frame_header(opcode, payload.len());
        bytes[1] |= 0x80;
        bytes.extend_from_slice(&mask);
        bytes.extend(
            payload
                .iter()
                .enumerate()
                .map(|(index, byte)| byte ^ mask[index % 4]),
        );
        bytes
    }

    fn drive(stream: &mut ConsoleWs, limit: usize) -> Vec<u8> {
        let mut bytes = Vec::new();
        let mut out = OutBuffer::new(&mut bytes, limit);
        stream.on_event(StreamEvent::Writable, &mut out);
        bytes
    }

    fn drain(stream: &mut ConsoleWs, limit: usize) -> Vec<u8> {
        let mut bytes = Vec::new();
        for _ in 0..64 {
            let mut out = OutBuffer::new(&mut bytes, limit);
            let step = stream.on_event(StreamEvent::Writable, &mut out);
            if matches!(step.action, StreamAction::Close(_)) {
                break;
            }
            if bytes.len() >= 6 && matches!(step.action, StreamAction::NeedRead) {
                break;
            }
        }
        bytes
    }

    fn open() -> (Arc<ConsoleHub>, ConsoleWs) {
        let hub = Arc::new(ConsoleHub::new());
        let subscription = hub.subscribe();
        let stream = ConsoleWs::new("accept-key".to_string(), subscription);
        (hub, stream)
    }

    #[test]
    fn the_handshake_comes_before_any_frame() {
        let (hub, mut stream) = open();
        hub.publish(json!({"services": []}));
        let bytes = drive(&mut stream, 4096);
        let (head, frames) = server_frames(&bytes);
        assert!(
            head.starts_with("HTTP/1.1 101 Switching Protocols"),
            "{head}"
        );
        assert!(head.contains("Sec-WebSocket-Accept: accept-key"), "{head}");
        assert!(
            frames.iter().any(|(opcode, payload)| *opcode == 0x1
                && String::from_utf8_lossy(payload).contains("\"snapshot\"")),
            "the first snapshot is a text frame"
        );
    }

    #[test]
    fn a_published_snapshot_arrives_as_one_envelope() {
        let (hub, mut stream) = open();
        hub.publish(json!({"services": [{"id": "a"}], "flows": [], "runs": []}));
        let bytes = drain(&mut stream, 64 * 1024);
        let (_, frames) = server_frames(&bytes);
        let text = frames
            .iter()
            .find(|(opcode, _)| *opcode == 0x1)
            .map(|(_, payload)| String::from_utf8_lossy(payload).to_string())
            .expect("a text frame");
        let value: serde_json::Value = serde_json::from_str(&text).expect("json");
        assert_eq!(value["type"], "snapshot");
        assert_eq!(value["snapshot"]["services"][0]["id"], "a");
        assert_eq!(value["snapshot"]["version"], 1);
    }

    #[test]
    fn an_unchanged_snapshot_is_not_resent() {
        let (hub, mut stream) = open();
        hub.publish(json!({"services": []}));
        let _ = drain(&mut stream, 64 * 1024);
        let more = drive(&mut stream, 64 * 1024);
        assert!(
            !String::from_utf8_lossy(&more).contains("\"snapshot\""),
            "the same fingerprint must not be pushed twice"
        );
    }

    #[test]
    fn a_client_ping_is_answered_with_pong() {
        let (_, mut stream) = open();
        let _ = drain(&mut stream, 64 * 1024);
        let mut bytes = Vec::new();
        let mut out = OutBuffer::new(&mut bytes, 64 * 1024);
        stream.on_event(
            StreamEvent::Data(&client_frame(0x1, b"{\"type\":\"ping\"}")),
            &mut out,
        );
        let (_, frames) = server_frames(&bytes);
        assert!(
            frames.iter().any(|(opcode, payload)| *opcode == 0x1
                && String::from_utf8_lossy(payload) == "{\"type\":\"pong\"}"),
            "ping gets a pong"
        );
    }

    #[test]
    fn the_frame_header_survives_a_torn_write() {
        let (hub, mut stream) = open();
        hub.publish(json!({"services": [{"id": "a"}]}));
        // 很小的输出上限：同一帧必须跨多次 Writable 写完。
        let mut bytes = Vec::new();
        for _ in 0..64 {
            let mut chunk = Vec::new();
            let mut out = OutBuffer::new(&mut chunk, 32);
            stream.on_event(StreamEvent::Writable, &mut out);
            bytes.extend_from_slice(&chunk);
        }
        let (head, frames) = server_frames(&bytes);
        assert!(head.contains("101"), "{head}");
        assert!(
            frames.iter().any(|(opcode, _)| *opcode == 0x1),
            "the frame is eventually complete"
        );
    }

    #[test]
    fn a_client_close_is_echoed_then_the_stream_ends() {
        let (_, mut stream) = open();
        let _ = drain(&mut stream, 64 * 1024);
        let mut bytes = Vec::new();
        let mut out = OutBuffer::new(&mut bytes, 64 * 1024);
        stream.on_event(
            StreamEvent::Data(&client_frame(0x8, &frame::close_payload(1000, "bye"))),
            &mut out,
        );
        let (_, frames) = server_frames(&bytes);
        assert!(
            frames.iter().any(|(opcode, payload)| *opcode == 0x8
                && frame::close_code(payload).ok().flatten() == Some(1000)),
            "close is echoed"
        );
    }

    #[test]
    fn an_oversized_client_frame_closes_with_1009() {
        let hub = Arc::new(ConsoleHub::new());
        let mut stream = ConsoleWs::with_limit("accept-key".to_string(), hub.subscribe(), 16);
        let mut bytes = Vec::new();
        let mut out = OutBuffer::new(&mut bytes, 64 * 1024);
        let big = client_frame(0x1, &vec![b'a'; 2048]);
        stream.on_event(StreamEvent::Data(&big), &mut out);
        let (_, frames) = server_frames(&bytes);
        assert!(
            frames.iter().any(|(opcode, payload)| *opcode == 0x8
                && frame::close_code(payload).ok().flatten() == Some(1009)),
            "oversized frames close with 1009"
        );
    }

    #[test]
    fn the_connection_counts_against_the_event_bus_budget() {
        let (_, stream) = open();
        assert!(matches!(stream.stream_class(), StreamClass::EventBus));
    }

    #[test]
    fn a_slow_reader_gets_the_next_snapshot_not_a_backlog() {
        let (hub, mut stream) = open();
        hub.publish(json!({"services": [{"id": "a"}]}));
        let _ = drain(&mut stream, 64 * 1024);
        hub.publish(json!({"services": [{"id": "b"}]}));
        hub.publish(json!({"services": [{"id": "c"}]}));
        let bytes = drain(&mut stream, 64 * 1024);
        let (_, frames) = server_frames(&bytes);
        let texts: Vec<String> = frames
            .iter()
            .filter(|(opcode, _)| *opcode == 0x1)
            .map(|(_, payload)| String::from_utf8_lossy(payload).to_string())
            .collect();
        assert_eq!(texts.len(), 1, "only the latest version is sent");
        assert!(texts[0].contains("\"c\""), "{}", texts[0]);
    }
}
