//! run 内的调用策略：timeout / retry / cache 的编译与执行辅助（P1-C）。
//!
//! 策略是节点的声明；能不能用取决于 run 起点解析出的 provider 声明（effect、
//! idempotent、stream），所以组合校验在解析之后、派发之前做，失败发生在任何
//! 副作用之前。

use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

use super::binding::ResolvedBinding;
use super::doc::{Effect, Policy};
use super::run::RunError;
use super::stream::StreamPolicy;

/// `retry` 落在非幂等写上：不自动重试，而且不静默降级。
pub const CLASS_RETRY_UNSAFE: &str = "policy_retry_unsafe";
/// `cache` 落在写上：写不能复用缓存。
pub const CLASS_CACHE_UNSAFE: &str = "policy_cache_unsafe";
/// `cache` 与 `stream` 同时声明。
pub const CLASS_CACHE_STREAM: &str = "policy_cache_stream";
/// `stream` 落在没有声明 stream 的 provider 上。
pub const CLASS_STREAM_UNSUPPORTED: &str = "policy_stream_unsupported";

/// 单条缓存值的上限；超过就不缓存（缓存永远是优化，不是正确性的一部分）。
pub const MAX_CACHE_VALUE_BYTES: usize = 1024 * 1024;

/// 引擎用的时钟。测试注入假时钟，生产用系统时钟。
pub trait Clock {
    fn now_ms(&self) -> u64;
    fn sleep(&self, ms: u64);
}

/// 系统时钟。backoff 在同步执行循环里就是线程睡眠；接事件循环归 P4。
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_millis() as u64)
            .unwrap_or(0)
    }

    fn sleep(&self, ms: u64) {
        if ms > 0 {
            std::thread::sleep(std::time::Duration::from_millis(ms));
        }
    }
}

/// 一个节点的有效策略。
#[derive(Clone, Debug, PartialEq)]
pub struct CompiledPolicy {
    /// 总派发次数（含第一次）；1 表示不重试。
    pub attempts: u32,
    /// 两次派发之间的等待。
    pub backoff_ms: u64,
    /// 每次派发的协作式 deadline。
    pub timeout_ms: Option<u64>,
    pub cache: Option<CachePlan>,
    pub stream: Option<StreamPolicy>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CachePlan {
    /// `None` 表示这条 run 内不过期。
    pub ttl_ms: Option<u64>,
}

/// 把 IR 声明编译成有效策略，并拒绝与 provider 契约冲突的组合。
pub fn compile(policy: &Policy, target: &ResolvedBinding) -> Result<CompiledPolicy, RunError> {
    let attempts = policy
        .retry
        .map(|retry| u32::from(retry.attempts.unwrap_or(1)).max(1))
        .unwrap_or(1);
    if attempts > 1 && !target.retry_safe() {
        return Err(RunError {
            class: CLASS_RETRY_UNSAFE.into(),
            detail: format!(
                "provider {} 是非幂等写，不能自动重试（attempts = {attempts}）",
                target.provider
            ),
        });
    }
    let backoff_ms = policy.retry.and_then(|retry| retry.backoff_ms).unwrap_or(0);
    let stream = match &policy.stream {
        None => None,
        Some(value) => {
            if !target.stream {
                return Err(RunError {
                    class: CLASS_STREAM_UNSUPPORTED.into(),
                    detail: format!(
                        "provider {} 没有声明 stream，不能声明 stream 策略",
                        target.provider
                    ),
                });
            }
            Some(StreamPolicy::parse(value)?)
        }
    };
    let cache = match policy.cache.as_ref() {
        None => None,
        Some(cache) => {
            if target.effect == Effect::Write {
                return Err(RunError {
                    class: CLASS_CACHE_UNSAFE.into(),
                    detail: format!("provider {} 是写能力，不能缓存", target.provider),
                });
            }
            if stream.is_some() {
                return Err(RunError {
                    class: CLASS_CACHE_STREAM.into(),
                    detail: "cache 与 stream 不能同时声明".into(),
                });
            }
            Some(CachePlan {
                ttl_ms: cache.ttl_ms,
            })
        }
    };
    Ok(CompiledPolicy {
        attempts,
        backoff_ms,
        timeout_ms: policy.timeout_secs.map(|secs| secs.saturating_mul(1000)),
        cache,
        stream,
    })
}

/// run 内缓存。只活在一次 `engine::run` 调用里；进程重启后从空开始——缓存
/// 是派生数据，journal 里的节点结果才是事实。
#[derive(Default)]
pub struct CallCache {
    entries: BTreeMap<String, CacheEntry>,
}

struct CacheEntry {
    value: Value,
    expires_at_ms: Option<u64>,
}

impl CallCache {
    pub fn new() -> CallCache {
        CallCache::default()
    }

    pub fn get(&mut self, key: &str, now_ms: u64) -> Option<Value> {
        let entry = self.entries.get(key)?;
        if entry
            .expires_at_ms
            .is_some_and(|deadline| now_ms >= deadline)
        {
            self.entries.remove(key);
            return None;
        }
        Some(entry.value.clone())
    }

    pub fn put(&mut self, key: String, value: Value, now_ms: u64, plan: CachePlan) {
        let size = serde_json::to_vec(&value)
            .map(|bytes| bytes.len())
            .unwrap_or(usize::MAX);
        if size > MAX_CACHE_VALUE_BYTES {
            return;
        }
        let expires_at_ms = plan.ttl_ms.map(|ttl| now_ms.saturating_add(ttl));
        self.entries.insert(
            key,
            CacheEntry {
                value,
                expires_at_ms,
            },
        );
    }
}

/// 缓存 key：provider + 版本 + 规范化后的输入。对象键排序，保证同一输入
/// 在两次序列化里得到同一个 key。
pub fn cache_key(target: &ResolvedBinding, input: &Value) -> String {
    let mut key = String::with_capacity(64);
    key.push_str(&target.provider);
    key.push('\u{1f}');
    key.push_str(&target.version);
    key.push('\u{1f}');
    canonical_json(input, &mut key);
    key
}

fn canonical_json(value: &Value, out: &mut String) {
    match value {
        Value::Object(map) => {
            out.push('{');
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            for (index, key) in keys.into_iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                out.push_str(&Value::String(key.clone()).to_string());
                out.push(':');
                canonical_json(&map[key], out);
            }
            out.push('}');
        }
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                canonical_json(item, out);
            }
            out.push(']');
        }
        scalar => out.push_str(&scalar.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flow::binding::ResolvedBinding;
    use crate::flow::doc::{CachePolicy, RetryPolicy};
    use serde_json::json;

    fn read() -> ResolvedBinding {
        resolved(Effect::Read, true, false)
    }

    fn resolved(effect: Effect, idempotent: bool, stream: bool) -> ResolvedBinding {
        ResolvedBinding {
            provider: "test:echo".into(),
            version: "1.0.0".into(),
            effect,
            idempotent,
            stream,
        }
    }

    fn policy() -> Policy {
        Policy::default()
    }

    #[test]
    fn a_plain_policy_is_one_attempt() {
        let compiled = compile(&policy(), &read()).expect("policy");
        assert_eq!(compiled.attempts, 1);
        assert_eq!(compiled.backoff_ms, 0);
        assert_eq!(compiled.timeout_ms, None);
        assert!(compiled.cache.is_none());
        assert!(compiled.stream.is_none());
    }

    #[test]
    fn retry_attempts_and_backoff_are_compiled() {
        let mut policy = policy();
        policy.retry = Some(RetryPolicy {
            attempts: Some(3),
            backoff_ms: Some(250),
        });
        policy.timeout_secs = Some(2);
        let compiled = compile(&policy, &read()).expect("policy");
        assert_eq!(compiled.attempts, 3);
        assert_eq!(compiled.backoff_ms, 250);
        assert_eq!(compiled.timeout_ms, Some(2000));
    }

    #[test]
    fn retrying_a_non_idempotent_write_is_rejected() {
        let mut policy = policy();
        policy.retry = Some(RetryPolicy {
            attempts: Some(2),
            backoff_ms: None,
        });
        let error = compile(&policy, &resolved(Effect::Write, false, false)).expect_err("unsafe");
        assert_eq!(error.class, CLASS_RETRY_UNSAFE);
    }

    #[test]
    fn attempts_of_one_is_not_a_retry_and_is_allowed_on_writes() {
        let mut policy = policy();
        policy.retry = Some(RetryPolicy {
            attempts: Some(1),
            backoff_ms: None,
        });
        let compiled = compile(&policy, &resolved(Effect::Write, false, false)).expect("policy");
        assert_eq!(compiled.attempts, 1);
    }

    #[test]
    fn caching_a_write_is_rejected() {
        let mut policy = policy();
        policy.cache = Some(CachePolicy { ttl_ms: None });
        let error = compile(&policy, &resolved(Effect::Write, true, false)).expect_err("cache");
        assert_eq!(error.class, CLASS_CACHE_UNSAFE);
    }

    #[test]
    fn cache_and_stream_together_are_rejected() {
        let mut policy = policy();
        policy.cache = Some(CachePolicy { ttl_ms: None });
        policy.stream = Some(json!({"mode": "collect"}));
        let error = compile(&policy, &resolved(Effect::Read, true, true)).expect_err("both");
        assert_eq!(error.class, CLASS_CACHE_STREAM);
    }

    #[test]
    fn stream_needs_a_provider_that_declares_it() {
        let mut policy = policy();
        policy.stream = Some(json!({"mode": "collect"}));
        let error = compile(&policy, &resolved(Effect::Read, true, false)).expect_err("stream");
        assert_eq!(error.class, CLASS_STREAM_UNSUPPORTED);
    }

    #[test]
    fn the_cache_key_ignores_object_key_order_but_tracks_the_provider() {
        let target = read();
        let first = json!({"a": 1, "b": {"c": 2, "d": 3}});
        let second = json!({"b": {"d": 3, "c": 2}, "a": 1});
        assert_eq!(cache_key(&target, &first), cache_key(&target, &second));
        let mut other = target.clone();
        other.provider = "test:other".into();
        assert_ne!(cache_key(&target, &first), cache_key(&other, &first));
    }

    #[test]
    fn a_cached_value_expires_at_its_deadline() {
        let mut cache = CallCache::new();
        cache.put(
            "k".into(),
            json!({"ok": true}),
            1000,
            CachePlan { ttl_ms: Some(100) },
        );
        assert_eq!(cache.get("k", 1099), Some(json!({"ok": true})));
        assert_eq!(cache.get("k", 1100), None);
        // 过期条目被删掉，而不是一直留在表里。
        assert_eq!(cache.get("k", 1100), None);
    }

    #[test]
    fn oversized_values_are_not_cached() {
        let mut cache = CallCache::new();
        let value = Value::String("x".repeat(MAX_CACHE_VALUE_BYTES + 1));
        cache.put("k".into(), value, 0, CachePlan { ttl_ms: None });
        assert_eq!(cache.get("k", 0), None);
    }
}
