//! `stats.log` 行的解析（ADR-0024）。
//!
//! 写侧在监督槽（`supervise::ops::slot::stats`），读侧是 `svc stats`。键名与
//! 行的主要形状只在这里出现一次：写侧的契约测试用同一个解析器回读自己产出的
//! 行，`svc stats` 也用它，避免读侧再写一套格式。`svc logs stats` 是原始日志
//! 读取，不经过这里。
//!
//! 一行是一条完整的日志行（ADR-0022）：`<时间> <级别> stats <消息>`，消息是
//! `<服务 id> key=value ...`。固定列之后是错误分桶（`err.<class>`、`err_other`）
//! 与能力分桶（`cap.<name>`、`cap_other`），解析时原样保留键名。

use std::collections::BTreeMap;

use super::log;

/// 统计行在来源列里的名字。
pub const SOURCE: &str = "stats";

/// 一行统计的解析结果。固定列按 ADR-0024 的顺序，未知的额外键进 [`Self::buckets`]。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    /// 服务 id（消息的第一个词）。
    pub service: String,
    pub calls: u64,
    pub errors: u64,
    pub in_flight: u64,
    pub sum_ms: u64,
    pub max_ms: u64,
    /// 计数窗口累计了多少秒。
    pub age_s: u64,
    /// 最后一次调用距今的秒数；`None` 表示窗口里还没有调用（行里写 `-`）。
    pub last_s_ago: Option<u64>,
    /// 固定列之外的键值：`err.<class>`、`err_other`、`cap.<name>`、`cap_other`。
    /// 键名保持日志里的原样，JSON 输出因此与日志键一一对应。
    pub buckets: BTreeMap<String, u64>,
}

impl Snapshot {
    /// 按固定的日志键名渲染一行（`svc stats --json` 用）。固定列不落进
    /// `buckets`，其余键原样展开。
    pub fn json(&self) -> serde_json::Value {
        let mut object = serde_json::Map::new();
        object.insert("service".to_string(), serde_json::json!(self.service));
        object.insert("calls".to_string(), serde_json::json!(self.calls));
        object.insert("errors".to_string(), serde_json::json!(self.errors));
        object.insert("in_flight".to_string(), serde_json::json!(self.in_flight));
        object.insert("sum_ms".to_string(), serde_json::json!(self.sum_ms));
        object.insert("max_ms".to_string(), serde_json::json!(self.max_ms));
        object.insert("age_s".to_string(), serde_json::json!(self.age_s));
        object.insert(
            "last_s_ago".to_string(),
            match self.last_s_ago {
                Some(seconds) => serde_json::json!(seconds),
                None => serde_json::Value::Null,
            },
        );
        for (key, value) in &self.buckets {
            object.insert(key.clone(), serde_json::json!(value));
        }
        serde_json::Value::Object(object)
    }
}

/// 解析一行 `stats.log`。不是统计行（别的来源、旧格式、缺固定列）时返回 `None`。
pub fn parse(line: &str) -> Option<Snapshot> {
    // 固定列布局：时间 24 字节、空格、级别 5 字节、空格、来源、空格、消息。
    if line.len() < 24 + 1 + 5 + 1 {
        return None;
    }
    // 时间与级别列由日志契约校验；这不是统计行就尽早退出。
    log::parse_level(line)?;
    let rest = line.get(31..)?;
    let (source, message) = rest.split_once(' ')?;
    if source != SOURCE {
        return None;
    }
    let mut fields = message.split_whitespace();
    let service = fields.next()?;
    if service.is_empty() {
        return None;
    }
    let mut calls = None;
    let mut errors = None;
    let mut in_flight = None;
    let mut sum_ms = None;
    let mut max_ms = None;
    let mut age_s = None;
    let mut last_s_ago = None;
    let mut buckets = BTreeMap::new();
    for token in fields {
        let (key, value) = token.split_once('=')?;
        if key == "last_s_ago" {
            last_s_ago = Some(if value == "-" {
                None
            } else {
                Some(value.parse().ok()?)
            });
            continue;
        }
        let value: u64 = value.parse().ok()?;
        // 六个固定列各出现一次；重复出现视为损坏的行，交给写侧修。
        let slot = match key {
            "calls" => &mut calls,
            "errors" => &mut errors,
            "in_flight" => &mut in_flight,
            "sum_ms" => &mut sum_ms,
            "max_ms" => &mut max_ms,
            "age_s" => &mut age_s,
            _ => {
                buckets.insert(key.to_string(), value);
                continue;
            }
        };
        if slot.replace(value).is_some() {
            return None;
        }
    }
    Some(Snapshot {
        service: service.to_string(),
        calls: calls?,
        errors: errors?,
        in_flight: in_flight?,
        sum_ms: sum_ms?,
        max_ms: max_ms?,
        age_s: age_s?,
        last_s_ago: last_s_ago?,
        buckets,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const LINE: &str = "2023-11-14T22:13:20.123Z INFO  stats demo calls=42 errors=3 in_flight=1 sum_ms=812 max_ms=120 age_s=3600 last_s_ago=12 err.timeout=2 err_other=1 cap.echo=40 cap_other=2";

    #[test]
    fn parses_every_fixed_column_and_keeps_the_bucket_keys() {
        let snapshot = parse(LINE).expect("a stats line");
        assert_eq!(snapshot.service, "demo");
        assert_eq!(snapshot.calls, 42);
        assert_eq!(snapshot.errors, 3);
        assert_eq!(snapshot.in_flight, 1);
        assert_eq!(snapshot.sum_ms, 812);
        assert_eq!(snapshot.max_ms, 120);
        assert_eq!(snapshot.age_s, 3600);
        assert_eq!(snapshot.last_s_ago, Some(12));
        assert_eq!(
            snapshot.buckets,
            BTreeMap::from([
                ("cap.echo".to_string(), 40),
                ("cap_other".to_string(), 2),
                ("err.timeout".to_string(), 2),
                ("err_other".to_string(), 1),
            ])
        );
    }

    #[test]
    fn a_window_without_calls_reads_last_s_ago_as_none() {
        let snapshot = parse(
            "2023-11-14T22:13:20.123Z INFO  stats demo calls=0 errors=0 in_flight=0 sum_ms=0 max_ms=0 age_s=0 last_s_ago=-",
        )
        .expect("a stats line");
        assert_eq!(snapshot.last_s_ago, None);
        assert!(snapshot.buckets.is_empty());
    }

    #[test]
    fn lines_from_another_source_or_another_shape_are_ignored() {
        for line in [
            "",
            "old format line",
            "2023-11-14T22:13:20.123Z INFO  svcd stats demo calls=0",
            // 缺固定列：消息只有服务 id。
            "2023-11-14T22:13:20.123Z INFO  stats demo",
            // 固定列重复。
            "2023-11-14T22:13:20.123Z INFO  stats demo calls=1 calls=2 errors=0 in_flight=0 sum_ms=0 max_ms=0 age_s=0 last_s_ago=-",
            // 数值不合法。
            "2023-11-14T22:13:20.123Z INFO  stats demo calls=x errors=0 in_flight=0 sum_ms=0 max_ms=0 age_s=0 last_s_ago=-",
        ] {
            assert!(parse(line).is_none(), "{line:?} must not parse");
        }
    }

    #[test]
    fn the_json_projection_uses_the_log_key_names() {
        let value = parse(LINE).expect("a stats line").json();
        assert_eq!(value["service"], "demo");
        assert_eq!(value["calls"], 42);
        assert_eq!(value["last_s_ago"], 12);
        assert_eq!(value["err.timeout"], 2);
        assert_eq!(value["err_other"], 1);
        assert!(value.get("buckets").is_none(), "{value:?}");
    }
}
