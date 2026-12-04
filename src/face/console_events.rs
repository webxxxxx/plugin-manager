#![cfg_attr(not(feature = "http"), allow(dead_code))]
//! 控制台的 host → client 消息总线（#557）。
//!
//! 一个 SSE 连接只读“最新一份全量快照”，没有 per-client 队列。发布者
//! （daemon 事件循环）在状态变化时写入 JSON；慢客户端最多看到更少的版本，
//! 不会阻塞发布者，也不会让内存随订阅者增长。

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
#[cfg(feature = "http")]
use std::time::{Duration, Instant};

#[cfg(feature = "http")]
use crate::server::http::{
    OutBuffer, StreamAction, StreamClass, StreamEvent, StreamHandler, StreamStep,
};

#[cfg(feature = "http")]
const HEAD: &[u8] = b"HTTP/1.1 200 OK\r\n\
Content-Type: text/event-stream\r\n\
Cache-Control: no-cache\r\n\
Connection: keep-alive\r\n\
X-Accel-Buffering: no\r\n\
Transfer-Encoding: chunked\r\n\r\n";
#[cfg(feature = "http")]
const PING: &[u8] = b": ping\n\n";
#[cfg(feature = "http")]
const HEARTBEAT: Duration = Duration::from_secs(15);
/// 等一次发布的最长时间；发布方会 wake 服务器 loop，这个轮询只是兜底。
#[cfg(feature = "http")]
const POLL: Duration = Duration::from_millis(100);
/// 最长的十六进制 chunk 长度行加两组 CRLF。
#[cfg(feature = "http")]
const CHUNK_OVERHEAD: usize = 10 + 4;

/// 发布者在有新快照时唤唤醒服务器 loop（沿用 `uichannel` 的 wake 约定）。
pub type Wake = Arc<dyn Fn() + Send + Sync>;

/// 一份快照的版本与已经框好的 SSE 字节。
struct Published {
    version: u64,
    json: String,
    event: Arc<Vec<u8>>,
}

pub struct ConsoleHub {
    latest: Mutex<Option<Published>>,
    subscribers: AtomicUsize,
    wake: Mutex<Option<Wake>>,
}

impl Default for ConsoleHub {
    fn default() -> Self {
        Self::new()
    }
}

impl ConsoleHub {
    pub fn new() -> ConsoleHub {
        ConsoleHub {
            latest: Mutex::new(None),
            subscribers: AtomicUsize::new(0),
            wake: Mutex::new(None),
        }
    }

    pub fn set_wake(&self, wake: Wake) {
        *self.wake.lock().expect("console wake") = Some(wake);
    }

    pub fn has_subscribers(&self) -> bool {
        self.subscribers.load(Ordering::Acquire) > 0
    }

    /// 注册一个只读最新值的订阅者。新订阅者会唤醒 daemon 补一份快照。
    pub fn subscribe(self: &Arc<Self>) -> Subscription {
        self.subscribers.fetch_add(1, Ordering::AcqRel);
        self.wake();
        Subscription {
            hub: self.clone(),
            cursor: 0,
        }
    }

    /// 发布一份快照。内容相同就不递增版本、不发送；`version` 由 hub 注入。
    pub fn publish(&self, value: Value) {
        let body = value.to_string();
        let mut latest = self.latest.lock().expect("console snapshot");
        if latest
            .as_ref()
            .is_some_and(|published| published.json == body)
        {
            return;
        }
        let version = latest.as_ref().map_or(1, |published| published.version + 1);
        let mut value = value;
        value["version"] = json!(version);
        let json = value.to_string();
        *latest = Some(Published {
            version,
            json: body,
            event: Arc::new(frame(version, &json)),
        });
        drop(latest);
        self.wake();
    }

    fn snapshot(&self) -> Option<(u64, Arc<Vec<u8>>)> {
        self.latest
            .lock()
            .expect("console snapshot")
            .as_ref()
            .map(|published| (published.version, published.event.clone()))
    }

    fn unsubscribe(&self) {
        if self.subscribers.fetch_sub(1, Ordering::AcqRel) == 1 {
            // 最后一个订阅者离开后不再保留快照；新订阅者会唤醒 daemon 在合并
            // 窗口内重建。锁内复查一次，避免把刚加入的订阅者的快照清掉。
            let mut latest = self.latest.lock().expect("console snapshot");
            if self.subscribers.load(Ordering::Acquire) == 0 {
                *latest = None;
            }
        }
    }

    fn wake(&self) {
        if let Some(wake) = self.wake.lock().expect("console wake").as_ref() {
            wake();
        }
    }
}

pub struct Subscription {
    hub: Arc<ConsoleHub>,
    cursor: u64,
}

impl Subscription {
    /// 取比当前游标新的一版；版本跳跃时直接给最新版。
    pub fn poll(&mut self) -> Option<Arc<Vec<u8>>> {
        let (version, event) = self.hub.snapshot()?;
        if version <= self.cursor {
            return None;
        }
        self.cursor = version;
        Some(event)
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        self.hub.unsubscribe();
    }
}

fn frame(version: u64, json: &str) -> Vec<u8> {
    format!("event: snapshot\ndata: {json}\nid: {version}\n\n").into_bytes()
}

#[cfg(feature = "http")]
/// `/api/v1/events` 的 sans-IO handler。
pub struct ConsoleSse {
    subscription: Subscription,
    head_at: usize,
    /// 一帧正在写出的 SSE 事件和已经写到的偏移。
    pending: Option<(Arc<Vec<u8>>, usize)>,
    heartbeat: Instant,
}

#[cfg(feature = "http")]
impl ConsoleSse {
    pub fn new(subscription: Subscription) -> ConsoleSse {
        ConsoleSse {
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
            if let Some(event) = self.subscription.poll() {
                self.pending = Some((event, 0));
                continue;
            }
            if self.heartbeat.elapsed() >= HEARTBEAT {
                self.heartbeat = now;
                self.pending = Some((Arc::new(PING.to_vec()), 0));
                continue;
            }
            break;
        }
        if out.remaining() < 32 {
            return self.wait(StreamAction::NeedWrite, now);
        }
        self.wait(StreamAction::NeedRead, now)
    }
}

#[cfg(feature = "http")]
impl StreamHandler for ConsoleSse {
    fn stream_class(&self) -> StreamClass {
        StreamClass::EventBus
    }

    fn on_event(&mut self, event: StreamEvent<'_>, out: &mut OutBuffer<'_>) -> StreamStep {
        match event {
            StreamEvent::Writable => self.on_writable(out),
            StreamEvent::Tick(now) => {
                if self.pending.as_ref().is_none_or(|(_, at)| *at == 0)
                    && now.saturating_duration_since(self.heartbeat) >= HEARTBEAT
                {
                    self.heartbeat = now;
                    self.pending = Some((Arc::new(PING.to_vec()), 0));
                }
                self.on_writable(out)
            }
            StreamEvent::Data(_) | StreamEvent::BlockingDone(_) => {
                self.wait(StreamAction::NeedRead, Instant::now())
            }
            StreamEvent::Closed(reason) => StreamStep::wait(StreamAction::Close(reason)),
        }
    }
}

#[cfg(all(test, feature = "http"))]
mod tests {
    use super::*;
    use crate::server::http::{CloseReason, OutBuffer};

    fn drive(stream: &mut ConsoleSse, limit: usize, rounds: usize) -> Vec<u8> {
        let mut bytes = Vec::new();
        for _ in 0..rounds {
            let mut out = OutBuffer::new(&mut bytes, limit);
            let step = stream.on_event(StreamEvent::Writable, &mut out);
            if matches!(step.action, StreamAction::Close(_)) {
                break;
            }
        }
        bytes
    }

    #[test]
    fn publish_keeps_only_the_latest_version() {
        let hub = Arc::new(ConsoleHub::new());
        let mut subscription = hub.subscribe();
        assert!(subscription.poll().is_none(), "no snapshot yet");

        hub.publish(json!({"services": []}));
        let first = subscription.poll().expect("first snapshot");
        assert!(String::from_utf8_lossy(&first).contains("\"services\""));

        hub.publish(json!({"services": [{"id": "a"}]}));
        let second = subscription.poll().expect("second snapshot");
        assert!(String::from_utf8_lossy(&second).contains("\"id\":\"a\""));
        assert!(
            subscription.poll().is_none(),
            "no new version after the latest"
        );

        hub.publish(json!({"services": [{"id": "a"}]}));
        assert!(subscription.poll().is_none(), "identical json is ignored");
    }

    #[test]
    fn subscribers_are_counted_and_the_wake_fires() {
        let hub = Arc::new(ConsoleHub::new());
        let woke = Arc::new(AtomicUsize::new(0));
        let counter = woke.clone();
        hub.set_wake(Arc::new(move || {
            counter.fetch_add(1, Ordering::Relaxed);
        }));
        assert!(!hub.has_subscribers());
        let subscription = hub.subscribe();
        assert!(hub.has_subscribers());
        assert!(
            woke.load(Ordering::Relaxed) >= 1,
            "subscribe wakes the loop"
        );
        drop(subscription);
        assert!(!hub.has_subscribers());
    }

    #[test]
    fn the_last_subscriber_drops_the_snapshot() {
        let hub = Arc::new(ConsoleHub::new());
        hub.publish(json!({"services": []}));
        assert!(hub.snapshot().is_some());
        let first = hub.subscribe();
        let second = hub.subscribe();
        drop(first);
        assert!(
            hub.snapshot().is_some(),
            "another subscriber still holds the snapshot"
        );
        drop(second);
        assert!(hub.snapshot().is_none(), "the last subscriber clears it");

        let mut fresh = hub.subscribe();
        assert!(
            fresh.poll().is_none(),
            "the new subscriber waits for a rebuild"
        );
        hub.publish(json!({"services": [{"id": "a"}]}));
        assert!(fresh.poll().is_some());
    }

    #[test]
    fn the_handler_writes_the_head_and_the_snapshot() {
        let hub = Arc::new(ConsoleHub::new());
        hub.publish(json!({"services": [], "flows": [], "runs": []}));
        let mut stream = ConsoleSse::new(hub.subscribe());
        let bytes = drive(&mut stream, 64 * 1024, 8);
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.starts_with("HTTP/1.1 200 OK\r\n"), "{text}");
        assert!(
            text.contains("Content-Type: text/event-stream\r\n"),
            "{text}"
        );
        assert!(text.contains("event: snapshot\n"), "{text}");
        assert!(text.contains("\"services\""), "{text}");
    }

    #[test]
    fn a_closed_peer_closes_the_handler() {
        let hub = Arc::new(ConsoleHub::new());
        let mut stream = ConsoleSse::new(hub.subscribe());
        let mut bytes = Vec::new();
        let mut out = OutBuffer::new(&mut bytes, 4096);
        let step = stream.on_event(StreamEvent::Closed(CloseReason::PeerClosed), &mut out);
        assert!(matches!(
            step.action,
            StreamAction::Close(CloseReason::PeerClosed)
        ));
    }

    fn _assert_arc_send() {
        fn check<T: Send>() {}
        check::<Arc<ConsoleHub>>();
    }
}
