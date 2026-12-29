//! 宿主与插件事件总线：宿主状态变化与插件命名空间通知，面向宿主内部组件与
//! 插件桥订阅者。
//!
//! 事件只是失效提示：不持久化、不做事件溯源、不要求 ack。总线保留一段有界
//! 环形历史用于检测订阅者落后；订阅只接收建立之后的实时事件，落后时返回
//! `Reset`，订阅者应重新读取权威来源。

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

use crate::platform::host::wake::Wake;

/// 全局事件环最多保留的事件数。
pub const HOST_EVENT_RING_EVENTS: usize = 1024;
/// 全局事件环最多保留的字节数。
pub const HOST_EVENT_RING_BYTES: usize = 1024 * 1024;
/// 单条宿主事件 payload 的最大序列化字节数。
pub const HOST_EVENT_PAYLOAD_MAX_BYTES: usize = 16 * 1024;

/// 第一版唯一发布的宿主事件：某个受管服务的配置写成功。
pub const SERVICE_CONFIG_CHANGED: &str = "service.config_changed";
/// 某个受管服务的启用状态发生变化（enable/disable 成功）。
pub const SERVICE_STATE_CHANGED: &str = "service.state_changed";
/// flow run 进入终态或 `paused(interrupted)` 时的宿主状态失效提示。
pub const SERVICE_FLOW_RUN_CHANGED: &str = "service.flow_run_changed";
/// flow run 步骤可见投影变化时的进度失效提示。
pub const SERVICE_FLOW_RUN_PROGRESS: &str = "service.flow_run_progress";

/// 符合插件命名空间形状的主题：`<plugin_id>.<event>`；`service.*` / `svcd.*`
/// 为宿主保留。首段是否为已知插件由宿主桥结合注册表校验。
pub fn plugin_topic_namespaced(topic: &str) -> bool {
    let Some((namespace, rest)) = topic.split_once('.') else {
        return false;
    };
    !namespace.is_empty()
        && !rest.is_empty()
        && namespace != "service"
        && namespace != "svcd"
        && !namespace
            .chars()
            .any(|c| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'))
        && !topic.chars().any(char::is_whitespace)
}

/// 插件桥允许订阅的 topic 白名单：宿主配置/flow 状态事件 + 插件命名空间事件。
pub fn plugin_topic_allowed(topic: &str) -> bool {
    topic == SERVICE_CONFIG_CHANGED
        || topic == SERVICE_STATE_CHANGED
        || topic == SERVICE_FLOW_RUN_CHANGED
        || topic == SERVICE_FLOW_RUN_PROGRESS
        || plugin_topic_namespaced(topic)
}

/// 插件只能发布自己命名空间下的主题。
pub fn plugin_topic_publishable(plugin: &str, topic: &str) -> bool {
    plugin_topic_namespaced(topic)
        && topic
            .strip_prefix(plugin)
            .is_some_and(|rest| rest.starts_with('.'))
}

/// 一条宿主事件；`seq` 在单个 daemon 进程内单调递增，重启归零。
#[derive(Clone, Debug, PartialEq)]
pub struct HostEvent {
    pub seq: u64,
    pub topic: String,
    pub payload: Value,
}

/// 订阅成功时返回的游标；只接收此后产生的事件。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostSubscription {
    pub id: u64,
    pub seq: u64,
}

/// 一次轮询的结果。
#[derive(Debug, Clone, PartialEq)]
pub enum Polled {
    /// 每个匹配 topic 最多一条最新事件，按 `seq` 升序。
    Events(Vec<HostEvent>),
    /// 订阅者落后于事件环；游标已跳到最新，订阅者应回源刷新全部 topic。
    Reset {
        seq: u64,
    },
    Empty,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubscribeError {
    EmptyTopics,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PublishError {
    EmptyTopic,
    InvalidPayload,
}

struct StoredEvent {
    event: HostEvent,
    bytes: usize,
}

struct SubscriptionState {
    topics: BTreeSet<String>,
    cursor: u64,
}

struct State {
    next_seq: u64,
    ring: VecDeque<StoredEvent>,
    ring_bytes: usize,
    subscriptions: BTreeMap<u64, SubscriptionState>,
}

/// 宿主进程内的事件总线。订阅只保留游标，不按订阅者复制队列；慢订阅者由
/// 有界环检测落后并返回 `Reset`，不阻塞发布方。
pub struct HostEventBus {
    inner: Mutex<State>,
    wake: Mutex<Option<Arc<Wake>>>,
    next_id: AtomicU64,
}

impl Default for HostEventBus {
    fn default() -> Self {
        Self::new()
    }
}

impl HostEventBus {
    pub fn new() -> Self {
        HostEventBus {
            inner: Mutex::new(State {
                next_seq: 0,
                ring: VecDeque::new(),
                ring_bytes: 0,
                subscriptions: BTreeMap::new(),
            }),
            wake: Mutex::new(None),
            next_id: AtomicU64::new(1),
        }
    }

    /// 绑定 daemon 的唤醒闩：发布事件后叫醒事件循环投递通知。
    pub fn set_wake(&self, wake: Arc<Wake>) {
        *self.wake.lock().unwrap_or_else(|error| error.into_inner()) = Some(wake);
    }

    /// 当前最新事件序号；订阅建立时以此作为起点，不补发历史。
    pub fn latest_seq(&self) -> u64 {
        self.lock().next_seq
    }

    /// 发布一条事件。payload 序列化后不得超过 16 KiB。
    pub fn publish(&self, topic: &str, payload: Value) -> Result<u64, PublishError> {
        if topic.trim().is_empty() {
            return Err(PublishError::EmptyTopic);
        }
        let payload_bytes = serde_json::to_vec(&payload)
            .map_err(|_| PublishError::InvalidPayload)?
            .len();
        if payload_bytes > HOST_EVENT_PAYLOAD_MAX_BYTES {
            return Err(PublishError::InvalidPayload);
        }
        let seq = {
            let mut state = self.lock();
            state.next_seq = state.next_seq.saturating_add(1);
            let seq = state.next_seq;
            let bytes = topic.len().saturating_add(payload_bytes);
            state.ring.push_back(StoredEvent {
                event: HostEvent {
                    seq,
                    topic: topic.to_string(),
                    payload,
                },
                bytes,
            });
            state.ring_bytes = state.ring_bytes.saturating_add(bytes);
            while state.ring.len() > HOST_EVENT_RING_EVENTS
                || state.ring_bytes > HOST_EVENT_RING_BYTES
            {
                let Some(expired) = state.ring.pop_front() else {
                    break;
                };
                state.ring_bytes = state.ring_bytes.saturating_sub(expired.bytes);
            }
            seq
        };
        let wake = self
            .wake
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        if let Some(wake) = wake {
            wake.notify();
        }
        Ok(seq)
    }

    /// 发布第一版唯一的宿主事件 `service.config_changed`。
    pub fn publish_service_config_changed(&self, service: &str) -> Result<u64, PublishError> {
        self.publish(SERVICE_CONFIG_CHANGED, json!({ "service": service }))
    }

    /// 发布插件启用状态变化事件；只作失效提示，订阅方需回读权威状态。
    pub fn publish_service_state_changed(
        &self,
        service: &str,
        enabled: bool,
    ) -> Result<u64, PublishError> {
        self.publish(
            SERVICE_STATE_CHANGED,
            json!({ "service": service, "enabled": enabled }),
        )
    }

    /// 登记一个实时订阅；返回当前游标，不补发历史事件。
    pub fn subscribe(&self, topics: &[String]) -> Result<HostSubscription, SubscribeError> {
        let mut set = BTreeSet::new();
        for topic in topics {
            if !topic.is_empty() {
                set.insert(topic.clone());
            }
        }
        if set.is_empty() {
            return Err(SubscribeError::EmptyTopics);
        }
        let mut state = self.lock();
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let seq = state.next_seq;
        state.subscriptions.insert(
            id,
            SubscriptionState {
                topics: set,
                cursor: seq,
            },
        );
        Ok(HostSubscription { id, seq })
    }

    pub fn unsubscribe(&self, id: u64) {
        self.lock().subscriptions.remove(&id);
    }

    /// 读取该订阅尚未投递的事件：每个 topic 只返回最新一条；落后于事件环时
    /// 返回 `Reset` 并把游标推进到最新序号。
    pub fn poll(&self, id: u64) -> Polled {
        let mut state = self.lock();
        let latest = state.next_seq;
        let front = state.ring.front().map(|stored| stored.event.seq);
        let Some((cursor, topics)) = state
            .subscriptions
            .get(&id)
            .map(|subscription| (subscription.cursor, subscription.topics.clone()))
        else {
            return Polled::Empty;
        };
        if latest <= cursor {
            return Polled::Empty;
        }
        let missed = match front {
            None => true,
            Some(front) => front > cursor.saturating_add(1),
        };
        if missed {
            if let Some(subscription) = state.subscriptions.get_mut(&id) {
                subscription.cursor = latest;
            }
            return Polled::Reset { seq: latest };
        }
        let mut latest_by_topic: BTreeMap<String, HostEvent> = BTreeMap::new();
        for stored in &state.ring {
            if stored.event.seq <= cursor {
                continue;
            }
            if topics.contains(&stored.event.topic) {
                latest_by_topic.insert(stored.event.topic.clone(), stored.event.clone());
            }
        }
        if let Some(subscription) = state.subscriptions.get_mut(&id) {
            subscription.cursor = latest;
        }
        if latest_by_topic.is_empty() {
            Polled::Empty
        } else {
            let mut events: Vec<HostEvent> = latest_by_topic.into_values().collect();
            events.sort_by_key(|event| event.seq);
            Polled::Events(events)
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.inner.lock().unwrap_or_else(|error| error.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn subscribe_is_live_only_and_poll_coalesces_per_topic() {
        let bus = HostEventBus::new();
        bus.publish("a", json!({"n": 0})).expect("publish old");
        let subscription = bus.subscribe(&["a".into(), "b".into()]).expect("subscribe");
        assert_eq!(subscription.seq, 1);
        assert_eq!(bus.poll(subscription.id), Polled::Empty);

        let first = bus.publish("a", json!({"n": 1})).expect("a1");
        let second = bus.publish("b", json!({"n": 2})).expect("b2");
        let latest = bus.publish("a", json!({"n": 3})).expect("a3");
        let Polled::Events(events) = bus.poll(subscription.id) else {
            panic!("expected events");
        };
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].seq, second);
        assert_eq!(events[0].topic, "b");
        assert_eq!(events[1].seq, latest);
        assert_eq!(events[1].topic, "a");
        assert_eq!(events[1].payload, json!({"n": 3}));
        let _ = first;
        assert_eq!(bus.poll(subscription.id), Polled::Empty);
    }

    #[test]
    fn poll_returns_reset_when_the_ring_dropped_unseen_events() {
        let bus = HostEventBus::new();
        let subscription = bus.subscribe(&["a".into()]).expect("subscribe");
        for index in 0..=HOST_EVENT_RING_EVENTS {
            bus.publish("a", json!({"n": index})).expect("publish");
        }
        let Polled::Reset { seq } = bus.poll(subscription.id) else {
            panic!("expected reset");
        };
        assert_eq!(seq, (HOST_EVENT_RING_EVENTS + 1) as u64);
        assert_eq!(bus.poll(subscription.id), Polled::Empty);
    }

    #[test]
    fn publish_rejects_empty_topic_and_oversized_payload() {
        let bus = HostEventBus::new();
        assert_eq!(bus.publish("", json!({})), Err(PublishError::EmptyTopic));
        let oversized = json!({ "text": "x".repeat(HOST_EVENT_PAYLOAD_MAX_BYTES) });
        assert_eq!(
            bus.publish("a", oversized),
            Err(PublishError::InvalidPayload)
        );
    }

    #[test]
    fn only_known_topics_are_open_to_plugin_subscriptions() {
        assert!(plugin_topic_allowed(SERVICE_CONFIG_CHANGED));
        assert!(plugin_topic_allowed(SERVICE_STATE_CHANGED));
        assert!(plugin_topic_allowed(SERVICE_FLOW_RUN_CHANGED));
        assert!(plugin_topic_allowed(SERVICE_FLOW_RUN_PROGRESS));
        assert!(!plugin_topic_allowed("service.unknown_changed"));
        assert!(plugin_topic_allowed("agent.approval.requested"));
        assert!(!plugin_topic_allowed("not a topic"));
        assert!(plugin_topic_publishable(
            "agent",
            "agent.approval.requested"
        ));
        assert!(!plugin_topic_publishable(
            "agent",
            "webxui.approval.requested"
        ));
        assert!(!plugin_topic_publishable("agent", "service.config_changed"));
    }

    #[test]
    fn state_changed_publishes_service_and_enabled() {
        let bus = HostEventBus::new();
        let subscription = bus
            .subscribe(&[SERVICE_STATE_CHANGED.to_string()])
            .expect("subscribe");
        bus.publish_service_state_changed("anydoc", false)
            .expect("publish");
        match bus.poll(subscription.id) {
            Polled::Events(events) => {
                assert_eq!(events.len(), 1);
                assert_eq!(events[0].topic, SERVICE_STATE_CHANGED);
                assert_eq!(events[0].payload, json!({"service": "anydoc", "enabled": false}));
            }
            other => panic!("expected event, got {other:?}"),
        }
    }
}
