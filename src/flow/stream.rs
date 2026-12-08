//! `policy.stream`：把一次调用期间的 data 块折成一个值（P1-C）。
//!
//! 形状沿用 v1 的 `stream`：默认 `collect` 收成数组；`fold` 用 `acc` / `chunk`
//! 两个表达式归约。声明了 `stream` 时 provider 的最终回复被折叠值取代，再走
//! 节点的 `out` 映射；每次 attempt 重新开始，超时/失败丢弃累加值。
//!
//! 事件通道本身不改变完成语义（ADR-0013）：这里只折叠，不把块写进 journal。

use std::collections::BTreeMap;

use serde_json::Value;

use super::expr::{self, Expr, Scope};
use super::run::RunError;

/// `stream` 声明本身不合法（加载期应已拒绝，运行期再兜一次）。
pub const CLASS_INVALID: &str = "policy_stream_invalid";
/// collect 条数 / 字节超限，或 fold 累加值超限；确定性失败，不重试。
pub const CLASS_OVERFLOW: &str = "stream_overflow";
/// fold 表达式求值失败；确定性失败，不重试。
pub const CLASS_FOLD: &str = "stream_fold";

const DEFAULT_MAX_EVENTS: usize = 4096;
const MAX_MAX_EVENTS: usize = 65536;
const DEFAULT_MAX_BYTES: usize = 1024 * 1024;
const MAX_VALUE_BYTES: usize = 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Collect,
    Fold,
}

/// 解析后的 `stream` 策略。
#[derive(Clone, Debug, PartialEq)]
pub struct StreamPolicy {
    mode: Mode,
    max_events: usize,
    max_bytes: usize,
    fold: Option<Fold>,
}

#[derive(Clone, Debug, PartialEq)]
struct Fold {
    acc: Expr,
    chunk: Expr,
}

impl StreamPolicy {
    /// 解析并校验 `stream` 对象。`Ok` 之前不接受任何未识别字段。
    pub fn parse(value: &Value) -> Result<StreamPolicy, RunError> {
        let Some(object) = value.as_object() else {
            return Err(invalid("stream 必须是对象"));
        };
        for key in object.keys() {
            if !matches!(key.as_str(), "mode" | "max_events" | "max_bytes" | "fold") {
                return Err(invalid(format!("stream 不认识的字段 {key:?}")));
            }
        }
        let mode = match object.get("mode") {
            None => "collect",
            Some(Value::String(mode)) => match mode.as_str() {
                "collect" => "collect",
                "fold" => "fold",
                other => {
                    return Err(invalid(format!(
                        "stream.mode 只能是 collect/fold，收到 {other:?}"
                    )))
                }
            },
            Some(_) => return Err(invalid("stream.mode 必须是字符串")),
        };
        if mode == "collect" {
            if object.contains_key("fold") {
                return Err(invalid("collect 不接受 fold"));
            }
            return Ok(StreamPolicy {
                mode: Mode::Collect,
                max_events: number(object, "max_events", DEFAULT_MAX_EVENTS, 1, MAX_MAX_EVENTS)?,
                max_bytes: number(object, "max_bytes", DEFAULT_MAX_BYTES, 1, MAX_VALUE_BYTES)?,
                fold: None,
            });
        }
        if object.contains_key("max_events") || object.contains_key("max_bytes") {
            return Err(invalid("fold 不接受 max_events / max_bytes"));
        }
        let Some(fold) = object.get("fold") else {
            return Err(invalid("mode: fold 需要 fold.acc 与 fold.chunk"));
        };
        let Some(fold) = fold.as_object() else {
            return Err(invalid("stream.fold 必须是对象"));
        };
        for key in fold.keys() {
            if !matches!(key.as_str(), "acc" | "chunk") {
                return Err(invalid(format!("stream.fold 不认识的字段 {key:?}")));
            }
        }
        let acc = fold
            .get("acc")
            .ok_or_else(|| invalid("fold 缺少 acc"))
            .and_then(|value| expr(value).map_err(|error| invalid(error.detail)))?;
        let chunk = fold
            .get("chunk")
            .ok_or_else(|| invalid("fold 缺少 chunk"))
            .and_then(|value| expr(value).map_err(|error| invalid(error.detail)))?;
        Ok(StreamPolicy {
            mode: Mode::Fold,
            max_events: 0,
            max_bytes: 0,
            fold: Some(Fold { acc, chunk }),
        })
    }

    /// 每次 attempt 一个新的收集器；上一次 attempt 的累加值不继承。
    pub fn collector(&self) -> Collector<'_> {
        Collector {
            policy: self,
            items: Vec::new(),
            bytes: 2,
            acc: None,
        }
    }
}

fn expr(value: &Value) -> Result<Expr, expr::ExprError> {
    Expr::parse(value)
}

fn number(
    object: &serde_json::Map<String, Value>,
    key: &str,
    default: usize,
    min: usize,
    max: usize,
) -> Result<usize, RunError> {
    let Some(value) = object.get(key) else {
        return Ok(default);
    };
    let Some(number) = value.as_u64() else {
        return Err(invalid(format!("stream.{key} 必须是正整数")));
    };
    let number = usize::try_from(number).unwrap_or(usize::MAX);
    if number < min || number > max {
        return Err(invalid(format!("stream.{key} 必须在 {min}..={max}")));
    }
    Ok(number)
}

fn invalid(detail: impl Into<String>) -> RunError {
    RunError {
        class: CLASS_INVALID.into(),
        detail: detail.into(),
    }
}

/// 一次 attempt 的块收集器。
pub struct Collector<'a> {
    policy: &'a StreamPolicy,
    items: Vec<Value>,
    /// 数组序列化后的字节数（含方括号与逗号）；空数组是 2。
    bytes: usize,
    acc: Option<Value>,
}

impl Collector<'_> {
    /// 收到一个 data 块。返回错误时 provider 必须中止并原样失败。
    pub fn push(&mut self, chunk: Value) -> Result<(), RunError> {
        match self.policy.mode {
            Mode::Collect => {
                if self.items.len() + 1 > self.policy.max_events {
                    return Err(RunError {
                        class: CLASS_OVERFLOW.into(),
                        detail: format!("collect 超过 {} 个块", self.policy.max_events),
                    });
                }
                let size = serde_json::to_vec(&chunk)
                    .map_err(|error| invalid(format!("块无法序列化：{error}")))?
                    .len();
                let separator = if self.items.is_empty() { 0 } else { 1 };
                self.items.push(chunk);
                self.bytes += size + separator;
                if self.bytes > self.policy.max_bytes {
                    return Err(RunError {
                        class: CLASS_OVERFLOW.into(),
                        detail: format!("collect 超过 {} 字节", self.policy.max_bytes),
                    });
                }
                Ok(())
            }
            Mode::Fold => self.fold(chunk),
        }
    }

    fn fold(&mut self, chunk: Value) -> Result<(), RunError> {
        let fold = self
            .policy
            .fold
            .as_ref()
            .expect("Mode::Fold 一定有 fold 表达式");
        let mapped = self.evaluate(&fold.chunk, Some(&chunk))?;
        let next = self.evaluate(&fold.acc, Some(&mapped))?;
        let size = serde_json::to_vec(&next)
            .map_err(|error| invalid(format!("fold acc 无法序列化：{error}")))?
            .len();
        if size > MAX_VALUE_BYTES {
            return Err(RunError {
                class: CLASS_OVERFLOW.into(),
                detail: format!("fold acc 超过 {MAX_VALUE_BYTES} 字节"),
            });
        }
        self.acc = Some(next);
        Ok(())
    }

    fn evaluate(&self, expression: &Expr, chunk: Option<&Value>) -> Result<Value, RunError> {
        let null = Value::Null;
        let consts = BTreeMap::new();
        let nodes = BTreeMap::new();
        let scope = Scope {
            input: &null,
            params: &null,
            consts: &consts,
            nodes: &nodes,
            reply: None,
            acc: self.acc.as_ref(),
            chunk,
        };
        expr::eval(expression, &scope).map_err(|error| RunError {
            class: CLASS_FOLD.into(),
            detail: error.detail,
        })
    }

    /// 折叠结果：collect 是数组（空流 `[]`），fold 是累加值（空流 `null`）。
    pub fn finish(self) -> Value {
        match self.policy.mode {
            Mode::Collect => Value::Array(self.items),
            Mode::Fold => self.acc.unwrap_or(Value::Null),
        }
    }
}

/// provider 的 data sink 接在收集器上的适配层；记住第一个收集错误，
/// 让引擎在 provider 忽略 sink 错误返回成功时仍然按确定性失败处理。
pub struct StreamSink<'a> {
    collector: Collector<'a>,
    error: Option<RunError>,
}

impl<'a> StreamSink<'a> {
    pub fn new(policy: &'a StreamPolicy) -> StreamSink<'a> {
        StreamSink {
            collector: policy.collector(),
            error: None,
        }
    }

    pub fn push(&mut self, chunk: Value) -> Result<(), RunError> {
        match self.collector.push(chunk) {
            Ok(()) => Ok(()),
            Err(error) => {
                if self.error.is_none() {
                    self.error = Some(error.clone());
                }
                Err(error)
            }
        }
    }

    pub fn error(&self) -> Option<&RunError> {
        self.error.as_ref()
    }

    pub fn finish(self) -> Value {
        self.collector.finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn collect(stream: Value) -> StreamPolicy {
        StreamPolicy::parse(&stream).expect("stream")
    }

    #[test]
    fn an_empty_stream_object_means_bounded_collect() {
        let policy = collect(json!({}));
        assert_eq!(policy.mode, Mode::Collect);
        assert_eq!(policy.max_events, DEFAULT_MAX_EVENTS);
        assert_eq!(policy.max_bytes, DEFAULT_MAX_BYTES);
    }

    #[test]
    fn unknown_stream_fields_are_rejected() {
        let error =
            StreamPolicy::parse(&json!({"mode": "collect", "drop": true})).expect_err("unknown");
        assert_eq!(error.class, CLASS_INVALID);
    }

    #[test]
    fn collect_gathers_chunks_into_an_array() {
        let policy = collect(json!({}));
        let mut collector = policy.collector();
        collector.push(json!(1)).expect("1");
        collector.push(json!({"v": 2})).expect("2");
        assert_eq!(collector.finish(), json!([1, {"v": 2}]));
    }

    #[test]
    fn collect_stops_at_the_event_limit() {
        let policy = collect(json!({"max_events": 2}));
        let mut collector = policy.collector();
        collector.push(json!(1)).expect("1");
        collector.push(json!(2)).expect("2");
        let error = collector.push(json!(3)).expect_err("overflow");
        assert_eq!(error.class, CLASS_OVERFLOW);
    }

    #[test]
    fn collect_stops_at_the_byte_limit() {
        let policy = collect(json!({"max_bytes": 10}));
        let mut collector = policy.collector();
        let error = collector
            .push(json!("0123456789"))
            .expect_err("byte overflow");
        assert_eq!(error.class, CLASS_OVERFLOW);
    }

    #[test]
    fn fold_sums_the_mapped_chunks() {
        let policy = collect(json!({
            "mode": "fold",
            "fold": {
                "chunk": {"$from": "/chunk/v"},
                "acc": {"$add": [{"$default": [{"$from": "/acc"}, 0]}, {"$from": "/chunk"}]}
            }
        }));
        let mut collector = policy.collector();
        collector.push(json!({"v": 2})).expect("2");
        collector.push(json!({"v": 3})).expect("3");
        assert_eq!(collector.finish(), json!(5));
    }

    #[test]
    fn an_empty_fold_is_null() {
        let policy = collect(json!({
            "mode": "fold",
            "fold": {"chunk": {"$from": "/chunk"}, "acc": {"$from": "/chunk"}}
        }));
        assert_eq!(policy.collector().finish(), Value::Null);
    }

    #[test]
    fn a_bad_fold_expression_is_a_deterministic_failure() {
        let policy = collect(json!({
            "mode": "fold",
            "fold": {"chunk": {"$from": "/input/x"}, "acc": {"$from": "/acc"}}
        }));
        let mut collector = policy.collector();
        let error = collector.push(json!(1)).expect_err("bad root");
        assert_eq!(error.class, CLASS_FOLD);
    }

    #[test]
    fn collect_rejects_fold_fields_and_fold_rejects_limits() {
        assert_eq!(
            StreamPolicy::parse(&json!({"mode": "collect", "fold": {}}))
                .expect_err("collect + fold")
                .class,
            CLASS_INVALID
        );
        assert_eq!(
            StreamPolicy::parse(&json!({
                "mode": "fold",
                "max_events": 10,
                "fold": {"chunk": {}, "acc": {}}
            }))
            .expect_err("fold + max")
            .class,
            CLASS_INVALID
        );
    }

    #[test]
    fn the_sink_remembers_the_first_collection_error() {
        let policy = collect(json!({"max_events": 1}));
        let mut sink = StreamSink::new(&policy);
        sink.push(json!(1)).expect("1");
        sink.push(json!(2)).expect_err("overflow");
        assert_eq!(sink.error().expect("error").class, CLASS_OVERFLOW);
    }
}
