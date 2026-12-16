//! 复合应用包的组件控制台路由（#952）。
//!
//! 只暴露运行时需要的四个动作：查看组件实例、读写主插件自己的组件配置、
//! 打开组件自带 UI 的受限 token、读取某个组件实例的日志。安装/卸载与
//! 应用 flow 由 #955 接线，这里不重复。

use super::*;

use crate::manage::model::layout::package_dir;
use crate::server::auth::lan;

impl ApiFace {
    fn component_effective(&self, app: &str, dep: &str) -> Result<Vec<u8>, Response> {
        if !crate::kernel::registry::valid_id(app) || !crate::kernel::registry::valid_id(dep) {
            return Err(error_response(
                400,
                "invalid",
                "invalid app or component id",
            ));
        }
        crate::manage::ops::component::app_component_effective_config(&self.config.paths, app, dep)
            .map_err(|error| match error.problem {
                crate::kernel::failure::Problem::UnknownPlugin => {
                    error_response(404, "not_found", error.detail())
                }
                _ => problem_error_response(&error),
            })
    }

    pub(super) fn app_components(&self, call: &ApiCall<'_>) -> Response {
        let app = call.param("app");
        if package_dir(&self.config.paths, &app).is_none() {
            return error_response(404, "not_found", &format!("unknown app: {}", app));
        }
        match self.rpc(call.budget(), "app.components", json!({ "app": app })) {
            Ok(value) => Response::json(200, &value),
            Err(response) => response,
        }
    }

    pub(super) fn app_component_config_get(&self, call: &ApiCall<'_>) -> Response {
        let app = call.param("app");
        let dep = call.param("dep");
        let effective = match self.component_effective(&app, &dep) {
            Ok(effective) => effective,
            Err(response) => return response,
        };
        Response::new(200, "text/plain; charset=utf-8", effective)
    }

    pub(super) fn app_component_config_put(&self, call: &ApiCall<'_>) -> Response {
        let app = call.param("app");
        let dep = call.param("dep");
        if let Err(response) = self.component_effective(&app, &dep).map(|_| ()) {
            return response;
        }
        let body = call.body();
        if let Err(error) = crate::manage::ops::component::write_app_component_config(
            &self.config.paths,
            &app,
            &dep,
            body,
        ) {
            return problem_error_response(&error);
        }
        Response::json(200, &json!({ "saved": true }))
    }

    pub(super) fn app_component_config_form_get(&self, call: &ApiCall<'_>) -> Response {
        let app = call.param("app");
        let dep = call.param("dep");
        if let Err(response) = self.component_effective(&app, &dep).map(|_| ()) {
            return response;
        }
        match crate::manage::ops::component::read_component_form(&self.config.paths, &app, &dep) {
            Ok(view) => Response::json(200, &view.to_json()),
            Err(error) => component_form_error(&dep, error),
        }
    }

    pub(super) fn app_component_config_form_put(&self, call: &ApiCall<'_>) -> Response {
        let app = call.param("app");
        let dep = call.param("dep");
        if let Err(response) = self.component_effective(&app, &dep).map(|_| ()) {
            return response;
        }
        match crate::manage::ops::component::apply_component_form(
            &self.config.paths,
            &app,
            &dep,
            call.body(),
        ) {
            Ok(changed) => Response::json(200, &json!({ "saved": true, "changed": changed })),
            Err(error) => component_form_error(&dep, error),
        }
    }

    pub(super) fn app_component_ui_token(&self, call: &ApiCall<'_>) -> Response {
        let app = call.param("app");
        let dep = call.param("dep");
        if let Err(response) = self.component_effective(&app, &dep).map(|_| ()) {
            return response;
        }
        if crate::manage::component_web_assets(&self.config.paths, &app, &dep).is_none() {
            return error_response(
                404,
                "not_found",
                &format!("component {} has no web UI", dep),
            );
        }
        let scope = crate::manage::ui_scope(&app, &dep);
        let Some(binding) =
            crate::manage::ops::component::component_scope_binding(&self.config.paths, &app, &dep)
        else {
            return error_response(404, "not_found", "component is not resolvable");
        };
        let token = match self.lan.lock() {
            Ok(mut state) => state.issue_plugin_token_for(&scope, Some(binding)),
            Err(_) => return error_response(500, "internal", "auth state unavailable"),
        };
        Response::json(
            200,
            &json!({
                "token": token,
                "url": format!("/plugin-ui/{}/{}/", scope, token),
                "expiresIn": lan::plugin_token_ttl_secs(),
                "app": app,
                "dep": dep,
            }),
        )
    }

    pub(super) fn app_component_logs(&self, call: &ApiCall<'_>) -> Response {
        let app = call.param("app");
        let dep = call.param("dep");
        let value = match self.rpc(call.budget(), "app.components", json!({ "app": app })) {
            Ok(value) => value,
            Err(response) => return response,
        };
        let Some(instance) = value
            .get("components")
            .and_then(Value::as_array)
            .and_then(|rows| rows.iter().find(|row| row["dep"] == dep))
            .and_then(|row| row.get("instanceId"))
            .and_then(Value::as_str)
        else {
            return error_response(404, "not_found", &format!("no log for {}", dep));
        };
        self.tail_log_rpc(instance, call.query())
    }
}

fn component_form_error(dep: &str, error: crate::manage::ops::config_form::FormError) -> Response {
    use crate::manage::ops::config_form::FormError;
    match error {
        FormError::NoConfig => error_response(
            404,
            "not_found",
            &format!("component {} has no config", dep),
        ),
        FormError::NoSchema => error_response(
            404,
            "not_found",
            &format!("component {} has no config schema", dep),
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
