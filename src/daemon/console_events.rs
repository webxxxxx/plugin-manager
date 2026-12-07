//! 控制台事件总线的快照构建（#557）。
//!
//! 快照必须和同一时刻的 REST 投影一致：`services` 走 `/api/v1/services` 的
//! 同一套投影，`flows` 走 `flow.list`；`runs` 保留 ring 里全部 run 的摘要
//! （不含 steps），这样运行记录弹框里的 run 终态也能随 SSE 更新。

use serde_json::{json, Value};

use crate::platform::clock::Now;
use crate::platform::config::Config;
use crate::supervise::ops::host::Supervisor;

#[cfg(feature = "flow")]
use crate::orchestrate::model::run::StepState;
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

/// 列表只要摘要：控制台表格与运行记录弹框不读 steps，详情单独取。
#[cfg(feature = "flow")]
fn runs(engine: &Engine) -> Vec<Value> {
    engine
        .list()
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
