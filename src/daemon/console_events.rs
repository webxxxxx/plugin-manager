//! 控制台事件总线的快照构建（#557）。
//!
//! 快照必须和同一时刻的 REST 投影一致：`services` 走 `/api/v1/services` 的
//! 同一套投影；`runs` 走 v4 `FlowRuntime` 的内存投影（`run_id` 行），这样运行
//! 记录弹框里的 run 终态也能随 SSE 更新。定义清单不放进快照：v4 的 roster
//! 要读盘校验，编排页按需请求 `/api/v1/flows`，由 `flows.js` 自己合并（空数组
//! 不会清掉已加载的列表）。

use serde_json::{json, Value};

use crate::platform::clock::Now;
use crate::platform::config::Config;
use crate::supervise::ops::host::Supervisor;

#[cfg(feature = "flow")]
use crate::daemon::flow_runtime::{FlowRuntime, RUNS_PAGE};

#[cfg(feature = "flow")]
pub(super) fn snapshot(host: &Supervisor, flow: &FlowRuntime, now: Now, config: &Config) -> Value {
    json!({
        "services": services(&host.statuses(now), config),
        "packages": packages(&host.packages(now), config),
        "flows": Vec::<Value>::new(),
        "runs": runs(flow),
    })
}

#[cfg(not(feature = "flow"))]
pub(super) fn snapshot(host: &Supervisor, now: Now, config: &Config) -> Value {
    json!({
        "services": services(&host.statuses(now), config),
        "packages": packages(&host.packages(now), config),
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

/// 工具型包在 `svc.list` 里由 List 命令补 `toolOnly: true`；控制台快照走
/// `host.packages()` 这条直路，不能漏掉它——漏了控制台就把它当普通服务，
/// 显示「已停止」和自启开关。这里补上与 `svc.list` 一致的标记。
fn packages(statuses: &[crate::kernel::projection::Status], config: &Config) -> Vec<Value> {
    services(statuses, config)
        .into_iter()
        .map(|mut row| {
            if let Some(object) = row.as_object_mut() {
                object.insert("toolOnly".to_string(), Value::Bool(true));
            }
            row
        })
        .collect()
}

/// 列表只要摘要：控制台表格与运行记录弹框不读 steps，详情单独取。
#[cfg(feature = "flow")]
fn runs(flow: &FlowRuntime) -> Vec<Value> {
    flow.runs(None, RUNS_PAGE)
        .iter()
        .filter_map(|view| serde_json::to_value(view).ok())
        .collect()
}
