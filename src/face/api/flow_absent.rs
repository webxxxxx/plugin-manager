//! 没有 `flow` feature 的构建里，flow/run 路由保留但逐个回 404。
//!
//! 路由表还在 `api/flow.rs`：控制台用「这个端点 404」判断要不要显示编排页签，
//! 所以路由不能消失，只能让处理函数回空壳。这几条桩原本也放在 `api/flow.rs`
//! 里，搬出来是因为那个文件有 700 行预算（#43 修 http-only 构建时补了
//! `flow_retry` 与 `run_events` 两条，超出预算）。

use super::*;

/// A build without orchestration keeps the routes and answers 404, which is
/// what the console's probe reads to hide the tab.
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
    pub(super) fn flow_validate(&self, call: &ApiCall<'_>) -> Response {
        absent(call)
    }
    pub(super) fn flow_definition(&self, call: &ApiCall<'_>) -> Response {
        absent(call)
    }
    pub(super) fn flow_definition_put(&self, call: &ApiCall<'_>) -> Response {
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
    /// `/api/v1/runs/{id}/events` 是流式行：没有 flow 时回一条流式 404，保持
    /// 路由形态（Streamed 行不能回 buffered 响应）。
    pub(super) fn run_events(
        &self,
        _request: &Request,
        _matched: &routes::Matched<'_>,
    ) -> Exchange {
        Exchange::Stream(Box::new(AssetStream::error(
            404,
            "not_found",
            "this daemon has no flow runtime",
        )))
    }
}

/// 没有编排时的 404 body；流式端点各自包成 `Exchange::Stream`。
fn absent(_call: &ApiCall<'_>) -> Response {
    error_response(404, "not_found", "this build has no orchestration")
}
