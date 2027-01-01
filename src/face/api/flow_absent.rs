//! 无 `flow` feature 的构建：保留路由、逐个回 404。
//!
//! `HANDLERS` 里每个 handler 都必须有同名方法，否则那条路由在无编排构建里会回
//! 500 而不是 404；控制台据此隐藏编排页签。

use super::*;

/// 无编排构建保留全部路由：每个 handler 回 404，控制台据此隐藏页签。
impl ApiFace {
    pub(super) fn flow_list(&self, call: &ApiCall<'_>) -> Response {
        absent(call)
    }
    pub(super) fn flow_logs(&self, call: &ApiCall<'_>) -> Response {
        absent(call)
    }
    pub(super) fn flow_logs_clear(&self, call: &ApiCall<'_>) -> Response {
        absent(call)
    }
    pub(super) fn flow_targets(&self, call: &ApiCall<'_>) -> Response {
        absent(call)
    }
    pub(super) fn editor_descriptors(&self, call: &ApiCall<'_>) -> Response {
        absent(call)
    }
    pub(super) fn flow_validate(&self, call: &ApiCall<'_>) -> Response {
        absent(call)
    }
    pub(super) fn flow_definition(&self, call: &ApiCall<'_>) -> Response {
        absent(call)
    }
    pub(super) fn flow_definition_put(&self, call: &ApiCall<'_>) -> Response {
        absent(call)
    }
    pub(super) fn flow_definition_rename(&self, call: &ApiCall<'_>) -> Response {
        absent(call)
    }
    pub(super) fn flow_delete(&self, call: &ApiCall<'_>) -> Response {
        absent(call)
    }
    pub(super) fn flow_armed(&self, call: &ApiCall<'_>) -> Response {
        absent(call)
    }
    pub(super) fn flow_runs_clear_flow(&self, call: &ApiCall<'_>) -> Response {
        absent(call)
    }
    pub(super) fn flow_run_start(&self, call: &ApiCall<'_>) -> Response {
        absent(call)
    }
    pub(super) fn flow_runs(&self, call: &ApiCall<'_>) -> Response {
        absent(call)
    }
    pub(super) fn flow_runs_clear(&self, call: &ApiCall<'_>) -> Response {
        absent(call)
    }
    pub(super) fn flow_run(&self, call: &ApiCall<'_>) -> Response {
        absent(call)
    }
    pub(super) fn flow_run_input(&self, call: &ApiCall<'_>) -> Response {
        absent(call)
    }
    pub(super) fn flow_run_definition(&self, call: &ApiCall<'_>) -> Response {
        absent(call)
    }
    pub(super) fn flow_run_blob(&self, call: &ApiCall<'_>) -> Exchange {
        Exchange::Response(absent(call))
    }
    pub(super) fn flow_run_content(&self, call: &ApiCall<'_>) -> Response {
        absent(call)
    }
    pub(super) fn flow_run_delete(&self, call: &ApiCall<'_>) -> Response {
        absent(call)
    }
    pub(super) fn flow_cancel(&self, call: &ApiCall<'_>) -> Response {
        absent(call)
    }
    pub(super) fn flow_pause(&self, call: &ApiCall<'_>) -> Response {
        absent(call)
    }
    pub(super) fn flow_continue(&self, call: &ApiCall<'_>) -> Response {
        absent(call)
    }
    pub(super) fn flow_compact(&self, call: &ApiCall<'_>) -> Response {
        absent(call)
    }
    pub(super) fn flow_submit(&self, call: &ApiCall<'_>) -> Response {
        absent(call)
    }
    pub(super) fn flow_approve(&self, call: &ApiCall<'_>) -> Response {
        absent(call)
    }
    pub(super) fn flow_signal(&self, call: &ApiCall<'_>) -> Response {
        absent(call)
    }
    pub(super) fn flow_recover(&self, call: &ApiCall<'_>) -> Response {
        absent(call)
    }
    pub(super) fn flow_retry(&self, call: &ApiCall<'_>) -> Response {
        absent(call)
    }
    pub(super) fn flow_requests(&self, call: &ApiCall<'_>) -> Response {
        absent(call)
    }
    pub(super) fn flow_request(&self, call: &ApiCall<'_>) -> Response {
        absent(call)
    }
    pub(super) fn flow_request_answer(&self, call: &ApiCall<'_>) -> Response {
        absent(call)
    }
}

/// 无编排构建统一回 404；错误码和文案与完整构建的缺省分支一致。
fn absent(_call: &ApiCall<'_>) -> Response {
    error_response(404, "not_found", "this build has no orchestration")
}
