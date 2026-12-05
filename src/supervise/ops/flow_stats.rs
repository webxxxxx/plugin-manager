//! 只读聚合：把 run 记录压成按 flow / target 的统计（#580）。
//!
//! 数据源只有已有的 `RunRecord`：run 的 `queued_at`/`started_at`/`finished_at`
//! 与 `steps[]` 的 `duration_ms`、`attempts`、`class`、`state`。不做任何写入。

use std::collections::BTreeMap;

use serde_json::{json, Value};

use crate::orchestrate::model::run::{RunRecord, RunState, StepState};

/// 聚合窗口：按 flow 缩小，或只看最近一段（`since_secs` 秒）。
#[derive(Debug, Default, Clone)]
pub(crate) struct Filter {
    pub flow: Option<String>,
    pub since_secs: Option<u64>,
}

/// 一条 run 的墙钟毫秒（started/queued → finished）；没有终态时间的跳过。
fn wall_ms(record: &RunRecord) -> Option<u64> {
    let start = record
        .started_at
        .as_deref()
        .or(Some(record.queued_at.as_str()))?;
    let end = record.finished_at.as_deref()?;
    let start = parse_iso_ms(start)?;
    let end = parse_iso_ms(end)?;
    Some(end.saturating_sub(start))
}

/// `YYYY-MM-DDTHH:MM:SS[.mmm]Z` → epoch 毫秒。记录里的时间由 `iso8601`
/// 写成带毫秒的 24 字节形式；旧记录可能没有毫秒，两种都接受。
fn parse_iso_ms(text: &str) -> Option<u64> {
    let bytes = text.as_bytes();
    let has_millis = bytes.len() == 24 && bytes[19] == b'.' && bytes[23] == b'Z';
    if !has_millis && !(bytes.len() == 20 && bytes[19] == b'Z') {
        return None;
    }
    let year: i64 = text.get(0..4)?.parse().ok()?;
    let month: i64 = text.get(5..7)?.parse().ok()?;
    let day: i64 = text.get(8..10)?.parse().ok()?;
    let hour: i64 = text.get(11..13)?.parse().ok()?;
    let minute: i64 = text.get(14..16)?.parse().ok()?;
    let second: i64 = text.get(17..19)?.parse().ok()?;
    let millis: i64 = if has_millis {
        text.get(20..23)?.parse().ok()?
    } else {
        0
    };
    let days = days_from_civil(year, month, day);
    let seconds = days * 86_400 + hour * 3_600 + minute * 60 + second;
    (seconds >= 0).then_some(seconds as u64 * 1_000 + millis as u64)
}

/// 反向的 `civil_from_days`（Howard Hinnant）。
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let month = if month > 2 { month - 3 } else { month + 9 };
    let day_of_year = (153 * month + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

fn percentile(sorted: &[u64], percent: usize) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let rank = (sorted.len() * percent).div_ceil(100).saturating_sub(1);
    sorted[rank.min(sorted.len() - 1)]
}

#[derive(Default)]
struct FlowAgg {
    runs: u64,
    succeeded: u64,
    failed: u64,
    cancelled: u64,
    steps: u64,
    wall: Vec<u64>,
}

#[derive(Default)]
struct TargetAgg {
    calls: u64,
    failed: u64,
    retries: u64,
    durations: Vec<u64>,
}

/// 聚合一个窗口；返回 `flows` / `targets` 两张表与窗口摘要。
pub(crate) fn aggregate(records: &[RunRecord], filter: &Filter, now_ms: u64) -> Value {
    let cutoff_ms = filter
        .since_secs
        .map(|secs| now_ms.saturating_sub(secs.saturating_mul(1_000)));
    let mut flows: BTreeMap<String, FlowAgg> = BTreeMap::new();
    let mut targets: BTreeMap<String, TargetAgg> = BTreeMap::new();
    let mut counted = 0u64;

    for record in records {
        if let Some(flow) = &filter.flow {
            if record.flow != *flow {
                continue;
            }
        }
        if let Some(cutoff) = cutoff_ms {
            let stamp = record
                .finished_at
                .as_deref()
                .or(record.started_at.as_deref())
                .unwrap_or(record.queued_at.as_str());
            match parse_iso_ms(stamp) {
                Some(at) if at >= cutoff => {}
                _ => continue,
            }
        }
        counted += 1;
        let flow = flows.entry(record.flow.clone()).or_default();
        flow.runs += 1;
        match record.state {
            RunState::Succeeded => flow.succeeded += 1,
            RunState::Failed => flow.failed += 1,
            RunState::Cancelled => flow.cancelled += 1,
            _ => {}
        }
        flow.steps += record.steps.len() as u64;
        if let Some(ms) = wall_ms(record) {
            flow.wall.push(ms);
        }
        for step in &record.steps {
            let target = targets.entry(step.target.clone()).or_default();
            target.calls += 1;
            if step.state == StepState::Failed {
                target.failed += 1;
            }
            if step.attempts > 1 {
                target.retries += 1;
            }
            if let Some(ms) = step.duration_ms {
                target.durations.push(ms);
            }
        }
    }

    let flows: Vec<Value> = flows
        .into_iter()
        .map(|(flow, mut agg)| {
            agg.wall.sort_unstable();
            let avg = if agg.wall.is_empty() {
                0
            } else {
                agg.wall.iter().sum::<u64>() / agg.wall.len() as u64
            };
            json!({
                "flow": flow,
                "runs": agg.runs,
                "succeeded": agg.succeeded,
                "failed": agg.failed,
                "cancelled": agg.cancelled,
                "avg_ms": avg,
                "p95_ms": percentile(&agg.wall, 95),
                "steps": agg.steps,
            })
        })
        .collect();
    let targets: Vec<Value> = targets
        .into_iter()
        .map(|(target, mut agg)| {
            agg.durations.sort_unstable();
            let avg = if agg.durations.is_empty() {
                0
            } else {
                agg.durations.iter().sum::<u64>() / agg.durations.len() as u64
            };
            json!({
                "target": target,
                "calls": agg.calls,
                "failed": agg.failed,
                "avg_ms": avg,
                "max_ms": agg.durations.last().copied().unwrap_or(0),
                "retries": agg.retries,
            })
        })
        .collect();

    json!({
        "window": {
            "flow": filter.flow,
            "since_secs": filter.since_secs,
            "runs": counted,
        },
        "flows": flows,
        "targets": targets,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::orchestrate::model::run::{RunError, StepRecord};
    use serde_json::json;

    fn step(id: &str, target: &str, state: StepState, attempts: u32, duration: u64) -> StepRecord {
        StepRecord {
            cached: false,
            repeat_: None,
            queue_ms: None,
            id: id.into(),
            target: target.into(),
            state,
            attempts,
            started_at: None,
            finished_at: None,
            duration_ms: Some(duration),
            class: None,
            detail: None,
            skip_reason: None,
            output_bytes: None,
            output_preview: None,
            truncated: false,
            blob: None,
            events: Vec::new(),
            events_truncated: false,
            events_dropped: 0,
            loop_: None,
            resumed: false,
        }
    }

    fn record(
        id: &str,
        flow: &str,
        state: RunState,
        start: &str,
        end: &str,
        steps: Vec<StepRecord>,
    ) -> RunRecord {
        RunRecord {
            schema: 1,
            id: id.into(),
            flow: flow.into(),
            trigger: crate::orchestrate::model::run::Trigger::Manual {
                source: "manual".into(),
            },
            state,
            partial: false,
            input_bytes: 0,
            input_preview: None,
            input_truncated: false,
            input_blob: None,
            queued_at: start.into(),
            started_at: Some(start.into()),
            finished_at: Some(end.into()),
            steps,
            error: None::<RunError>,
            notification: None,
            resumed_from: None,
            resumed_step: None,
            parent_run: None,
            parent_step: None,
            resumed_force: false,
            gate_step: None,
            paused_at: None,
            approved_at: None,
            approve_note: None,
            approvals: Vec::new(),
        }
    }

    #[test]
    fn an_empty_window_is_zeroed_but_keeps_its_shape() {
        let value = aggregate(&[], &Filter::default(), 0);
        assert_eq!(value["window"]["runs"], 0);
        assert_eq!(value["flows"], json!([]));
        assert_eq!(value["targets"], json!([]));
    }

    #[test]
    fn failures_and_retries_aggregate_per_target() {
        let records = vec![record(
            "r-1",
            "digest",
            RunState::Failed,
            "2026-01-01T00:00:00Z",
            "2026-01-01T00:00:02Z",
            vec![
                step("a", "svc.version", StepState::Succeeded, 1, 100),
                step("b", "svc.version", StepState::Failed, 2, 300),
            ],
        )];
        let value = aggregate(&records, &Filter::default(), 0);
        let flow = &value["flows"][0];
        assert_eq!(flow["runs"], 1);
        assert_eq!(flow["failed"], 1);
        assert_eq!(flow["steps"], 2);
        assert_eq!(flow["avg_ms"], 2_000);
        let target = &value["targets"][0];
        assert_eq!(target["target"], "svc.version");
        assert_eq!(target["calls"], 2);
        assert_eq!(target["failed"], 1);
        assert_eq!(target["retries"], 1);
        assert_eq!(target["avg_ms"], 200);
        assert_eq!(target["max_ms"], 300);
    }

    #[test]
    fn wall_clock_parses_the_millisecond_format_the_records_use() {
        let records = vec![record(
            "r-1",
            "digest",
            RunState::Succeeded,
            "2026-01-01T00:00:00.250Z",
            "2026-01-01T00:00:01.750Z",
            vec![step("a", "svc.version", StepState::Succeeded, 1, 10)],
        )];
        let value = aggregate(&records, &Filter::default(), 0);
        assert_eq!(value["flows"][0]["avg_ms"], 1_500);
        assert_eq!(value["flows"][0]["p95_ms"], 1_500);
    }

    #[test]
    fn flows_are_separate_and_p95_uses_nearest_rank() {
        let mut records = Vec::new();
        for (index, end) in [
            "2026-01-01T00:00:01Z",
            "2026-01-01T00:00:02Z",
            "2026-01-01T00:00:03Z",
        ]
        .iter()
        .enumerate()
        {
            records.push(record(
                &format!("a-{index}"),
                "alpha",
                RunState::Succeeded,
                "2026-01-01T00:00:00Z",
                end,
                vec![step("a", "svc.version", StepState::Succeeded, 1, 10)],
            ));
        }
        records.push(record(
            "b-0",
            "beta",
            RunState::Cancelled,
            "2026-01-01T00:00:00Z",
            "2026-01-01T00:00:04Z",
            vec![step("a", "svc.echo", StepState::Cancelled, 1, 20)],
        ));
        let value = aggregate(&records, &Filter::default(), 0);
        let flows = value["flows"].as_array().expect("flows");
        assert_eq!(flows.len(), 2);
        assert_eq!(flows[0]["flow"], "alpha");
        assert_eq!(flows[0]["p95_ms"], 3_000);
        assert_eq!(flows[1]["cancelled"], 1);
        assert_eq!(value["targets"].as_array().expect("targets").len(), 2);
    }

    #[test]
    fn since_and_flow_filters_narrow_the_window() {
        let records = vec![
            record(
                "old",
                "alpha",
                RunState::Succeeded,
                "2026-01-01T00:00:00Z",
                "2026-01-01T00:00:01Z",
                vec![step("a", "svc.version", StepState::Succeeded, 1, 10)],
            ),
            record(
                "new",
                "alpha",
                RunState::Succeeded,
                "2026-01-10T00:00:00Z",
                "2026-01-10T00:00:01Z",
                vec![step("a", "svc.version", StepState::Succeeded, 1, 10)],
            ),
            record(
                "beta",
                "beta",
                RunState::Succeeded,
                "2026-01-10T00:00:00Z",
                "2026-01-10T00:00:01Z",
                vec![step("a", "svc.version", StepState::Succeeded, 1, 10)],
            ),
        ];
        let now = parse_iso_ms("2026-01-10T12:00:00Z").expect("now");
        let filtered = aggregate(
            &records,
            &Filter {
                flow: Some("alpha".into()),
                since_secs: Some(7 * 86_400),
            },
            now,
        );
        assert_eq!(filtered["window"]["runs"], 1);
        assert_eq!(filtered["flows"][0]["flow"], "alpha");
        assert_eq!(filtered["flows"][0]["runs"], 1);
    }
}
