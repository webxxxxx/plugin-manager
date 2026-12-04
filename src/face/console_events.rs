#![cfg_attr(not(feature = "http"), allow(dead_code))]
//! 控制台的 host → client 消息总线（#557）。
//!
//! 一个订阅只读“最新一份全量快照”，没有 per-client 队列。发布者（daemon
//! 事件循环）在状态变化时写入 JSON；慢客户端最多看到更少的版本，不会阻塞
//! 发布者，也不会让内存随订阅者增长。传输只有 `/api/v1/ws`（#567 删掉 SSE）。

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

/// 发布者在有新快照时唤唤醒服务器 loop（沿用 `uichannel` 的 wake 约定）。
pub type Wake = Arc<dyn Fn() + Send + Sync>;

/// 一份已发布的快照：版本与带 `version` 的完整 JSON。
pub struct Snapshot {
    pub version: u64,
    /// 完整快照 JSON（含 `version` 字段），由 `/api/v1/ws` 直接下发。
    pub json: Arc<String>,
}

/// 最新发布：快照与语义指纹。指纹只用于去重，不发给客户端。
struct Published {
    snapshot: Arc<Snapshot>,
    fingerprint: String,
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
    ///
    /// 清掉旧快照是必要的：`since` / `next_at` 不参与去重，新连接如果直接
    /// 拿到上一次语义变化时的帧，这两个时间会停在几秒/几分钟前。清掉后
    /// daemon 会在合并窗口内重建并发送一份带当前时间的快照。
    pub fn subscribe(self: &Arc<Self>) -> Subscription {
        self.subscribers.fetch_add(1, Ordering::AcqRel);
        *self.latest.lock().expect("console snapshot") = None;
        self.wake();
        Subscription {
            hub: self.clone(),
            cursor: 0,
        }
    }

    /// 发布一份快照。只有语义状态变化才递增版本、发送；`version` 由 hub 注入。
    ///
    /// `since` / `next_at` 是 `Now` 的整数秒换算，跨秒相位会 ±1 抖动；它们不
    /// 是列表状态，不能因此唤醒所有订阅者。指纹里去掉这两个字段，完整帧仍
    /// 带最新值，下一次真实变化一起更新。
    pub fn publish(&self, value: Value) {
        let fingerprint = stable_fingerprint(&value);
        let mut latest = self.latest.lock().expect("console snapshot");
        if latest
            .as_ref()
            .is_some_and(|published| published.fingerprint == fingerprint)
        {
            return;
        }
        let version = latest
            .as_ref()
            .map_or(1, |published| published.snapshot.version + 1);
        let mut value = value;
        value["version"] = json!(version);
        let json = value.to_string();
        let snapshot = Arc::new(Snapshot {
            version,
            json: Arc::new(json),
        });
        *latest = Some(Published {
            snapshot,
            fingerprint,
        });
        drop(latest);
        self.wake();
    }

    fn snapshot(&self) -> Option<Arc<Snapshot>> {
        self.latest
            .lock()
            .expect("console snapshot")
            .as_ref()
            .map(|published| published.snapshot.clone())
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
    pub fn poll(&mut self) -> Option<Arc<Snapshot>> {
        let snapshot = self.hub.snapshot()?;
        if snapshot.version <= self.cursor {
            return None;
        }
        self.cursor = snapshot.version;
        Some(snapshot)
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        self.hub.unsubscribe();
    }
}

/// 去掉纯时间换算抖动字段后的指纹；其余字段（state/pid/last_run/…）原样保留。
fn stable_fingerprint(value: &Value) -> String {
    let mut stable = value.clone();
    if let Some(services) = stable.get_mut("services").and_then(Value::as_array_mut) {
        for service in services {
            if let Some(object) = service.as_object_mut() {
                object.remove("since");
            }
        }
    }
    if let Some(flows) = stable.get_mut("flows").and_then(Value::as_array_mut) {
        for flow in flows {
            if let Some(object) = flow.as_object_mut() {
                object.remove("next_at");
            }
        }
    }
    stable.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn publish_keeps_only_the_latest_version() {
        let hub = Arc::new(ConsoleHub::new());
        let mut subscription = hub.subscribe();
        assert!(subscription.poll().is_none(), "no snapshot yet");

        hub.publish(json!({"services": []}));
        let first = subscription.poll().expect("first snapshot");
        assert!(first.json.contains("\"services\""));

        hub.publish(json!({"services": [{"id": "a"}]}));
        let second = subscription.poll().expect("second snapshot");
        assert!(second.json.contains("\"id\":\"a\""));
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
        let first = hub.subscribe();
        let second = hub.subscribe();
        hub.publish(json!({"services": []}));
        assert!(hub.snapshot().is_some());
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
    fn time_only_changes_do_not_publish() {
        let hub = Arc::new(ConsoleHub::new());
        let mut subscription = hub.subscribe();
        hub.publish(json!({
            "services": [{"id": "a", "state": "running", "since": 1}],
            "flows": [],
        }));
        assert!(subscription.poll().is_some());

        hub.publish(json!({
            "services": [{"id": "a", "state": "running", "since": 2}],
            "flows": [],
        }));
        assert!(
            subscription.poll().is_none(),
            "a since tick alone must not wake subscribers"
        );

        hub.publish(json!({
            "services": [{"id": "a", "state": "stopped", "since": 3}],
            "flows": [],
        }));
        assert!(
            subscription.poll().is_some(),
            "a real state change still publishes"
        );
    }

    #[test]
    fn a_flow_next_at_tick_alone_does_not_publish() {
        let hub = Arc::new(ConsoleHub::new());
        let mut subscription = hub.subscribe();
        hub.publish(json!({
            "services": [],
            "flows": [{"id": "f", "state": "running", "next_at": 10, "last_run": null}],
        }));
        assert!(subscription.poll().is_some());

        hub.publish(json!({
            "services": [],
            "flows": [{"id": "f", "state": "running", "next_at": 11, "last_run": null}],
        }));
        assert!(subscription.poll().is_none(), "next_at jitter only");

        hub.publish(json!({
            "services": [],
            "flows": [{"id": "f", "state": "running", "next_at": 11, "last_run": 12}],
        }));
        assert!(subscription.poll().is_some(), "a fired trigger publishes");
    }

    fn _assert_arc_send() {
        fn check<T: Send>() {}
        check::<Arc<ConsoleHub>>();
    }
}
