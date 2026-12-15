//! Log endpoints: the plugin tail (`/api/v1/logs/{id}`) and the daemon tail
//! (`/api/v1/logs`), plus the clear routes that go through the writer.
//!
//! Kept out of `api.rs` because that file is at its line budget; the methods
//! are still inherent on [`ApiFace`], so the route table in the parent module
//! names them like every other handler.

use super::*;

fn parse_log_query(query: &str) -> Result<(usize, Option<Level>), Response> {
    let lines = match support::query_value(query, "lines") {
        None => 200,
        Some(value) => match value.parse::<usize>() {
            Ok(lines) if lines <= log::MAX_TAIL_LINES => lines,
            _ => {
                return Err(error_response(
                    400,
                    "bad_request",
                    &format!(
                        "lines must be an integer between 0 and {}",
                        log::MAX_TAIL_LINES
                    ),
                ))
            }
        },
    };
    let level = match support::query_value(query, "level") {
        None => None,
        Some(value) => match Level::parse(&value) {
            Some(level) => Some(level),
            None => {
                return Err(error_response(
                    400,
                    "bad_request",
                    "level must be one of error, warn, info, debug, trace",
                ))
            }
        },
    };
    Ok((lines, level))
}

impl ApiFace {
    /// Parse the `lines` / `level` query and tail one log file. The plugin and
    /// daemon routes share it, so the two surfaces cannot drift.
    pub(super) fn tail_log_rpc(&self, base: &str, query: &str) -> Response {
        let (lines, level) = match parse_log_query(query) {
            Ok(values) => values,
            Err(response) => return response,
        };
        match log::tail_log(&self.config.paths.logs_dir, Some(base), lines, level) {
            Ok(text) => Response::new(
                200,
                "text/plain; charset=utf-8",
                cap_log(text, self.config.limits.log_max_bytes).into_bytes(),
            ),
            Err(cause) if cause.kind() == io::ErrorKind::NotFound => {
                error_response(404, "not_found", &format!("no log for {}", base))
            }
            Err(cause) => error_response(500, "internal", &format!("cannot read log: {}", cause)),
        }
    }

    fn logs_rpc(&self, budget: &CallBudget, id: &str, query: &str) -> Response {
        if let Err(response) = self.require_plugin(budget, id) {
            return response;
        }
        if let Some(response) = self.merged_component_logs(id, query) {
            return response;
        }
        self.tail_log_rpc(id, query)
    }

    /// 复合应用条目：先读合并后的组件实例日志；没有组件日志再回退应用自身文件。
    pub(super) fn merged_component_logs(&self, id: &str, query: &str) -> Option<Response> {
        let (lines, level) = match parse_log_query(query) {
            Ok(values) => values,
            Err(response) => return Some(response),
        };
        match crate::manage::ops::component::tail_app_logs(&self.config, id, lines, level) {
            Ok(Some(text)) => Some(Response::new(
                200,
                "text/plain; charset=utf-8",
                cap_log(text, self.config.limits.log_max_bytes).into_bytes(),
            )),
            Ok(None) => None,
            Err(cause) => Some(error_response(
                500,
                "internal",
                &format!("cannot read log: {}", cause),
            )),
        }
    }

    fn daemon_logs_rpc(&self, query: &str) -> Response {
        self.tail_log_rpc("svcd", query)
    }

    /// Clear one log through `method`: the daemon/plugin logs go through
    /// `svc.logs.clear`, the engine's through `flow.logs.clear`. The daemon
    /// reports how many files it removed; zero means there was nothing to
    /// clear, which the API states as 404 under `label`.
    pub(super) fn clear_log_rpc(
        &self,
        budget: &CallBudget,
        method: &str,
        params: Value,
        label: &str,
    ) -> Response {
        match self.rpc(budget, method, params) {
            Ok(value) => {
                if value.get("files").and_then(Value::as_u64).unwrap_or(0) == 0 {
                    return error_response(404, "not_found", &format!("no log for {}", label));
                }
                Response::json(200, &value)
            }
            Err(response) => response,
        }
    }

    /// Clear one log (plugin when `id` is set, the daemon log otherwise).
    fn clear_logs_rpc(&self, budget: &CallBudget, id: Option<&str>) -> Response {
        let (params, label) = match id {
            Some(id) => (json!({ "id": id }), id),
            None => (json!({}), "svcd"),
        };
        self.clear_log_rpc(budget, "svc.logs.clear", params, label)
    }

    pub(super) fn logs(&self, call: &ApiCall<'_>) -> Response {
        self.logs_rpc(call.budget(), &call.param("id"), call.query())
    }

    pub(super) fn logs_clear(&self, call: &ApiCall<'_>) -> Response {
        let id = call.param("id");
        if let Err(response) = self.require_plugin(call.budget(), &id) {
            return response;
        }
        self.clear_logs_rpc(call.budget(), Some(&id))
    }

    pub(super) fn daemon_logs(&self, call: &ApiCall<'_>) -> Response {
        self.daemon_logs_rpc(call.query())
    }

    pub(super) fn daemon_logs_clear(&self, call: &ApiCall<'_>) -> Response {
        self.clear_logs_rpc(call.budget(), None)
    }
}
