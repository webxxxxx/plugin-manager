//! 系统级调度原语：cron 表达式与固定周期，算「下一次触发」。
//!
//! 只有时间换算，没有「触发什么」——那是 flow 的 `interface.triggers` 与
//! daemon 调度器的事。v1 与 v4 共用这一份：cron 的最小粒度是秒，所以 cron
//! 的下一次总落在整秒；固定周期从「现在」起算一个完整周期，不与整秒对齐。

use super::cron::{self, Cron};

/// 固定周期的上限：与 v1 `flow.triggers` 的 `every_secs` 一致（一周）。
pub const MAX_EVERY_SECS: u64 = 604_800;

/// 一条可调度的周期。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Schedule {
    /// 6 段 cron + 固定 UTC offset。
    Cron(Cron),
    /// 固定周期（秒），1 秒到一周。
    Every(u64),
}

impl Schedule {
    /// IR 里的 kind：`schedule` / `interval`。
    pub fn kind(&self) -> &'static str {
        match self {
            Schedule::Cron(_) => "schedule",
            Schedule::Every(_) => "interval",
        }
    }

    /// 严格晚于 `now_ms` 的下一次触发（epoch 毫秒）。
    pub fn next_after_ms(&self, now_ms: u64) -> Option<u64> {
        match self {
            Schedule::Cron(cron) => cron
                .next_after(now_ms / 1000)
                .map(|seconds| seconds.saturating_mul(1000)),
            Schedule::Every(secs) => Some(now_ms.saturating_add(secs.saturating_mul(1000))),
        }
    }
}

/// 解析 cron + 固定 offset；八年窗口内没有任何匹配的表达式直接拒绝。
pub fn cron_schedule(expr: &str, tz: Option<&str>) -> Result<Schedule, String> {
    let cron = cron::parse(expr, tz)?;
    if cron.next_after(0).is_none() {
        return Err("cron 在八年窗口内没有任何匹配".to_string());
    }
    Ok(Schedule::Cron(cron))
}

/// 固定周期；0 没有意义，超过一周也拒绝——与 v1 的 `every_secs` 同一条边界，
/// v4 不在调度原语里另造一套口径。
pub fn every(secs: u64) -> Result<Schedule, String> {
    if secs == 0 {
        return Err("固定周期必须至少 1 秒".to_string());
    }
    if secs > MAX_EVERY_SECS {
        return Err(format!(
            "固定周期最多 {MAX_EVERY_SECS} 秒（一周），收到 {secs}"
        ));
    }
    Ok(Schedule::Every(secs))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cron_schedule_lands_on_a_whole_second() {
        let schedule = cron_schedule("*/5 * * * * *", None).expect("cron");
        assert_eq!(
            schedule.next_after_ms(1_700_000_000_123),
            Some(1_700_000_005_000)
        );
    }

    #[test]
    fn an_interval_starts_a_full_period_from_now() {
        let schedule = every(90).expect("interval");
        assert_eq!(
            schedule.next_after_ms(1_700_000_000_123),
            Some(1_700_000_090_123)
        );
    }

    #[test]
    fn a_zero_interval_is_refused() {
        assert!(every(0).is_err());
    }

    #[test]
    fn an_interval_longer_than_a_week_is_refused() {
        assert!(every(MAX_EVERY_SECS + 1).is_err());
        assert!(every(MAX_EVERY_SECS).is_ok());
    }

    #[test]
    fn an_impossible_cron_is_refused_at_parse_time() {
        assert!(cron_schedule("0 0 0 30 2 *", None).is_err());
    }
}
