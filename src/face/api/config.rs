//! Config endpoints for both install domains.
//!
//! The raw text surface and the schema-form surface are the same verbs for a
//! plugin and for a host-managed core package (ADR-0050); only the directory
//! they resolve to differs, and `manage::model::layout::package_dir` answers
//! that. A saved system component is restarted by the host because a core
//! package has no start/stop surface of its own: that restart is the only way
//! the new config takes effect.
//!
//! Split out of `api.rs` to keep that file inside the production-line budget.
//! Both writers take the same config lock; the form path then defers to
//! `manage::ops::config_form`, which runs `configCheck` and last-good.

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
        let previous = self.read_active_config(id);
        match plugin::replace_config_from(
            &self.config.paths,
            id,
            plugin::ConfigSource::Text(body.to_vec()),
        ) {
            Ok(_) => self.after_save(budget, id, host_managed, previous, None),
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
            Ok(_) => self.after_save(budget, id, host_managed, previous, None),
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
            config_form::apply_form(&self.config.paths, id, body)
        };
        match result {
            Ok(changed) => self.after_save(budget, id, host_managed, previous, Some(changed)),
            Err(FormError::NoConfig) => {
                error_response(404, "not_found", &format!("plugin {} has no config", id))
            }
            Err(FormError::NoSchema) => error_response(
                404,
                "not_found",
                &format!("plugin {} has no config schema", id),
            ),
            Err(FormError::Schema(reason)) => error_response(409, "conflict", &reason),
            Err(FormError::BadRequest { message, fields }) => {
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
            Err(FormError::Problem(error)) => problem_error_response(&error),
        }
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
    fn after_save(
        &self,
        budget: &CallBudget,
        id: &str,
        host_managed: bool,
        previous: Option<Vec<u8>>,
        changed: Option<usize>,
    ) -> Response {
        // A saved MCP config may not point the component back at svcd's own
        // face (ADR-0050). The check runs on the bytes that are now active, so
        // it sees the whole document regardless of which writer produced it.
        let bind = self
            .lan
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .bind;
        let current = self.read_active_config(id);
        if let Err(error) = crate::manage::ops::mcp_guard::validate(
            id,
            current.as_deref().unwrap_or_default(),
            bind,
        ) {
            let restored = self.restore_config(id, previous);
            return error_response(
                409,
                "conflict",
                &format!(
                    "{}；{}",
                    error.detail(),
                    if restored {
                        "已回滚上一份配置"
                    } else {
                        "回滚上一份配置失败，请检查配置文件"
                    }
                ),
            );
        }
        if !host_managed {
            return Response::json(200, &saved_body(changed, false));
        }
        match self.restart_package(budget, id) {
            Ok(()) => Response::json(200, &saved_body(changed, true)),
            Err(failure) => {
                let restored = self.restore_config(id, previous);
                // Start the rolled-back config so the component is not left
                // stopped; a failure here is reported inside the message.
                let restart = self.restart_package(budget, id);
                let outcome = match restart {
                    Ok(()) => "the previous config is running again",
                    Err(error) => {
                        let _ = error;
                        "the previous config was restored but the component did not start"
                    }
                };
                error_response(
                    502,
                    "restart_failed",
                    &format!(
                        "{} did not start with the new config ({}); {}; {}",
                        id,
                        failure.message,
                        if restored {
                            outcome
                        } else {
                            "restoring the previous config failed"
                        },
                        "check the component log under 设置 → 系统组件"
                    ),
                )
            }
        }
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

    fn restore_config(&self, id: &str, previous: Option<Vec<u8>>) -> bool {
        let source = match previous {
            Some(bytes) => plugin::ConfigSource::Text(bytes),
            None => plugin::ConfigSource::Reset,
        };
        plugin::replace_config_from(&self.config.paths, id, source).is_ok()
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
