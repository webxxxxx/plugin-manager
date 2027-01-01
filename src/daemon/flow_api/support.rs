use serde_json::{json, Value};

use crate::kernel::failure::{Problem, ProblemError};

use super::super::permissions::{self, Principal};

pub(super) fn accepted(run: &str) -> Value {
    json!({ "run_id": run, "accepted": true })
}

pub(super) fn unknown_run(run: &str) -> ProblemError {
    ProblemError::new(Problem::UnknownService, format!("没有 run {run}"))
}

/// 需要 flow 归属校验的主体：用户/操作员与 Agent（旧行为）返回 None。
pub(super) fn plugin_guard(principal: &Principal) -> Option<&str> {
    match principal {
        Principal::Plugin(plugin) if plugin != "agent" => Some(plugin.as_str()),
        _ => None,
    }
}

/// 插件是否拥有这条 flow（归属表里登记的作者就是它）。
pub(super) fn flow_owned_by(paths: &crate::platform::paths::Paths, id: &str, plugin: &str) -> bool {
    permissions::flow_owner(paths, id).as_deref() == Some(plugin)
}
