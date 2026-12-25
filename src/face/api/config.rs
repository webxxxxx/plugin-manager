//! Config endpoints for both install domains.
//!
//! The raw text surface and the schema-form surface are the same verbs for a
//! plugin and for a host-managed core package (ADR-0050); only the directory
//! they resolve to differs, and `manage::model::layout::package_dir` answers
//! that. A saved system component is restarted by the host because a core
//! package has no start/stop surface of its own: that restart is the only way
//! the new config takes effect. A tool-only core is the exception: it has no
//! process and re-reads its config on every call, so the write is complete.
//!
//! Two rules shape the write path:
//!
//! - The MCP loopback guard runs **before** the bytes are written, on the exact
//!   document each writer would commit. A refusal therefore leaves the active
//!   config and `config.last-good` untouched.
//! - A restart failure rolls the previous bytes back **without** copying the
//!   failed document into `config.last-good`; the operator keeps a fallback
//!   that is known to have run.

use super::*;

use crate::manage::ops::config_form::{self, FormError};

impl ApiFace {
    pub(super) fn config_reset(&self, call: &ApiCall<'_>) -> Response {
        self.reset_config_rpc(call.budget(), &call.param("id"))
    }

    pub(super) fn config_get(&self, call: &ApiCall<'_>) -> Response {
        self.get_config_rpc(call.budget(), &call.param("id"))
    }

    pub(super) fn config_put(&self, call: &ApiCall<'_>) -> Response {
        self.put_config_rpc(call.budget(), &call.param("id"), call.body())
    }

    pub(super) fn config_form_get(&self, call: &ApiCall<'_>) -> Response {
        self.get_config_form_rpc(call.budget(), &call.param("id"))
    }

    pub(super) fn config_form_put(&self, call: &ApiCall<'_>) -> Response {
        self.put_config_form_rpc(call.budget(), &call.param("id"), call.body())
    }

    fn get_config_rpc(&self, budget: &CallBudget, id: &str) -> Response {
        if let Err(response) = self.require_package(budget, id) {
            return response;
        }
        let Some(path) = plugin::active_config(&self.config.paths, id) else {
            return error_response(404, "not_found", &format!("plugin {} has no config", id));
        };
        match std::fs::read(&path) {
            Ok(data) => Response::new(200, "text/plain", data),
            Err(cause) => error_response(500, "internal", &format!("read config: {}", cause)),
        }
    }

    fn put_config_rpc(&self, budget: &CallBudget, id: &str, body: &[u8]) -> Response {
        let host_managed = match self.require_package(budget, id) {
            Ok(host_managed) => host_managed,
            Err(response) => return response,
        };
        if let Err(error) = crate::manage::ops::mcp_guard::validate(id, body, self.self_bind()) {
            return problem_error_response(&error);
        }
        let previous = self.read_active_config(id);
        match plugin::replace_config_from(
            &self.config.paths,
            id,
            plugin::ConfigSource::Text(body.to_vec()),
        ) {
            Ok(written) => {
                let changed = previous.as_deref() != Some(written.as_slice());
                let response = self.finish_save(budget, id, host_managed, previous, None);
                if changed && response.status == 200 {
                    self.publish_config_changed(id);
                }
                response
            }
            Err(error) => problem_error_response(&error),
        }
    }

    fn reset_config_rpc(&self, budget: &CallBudget, id: &str) -> Response {
        let host_managed = match self.require_package(budget, id) {
            Ok(host_managed) => host_managed,
            Err(response) => return response,
        };
        let previous = self.read_active_config(id);
        match plugin::replace_config_from(&self.config.paths, id, plugin::ConfigSource::Reset) {
            Ok(written) => {
                let changed = previous.as_deref() != Some(written.as_slice());
                let response = self.finish_save(budget, id, host_managed, previous, None);
                if changed && response.status == 200 {
                    self.publish_config_changed(id);
                }
                response
            }
            Err(error) => problem_error_response(&error),
        }
    }

    fn get_config_form_rpc(&self, budget: &CallBudget, id: &str) -> Response {
        if let Err(response) = self.require_package(budget, id) {
            return response;
        }
        match config_form::read_form(&self.config.paths, id) {
            Ok(view) => Response::json(200, &view.to_json()),
            Err(FormError::NoConfig) => {
                error_response(404, "not_found", &format!("plugin {} has no config", id))
            }
            Err(FormError::NoSchema) => error_response(
                404,
                "not_found",
                &format!("plugin {} has no config schema", id),
            ),
            Err(FormError::Schema(reason)) => error_response(409, "conflict", &reason),
            Err(FormError::BadRequest { message, .. }) => {
                error_response(400, "bad_request", &message)
            }
            Err(FormError::Problem(error)) => problem_error_response(&error),
        }
    }

    fn put_config_form_rpc(&self, budget: &CallBudget, id: &str, body: &[u8]) -> Response {
        let host_managed = match self.require_package(budget, id) {
            Ok(host_managed) => host_managed,
            Err(response) => return response,
        };
        let previous = self.read_active_config(id);
        let result = {
            let _guard = plugin::config_lock();
            let _lock = match plugin::lock_config(&self.config.paths, id) {
                Ok(lock) => lock,
                Err(error) => return problem_error_response(&error),
            };
            let bind = self.self_bind();
            config_form::apply_form_with(&self.config.paths, id, body, &|bytes| {
                crate::manage::ops::mcp_guard::validate(id, bytes, bind)
            })
        };
        match result {
            Ok(changed) => {
                let response =
                    self.finish_save(budget, id, host_managed, previous, Some(changed));
                if changed > 0 && response.status == 200 {
                    self.publish_config_changed(id);
                }
                response
            }
            Err(error) => form_error_response("plugin", id, error),
        }
    }

    /// 配置写入成功后发布 `service.config_changed`；事件只是失效提示，
    /// 订阅者会回权威来源重新读取。发布失败只记日志，不影响配置保存结果。
    fn publish_config_changed(&self, id: &str) {
        if let Err(error) = self.host_events.publish_service_config_changed(id) {
            warn!("cannot publish service.config_changed for {id}: {error:?}");
        }
    }

    /// 本机实际绑定的监听地址；保存时的回环检查用它而不是请求里的 bind。
    pub(super) fn self_bind(&self) -> std::net::SocketAddr {
        self.lan
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .bind
    }

    /// The bytes of the active config, captured before a write so a failed
    /// restart can put them back.
    fn read_active_config(&self, id: &str) -> Option<Vec<u8>> {
        plugin::active_config(&self.config.paths, id).and_then(|path| std::fs::read(path).ok())
    }

    /// A plugin keeps the historical "restart it yourself" behavior. A system
    /// component has no start/stop surface, so the host restarts it here; if
    /// the new config cannot serve, the previous one is restored and the
    /// component restarted again (last-good, ADR-0050).
    fn finish_save(
        &self,
        budget: &CallBudget,
        id: &str,
        host_managed: bool,
        previous: Option<Vec<u8>>,
        changed: Option<usize>,
    ) -> Response {
        if !host_managed {
            return Response::json(200, &saved_body(changed, false));
        }
        // A tool-only core has no supervised process to restart; every call
        // reads the config again, so a successful write is the whole save.
        if self.package_tool_only(budget, id) {
            return Response::json(200, &saved_body(changed, false));
        }
        let restart = || {
            self.restart_package(budget, id)
                .map_err(|failure| failure.message)
        };
        let restore = || self.restore_previous(id, previous.as_deref());
        match restart_with_rollback(&restart, &restore) {
            Restart::Restarted => Response::json(200, &saved_body(changed, true)),
            Restart::RolledBack { running: true } => error_response(
                502,
                "restart_failed",
                &format!("{} 没有用新配置起来；已回滚上一份配置并重新启动", id),
            ),
            Restart::RolledBack { running: false } => error_response(
                502,
                "restart_failed",
                &format!(
                    "{} 没有用新配置起来；已回滚上一份配置，但组件仍未启动，检查组件日志",
                    id
                ),
            ),
            Restart::RollbackFailed => error_response(
                502,
                "restart_failed",
                &format!(
                    "{} 没有用新配置起来，且回滚上一份配置失败；检查配置文件",
                    id
                ),
            ),
        }
    }

    /// Whether the package is answered by one short-lived process per call.
    /// `svc.status` carries the marker because a tool-only package has no
    /// service state; a failed lookup falls back to the normal restart path.
    fn package_tool_only(&self, budget: &CallBudget, id: &str) -> bool {
        crate::face::support::rpc_result(
            self.config.paths.control_dir(),
            "svc.status",
            json!({ "id": id }),
            budget,
        )
        .ok()
        .and_then(|status| status.pointer("/summary/toolOnly").and_then(Value::as_bool))
        .unwrap_or(false)
    }

    fn restart_package(
        &self,
        budget: &CallBudget,
        id: &str,
    ) -> Result<(), crate::face::support::RpcFailure> {
        crate::face::support::rpc_result(
            self.config.paths.control_dir(),
            "svc.restart",
            json!({ "id": id }),
            budget,
        )
        .map(|_| ())
    }

    /// Put the captured bytes back without promoting the failed document to
    /// last-good. With no captured bytes (a fresh config) the packaged template
    /// is restored instead.
    fn restore_previous(&self, id: &str, previous: Option<&[u8]>) -> bool {
        let bytes = match previous {
            Some(bytes) => Some(bytes.to_vec()),
            None => plugin::config_template(&self.config.paths, id).map(|(bytes, _)| bytes),
        };
        let Some(bytes) = bytes else {
            return false;
        };
        crate::manage::ops::config::restore_config(&self.config.paths, id, &bytes).is_ok()
    }
}

/// 配置表单失败在两处路由（普通插件、应用组件 tab）共用的响应映射。
pub(super) fn form_error_response(noun: &str, id: &str, error: FormError) -> Response {
    match error {
        FormError::NoConfig => {
            error_response(404, "not_found", &format!("{noun} {id} has no config"))
        }
        FormError::NoSchema => error_response(
            404,
            "not_found",
            &format!("{noun} {id} has no config schema"),
        ),
        FormError::Schema(reason) => error_response(409, "conflict", &reason),
        FormError::BadRequest { message, fields } => {
            let fields: Vec<Value> = fields
                .iter()
                .map(|field| {
                    json!({
                        "key": field.key,
                        "kind": field.kind,
                        "message": field.message,
                    })
                })
                .collect();
            Response::json(
                400,
                &json!({
                    "error": {
                        "code": "bad_request",
                        "message": message,
                        "fields": fields,
                    }
                }),
            )
        }
        FormError::Problem(error) => problem_error_response(&error),
    }
}

/// What a save+restart did, so the response text and its tests agree.
#[derive(Debug, PartialEq, Eq)]
enum Restart {
    Restarted,
    RolledBack { running: bool },
    RollbackFailed,
}

/// Restart, and on failure restore the previous config and try once more.
/// Split out from the face so the sequence has a test seam without a daemon.
fn restart_with_rollback(
    restart: &dyn Fn() -> Result<(), String>,
    restore: &dyn Fn() -> bool,
) -> Restart {
    if restart().is_ok() {
        return Restart::Restarted;
    }
    if !restore() {
        return Restart::RollbackFailed;
    }
    Restart::RolledBack {
        running: restart().is_ok(),
    }
}

fn saved_body(changed: Option<usize>, restarted: bool) -> Value {
    let mut body = json!({ "ok": true });
    if let Some(changed) = changed {
        body["changed"] = json!(changed);
    }
    if restarted {
        body["restarted"] = json!(true);
    }
    body
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_successful_restart_does_not_touch_the_previous_config() {
        let outcome = restart_with_rollback(&|| Ok(()), &|| panic!("must not roll back"));
        assert_eq!(outcome, Restart::Restarted);
    }

    #[test]
    fn a_failed_restart_restores_and_restarts_again() {
        let calls = std::cell::Cell::new(0);
        let restart = || {
            calls.set(calls.get() + 1);
            if calls.get() == 1 {
                Err("boom".into())
            } else {
                Ok(())
            }
        };
        let restored = std::cell::Cell::new(false);
        let outcome = restart_with_rollback(&restart, &|| {
            restored.set(true);
            true
        });
        assert_eq!(outcome, Restart::RolledBack { running: true });
        assert!(restored.get());
        assert_eq!(calls.get(), 2);
    }

    #[test]
    fn a_restored_config_that_still_does_not_start_is_reported() {
        let calls = std::cell::Cell::new(0);
        let restart = || {
            calls.set(calls.get() + 1);
            Err("boom".into())
        };
        let outcome = restart_with_rollback(&restart, &|| true);
        assert_eq!(outcome, Restart::RolledBack { running: false });
        assert_eq!(calls.get(), 2);
    }

    #[test]
    fn a_failed_restore_is_reported_without_a_second_restart() {
        let calls = std::cell::Cell::new(0);
        let restart = || {
            calls.set(calls.get() + 1);
            Err("boom".into())
        };
        let outcome = restart_with_rollback(&restart, &|| false);
        assert_eq!(outcome, Restart::RollbackFailed);
        assert_eq!(calls.get(), 1);
    }
}
