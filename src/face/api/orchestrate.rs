//! Orchestration routes (#501): the 编排 page reads the flow roster and the
//! run records, queues one manual run and cancels a run.
//!
//! Kept out of `api.rs` because that file is at its line budget; the methods are
//! still inherent on [`ApiFace`], so the route table in the parent module names
//! them like every other handler.
//!
//! A build without the `orchestrate` feature keeps the routes and answers 404.
//! The console probes `GET /api/v1/flows` and hides the tab when the daemon has
//! no orchestration, which is the one answer a 404 gives unambiguously.

use super::*;

/// The 编排 routes and their handlers live here rather than in `api.rs`: that
/// file is at its line budget, and these five rows are data, not dispatch
/// logic. `route_defs()` chains them and the handler lookup falls back to
/// them, so the wiring is the same one table (#501).
pub(super) static ROUTES: &[routes::ApiRouteDef] = &[
    routes::ApiRouteDef::api("GET", "/api/v1/flows", "flow_roster", false),
    routes::ApiRouteDef::api("GET", "/api/v1/runs", "flow_runs", false),
    routes::ApiRouteDef::api("GET", "/api/v1/runs/{id}", "flow_run", false),
    routes::ApiRouteDef::api("POST", "/api/v1/runs/{id}/cancel", "flow_cancel", false),
    routes::ApiRouteDef::json("POST", "/api/v1/flows/{id}/trigger", "flow_trigger"),
];

pub(super) static HANDLERS: &[(&str, HandlerKind)] = &[
    ("flow_roster", HandlerKind::Response(ApiFace::flow_roster)),
    ("flow_runs", HandlerKind::Response(ApiFace::flow_runs)),
    ("flow_run", HandlerKind::Response(ApiFace::flow_run)),
    ("flow_trigger", HandlerKind::Response(ApiFace::flow_trigger)),
    ("flow_cancel", HandlerKind::Response(ApiFace::flow_cancel)),
];

impl ApiFace {
    /// `GET /api/v1/flows`: the roster the 编排 tab lists (state, triggers,
    /// entry). One call per refresh instead of a status request per service.
    pub(super) fn flow_roster(&self, call: &ApiCall<'_>) -> Response {
        #[cfg(feature = "orchestrate")]
        {
            flow_rpc(self, call, "flow.list", json!({}))
        }
        #[cfg(not(feature = "orchestrate"))]
        {
            let _ = call;
            no_orchestration()
        }
    }

    /// `GET /api/v1/runs`: active runs plus the recent ring (`flow.runs`).
    pub(super) fn flow_runs(&self, call: &ApiCall<'_>) -> Response {
        #[cfg(feature = "orchestrate")]
        {
            flow_rpc(self, call, "flow.runs", json!({}))
        }
        #[cfg(not(feature = "orchestrate"))]
        {
            let _ = call;
            no_orchestration()
        }
    }

    /// `GET /api/v1/runs/{id}`: one record, including the steps the drawer
    /// renders. An unknown id is the daemon's 404, not an empty record.
    pub(super) fn flow_run(&self, call: &ApiCall<'_>) -> Response {
        #[cfg(feature = "orchestrate")]
        {
            flow_rpc(self, call, "flow.run", json!({ "id": call.param("id") }))
        }
        #[cfg(not(feature = "orchestrate"))]
        {
            let _ = call;
            no_orchestration()
        }
    }

    /// `POST /api/v1/flows/{id}/trigger`: queue one manual run. The body is
    /// `{"input": {...}}`; an absent body queues an empty object. A full queue
    /// comes back as the daemon's conflict, which the console shows as-is.
    pub(super) fn flow_trigger(&self, call: &ApiCall<'_>) -> Response {
        #[cfg(feature = "orchestrate")]
        {
            let input = match trigger_input(call.body()) {
                Ok(input) => input,
                Err(response) => return response,
            };
            flow_rpc(
                self,
                call,
                "flow.trigger",
                json!({ "flow": call.param("id"), "input": input }),
            )
        }
        #[cfg(not(feature = "orchestrate"))]
        {
            let _ = call;
            no_orchestration()
        }
    }

    /// `POST /api/v1/runs/{id}/cancel`: ask the engine to cancel. A finished
    /// run is not cancelled: the engine answers `cancelled: false` through the
    /// same 404 the unknown id gets, so the console refreshes and says so.
    pub(super) fn flow_cancel(&self, call: &ApiCall<'_>) -> Response {
        #[cfg(feature = "orchestrate")]
        {
            flow_rpc(self, call, "flow.cancel", json!({ "id": call.param("id") }))
        }
        #[cfg(not(feature = "orchestrate"))]
        {
            let _ = call;
            no_orchestration()
        }
    }
}

/// One control round trip, rendered the same way the other management routes
/// render theirs: 200 + the daemon's result, or the daemon's error status.
#[cfg(feature = "orchestrate")]
fn flow_rpc(face: &ApiFace, call: &ApiCall<'_>, method: &str, params: Value) -> Response {
    match face.rpc(call.budget(), method, params) {
        Ok(value) => Response::json(200, &value),
        Err(response) => response,
    }
}

/// The manual-run body: `{"input": {...}}`, or nothing for `{}`.
#[cfg(feature = "orchestrate")]
fn trigger_input(body: &[u8]) -> Result<Value, Response> {
    if body.is_empty() {
        return Ok(json!({}));
    }
    let parsed: Value = match serde_json::from_slice(body) {
        Ok(parsed) => parsed,
        Err(_) => return Err(bad_request("the body must be JSON")),
    };
    if !parsed.is_object() {
        return Err(bad_request("the body must be a JSON object"));
    }
    match parsed.get("input") {
        None | Some(Value::Null) => Ok(json!({})),
        Some(Value::Object(_)) => Ok(parsed["input"].clone()),
        Some(_) => Err(bad_request("input must be a JSON object")),
    }
}

#[cfg(feature = "orchestrate")]
fn bad_request(message: &str) -> Response {
    error_response(400, "bad_request", message)
}

/// The answer when the daemon was built without orchestration: the page is not
/// there, so the console hides its tab instead of showing an empty list.
#[cfg(not(feature = "orchestrate"))]
fn no_orchestration() -> Response {
    error_response(404, "not_found", "this build has no orchestration")
}
