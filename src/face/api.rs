//! `/api/v1` face: URL → capability projection.
//!
//! #113 moved `GET /api/v1/version` through the S4 seam, #116 added the first
//! `Blocking` route, and #117 moves the remaining management JSON routes here.
//! Blob/file downloads (#118) and uploads (#119) are claimed by their own
//! stream faces before the body is read; #120 moved export spk/spkb to
//! `face/export.rs`; #121 moved package import/install to `face/install.rs`.
//! The plugin UI streams keep their own path (#122). This face owns the
//! ordinary management surface, the console page and login/logout.

use std::io;
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

use crate::face::asset::AssetStream;
use crate::face::console_events::{ConsoleHub, ConsoleSse};
use crate::face::console_ws::ConsoleWs;
use crate::face::install_job;
use crate::kernel::schema::{MAX_PROTOCOL, MAX_SCHEMA};
use crate::manage as plugin;
use crate::platform::config::Config;
use crate::platform::log::{self, Level};
use crate::server::auth::lan::{self, AuthKind, Lan};
use crate::server::http::model as http;
use crate::server::http::{Completion, Exchange, Face, Request, Response, Route};

use super::reply::{
    cap_log, decode, download_response, error_response, method_not_allowed, problem_error_response,
    project_service, rpc_error, safe_filename, summary_response,
};
use super::routes::{self, Endpoint};

mod config;
mod disk;
mod dispatch;
mod installs;
mod logs;
mod orchestrate;
mod settings;
mod upgrade;

use self::dispatch::{console_response, handler_for};

use super::blob;
use super::console;
use super::export;
use super::support::{self, CallBudget};

/// One ordinary API handler: the macro table stores a function pointer, so
/// dispatch is a table lookup instead of a `match` arm per endpoint.
#[derive(Clone, Copy)]
enum HandlerKind {
    Response(fn(&ApiFace, &ApiCall<'_>) -> Response),
}

/// Everything a handler needs from the matched request. This is the one place
/// that turns a path parameter, query string, body and budget into values, so
/// handlers do not repeat the closure plumbing the old per-endpoint dispatch carried.
pub(crate) struct ApiCall<'a> {
    request: &'a Request,
    matched: &'a routes::Matched<'a>,
    budget: CallBudget,
}

impl<'a> ApiCall<'a> {
    fn new(request: &'a Request, matched: &'a routes::Matched<'a>) -> ApiCall<'a> {
        ApiCall {
            request,
            matched,
            budget: CallBudget::from_request(request),
        }
    }

    pub(crate) fn param(&self, name: &str) -> String {
        self.matched.param(name).map(decode).unwrap_or_default()
    }

    pub(crate) fn query(&self) -> &'a str {
        routes::split_query(&self.request.path).1
    }

    pub(crate) fn body(&self) -> &'a [u8] {
        &self.request.body
    }

    pub(crate) fn budget(&self) -> &CallBudget {
        &self.budget
    }
}

/// The ordinary `/api/v1` rows. A method miss is a 405; historical 404 rows
/// use `api_quiet_routes!` below. Only method, path and handler are written.
macro_rules! api_routes {
    ($($method:ident $path:literal => $handler:ident),* $(,)?) => {
        static API_CLAIM_ROUTES: &[crate::face::routes::ApiRouteDef] = &[
            $(crate::face::routes::ApiRouteDef::api(
                stringify!($method),
                $path,
                stringify!($handler),
                false,
            ),)*
        ];
        static API_CLAIM_HANDLERS: &[(&str, HandlerKind)] = &[
            $((stringify!($handler), HandlerKind::Response(ApiFace::$handler)),)*
        ];
    };
}

/// The rare POST that reads a JSON body. Same line shape; the block name is
/// the body policy, so callers never pass a body flag.
macro_rules! api_json_routes {
    ($($method:ident $path:literal => $handler:ident),* $(,)?) => {
        static API_JSON_ROUTES: &[crate::face::routes::ApiRouteDef] = &[
            $(crate::face::routes::ApiRouteDef::json(
                stringify!($method),
                $path,
                stringify!($handler),
            ),)*
        ];
        static API_JSON_HANDLERS: &[(&str, HandlerKind)] = &[
            $((stringify!($handler), HandlerKind::Response(ApiFace::$handler)),)*
        ];
    };
}

api_json_routes! {
    POST   "/api/v1/trust"                    => trust_add,
    POST   "/api/v1/installs"                 => installs_create,
}

/// The historical 404-on-method-miss rows. Same line shape as `api_routes!`.
macro_rules! api_quiet_routes {
    ($($method:ident $path:literal => $handler:ident),* $(,)?) => {
        static API_QUIET_ROUTES: &[crate::face::routes::ApiRouteDef] = &[
            $(crate::face::routes::ApiRouteDef::api(
                stringify!($method),
                $path,
                stringify!($handler),
                true,
            ),)*
        ];
        static API_QUIET_HANDLERS: &[(&str, HandlerKind)] = &[
            $((stringify!($handler), HandlerKind::Response(ApiFace::$handler)),)*
        ];
    };
}

api_routes! {
    GET    "/api/v1/config/{id}"              => config_get,
    PUT    "/api/v1/config/{id}"              => config_put,
    POST   "/api/v1/config/{id}/reset"        => config_reset,
    GET    "/api/v1/config/{id}/form"         => config_form_get,
    PUT    "/api/v1/config/{id}/form"         => config_form_put,
    GET    "/api/v1/export/{id}/config"       => export_config,
    GET    "/api/v1/trust"                    => trust_list,
    DELETE "/api/v1/trust/{key}"              => trust_remove,
    GET    "/api/v1/upgrade/check"            => upgrade_check,
    POST   "/api/v1/upgrade/apply"            => upgrade_apply,
    GET    "/api/v1/installs"                 => installs_list,
    GET    "/api/v1/installs/{job}"           => installs_get,
    DELETE "/api/v1/installs/{job}"           => installs_cancel,
    GET    "/api/v1/settings"                 => settings,
    PUT    "/api/v1/settings"                 => settings_put,
    GET    "/api/v1/logs"                     => daemon_logs,
    DELETE "/api/v1/logs"                     => daemon_logs_clear,
    GET    "/api/v1/logs/{id}"                => logs,
    DELETE "/api/v1/logs/{id}"                => logs_clear,
    POST   "/api/v1/plugins/{id}/ui-token"    => plugin_ui_token,
}

api_quiet_routes! {
    GET    "/api/v1/version"                  => version,
    GET    "/api/v1/compat"                   => compat,
    GET    "/api/v1/disk"                     => disk,
    GET    "/api/v1/auth"                     => auth,
    GET    "/api/v1/services"                 => services,
    GET    "/api/v1/services/{id}"            => service_status,
    POST   "/api/v1/services/{id}/start"      => service_start,
    POST   "/api/v1/services/{id}/stop"       => service_stop,
    POST   "/api/v1/services/{id}/restart"    => service_restart,
    POST   "/api/v1/services/{id}/enable"     => service_enable,
    POST   "/api/v1/services/{id}/disable"    => service_disable,
    DELETE "/api/v1/plugins/{id}"             => plugin_uninstall,
    GET    "/api/v1/plugins/{id}/icon"        => plugin_icon,
    GET    "/api/v1/plugins/{id}/manifest"    => plugin_manifest,
    DELETE "/api/v1/blobs/{id}"               => blob_delete,
    DELETE "/api/v1/file/{id}"                => file_delete,
}

/// Every macro-declared row, in table order.
pub(crate) fn route_defs() -> impl Iterator<Item = &'static crate::face::routes::ApiRouteDef> {
    API_CLAIM_ROUTES
        .iter()
        .chain(API_JSON_ROUTES)
        .chain(API_QUIET_ROUTES)
        .chain(orchestrate::ROUTES)
}

/// The management API face.
pub struct ApiFace {
    config: Arc<Config>,
    lan: Arc<Mutex<Lan>>,
    jobs: Arc<install_job::Jobs>,
    /// The console's host → client snapshot bus. The daemon publishes; the
    /// `/api/v1/events` handler subscribes.
    console: Arc<ConsoleHub>,
}

impl ApiFace {
    pub fn new(config: Arc<Config>, lan: Arc<Mutex<Lan>>, console: Arc<ConsoleHub>) -> ApiFace {
        ApiFace {
            config,
            lan,
            jobs: Arc::new(install_job::Jobs::new()),
            console,
        }
    }

    /// `/api/v1/ws`：控制台唯一的实时通道（#564）。
    ///
    /// 拒绝必须在返回流之前做完，否则浏览器只会看到一条被关掉的 WebSocket。
    /// 与 SSE 不同，WebSocket 不受同源策略约束：跨站页面也能直接连
    /// `ws://127.0.0.1:8787`，所以这里无条件校验 `Origin`（非浏览器客户端不带
    /// 这个头，不构成 CSRF 通道）。
    fn console_ws(&self, request: &Request) -> Exchange {
        if http::header(&request.headers, "origin").is_some()
            && !http::same_origin(&request.headers)
        {
            return Exchange::Stream(Box::new(AssetStream::error(
                403,
                "forbidden",
                "cross-origin WebSocket calls are not allowed",
            )));
        }
        if request.principal == AuthKind::Cookie
            && http::header(&request.headers, "origin").is_none()
        {
            return Exchange::Stream(Box::new(AssetStream::error(
                403,
                "forbidden",
                "Origin is required for cookie-authenticated WebSocket calls",
            )));
        }
        match crate::wire::ws::accept::ws_accept(&request.headers) {
            Ok(accept) => {
                Exchange::Stream(Box::new(ConsoleWs::new(accept, self.console.subscribe())))
            }
            Err(message) => Exchange::Stream(Box::new(AssetStream::response(
                http::response_with_headers(
                    426,
                    "text/plain; charset=utf-8",
                    &[
                        ("Upgrade".to_string(), "websocket".to_string()),
                        ("Sec-WebSocket-Version".to_string(), "13".to_string()),
                    ],
                    message.as_bytes(),
                ),
            ))),
        }
    }

    fn rpc(&self, budget: &CallBudget, method: &str, params: Value) -> Result<Value, Response> {
        support::rpc_result(self.config.paths.control_dir(), method, params, budget)
            .map_err(rpc_error)
    }

    fn require_plugin(&self, budget: &CallBudget, id: &str) -> Result<(), Response> {
        support::require_plugin_result(self.config.paths.control_dir(), id, budget)
            .map_err(rpc_error)
    }

    /// Project `svc.list` into the summaries the console consumes.
    fn list_services_rpc(&self, budget: &CallBudget) -> Response {
        match self.rpc(budget, "svc.list", json!({})) {
            Ok(value) => {
                let services: Vec<Value> = value
                    .get("services")
                    .and_then(Value::as_array)
                    .map(|services| {
                        services
                            .iter()
                            .filter_map(|service| project_service(service, &self.config.paths))
                            .collect()
                    })
                    .unwrap_or_default();
                Response::json(200, &json!({ "services": services }))
            }
            Err(response) => response,
        }
    }

    fn service_status_rpc(&self, budget: &CallBudget, id: &str) -> Response {
        match self.rpc(budget, "svc.status", json!({ "id": id })) {
            Ok(status) => Response::json(200, &status),
            Err(response) => response,
        }
    }

    fn service_action(&self, budget: &CallBudget, method: &str, id: &str) -> Response {
        match self.rpc(budget, method, json!({ "id": id })) {
            Ok(status) => summary_response(status),
            Err(response) => response,
        }
    }

    /// A store's control channel carries the download the host install job is
    /// waiting on; stopping or restarting it mid-transfer would strand the
    /// bytes. The job itself owns cleanup, so the service face refuses until
    /// the job is done or cancelled.
    fn store_install_guard(&self, id: &str) -> Option<Response> {
        let job = self.jobs.busy_store(id)?;
        Some(Response::json(
            409,
            &json!({
                "error": {
                    "code": "install_busy",
                    "message": format!("{id} 正在执行安装任务 {job}，完成或取消后再操作"),
                    "data": { "job": job },
                }
            }),
        ))
    }

    fn plugin_ui_token_rpc(&self, id: &str) -> Response {
        if crate::face::plugin_ui::web_assets_for(&self.config.paths, id).is_none() {
            if crate::kernel::registry::valid_id(id) {
                return error_response(404, "not_found", &format!("plugin {} has no web UI", id));
            }
            return error_response(404, "not_found", &format!("unknown plugin UI: {}", id));
        }
        let token = match self.lan.lock() {
            Ok(mut state) => state.issue_plugin_token(id),
            Err(_) => return error_response(500, "internal", "auth state unavailable"),
        };
        Response::json(
            200,
            &json!({
                "token": token,
                "url": format!("/plugin-ui/{}/{}/", id, token),
                "expiresIn": lan::plugin_token_ttl_secs(),
            }),
        )
    }

    /// The package's declared icon, served from the installed version dir.
    /// No transform: the file is already a browser format and the manifest
    /// rules cap its size.
    fn plugin_icon_rpc(&self, id: &str) -> Response {
        let Some(asset) = crate::manage::icon_asset(&self.config.paths, id) else {
            return error_response(404, "not_found", &format!("plugin {} has no icon", id));
        };
        match std::fs::read(&asset.path) {
            Ok(bytes) => Response::new(200, asset.mime, bytes)
                .with_header("Cache-Control", "no-cache")
                .with_header("X-Content-Type-Options", "nosniff"),
            Err(_) => error_response(
                404,
                "not_found",
                &format!("plugin {} icon is unreadable", id),
            ),
        }
    }

    fn uninstall_plugin_rpc(
        &self,
        budget: &CallBudget,
        id: &str,
        purge: bool,
        force: bool,
    ) -> Response {
        match self.rpc(
            budget,
            "plugin.uninstall",
            json!({ "id": id, "purge": purge, "force": force }),
        ) {
            Ok(_) => Response::json(200, &json!({ "ok": true })),
            Err(response) => response,
        }
    }

    fn export_config_rpc(&self, budget: &CallBudget, id: &str) -> Response {
        if let Err(response) = self.require_plugin(budget, id) {
            return response;
        }
        match plugin::export_config(&self.config.paths, id) {
            Ok((version, data)) => download_response(
                &format!("{}-{}.config", safe_filename(id), safe_filename(&version)),
                &data,
            ),
            Err(error) => problem_error_response(&error),
        }
    }

    fn trust_list(&self, _call: &ApiCall<'_>) -> Response {
        match crate::manage::check::trust::keys(&self.config.paths) {
            Ok(keys) => Response::json(
                200,
                &json!({
                    "keys": keys,
                    "directory": self.config.paths.trust_dir.to_string_lossy(),
                }),
            ),
            Err(error) => problem_error_response(&error),
        }
    }

    fn trust_add_rpc(&self, body: &[u8], query: &str) -> Response {
        let Some(key_id) = support::query_value(query, "key_id") else {
            return error_response(400, "bad_request", "key_id is required");
        };
        if body.is_empty() {
            return error_response(400, "bad_request", "empty public key");
        }
        match crate::manage::check::trust::add(&self.config.paths, &key_id, body) {
            Ok(path) => Response::json(
                200,
                &json!({
                    "keyId": key_id,
                    "path": path.to_string_lossy(),
                }),
            ),
            Err(error) => problem_error_response(&error),
        }
    }

    fn trust_remove_rpc(&self, key_id: &str) -> Response {
        match crate::manage::check::trust::remove(&self.config.paths, key_id) {
            Ok(true) => Response::json(200, &json!({ "keyId": key_id, "removed": true })),
            Ok(false) => error_response(
                404,
                "not_found",
                &format!("unknown trusted key: {}", key_id),
            ),
            Err(error) => problem_error_response(&error),
        }
    }

    fn compat(&self, _call: &ApiCall<'_>) -> Response {
        Response::json(
            200,
            &serde_json::to_value(crate::platform::compat::detect(
                &self.config.paths,
                MAX_SCHEMA,
                MAX_PROTOCOL,
            ))
            .unwrap_or(Value::Null),
        )
    }

    fn auth(&self, _call: &ApiCall<'_>) -> Response {
        match self.lan.lock() {
            Ok(state) => {
                // One face-neutral value, two renderers: auth.status and this
                // route both read LanStatus, so password_set has a single
                // derivation. The renderer still spells this protocol's keys;
                // the cross-surface test keeps the two shapes honest.
                let status = state.status();
                Response::json(
                    200,
                    &json!({
                        "bind": status.bind.to_string(),
                        "requestedBind": status.requested_bind.to_string(),
                        "authRequired": status.require_auth,
                        "passwordSet": status.password_set,
                    }),
                )
            }
            Err(_) => error_response(500, "internal", "auth state unavailable"),
        }
    }

    fn version(&self, _call: &ApiCall<'_>) -> Response {
        Response::json(
            200,
            &json!({
                "version": env!("CARGO_PKG_VERSION"),
                "protocol": 1,
                "platform": crate::platform::target(),
                "features": crate::platform::features::enabled().collect::<Vec<_>>(),
            }),
        )
    }

    fn services(&self, call: &ApiCall<'_>) -> Response {
        self.list_services_rpc(call.budget())
    }

    fn service_status(&self, call: &ApiCall<'_>) -> Response {
        self.service_status_rpc(call.budget(), &call.param("id"))
    }

    fn service_start(&self, call: &ApiCall<'_>) -> Response {
        self.service_action(call.budget(), "svc.start", &call.param("id"))
    }

    fn service_stop(&self, call: &ApiCall<'_>) -> Response {
        let id = call.param("id");
        if let Some(response) = self.store_install_guard(&id) {
            return response;
        }
        self.service_action(call.budget(), "svc.stop", &id)
    }

    /// The same sequence `svc restart` runs (stop action, tree termination,
    /// start action, spawn, started action). A plugin's own page uses it after
    /// writing a config the process only reads at startup.
    fn service_restart(&self, call: &ApiCall<'_>) -> Response {
        let id = call.param("id");
        if let Some(response) = self.store_install_guard(&id) {
            return response;
        }
        self.service_action(call.budget(), "svc.restart", &id)
    }

    fn service_enable(&self, call: &ApiCall<'_>) -> Response {
        self.service_action(call.budget(), "svc.enable", &call.param("id"))
    }

    fn service_disable(&self, call: &ApiCall<'_>) -> Response {
        self.service_action(call.budget(), "svc.disable", &call.param("id"))
    }

    fn plugin_ui_token(&self, call: &ApiCall<'_>) -> Response {
        self.plugin_ui_token_rpc(&call.param("id"))
    }

    fn plugin_icon(&self, call: &ApiCall<'_>) -> Response {
        self.plugin_icon_rpc(&call.param("id"))
    }

    /// `GET /api/v1/plugins/{id}/manifest`: the installed package's display
    /// fields, so a plugin the store has never seen still opens a detail
    /// dialog with its author, license, homepage and size (#447).
    fn plugin_manifest(&self, call: &ApiCall<'_>) -> Response {
        let id = call.param("id");
        match crate::manage::manifest_view(&self.config.paths, &id) {
            Some(view) => Response::json(200, &view).with_header("Cache-Control", "no-store"),
            None => error_response(
                404,
                "not_found",
                &format!("plugin {id} has no readable manifest"),
            ),
        }
    }

    /// `DELETE /api/v1/blobs/{id}`: release a transfer artifact instead of
    /// waiting for `temp_retention_secs`. The store calls this right after the
    /// browser has the package bytes, which is what makes an install's disk
    /// peak one package instead of two (#291).
    fn blob_delete(&self, call: &ApiCall<'_>) -> Response {
        if crate::platform::storage::forget_blob(&self.config.paths, &call.param("id")) {
            Response::json(200, &json!({ "removed": true }))
        } else {
            error_response(404, "not_found", "no such blob")
        }
    }

    /// `DELETE /api/v1/file/{id}`: the manifest and its parts are one unit, so
    /// the whole bundle goes. `GET /api/v1/files/{id}` is the download alias;
    /// it is not a delete route.
    fn file_delete(&self, call: &ApiCall<'_>) -> Response {
        if crate::platform::storage::forget_file(&self.config.paths, &call.param("id")) {
            Response::json(200, &json!({ "removed": true }))
        } else {
            error_response(404, "not_found", "no such file")
        }
    }

    fn plugin_uninstall(&self, call: &ApiCall<'_>) -> Response {
        let purge = support::query_bool(call.query(), "purge").unwrap_or(false);
        // `force=true` forgets the record of a plugin whose root is not
        // available; without it the daemon answers 409 with the volume path.
        let force = support::query_bool(call.query(), "force").unwrap_or(false);
        self.uninstall_plugin_rpc(call.budget(), &call.param("id"), purge, force)
    }

    fn export_config(&self, call: &ApiCall<'_>) -> Response {
        self.export_config_rpc(call.budget(), &call.param("id"))
    }

    fn trust_add(&self, call: &ApiCall<'_>) -> Response {
        self.trust_add_rpc(call.body(), call.query())
    }

    fn trust_remove(&self, call: &ApiCall<'_>) -> Response {
        self.trust_remove_rpc(&call.param("key"))
    }

    fn login(&self, request: &Request) -> Response {
        let password = http::header(&request.headers, "authorization")
            .and_then(|value| value.strip_prefix("Bearer "))
            .map(str::trim)
            .map(str::to_string)
            .or_else(|| {
                serde_json::from_slice::<Value>(&request.body)
                    .ok()
                    .and_then(|value| {
                        value
                            .get("password")
                            .or_else(|| value.get("token"))
                            .and_then(Value::as_str)
                            .map(str::to_string)
                    })
            });
        let Some(password) = password else {
            return error_response(401, "unauthorized", "password required");
        };
        let session = match self.lan.lock() {
            Ok(mut state) => match state.login(&password) {
                Ok(session) => session,
                Err(message) => return error_response(401, "unauthorized", &message),
            },
            Err(_) => return error_response(500, "internal", "auth state unavailable"),
        };
        let mut response = Response::json(200, &json!({ "ok": true }));
        for (name, value) in lan::cookie_headers(&session) {
            response = response.with_header(name, value);
        }
        response
    }

    fn logout(&self, request: &Request) -> Response {
        if let Ok(mut state) = self.lan.lock() {
            state.logout(&request.headers);
        }
        let mut response = Response::json(200, &json!({ "ok": true }));
        for (name, value) in lan::clear_cookie_headers() {
            response = response.with_header(name, value);
        }
        response
    }
}

impl Face for ApiFace {
    fn route(&self, method: &str, path: &str) -> Option<Route> {
        match routes::resolve(method, path) {
            routes::Match::Found(matched) if matched.spec.owner == routes::Owner::Api => {
                Some(matched.spec.route(&self.config.limits))
            }
            routes::Match::MethodNotAllowed { owners, spec, .. } if owners.api_claims() => {
                Some(spec.route_for_405())
            }
            _ => None,
        }
    }

    fn handle(&self, request: Request, done: Completion) {
        let matched = match routes::resolve(&request.method, &request.path) {
            routes::Match::Found(matched) => matched,
            routes::Match::MethodNotAllowed { allow, .. } => {
                done.complete(Exchange::Response(method_not_allowed(&allow)));
                return;
            }
            routes::Match::NotFound => {
                done.complete(Exchange::Response(error_response(
                    500,
                    "internal",
                    "face handled a route it did not claim",
                )));
                return;
            }
        };
        match matched.spec.endpoint {
            Endpoint::ExportSpk | Endpoint::ExportBundle => {
                let Some(target) = export::export_target(&request.method, &request.path) else {
                    done.complete(Exchange::Response(error_response(
                        500,
                        "internal",
                        "export route mismatch",
                    )));
                    return;
                };
                done.complete(Exchange::Stream(Box::new(export::ExportStream::open(
                    target,
                    self.config.paths.clone(),
                    self.config.settings.allow_insecure_install,
                ))));
            }
            Endpoint::BlobDownload | Endpoint::FileDownload => {
                let Some(target) = blob::download_target(&request.method, &request.path) else {
                    done.complete(Exchange::Response(error_response(
                        500,
                        "internal",
                        "download route mismatch",
                    )));
                    return;
                };
                done.complete(Exchange::Stream(Box::new(blob::DownloadStream::open(
                    &request,
                    target,
                    self.config.paths.clone(),
                ))));
            }
            Endpoint::ConsoleEvents => {
                done.complete(Exchange::Stream(Box::new(ConsoleSse::new(
                    self.console.subscribe(),
                ))));
            }
            Endpoint::ConsoleWs => {
                done.complete(self.console_ws(&request));
            }
            Endpoint::Login => {
                done.complete(Exchange::Response(self.login(&request)));
            }
            Endpoint::Logout => {
                done.complete(Exchange::Response(self.logout(&request)));
            }
            Endpoint::Console | Endpoint::ConsoleAsset => {
                done.complete(Exchange::Response(console_response(&request)));
            }
            Endpoint::UnknownApi => {
                done.complete(Exchange::Response(error_response(
                    404,
                    "not_found",
                    "unknown endpoint",
                )));
            }
            Endpoint::Api(name) => {
                if request.principal == AuthKind::Cookie
                    && http::is_write_method(&request.method)
                    && !http::csrf_ok(&request.headers)
                {
                    done.complete(Exchange::Response(error_response(
                        403,
                        "forbidden",
                        "cookie writes require Origin and X-Svcd-Csrf",
                    )));
                    return;
                }
                let Some(handler) = handler_for(name) else {
                    done.complete(Exchange::Response(error_response(
                        500,
                        "internal",
                        "no handler for route",
                    )));
                    return;
                };
                let call = ApiCall::new(&request, &matched);
                match handler {
                    HandlerKind::Response(handle) => {
                        done.complete(Exchange::Response(handle(self, &call)));
                    }
                }
            }
            _ => {
                done.complete(Exchange::Response(error_response(
                    500,
                    "internal",
                    "face handled a route it did not claim",
                )));
            }
        }
    }
}

#[cfg(test)]
mod tests;
