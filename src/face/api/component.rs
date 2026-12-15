//! 复合应用包的组件控制台路由（#952）。
//!
//! 只暴露运行时需要的四个动作：查看组件实例、读写主插件自己的组件配置、
//! 打开组件自带 UI 的受限 token、读取某个组件实例的日志。安装/卸载与
//! 应用 flow 由 #955 接线，这里不重复。

use super::*;

use crate::manage::model::layout::{current_version_at, package_dir};
use crate::server::auth::lan;

struct ComponentTarget {
    effective: Vec<u8>,
}

impl ApiFace {
    fn component_target(&self, app: &str, dep: &str) -> Result<ComponentTarget, Response> {
        if !crate::kernel::registry::valid_id(app) || !crate::kernel::registry::valid_id(dep) {
            return Err(error_response(
                400,
                "invalid",
                "invalid app or component id",
            ));
        }
        let paths = &self.config.paths;
        let app_dir = package_dir(paths, app)
            .ok_or_else(|| error_response(404, "not_found", &format!("unknown app: {}", app)))?;
        let version = current_version_at(&app_dir)
            .ok_or_else(|| error_response(404, "not_found", &format!("unknown app: {}", app)))?;
        let version_dir = app_dir.join(version);
        let manifest_bytes = std::fs::read(version_dir.join("manifest.json")).map_err(|error| {
            error_response(500, "internal", &format!("read manifest: {}", error))
        })?;
        let manifest = crate::manage::parse_manifest(&manifest_bytes)
            .map_err(|error| problem_error_response(&error))?;
        let reference = manifest
            .components
            .iter()
            .find(|reference| reference.id == dep)
            .ok_or_else(|| {
                error_response(
                    404,
                    "not_found",
                    &format!("{} does not depend on component {}", app, dep),
                )
            })?;
        let install = crate::manage::resolve_component(paths, reference, Some(&version_dir))
            .map_err(|error| problem_error_response(&error))?;
        let config_path =
            crate::manage::model::component::app_component_config_path(paths, app, dep)
                .ok_or_else(|| {
                    error_response(404, "not_found", &format!("unknown app: {}", app))
                })?;
        let template_path = install
            .manifest
            .config
            .as_deref()
            .unwrap_or("config/config");
        let effective = std::fs::read(&config_path)
            .unwrap_or_else(|_| std::fs::read(install.dir.join(template_path)).unwrap_or_default());
        Ok(ComponentTarget { effective })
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
        let target = match self.component_target(&app, &dep) {
            Ok(target) => target,
            Err(response) => return response,
        };
        Response::new(200, "text/plain; charset=utf-8", target.effective)
    }

    pub(super) fn app_component_config_put(&self, call: &ApiCall<'_>) -> Response {
        let app = call.param("app");
        let dep = call.param("dep");
        if let Err(response) = self.component_target(&app, &dep).map(|_| ()) {
            return response;
        }
        let body = call.body();
        if let Err(error) = crate::manage::model::component::write_app_component_config(
            &self.config.paths,
            &app,
            &dep,
            body,
        ) {
            return problem_error_response(&error);
        }
        Response::json(200, &json!({ "saved": true }))
    }

    pub(super) fn app_component_ui_token(&self, call: &ApiCall<'_>) -> Response {
        let app = call.param("app");
        let dep = call.param("dep");
        if let Err(response) = self.component_target(&app, &dep).map(|_| ()) {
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
        let token = match self.lan.lock() {
            Ok(mut state) => state.issue_plugin_token(&scope),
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
