//! v4 触发器（P4，#726）：`interface.triggers` 的加载期解析与调度计划。
//!
//! 两种 kind：
//! - `schedule`：`cron` 是 6 段表达式（秒 分 时 日 月 周），`tz` 是固定偏移
//!   `+HH:MM` / `-HH:MM`（缺省 UTC）。没有 IANA 时区与 DST，所以“下一次触发”
//!   是 epoch 毫秒上的纯函数。
//! - `interval`：`every_secs`（1..=604800，一周）是周期；不声明 `tz` / `cron`，
//!   下一次从触发时刻起算，不补停机期间错过的次数。
//!
//! cron 解析器是系统级能力（`platform::cron`），v1 与 v4 共用同一份；v4 的调度
//! 计划（cron + 固定周期）放在 `platform::schedule`。这个模块只做静态换算：
//! daemon 的 `FlowRuntime` 每 30 秒（或定义保存/删除后）重扫文档，按
//! [`TriggerPlan::next_after`] 武装，到点起 run。加载期校验与调度共用 [`parse`]，
//! 两处对“什么是合法触发器”不会漂移。

use crate::platform::schedule::{self, Schedule};

use super::doc::{FlowDoc, Trigger};

/// 一条可供调度的 trigger。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TriggerPlan {
    pub id: String,
    schedule: Schedule,
}

/// trigger 无法变成调度计划的原因；加载期校验按变体投影成 issue code。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// `kind` 不是 `schedule` / `interval`。
    Kind(String),
    /// `schedule` 的 `cron` / `tz` 解析失败、缺少 cron，或带了 interval 字段。
    Cron(String),
    /// `interval` 的 `every_secs` 缺失、为 0 或超过 604800，声明了 `tz`，或同时
    /// 声明了 `cron`。
    Interval(String),
}

impl TriggerPlan {
    /// IR 里声明的 kind（`schedule` / `interval`）；写进 `run.queued.trigger`。
    pub fn kind(&self) -> &'static str {
        self.schedule.kind()
    }

    /// 严格晚于 `now_ms` 的下一次触发（epoch 毫秒）。
    ///
    /// - `schedule`：cron 的最小粒度是秒，返回值总是整秒；
    /// - `interval`：从 `now_ms` 起算一个完整周期，不与整秒对齐。
    pub fn next_after(&self, now_ms: u64) -> Option<u64> {
        self.schedule.next_after_ms(now_ms)
    }
}

/// 解析并校验一条 trigger。
pub fn parse(trigger: &Trigger) -> Result<TriggerPlan, Error> {
    let schedule = match trigger.kind.as_str() {
        "schedule" => parse_schedule(trigger)?,
        "interval" => parse_interval(trigger)?,
        _ => {
            return Err(Error::Kind(format!(
                "触发器 {} 的 kind {:?} 不支持：v4 只认 schedule / interval",
                trigger.id, trigger.kind
            )))
        }
    };
    Ok(TriggerPlan {
        id: trigger.id.clone(),
        schedule,
    })
}

fn parse_schedule(trigger: &Trigger) -> Result<Schedule, Error> {
    if trigger.every_secs.is_some() {
        return Err(Error::Cron(format!(
            "schedule 触发器 {} 不能声明 every_secs",
            trigger.id
        )));
    }
    let Some(expr) = trigger.cron.as_deref() else {
        return Err(Error::Cron(format!(
            "schedule 触发器 {} 缺少 cron",
            trigger.id
        )));
    };
    // 八年窗口内一次都不匹配的表达式（例如 2 月 30 日）在 platform 的
    // `cron_schedule` 里就拒绝，否则它只会安静地永远不触发。
    schedule::cron_schedule(expr, trigger.tz.as_deref()).map_err(|detail| {
        Error::Cron(format!(
            "schedule 触发器 {} 的 cron 不合法：{detail}",
            trigger.id
        ))
    })
}

fn parse_interval(trigger: &Trigger) -> Result<Schedule, Error> {
    if trigger.cron.is_some() {
        return Err(Error::Interval(format!(
            "interval 触发器 {} 不能同时声明 cron",
            trigger.id
        )));
    }
    // `tz` 只属于 schedule 的 cron 墙钟；interval 按 epoch 起算一个完整周期，
    // 没有墙钟可偏移，声明了就是写错模型，直接拒绝。
    if trigger.tz.is_some() {
        return Err(Error::Interval(format!(
            "interval 触发器 {} 不能声明 tz（tz 只用于 schedule）",
            trigger.id
        )));
    }
    let Some(secs) = trigger.every_secs else {
        return Err(Error::Interval(format!(
            "interval 触发器 {} 缺少 every_secs",
            trigger.id
        )));
    };
    schedule::every(secs)
        .map_err(|detail| Error::Interval(format!("interval 触发器 {}：{detail}", trigger.id)))
}

/// 文档里所有可调度的 trigger。非法条目由加载期校验拒绝；这里跳过它们，
/// 调度器不猜一个解析不了的计划。
pub fn plan(doc: &FlowDoc) -> Vec<TriggerPlan> {
    doc.interface
        .triggers
        .iter()
        .filter_map(|trigger| parse(trigger).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::flow::validate;

    /// 2024-01-01T00:00:00Z；固定偏移用例都以它为锚。
    const NEW_YEAR_2024_MS: u64 = 1_704_067_200_000;

    fn doc(triggers: Vec<Trigger>) -> FlowDoc {
        let mut doc = validate::parse(json!({
            "ir": "flow/2.0",
            "id": "trigger",
            "version": "1.0.0",
            "contract": {},
            "interface": {},
            "graph": {
                "nodes": [{"id": "v", "kind": "value", "out": {}}],
                "edges": []
            }
        }))
        .expect("doc");
        doc.interface.triggers = triggers;
        doc
    }

    fn trigger(kind: &str, cron: Option<&str>, tz: Option<&str>) -> Trigger {
        Trigger {
            id: "tick".to_string(),
            kind: kind.to_string(),
            cron: cron.map(str::to_string),
            tz: tz.map(str::to_string),
            every_secs: None,
        }
    }

    fn interval(every_secs: Option<u64>, cron: Option<&str>) -> Trigger {
        Trigger {
            id: "poll".to_string(),
            kind: "interval".to_string(),
            cron: cron.map(str::to_string),
            tz: None,
            every_secs,
        }
    }

    #[test]
    fn a_schedule_trigger_plans_the_next_whole_second() {
        let doc = doc(vec![trigger("schedule", Some("*/1 * * * * *"), None)]);
        let plans = plan(&doc);
        assert_eq!(plans.len(), 1);
        assert_eq!(plans[0].id, "tick");
        assert_eq!(plans[0].kind(), "schedule");
        assert_eq!(
            plans[0].next_after(NEW_YEAR_2024_MS),
            Some(NEW_YEAR_2024_MS + 1000)
        );
    }

    #[test]
    fn a_fixed_offset_moves_the_wall_clock() {
        let doc = doc(vec![trigger(
            "schedule",
            Some("0 0 9 * * *"),
            Some("+08:00"),
        )]);
        let plans = plan(&doc);
        // 09:00 +08:00 是 01:00Z。
        assert_eq!(
            plans[0].next_after(NEW_YEAR_2024_MS),
            Some(NEW_YEAR_2024_MS + 3_600_000)
        );
    }

    #[test]
    fn an_interval_trigger_plans_one_period_from_now() {
        let doc = doc(vec![interval(Some(15), None)]);
        let plans = plan(&doc);
        assert_eq!(plans.len(), 1);
        assert_eq!(plans[0].kind(), "interval");
        assert_eq!(plans[0].next_after(1_000), Some(16_000));
        // 按触发时刻起算，不与整秒对齐。
        assert_eq!(plans[0].next_after(1_500), Some(16_500));
    }

    #[test]
    fn an_unknown_kind_is_refused() {
        let trigger = trigger("date", Some("*/1 * * * * *"), None);
        assert!(matches!(parse(&trigger), Err(Error::Kind(_))));
        assert!(plan(&doc(vec![trigger])).is_empty());
    }

    #[test]
    fn a_missing_or_broken_cron_is_refused() {
        for trigger in [
            trigger("schedule", None, None),
            trigger("schedule", Some("*/1 * * * *"), None),
            trigger("schedule", Some("not a cron"), None),
            trigger("schedule", Some("*/1 * * * * *"), Some("Asia/Shanghai")),
            trigger("schedule", Some("0 0 0 30 2 *"), None),
        ] {
            assert!(
                matches!(parse(&trigger), Err(Error::Cron(_))),
                "{trigger:?} must be rejected"
            );
            assert!(plan(&doc(vec![trigger])).is_empty());
        }
    }

    #[test]
    fn an_interval_trigger_needs_a_positive_period_and_no_cron() {
        for trigger in [
            interval(None, None),
            interval(Some(0), None),
            interval(Some(15), Some("*/1 * * * * *")),
        ] {
            assert!(
                matches!(parse(&trigger), Err(Error::Interval(_))),
                "{trigger:?} must be rejected"
            );
            assert!(plan(&doc(vec![trigger])).is_empty());
        }
    }

    #[test]
    fn an_interval_trigger_rejects_a_time_zone() {
        // `tz` 只描述 schedule 的 cron 墙钟；interval 按 epoch 走，带了就是写错。
        let mut trigger = interval(Some(15), None);
        trigger.tz = Some("+08:00".to_string());
        assert!(matches!(parse(&trigger), Err(Error::Interval(_))));
        assert!(plan(&doc(vec![trigger])).is_empty());
    }

    #[test]
    fn an_interval_trigger_is_capped_at_one_week_like_v1() {
        assert!(matches!(
            parse(&interval(Some(604_801), None)),
            Err(Error::Interval(_))
        ));
        // v1 的上限 604800 是合法值：满一周的周期照常解析。
        let plan = parse(&interval(Some(604_800), None)).expect("一周");
        assert_eq!(plan.kind(), "interval");
        assert_eq!(plan.next_after(1_000), Some(1_000 + 604_800_000));
    }

    #[test]
    fn a_schedule_trigger_cannot_carry_interval_fields() {
        let mut trigger = trigger("schedule", Some("*/1 * * * * *"), None);
        trigger.every_secs = Some(15);
        assert!(matches!(parse(&trigger), Err(Error::Cron(_))));
    }

    #[test]
    fn an_armed_match_does_not_fire_in_the_same_second() {
        let doc = doc(vec![trigger("schedule", Some("0 * * * * *"), None)]);
        let plans = plan(&doc);
        // 在匹配秒（第 60 秒）上武装，下一次是第 120 秒。
        assert_eq!(plans[0].next_after(60_000), Some(120_000));
    }
}
