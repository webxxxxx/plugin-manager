//! 宿主与插件事件适配器：校验插件桥的发布/订阅请求，并在事件循环里把事件
//! 推给插件。
//!
//! 事件总线本身在 [`crate::kernel::events`]；这里只处理插件桥的白名单、已知
//! 插件命名空间校验、进程身份校验、通知投递与溢出时的 reset。订阅随插件进程
//! 结束失效，新进程必须重新订阅。

use serde_json::{json, Value};

use crate::kernel::events::{
    plugin_topic_allowed, plugin_topic_publishable, Polled, PublishError, SubscribeError,
    SERVICE_CONFIG_CHANGED, SERVICE_FLOW_RUN_CHANGED, SERVICE_FLOW_RUN_PROGRESS,
    SERVICE_STATE_CHANGED,
};
use crate::kernel::failure::{Problem, ProblemError};
use crate::kernel::registry::Kind;
use crate::platform::clock::Clock;

use super::Daemon;

#[derive(Debug, Clone)]
pub(super) struct PluginEventSub {
    id: u64,
    pid: Option<u32>,
    since: Option<u64>,
    pending_reset: bool,
}

fn arguments_object<'a>(
    arguments: &'a Value,
    method: &str,
    allowed: &[&str],
) -> Result<&'a serde_json::Map<String, Value>, ProblemError> {
    let object = arguments
        .as_object()
        .ok_or_else(|| Problem::Invalid.error(format!("{method} arguments must be an object")))?;
    for key in object.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(Problem::Invalid.error(format!("unknown {method} argument: {key}")));
        }
    }
    Ok(object)
}

fn parse_subscribe_topics(arguments: &Value) -> Result<Vec<String>, ProblemError> {
    let object = arguments_object(arguments, "events_subscribe", &["topics"])?;
    let topics = object
        .get("topics")
        .and_then(Value::as_array)
        .ok_or_else(|| Problem::Invalid.error("events_subscribe requires topics array"))?;
    let mut parsed = Vec::new();
    for topic in topics {
        let topic = topic
            .as_str()
            .filter(|value| !value.is_empty())
            .ok_or_else(|| Problem::Invalid.error("topics must contain non-empty strings"))?;
        if !plugin_topic_allowed(topic) {
            return Err(Problem::Invalid.error(format!(
                "topic {topic:?} is not open to plugin subscriptions; use {SERVICE_CONFIG_CHANGED}, {SERVICE_STATE_CHANGED}, {SERVICE_FLOW_RUN_CHANGED}, {SERVICE_FLOW_RUN_PROGRESS} or <plugin>.<event>"
            )));
        }
        if !parsed.iter().any(|existing| existing == topic) {
            parsed.push(topic.to_string());
        }
    }
    if parsed.is_empty() {
        return Err(Problem::Invalid.error("events_subscribe requires at least one topic"));
    }
    Ok(parsed)
}

fn parse_publish_arguments(arguments: &Value) -> Result<(String, Value), ProblemError> {
    let object = arguments_object(arguments, "events_publish", &["topic", "payload"])?;
    let topic = object
        .get("topic")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| Problem::Invalid.error("events_publish requires a non-empty topic"))?
        .to_string();
    let payload = object.get("payload").cloned().unwrap_or(Value::Null);
    Ok((topic, payload))
}

impl Daemon {
    /// 订阅白名单里除宿主配置事件外，只接受已安装插件自己的命名空间。
    fn known_plugin_namespaces(&self, topics: &[String]) -> Result<(), ProblemError> {
        for topic in topics.iter().filter(|topic| {
            *topic != SERVICE_CONFIG_CHANGED
                && *topic != SERVICE_STATE_CHANGED
                && *topic != SERVICE_FLOW_RUN_CHANGED
                && *topic != SERVICE_FLOW_RUN_PROGRESS
        }) {
            let namespace = topic.split_once('.').map(|(namespace, _)| namespace);
            let known = namespace.is_some_and(|namespace| {
                self.host
                    .registry
                    .get(namespace)
                    .is_some_and(|service| service.kind == Kind::Plugin)
            });
            if !known {
                return Err(Problem::Invalid.error(format!(
                    "topic {topic:?} is not under a known plugin namespace"
                )));
            }
        }
        Ok(())
    }

    pub(super) fn host_events_publish(
        &mut self,
        plugin: &str,
        arguments: &Value,
    ) -> Result<Value, ProblemError> {
        let (topic, payload) = parse_publish_arguments(arguments)?;
        if !plugin_topic_publishable(plugin, &topic) {
            return Err(Problem::Invalid.error(format!(
                "plugin {plugin} may only publish topics under {plugin}.*; got {topic:?}"
            )));
        }
        let seq = self
            .host_events
            .publish(&topic, payload)
            .map_err(|error| match error {
                PublishError::EmptyTopic => Problem::Invalid.error("topic must not be empty"),
                PublishError::InvalidPayload => {
                    Problem::Invalid.error("payload must serialize to at most 16 KiB")
                }
            })?;
        Ok(json!({ "seq": seq }))
    }

    pub(super) fn host_events_subscribe(
        &mut self,
        clock: &Clock,
        plugin: &str,
        arguments: &Value,
    ) -> Result<Value, ProblemError> {
        let topics = parse_subscribe_topics(arguments)?;
        self.known_plugin_namespaces(&topics)?;
        let now = clock.now();
        let Some(status) = self.host.status_for_id(plugin, now) else {
            return Err(Problem::Invalid.error(format!("plugin {plugin} is not a managed service")));
        };
        if !self.host.is_live(plugin, now) {
            return Err(Problem::Invalid.error(format!(
                "plugin {plugin} must be running to subscribe to host events"
            )));
        }
        if let Some(old) = self.plugin_event_subs.remove(plugin) {
            self.host_events.unsubscribe(old.id);
        }
        let subscription = self
            .host_events
            .subscribe(&topics)
            .map_err(|error| match error {
                SubscribeError::EmptyTopics => {
                    Problem::Invalid.error("events_subscribe requires at least one topic")
                }
            })?;
        self.plugin_event_subs.insert(
            plugin.to_string(),
            PluginEventSub {
                id: subscription.id,
                pid: status.summary.pid,
                since: status.summary.since,
                pending_reset: false,
            },
        );
        Ok(json!({ "seq": subscription.seq }))
    }

    pub(super) fn host_events_unsubscribe(
        &mut self,
        plugin: &str,
        arguments: &Value,
    ) -> Result<Value, ProblemError> {
        let empty = arguments
            .as_object()
            .is_some_and(|object| object.is_empty());
        if !empty {
            return Err(
                Problem::Invalid.error("events_unsubscribe arguments must be an empty object")
            );
        }
        if let Some(subscription) = self.plugin_event_subs.remove(plugin) {
            self.host_events.unsubscribe(subscription.id);
        }
        Ok(json!({ "ok": true }))
    }

    /// 事件循环每次醒来时调用：清理已停止/已重启插件的订阅，把新事件排进
    /// 对应插件的通知队列。返回是否排入了通知（调用方随后 pump 一次）。
    pub(super) fn dispatch_host_events(&mut self, now: crate::platform::clock::Now) -> bool {
        let plugins: Vec<String> = self.plugin_event_subs.keys().cloned().collect();
        let mut sent = false;
        for plugin in plugins {
            let alive = self
                .plugin_event_subs
                .get(&plugin)
                .is_some_and(|subscription| {
                    self.host.is_live(&plugin, now)
                        && self.host.status_for_id(&plugin, now).is_some_and(|status| {
                            status.summary.pid == subscription.pid
                                && status.summary.since == subscription.since
                        })
                });
            if !alive {
                if let Some(subscription) = self.plugin_event_subs.remove(&plugin) {
                    self.host_events.unsubscribe(subscription.id);
                }
                continue;
            }
            let (id, pending_reset) = {
                let subscription = &self.plugin_event_subs[&plugin];
                (subscription.id, subscription.pending_reset)
            };
            if pending_reset {
                if self.host.notify_plugin(
                    &plugin,
                    "notifications/host_event_reset",
                    json!({ "seq": self.host_events.latest_seq() }),
                ) {
                    if let Some(subscription) = self.plugin_event_subs.get_mut(&plugin) {
                        subscription.pending_reset = false;
                    }
                    sent = true;
                }
                continue;
            }
            match self.host_events.poll(id) {
                Polled::Empty => {}
                Polled::Reset { seq } => {
                    if self.host.notify_plugin(
                        &plugin,
                        "notifications/host_event_reset",
                        json!({ "seq": seq }),
                    ) {
                        sent = true;
                    } else if let Some(subscription) = self.plugin_event_subs.get_mut(&plugin) {
                        subscription.pending_reset = true;
                    }
                }
                Polled::Events(events) => {
                    let mut failed = false;
                    for event in events {
                        let params = json!({
                            "seq": event.seq,
                            "topic": event.topic,
                            "payload": event.payload,
                        });
                        if !self
                            .host
                            .notify_plugin(&plugin, "notifications/host_event", params)
                        {
                            failed = true;
                            break;
                        }
                        sent = true;
                    }
                    if failed {
                        if let Some(subscription) = self.plugin_event_subs.get_mut(&plugin) {
                            subscription.pending_reset = true;
                        }
                    }
                }
            }
        }
        sent
    }
}
