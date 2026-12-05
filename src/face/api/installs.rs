//! `POST/GET/DELETE /api/v1/installs`: host-owned catalog install jobs.
//!
//! The request names a catalog entry; the host checks space/root, then the job
//! thread asks the store for the bytes and installs them through the same
//! `plugin.install` path the CLI uses. The browser never sees a blob.

use std::path::Path;

use serde_json::{json, Value};

use super::*;
use crate::face::install_job::{Request, StartError};

impl ApiFace {
    /// `POST /api/v1/installs` — precheck, then start one job.
    pub(super) fn installs_create(&self, call: &ApiCall<'_>) -> Response {
        let mut request: Request = match serde_json::from_slice(call.body()) {
            Ok(request) => request,
            Err(error) => {
                return error_response(400, "invalid", &format!("invalid install body: {error}"))
            }
        };
        if request.source.as_deref().unwrap_or("catalog") != "catalog" {
            return error_response(400, "invalid", "source must be catalog");
        }
        let store = request
            .store
            .take()
            .unwrap_or_else(|| crate::selfinstall::upgrade::STORE_ID.to_string());
        if !crate::kernel::registry::valid_id(&store) || store == "svc" {
            return error_response(400, "invalid", "invalid store id");
        }
        if !crate::kernel::registry::valid_id(&request.id) || request.id == "svc" {
            return error_response(400, "invalid", "invalid plugin id");
        }
        if request.name.trim().is_empty()
            || request.version.trim().is_empty()
            || request.platform.trim().is_empty()
        {
            return error_response(400, "invalid", "name, version and platform are required");
        }
        if request.size == 0 {
            return error_response(400, "invalid", "size must be positive");
        }
        let strategy = request.strategy.as_deref().unwrap_or("replace").to_string();
        if strategy != "replace" && strategy != "keep-old" {
            return error_response(400, "invalid", "strategy must be replace or keep-old");
        }
        // The caller names the domain; the host never reads it from the
        // package (ADR-0050). `core` is the settings-page upgrade path.
        let domain = match request.domain.as_deref() {
            None => crate::manage::Domain::Plugin,
            Some(text) => match crate::manage::Domain::parse(text) {
                Some(domain) => domain,
                None => return error_response(400, "invalid", "domain must be plugin or core"),
            },
        };
        request.store = Some(store);
        request.strategy = Some(strategy);

        // The same root decision the streamed upload uses; a refusal already
        // carries the 507 payload the console renders.
        let root = match crate::manage::ops::install_plugin::install_root(
            &self.config.paths,
            domain,
            &request.id,
            request.root.as_deref().map(Path::new),
            request.size,
        ) {
            Ok(root) => root,
            Err(error) => {
                return precheck_refusal(&error);
            }
        };
        match self.jobs.start(self.config.clone(), request, root, domain) {
            Ok(job) => Response::json(202, &json!({ "job": job })),
            Err(StartError::Busy(id)) => Response::json(
                409,
                &json!({
                    "error": {
                        "code": "install_busy",
                        "message": format!("install job {id} is already running"),
                        "data": { "job": id },
                    }
                }),
            ),
            Err(StartError::Spawn(message)) => error_response(
                500,
                "internal",
                &format!("cannot start install job: {message}"),
            ),
        }
    }

    /// `GET /api/v1/installs` — active and recent jobs, newest first.
    pub(super) fn installs_list(&self, _call: &ApiCall<'_>) -> Response {
        Response::json(200, &json!({ "jobs": self.jobs.list() }))
    }

    /// `GET /api/v1/installs/{job}`.
    pub(super) fn installs_get(&self, call: &ApiCall<'_>) -> Response {
        let id: u64 = match call.param("job").parse() {
            Ok(id) => id,
            Err(_) => return error_response(400, "invalid", "invalid job id"),
        };
        match self.jobs.get(id) {
            Some(job) => Response::json(200, &job),
            None => error_response(404, "not_found", &format!("unknown install job: {id}")),
        }
    }

    /// `DELETE /api/v1/installs/{job}` — best-effort cancel.
    pub(super) fn installs_cancel(&self, call: &ApiCall<'_>) -> Response {
        let id: u64 = match call.param("job").parse() {
            Ok(id) => id,
            Err(_) => return error_response(400, "invalid", "invalid job id"),
        };
        match self.jobs.cancel(id) {
            Some(job) => Response::json(202, &json!({ "cancelled": true, "job": job })),
            None => error_response(404, "not_found", &format!("unknown install job: {id}")),
        }
    }
}

/// The precheck refusal with its machine-readable space payload. The streamed
/// install face writes `support::problem_response` as a whole HTTP response;
/// here the body is just the JSON envelope, so build it from the same values.
fn precheck_refusal(error: &crate::kernel::failure::ProblemError) -> Response {
    let status = support::status_for_problem_error(error);
    let mut body = json!({
        "error": {
            "code": support::code_for(status),
            "message": error.detail(),
        }
    });
    if let Some(shortfall) = error.shortfall() {
        body["error"]["data"] = serde_json::to_value(shortfall).unwrap_or(Value::Null);
    }
    Response::json(status, &body)
}
