//! Plugin config endpoints: the raw text surface and the schema-form surface.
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
        if let Err(response) = self.require_plugin(budget, id) {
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
        if let Err(response) = self.require_plugin(budget, id) {
            return response;
        }
        let _guard = plugin::config_lock();
        let _lock = match plugin::lock_config(&self.config.paths, id) {
            Ok(lock) => lock,
            Err(error) => return problem_error_response(&error),
        };
        match plugin::replace_config(&self.config.paths, id, body, true) {
            Ok(()) => Response::json(200, &json!({ "ok": true })),
            Err(error) => problem_error_response(&error),
        }
    }

    fn reset_config_rpc(&self, budget: &CallBudget, id: &str) -> Response {
        if let Err(response) = self.require_plugin(budget, id) {
            return response;
        }
        let Some((template, _)) = plugin::config_template(&self.config.paths, id) else {
            return error_response(
                404,
                "not_found",
                &format!("plugin {} has no config template", id),
            );
        };
        let _guard = plugin::config_lock();
        let _lock = match plugin::lock_config(&self.config.paths, id) {
            Ok(lock) => lock,
            Err(error) => return problem_error_response(&error),
        };
        match plugin::replace_config(&self.config.paths, id, &template, true) {
            Ok(()) => Response::json(200, &json!({ "ok": true })),
            Err(error) => problem_error_response(&error),
        }
    }

    fn get_config_form_rpc(&self, budget: &CallBudget, id: &str) -> Response {
        if let Err(response) = self.require_plugin(budget, id) {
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
        if let Err(response) = self.require_plugin(budget, id) {
            return response;
        }
        let _guard = plugin::config_lock();
        let _lock = match plugin::lock_config(&self.config.paths, id) {
            Ok(lock) => lock,
            Err(error) => return problem_error_response(&error),
        };
        match config_form::apply_form(&self.config.paths, id, body) {
            Ok(changed) => Response::json(200, &json!({ "ok": true, "changed": changed })),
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
}
