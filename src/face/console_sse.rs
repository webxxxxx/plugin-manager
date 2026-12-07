//! `/api/v1/flows/events`：编排页的 SSE 通道。
//!
//! 读的还是同一个 `ConsoleHub` 快照（flows / runs 摘要），不新开数据源；
//! 与 WebSocket 的区别只是把 `event: snapshot` 帧写成 chunked SSE。
//! 连接预算用 `StreamClass::EventBus`，不占 `max_streams`。

#![cfg(feature = "http")]

use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::face::console_events::Subscription;
use crate::server::http::{
    OutBuffer, StreamAction, StreamClass, StreamEvent, StreamHandler, StreamStep,
};

const HEAD: &[u8] = b"HTTP/1.1 200 OK\r\n\
Content-Type: text/event-stream\r\n\
Cache-Control: no-cache\r\n\
Connection: keep-alive\r\n\
X-Accel-Buffering: no\r\n\
Transfer-Encoding: chunked\r\n\r\n";
const PING: &[u8] = b": ping\n\n";
const HEARTBEAT: Duration = Duration::from_secs(15);
const POLL: Duration = Duration::from_millis(100);
/// 最长的十六进制 chunk 长度行加两组 CRLF。
const CHUNK_OVERHEAD: usize = 10 + 4;

/// `/api/v1/flows/events` 的 sans-IO handler。
pub struct FlowSse {
    subscription: Subscription,
    head_at: usize,
    pending: Option<(Arc<Vec<u8>>, usize)>,
    heartbeat: Instant,
}

impl FlowSse {
    pub fn new(subscription: Subscription) -> FlowSse {
        FlowSse {
            subscription,
            head_at: 0,
            pending: None,
            heartbeat: Instant::now(),
        }
    }

    fn deadline(&self, now: Instant) -> Instant {
        let heartbeat = self.heartbeat + HEARTBEAT;
        let poll = now + POLL;
        let next = heartbeat.min(poll);
        if next > now {
            next
        } else {
            now + Duration::from_millis(1)
        }
    }

    fn wait(&self, action: StreamAction, now: Instant) -> StreamStep {
        StreamStep::wait(action).within(self.deadline(now))
    }

    fn flush(&mut self, out: &mut OutBuffer<'_>) -> bool {
        let Some((event, at)) = self.pending.as_mut() else {
            return true;
        };
        if *at >= event.len() {
            return true;
        }
        let remaining = event.len() - *at;
        if out.remaining() <= CHUNK_OVERHEAD {
            return false;
        }
        let take = remaining.min(out.remaining() - CHUNK_OVERHEAD);
        if take == 0 {
            return false;
        }
        out.write(format!("{:x}\r\n", take).as_bytes());
        out.write(&event[*at..*at + take]);
        out.write(b"\r\n");
        *at += take;
        *at >= event.len()
    }

    fn on_writable(&mut self, out: &mut OutBuffer<'_>) -> StreamStep {
        let now = Instant::now();
        if self.head_at < HEAD.len() {
            let take = (HEAD.len() - self.head_at).min(out.remaining());
            out.write(&HEAD[self.head_at..self.head_at + take]);
            self.head_at += take;
            if self.head_at < HEAD.len() {
                return self.wait(StreamAction::NeedWrite, now);
            }
        }
        loop {
            if self.pending.is_some() {
                if self.flush(out) {
                    self.pending = None;
                } else {
                    return self.wait(StreamAction::NeedWrite, now);
                }
            }
            let Some(snapshot) = self.subscription.poll() else {
                break;
            };
            let frame = format!(
                "event: snapshot\ndata: {}\nid: {}\n\n",
                snapshot.json, snapshot.version
            )
            .into_bytes();
            self.pending = Some((Arc::new(frame), 0));
        }
        if now.saturating_duration_since(self.heartbeat) >= HEARTBEAT {
            self.heartbeat = now;
            self.pending = Some((Arc::new(PING.to_vec()), 0));
            return self.wait(StreamAction::NeedWrite, now);
        }
        self.wait(StreamAction::NeedRead, now)
    }
}

impl StreamHandler for FlowSse {
    fn stream_class(&self) -> StreamClass {
        StreamClass::EventBus
    }

    fn on_event(&mut self, event: StreamEvent<'_>, out: &mut OutBuffer<'_>) -> StreamStep {
        match event {
            StreamEvent::Writable => self.on_writable(out),
            StreamEvent::Tick(_) => self.on_writable(out),
            StreamEvent::Data(_) => self.on_writable(out),
            StreamEvent::BlockingDone(_) => self.on_writable(out),
            StreamEvent::Closed(reason) => StreamStep::wait(StreamAction::Close(reason)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::face::console_events::ConsoleHub;
    use serde_json::json;
    use std::sync::Arc;

    #[test]
    fn a_subscribed_sse_client_gets_the_initial_snapshot() {
        let hub = Arc::new(ConsoleHub::new());
        let subscription = hub.subscribe();
        hub.publish(json!({"flows": [], "runs": []}));
        let mut sse = FlowSse::new(subscription);
        let mut bytes = Vec::new();
        let mut out = OutBuffer::new(&mut bytes, 4096);
        let _ = sse.on_event(StreamEvent::Writable, &mut out);
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.contains("text/event-stream"));
        assert!(text.contains("event: snapshot"));
        assert!(text.contains("\"flows\":[]"));
    }
}
