//! 控制台事件总线的快照构建（#557）。
//!
//! 快照必须和同一时刻的 REST 投影一致：`services` 走 `/api/v1/services` 的
//! 同一套投影，`flows` 走 `flow.list`；`runs` 只保留“每个 flow 最新一条 +
//! 当前活跃 run”的摘要（不含 steps），历史由运行记录弹框按需拉取。

use std::collections::BTreeSet;

use serde_json::{json, Value};

use crate::platform::clock::Now;
use crate::platform::config::Config;
use crate::supervise::ops::host::Supervisor;

#[cfg(feature = "flow")]
use crate::orchestrate::model::run::{RunState, StepState};
#[cfg(feature = "flow")]
use crate::orchestrate::model::RunRecord;
#[cfg(feature = "flow")]
use crate::orchestrate::ops::engine::Engine;

#[cfg(feature = "flow")]
pub(super) fn snapshot(host: &Supervisor, engine: &Engine, now: Now, config: &Config) -> Value {
    let mut statuses = host.statuses(now);
    for status in &mut statuses {
        crate::supervise::ops::flow::overlay(engine, status, now);
    }
    json!({
        "services": services(&statuses, config),
        "flows": flows(host, engine, now),
        "runs": runs(engine),
    })
}

#[cfg(not(feature = "flow"))]
pub(super) fn snapshot(host: &Supervisor, now: Now, config: &Config) -> Value {
    let statuses = host.statuses(now);
    json!({
        "services": services(&statuses, config),
        "flows": Vec::<Value>::new(),
        "runs": Vec::<Value>::new(),
    })
}

fn services(statuses: &[crate::kernel::projection::Status], config: &Config) -> Vec<Value> {
    statuses
        .iter()
        .filter_map(|status| {
            let value = serde_json::to_value(status).ok()?;
            crate::face::reply::project_service(&value, &config.paths)
        })
        .collect()
}

#[cfg(feature = "flow")]
fn flows(host: &Supervisor, engine: &Engine, now: Now) -> Value {
    crate::supervise::ops::flow::list(host, engine, now)
        .get("flows")
        .cloned()
        .unwrap_or_else(|| json!([]))
}

/// 只保留每个 flow 最新一条 + 所有活跃 run：控制台表格只用最新一条，
/// 历史弹框按需拉 `/api/v1/runs`。`engine.list()` 已按 queued_at 倒序。
#[cfg(feature = "flow")]
fn latest_and_active(runs: Vec<RunRecord>) -> Vec<RunRecord> {
    let mut seen = BTreeSet::new();
    runs.into_iter()
        .filter(|run| {
            let first = seen.insert(run.flow.clone());
            first
                || matches!(
                    run.state,
                    RunState::Queued | RunState::Running | RunState::Paused
                )
        })
        .collect()
}

/// 列表只要摘要：控制台表格与运行记录弹框不读 steps，详情单独取。
#[cfg(feature = "flow")]
fn runs(engine: &Engine) -> Vec<Value> {
    latest_and_active(engine.list())
        .into_iter()
        .map(|run| {
            let failed = run
                .steps
                .iter()
                .filter(|step| step.state == StepState::Failed)
                .count();
            let skipped = run
                .steps
                .iter()
                .filter(|step| step.state == StepState::Skipped)
                .count();
            json!({
                "id": run.id,
                "flow": run.flow,
                "state": run.state,
                "partial": run.partial,
                "queued_at": run.queued_at,
                "started_at": run.started_at,
                "finished_at": run.finished_at,
                "trigger": run.trigger,
                "error": run.error,
                "resumed_from": run.resumed_from,
                "resumed_force": run.resumed_force,
                "pause_reason": run.pause_reason,
                "gate_step": run.gate_step,
                "paused_at": run.paused_at,
                "failed_steps": failed,
                "skipped_steps": skipped,
            })
        })
        .collect()
}

#[cfg(all(test, feature = "flow"))]
mod tests {
    use super::*;
    use crate::orchestrate::model::run::Trigger;

    fn run(id: &str, flow: &str, state: RunState, queued_at: &str) -> RunRecord {
        RunRecord {
            schema: 1,
            id: id.into(),
            flow: flow.into(),
            trigger: Trigger::Manual {
                source: "test".into(),
            },
            state,
            partial: false,
            input_bytes: 0,
            input_preview: None,
            input_truncated: false,
            input_blob: None,
            queued_at: queued_at.into(),
            started_at: None,
            finished_at: None,
            steps: Vec::new(),
            error: None,
            notification: None,
            resumed_from: None,
            resumed_step: None,
            resumed_item: None,
            resumed_force: false,
            parent_run: None,
            parent_step: None,
            parent_attempt: None,
            parent_item: None,
            parent_round: None,
            reply_blob: None,
            gate_step: None,
            paused_at: None,
            approved_at: None,
            approve_note: None,
            approvals: Vec::new(),
            pause_reason: None,
        }
    }

    #[test]
    fn a_flow_keeps_only_its_latest_finished_run() {
        let runs = vec![
            run("new", "flow", RunState::Failed, "2026-01-02"),
            run("old", "flow", RunState::Succeeded, "2026-01-01"),
        ];
        let kept: Vec<String> = latest_and_active(runs)
            .into_iter()
            .map(|run| run.id)
            .collect();
        assert_eq!(kept, vec!["new"]);
    }

    #[test]
    fn every_active_run_is_kept_even_when_an_older_one_is_behind_the_latest() {
        let runs = vec![
            run("latest-finished", "flow", RunState::Succeeded, "2026-01-03"),
            run("older-active", "flow", RunState::Running, "2026-01-02"),
            run("other-finished", "other", RunState::Failed, "2026-01-01"),
        ];
        let kept: Vec<String> = latest_and_active(runs)
            .into_iter()
            .map(|run| run.id)
            .collect();
        assert_eq!(
            kept,
            vec!["latest-finished", "older-active", "other-finished"]
        );
    }
}
