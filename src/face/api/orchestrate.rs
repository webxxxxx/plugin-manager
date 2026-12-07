//! Orchestration routes (#501): the 编排 page reads the flow roster and the
//! run records, queues one manual run, cancels a run and resumes a finished
//! run from its journal (#518/#695).
//!
//! The rows live in this file rather than in the macro tables of
//! `api.rs`: that file is at its line budget, and the rows are data. `ROUTES`
//! and `HANDLERS` are declared next to each other so a route and its handler
//! cannot drift apart, and `route_defs()` / `handler_for` chain them into the
//! one table like every macro-declared row.
//!
//! A build without the `orchestrate` feature keeps the routes and answers 404.
//! The console probes `GET /api/v1/flows` and hides the tab when the daemon has
//! no orchestration, which is the one answer a 404 gives unambiguously.

use super::*;

pub(super) static ROUTES: &[routes::ApiRouteDef] = &[
    routes::ApiRouteDef::api("GET", "/api/v1/flows", "flow_list", false),
    routes::ApiRouteDef::api("GET", "/api/v1/flows/logs", "flow_logs", false),
    // 编辑器要的两次读（#607）：能力目录与 dry-run 校验。两者都是"读"的活，
    // 但 validate 要带一份定义，所以它是带 JSON body 的 POST。
    routes::ApiRouteDef::api("GET", "/api/v1/flows/targets", "flow_targets", false),
    routes::ApiRouteDef::json("POST", "/api/v1/flows/validate", "flow_validate"),
    routes::ApiRouteDef::api("DELETE", "/api/v1/flows/logs", "flow_logs_clear", false),
    routes::ApiRouteDef::api(
        "GET",
        "/api/v1/flows/{id}/definition",
        "flow_definition",
        false,
    ),
    routes::ApiRouteDef::json(
        "PUT",
        "/api/v1/flows/{id}/definition",
        "flow_definition_put",
    ),
    routes::ApiRouteDef::api("DELETE", "/api/v1/flows/{id}", "flow_delete", false),
    routes::ApiRouteDef::api("GET", "/api/v1/runs", "flow_runs", false),
    routes::ApiRouteDef::api("DELETE", "/api/v1/runs", "flow_runs_clear_all", false),
    routes::ApiRouteDef::api("GET", "/api/v1/runs/{id}", "flow_run", false),
    routes::ApiRouteDef::api("GET", "/api/v1/runs/{id}/input", "flow_run_input", false),
    routes::ApiRouteDef::api("DELETE", "/api/v1/runs/{id}", "flow_run_delete", false),
    routes::ApiRouteDef::api(
        "DELETE",
        "/api/v1/flows/{id}/runs",
        "flow_runs_clear",
        false,
    ),
    routes::ApiRouteDef::api("POST", "/api/v1/runs/{id}/cancel", "flow_cancel", false),
    routes::ApiRouteDef::api("POST", "/api/v1/runs/{id}/pause", "flow_pause", false),
    routes::ApiRouteDef::api("POST", "/api/v1/runs/{id}/continue", "flow_continue", false),
    routes::ApiRouteDef::json("POST", "/api/v1/runs/{id}/resume", "flow_resume"),
    routes::ApiRouteDef::json("POST", "/api/v1/runs/{id}/approve", "flow_approve"),
    routes::ApiRouteDef::json("POST", "/api/v1/flows/{id}/trigger", "flow_trigger"),
];

pub(super) static HANDLERS: &[(&str, HandlerKind)] = &[
    ("flow_list", HandlerKind::Response(ApiFace::flow_list)),
    ("flow_logs", HandlerKind::Response(ApiFace::flow_logs)),
    ("flow_targets", HandlerKind::Response(ApiFace::flow_targets)),
    (
        "flow_validate",
        HandlerKind::Response(ApiFace::flow_validate),
    ),
    (
        "flow_logs_clear",
        HandlerKind::Response(ApiFace::flow_logs_clear),
    ),
    (
        "flow_definition",
        HandlerKind::Response(ApiFace::flow_definition),
    ),
    (
        "flow_definition_put",
        HandlerKind::Response(ApiFace::flow_definition_put),
    ),
    ("flow_delete", HandlerKind::Response(ApiFace::flow_delete)),
    ("flow_runs", HandlerKind::Response(ApiFace::flow_runs)),
    ("flow_run", HandlerKind::Response(ApiFace::flow_run)),
    (
        "flow_run_input",
        HandlerKind::Response(ApiFace::flow_run_input),
    ),
    (
        "flow_run_delete",
        HandlerKind::Response(ApiFace::flow_run_delete),
    ),
    (
        "flow_runs_clear",
        HandlerKind::Response(ApiFace::flow_runs_clear),
    ),
    (
        "flow_runs_clear_all",
        HandlerKind::Response(ApiFace::flow_runs_clear_all),
    ),
    ("flow_trigger", HandlerKind::Response(ApiFace::flow_trigger)),
    ("flow_cancel", HandlerKind::Response(ApiFace::flow_cancel)),
    ("flow_pause", HandlerKind::Response(ApiFace::flow_pause)),
    (
        "flow_continue",
        HandlerKind::Response(ApiFace::flow_continue),
    ),
    ("flow_resume", HandlerKind::Response(ApiFace::flow_resume)),
    ("flow_approve", HandlerKind::Response(ApiFace::flow_approve)),
];

#[cfg(feature = "flow")]
impl ApiFace {
    /// `GET /api/v1/flows`: the roster the 编排 tab lists (state, triggers,
    /// entry). One call per refresh instead of a status request per service.
    pub(super) fn flow_list(&self, call: &ApiCall<'_>) -> Response {
        flow_rpc(self, call, "flow.list", json!({}))
    }

    /// `GET /api/v1/flows/logs`: the engine's `flows.log` tail as plain text,
    /// with the same `lines` / `level` query as the other log endpoints. The
    /// console's log viewer opens it from the 编排 header (#536).
    pub(super) fn flow_logs(&self, call: &ApiCall<'_>) -> Response {
        self.tail_log_rpc("flows", call.query())
    }

    /// `DELETE /api/v1/flows/logs`: clear the engine's `flows.log`. The clear
    /// runs through the sink that holds the open handle, so the engine keeps
    /// writing into the visible file (#553). A daemon that removed nothing
    /// answers 404, like the daemon and plugin log clears.
    pub(super) fn flow_logs_clear(&self, call: &ApiCall<'_>) -> Response {
        self.clear_log_rpc(call.budget(), "flow.logs.clear", json!({}), "flows")
    }

    /// `GET /api/v1/flows/targets`：所有可被 step 调用的能力，附上 step 需要的事实
    /// （effect、幂等、stream、入参与输出 schema）。目录一次取全量，控制台在浏览器里
    /// 过滤；`?service=<id>` 给只想看一个服务的调用方收窄。
    pub(super) fn flow_targets(&self, call: &ApiCall<'_>) -> Response {
        let mut params = json!({});
        if let Some(service) = support::query_value(call.query(), "service") {
            params["service"] = json!(service);
        }
        flow_rpc(self, call, "flow.targets", params)
    }

    /// `POST /api/v1/flows/validate`：拿一份定义对活 registry 做 dry-run。body 就是
    /// 定义本身，和下面的 `PUT` 一样；被拒是 200 + `ok: false` 加 issue，不是 4xx——
    /// 调用方在改草稿，issue 就是它要的答案。
    pub(super) fn flow_validate(&self, call: &ApiCall<'_>) -> Response {
        let definition: Value = match serde_json::from_slice::<Value>(call.body()) {
            Ok(value) if value.is_object() => value,
            _ => return bad_request("the body must be a JSON flow definition"),
        };
        flow_rpc(
            self,
            call,
            "flow.validate",
            json!({ "definition": definition }),
        )
    }

    /// `GET /api/v1/flows/{id}/definition`: the stored document, for the
    /// console's definition editor (#536), plus the `revision` the editor must
    /// send back as `If-Match`. Unknown or non-flow ids are the daemon's
    /// 404/409, not an invented empty document.
    pub(super) fn flow_definition(&self, call: &ApiCall<'_>) -> Response {
        flow_rpc(self, call, "flow.get", json!({ "id": call.param("id") }))
    }

    /// `PUT /api/v1/flows/{id}/definition`: replace the stored document. The
    /// body is the definition itself; its id must match the path so a typo
    /// cannot land under a different flow. Replacing an existing flow requires
    /// `If-Match` (the GET revision), so a stale editor cannot overwrite it;
    /// creating a new flow may omit it. The daemon validates and reloads, and
    /// puts the previous bytes back if the loader rejects it.
    pub(super) fn flow_definition_put(&self, call: &ApiCall<'_>) -> Response {
        let id = call.param("id");
        let if_match = call
            .header("if-match")
            .map(|value| value.trim().trim_matches('"').to_string())
            .filter(|value| !value.is_empty());
        let definition: Value = match serde_json::from_slice(call.body()) {
            Ok(value) => value,
            Err(_) => return bad_request("the body must be a JSON flow definition"),
        };
        if !definition.is_object() {
            return bad_request("the body must be a JSON flow definition");
        }
        if definition.get("id").and_then(Value::as_str) != Some(id.as_str()) {
            return bad_request("the definition id must match the path");
        }
        flow_rpc(
            self,
            call,
            "flow.upsert",
            json!({
                "definition": definition,
                "if_match": if_match,
                "require_if_match": true
            }),
        )
    }

    /// `DELETE /api/v1/flows/{id}`: remove the stored definition. The console
    /// sends `force=1` after its own confirmation, which also cancels queued or
    /// running runs; a caller that omits it gets the daemon's conflict instead.
    pub(super) fn flow_delete(&self, call: &ApiCall<'_>) -> Response {
        let force = support::query_bool(call.query(), "force").unwrap_or(false);
        flow_rpc(
            self,
            call,
            "flow.delete",
            json!({ "id": call.param("id"), "force": force }),
        )
    }

    /// `GET /api/v1/runs`: active runs plus the recent ring (`flow.runs`).
    pub(super) fn flow_runs(&self, call: &ApiCall<'_>) -> Response {
        flow_rpc(self, call, "flow.runs", json!({}))
    }

    /// `GET /api/v1/runs/{id}`: one record, including the steps the drawer
    /// renders. An unknown id is the daemon's 404, not an empty record.
    pub(super) fn flow_run(&self, call: &ApiCall<'_>) -> Response {
        flow_rpc(self, call, "flow.run", json!({ "id": call.param("id") }))
    }

    /// `GET /api/v1/runs/{id}/input`：一条 run 的完整输入（#579）。截断过的
    /// 输入从 `input_blob` 读回；未知 run 与读不回的输入都按 daemon 的错误回。
    pub(super) fn flow_run_input(&self, call: &ApiCall<'_>) -> Response {
        flow_rpc(
            self,
            call,
            "flow.run.input",
            json!({ "id": call.param("id") }),
        )
    }

    /// `DELETE /api/v1/runs/{id}`: remove one finished record. The engine
    /// refuses a queued/running run, which is the console's disabled delete.
    pub(super) fn flow_run_delete(&self, call: &ApiCall<'_>) -> Response {
        flow_rpc(
            self,
            call,
            "flow.run.delete",
            json!({ "id": call.param("id") }),
        )
    }

    /// `DELETE /api/v1/flows/{id}/runs`: clear the finished records of one
    /// flow. Active runs stay, because the engine still owns their records.
    pub(super) fn flow_runs_clear(&self, call: &ApiCall<'_>) -> Response {
        flow_rpc(
            self,
            call,
            "flow.runs.clear",
            json!({ "flow": call.param("id") }),
        )
    }

    /// `DELETE /api/v1/runs`: clear the finished records of every flow,
    /// including child runs and their journal/snapshot/blob files.
    pub(super) fn flow_runs_clear_all(&self, call: &ApiCall<'_>) -> Response {
        flow_rpc(self, call, "flow.runs.clear_all", json!({}))
    }

    /// `POST /api/v1/flows/{id}/trigger`: queue one manual run. The body is
    /// `{"input": {...}}`; an absent body queues an empty object. A full queue
    /// comes back as the daemon's conflict, which the console shows as-is.
    pub(super) fn flow_trigger(&self, call: &ApiCall<'_>) -> Response {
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

    /// `POST /api/v1/runs/{id}/cancel`: ask the engine to cancel a queued or
    /// running run. The engine only cancels runs it still holds, so a run that
    /// finished just before the click is the daemon's 404 and the console
    /// refreshes instead of claiming it stopped something.
    pub(super) fn flow_cancel(&self, call: &ApiCall<'_>) -> Response {
        flow_rpc(self, call, "flow.cancel", json!({ "id": call.param("id") }))
    }

    /// `POST /api/v1/runs/{id}/pause`: stop scheduling new steps on a running
    /// run. In-flight steps still settle; the run stays paused until continue.
    pub(super) fn flow_pause(&self, call: &ApiCall<'_>) -> Response {
        flow_rpc(self, call, "flow.pause", json!({ "id": call.param("id") }))
    }

    /// `POST /api/v1/runs/{id}/continue`: continue a run paused by an operator.
    pub(super) fn flow_continue(&self, call: &ApiCall<'_>) -> Response {
        flow_rpc(
            self,
            call,
            "flow.continue",
            json!({ "id": call.param("id") }),
        )
    }

    /// `POST /api/v1/runs/{id}/resume`: continue a finished run from a step
    /// journal (#518/#695). `from` chooses the step; without it the daemon picks
    /// the failed/interrupted one. `force` is the non-idempotent-write gate.
    pub(super) fn flow_resume(&self, call: &ApiCall<'_>) -> Response {
        let (from, force) = match resume_options(call.body()) {
            Ok(options) => options,
            Err(response) => return response,
        };
        let mut params = json!({ "id": call.param("id"), "force": force });
        if let Some(from) = from {
            params["from"] = json!(from);
        }
        flow_rpc(self, call, "flow.resume", params)
    }

    /// `POST /api/v1/runs/{id}/approve`: release a run paused at a gate. The
    /// body is optional `{"note": "..."}`; the daemon's `flow.approve` keeps the
    /// paused/running state machine.
    pub(super) fn flow_approve(&self, call: &ApiCall<'_>) -> Response {
        let note = match approve_note(call.body()) {
            Ok(note) => note,
            Err(response) => return response,
        };
        let mut params = json!({ "id": call.param("id") });
        if let Some(note) = note {
            params["note"] = json!(note);
        }
        // Distinguish an unknown run (404) from a known run that is not paused
        // (409), which is what the console's two error paths expect.
        let probe = flow_rpc(self, call, "flow.run", json!({ "id": call.param("id") }));
        if probe.status != 200 {
            return probe;
        }
        flow_rpc(self, call, "flow.approve", params)
    }
}

/// A build without orchestration keeps the routes and answers 404, which is
/// what the console's probe reads to hide the tab.
#[cfg(not(feature = "flow"))]
impl ApiFace {
    pub(super) fn flow_list(&self, call: &ApiCall<'_>) -> Response {
        absent(call)
    }
    pub(super) fn flow_logs(&self, call: &ApiCall<'_>) -> Response {
        absent(call)
    }
    pub(super) fn flow_targets(&self, call: &ApiCall<'_>) -> Response {
        absent(call)
    }
    pub(super) fn flow_validate(&self, call: &ApiCall<'_>) -> Response {
        absent(call)
    }
    pub(super) fn flow_logs_clear(&self, call: &ApiCall<'_>) -> Response {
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
    pub(super) fn flow_runs(&self, call: &ApiCall<'_>) -> Response {
        absent(call)
    }
    pub(super) fn flow_run(&self, call: &ApiCall<'_>) -> Response {
        absent(call)
    }
    pub(super) fn flow_run_input(&self, call: &ApiCall<'_>) -> Response {
        absent(call)
    }
    pub(super) fn flow_run_delete(&self, call: &ApiCall<'_>) -> Response {
        absent(call)
    }
    pub(super) fn flow_runs_clear(&self, call: &ApiCall<'_>) -> Response {
        absent(call)
    }
    pub(super) fn flow_runs_clear_all(&self, call: &ApiCall<'_>) -> Response {
        absent(call)
    }
    pub(super) fn flow_trigger(&self, call: &ApiCall<'_>) -> Response {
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
    pub(super) fn flow_resume(&self, call: &ApiCall<'_>) -> Response {
        absent(call)
    }
    pub(super) fn flow_approve(&self, call: &ApiCall<'_>) -> Response {
        absent(call)
    }
}

/// One control round trip, rendered the same way the other management routes
/// render theirs: 200 + the daemon's result, or the daemon's error status.
#[cfg(feature = "flow")]
fn flow_rpc(face: &ApiFace, call: &ApiCall<'_>, method: &str, params: Value) -> Response {
    match face.rpc(call.budget(), method, params) {
        Ok(value) => Response::json(200, &value),
        Err(response) => response,
    }
}

/// The approve body: absent/`{}` means no note; `{"note": "..."}` is passed
/// through to the engine.
#[cfg(feature = "flow")]
fn approve_note(body: &[u8]) -> Result<Option<String>, Response> {
    if body.is_empty() {
        return Ok(None);
    }
    let parsed: Value = match serde_json::from_slice(body) {
        Ok(parsed) => parsed,
        Err(_) => return Err(bad_request("the body must be JSON")),
    };
    if !parsed.is_object() {
        return Err(bad_request("the body must be a JSON object"));
    }
    match parsed.get("note") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(note)) => Ok(Some(note.clone())),
        Some(_) => Err(bad_request("note must be a string")),
    }
}

/// The manual-run body: `{"input": {...}}`, or nothing for `{}`.
#[cfg(feature = "flow")]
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

/// The resume body: `{"from": "<step>", "force": true}`. Both keys are
/// optional; without `from` the daemon resumes at the failed/interrupted step.
#[cfg(feature = "flow")]
fn resume_options(body: &[u8]) -> Result<(Option<String>, bool), Response> {
    if body.is_empty() {
        return Ok((None, false));
    }
    let parsed: Value = match serde_json::from_slice(body) {
        Ok(parsed) => parsed,
        Err(_) => return Err(bad_request("the body must be JSON")),
    };
    if !parsed.is_object() {
        return Err(bad_request("the body must be a JSON object"));
    }
    let from = match parsed.get("from") {
        None | Some(Value::Null) => None,
        Some(Value::String(step)) if !step.is_empty() => Some(step.clone()),
        Some(_) => return Err(bad_request("from must be a non-empty step id")),
    };
    let force = match parsed.get("force") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(force)) => *force,
        Some(_) => return Err(bad_request("force must be a boolean")),
    };
    Ok((from, force))
}

#[cfg(feature = "flow")]
fn bad_request(message: &str) -> Response {
    error_response(400, "bad_request", message)
}

#[cfg(not(feature = "flow"))]
fn absent(_call: &ApiCall<'_>) -> Response {
    error_response(404, "not_found", "this build has no orchestration")
}
