//! v4 flow/run 控制面路由（P4，#726）。
//!
//! 行入口 `/api/v1/flows`、`/api/v1/runs` 的字段按 `flow/2.0` 直接定形：
//! 定义是文件投影，run 是 journal 投影，控制动作直接落到 run 线程。旧引擎的
//! 路由（`/flows/logs`、`/runs/{id}/input`、pause/continue/resume、手动触发）
//! 随 v1 一起消失，不保留只读视图。
//!
//! 这些行放在这个文件里而不是 `api.rs` 的宏表：那张表到行数预算了，而这里是
//! 数据。`ROUTES` 和 `HANDLERS` 相邻声明，路由与处理函数不会漂开；无 `flow`
//! feature 的构建保留路由、逐个回 404（控制台据此隐藏页签）。

use super::*;

pub(super) static ROUTES: &[routes::ApiRouteDef] = &[
    routes::ApiRouteDef::api("GET", "/api/v1/flows", "flow_list", false),
    // 编辑器要的能力目录：读 registry，不是 v1 的 flow 定义。
    routes::ApiRouteDef::api("GET", "/api/v1/flows/targets", "flow_targets", false),
    routes::ApiRouteDef::json("POST", "/api/v1/flows/validate", "flow_validate"),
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
    routes::ApiRouteDef::json("POST", "/api/v1/runs", "flow_run_start"),
    routes::ApiRouteDef::api("GET", "/api/v1/runs", "flow_runs", false),
    routes::ApiRouteDef::api("GET", "/api/v1/runs/{id}", "flow_run", false),
    routes::ApiRouteDef::api("DELETE", "/api/v1/runs/{id}", "flow_run_delete", false),
    routes::ApiRouteDef::json("POST", "/api/v1/runs/{id}/cancel", "flow_cancel"),
    routes::ApiRouteDef::json("POST", "/api/v1/runs/{id}/submit", "flow_submit"),
    routes::ApiRouteDef::json("POST", "/api/v1/runs/{id}/approve", "flow_approve"),
    routes::ApiRouteDef::json("POST", "/api/v1/runs/{id}/signal", "flow_signal"),
    routes::ApiRouteDef::json("POST", "/api/v1/runs/{id}/recover", "flow_recover"),
];

pub(super) static HANDLERS: &[(&str, HandlerKind)] = &[
    ("flow_list", HandlerKind::Response(ApiFace::flow_list)),
    ("flow_targets", HandlerKind::Response(ApiFace::flow_targets)),
    (
        "flow_validate",
        HandlerKind::Response(ApiFace::flow_validate),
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
    (
        "flow_run_start",
        HandlerKind::Response(ApiFace::flow_run_start),
    ),
    ("flow_runs", HandlerKind::Response(ApiFace::flow_runs)),
    ("flow_run", HandlerKind::Response(ApiFace::flow_run)),
    (
        "flow_run_delete",
        HandlerKind::Response(ApiFace::flow_run_delete),
    ),
    ("flow_cancel", HandlerKind::Response(ApiFace::flow_cancel)),
    ("flow_submit", HandlerKind::Response(ApiFace::flow_submit)),
    ("flow_approve", HandlerKind::Response(ApiFace::flow_approve)),
    ("flow_signal", HandlerKind::Response(ApiFace::flow_signal)),
    ("flow_recover", HandlerKind::Response(ApiFace::flow_recover)),
];

#[cfg(feature = "flow")]
impl ApiFace {
    /// `GET /api/v1/flows`：flows 目录的 roster。
    pub(super) fn flow_list(&self, call: &ApiCall<'_>) -> Response {
        flow_rpc(self, call, "flow.defs", json!({}))
    }

    /// `GET /api/v1/flows/targets`：所有可被 `uses` 命中的能力，附上调用的
    /// 事实（effect、幂等、stream、入参与输出 schema）。目录一次取全量，
    /// 控制台在浏览器里过滤；`?service=<id>` 收窄到一个服务。
    pub(super) fn flow_targets(&self, call: &ApiCall<'_>) -> Response {
        let mut params = json!({});
        if let Some(service) = support::query_value(call.query(), "service") {
            params["service"] = json!(service);
        }
        flow_rpc(self, call, "flow.targets", params)
    }

    /// `POST /api/v1/flows/validate`：只校验不落盘。body 是定义本身；
    /// 有 issue 也是 200 + `issues`，调用方在改草稿，issue 就是它要的答案。
    pub(super) fn flow_validate(&self, call: &ApiCall<'_>) -> Response {
        let definition = match json_object(call.body()) {
            Ok(definition) => definition,
            Err(response) => return response,
        };
        flow_rpc(
            self,
            call,
            "flow.def.validate",
            json!({ "definition": definition }),
        )
    }

    /// `GET /api/v1/flows/{id}/definition`：原始文档 + `revision`。无效文档
    /// 也照样返回（编辑器要能打开它修），`valid`/`issues` 说明哪里不对。
    pub(super) fn flow_definition(&self, call: &ApiCall<'_>) -> Response {
        flow_rpc(self, call, "flow.def", json!({ "id": call.param("id") }))
    }

    /// `PUT /api/v1/flows/{id}/definition`：校验后原子替换。替换已有定义要带
    /// `If-Match`（GET 返回的 revision），过期编辑器不能覆盖别人的改动；
    /// 新建可以不带。定义的 `id` 必须与路径一致。
    pub(super) fn flow_definition_put(&self, call: &ApiCall<'_>) -> Response {
        let id = call.param("id");
        let definition = match json_object(call.body()) {
            Ok(definition) => definition,
            Err(response) => return response,
        };
        if definition.get("id").and_then(Value::as_str) != Some(id.as_str()) {
            return bad_request("the definition id must match the path");
        }
        let revision = call
            .header("if-match")
            .map(|value| value.trim().trim_matches('"').to_string())
            .filter(|value| !value.is_empty());
        flow_rpc(
            self,
            call,
            "flow.def.put",
            json!({ "id": id, "definition": definition, "revision": revision }),
        )
    }

    /// `DELETE /api/v1/flows/{id}`：删除定义本身；run 记录不在这里删。
    pub(super) fn flow_delete(&self, call: &ApiCall<'_>) -> Response {
        flow_rpc(
            self,
            call,
            "flow.def.delete",
            json!({ "id": call.param("id") }),
        )
    }

    /// `POST /api/v1/runs`：`{flow, version?, input?, bindings, trigger?}`。
    /// `bindings` 必填（`uses → provider`），daemon 只解析不猜默认。
    pub(super) fn flow_run_start(&self, call: &ApiCall<'_>) -> Response {
        let body = match json_object(call.body()) {
            Ok(body) => body,
            Err(response) => return response,
        };
        let Some(flow) = body.get("flow").and_then(Value::as_str) else {
            return bad_request("flow is required");
        };
        if flow.is_empty() {
            return bad_request("flow must be a non-empty id");
        }
        let Some(bindings) = body.get("bindings") else {
            return bad_request("bindings is required: uses -> provider");
        };
        if !bindings.is_object() {
            return bad_request("bindings must be a JSON object");
        }
        let mut params = json!({ "flow": flow, "bindings": bindings });
        if let Some(version) = body.get("version") {
            params["version"] = version.clone();
        }
        if let Some(input) = body.get("input") {
            params["input"] = input.clone();
        }
        if let Some(params_body) = body.get("params") {
            params["params"] = params_body.clone();
        }
        if let Some(trigger) = body.get("trigger") {
            params["trigger"] = trigger.clone();
        }
        flow_rpc_accepted(self, call, "flow.runs.start", params)
    }

    /// `GET /api/v1/runs?flow=&limit=`：active + 已结束，按时间倒序。
    pub(super) fn flow_runs(&self, call: &ApiCall<'_>) -> Response {
        let mut params = json!({});
        if let Some(flow) = support::query_value(call.query(), "flow") {
            params["flow"] = json!(flow);
        }
        if let Some(limit) = support::query_value(call.query(), "limit") {
            match limit.parse::<u64>() {
                Ok(limit) if (1..=1000).contains(&limit) => params["limit"] = json!(limit),
                _ => return bad_request("limit must be between 1 and 1000"),
            }
        }
        flow_rpc(self, call, "flow.runs.list", params)
    }

    /// `GET /api/v1/runs/{id}`：一条 run 的完整投影（状态、节点、暂停、输出）。
    pub(super) fn flow_run(&self, call: &ApiCall<'_>) -> Response {
        flow_rpc(
            self,
            call,
            "flow.runs.get",
            json!({ "id": call.param("id") }),
        )
    }

    /// `DELETE /api/v1/runs/{id}`：删一条已结束 run 的 journal；运行中的拒绝。
    pub(super) fn flow_run_delete(&self, call: &ApiCall<'_>) -> Response {
        flow_rpc(
            self,
            call,
            "flow.runs.delete",
            json!({ "id": call.param("id") }),
        )
    }

    /// `POST /api/v1/runs/{id}/cancel`：`?reason=` 可选。已经结束的 run 是
    /// daemon 的 409，控制台刷新而不是声称取消了什么。
    pub(super) fn flow_cancel(&self, call: &ApiCall<'_>) -> Response {
        let mut params = json!({ "id": call.param("id") });
        if let Some(reason) = support::query_value(call.query(), "reason") {
            params["reason"] = json!(reason);
        }
        flow_rpc_accepted(self, call, "flow.runs.cancel", params)
    }

    /// `POST /api/v1/runs/{id}/submit`：`{wait_id, values}`。暂停的 run 收到
    /// 提交后在 run 线程上继续；重复提交由 journal 的 `closed_waits` 去重。
    pub(super) fn flow_submit(&self, call: &ApiCall<'_>) -> Response {
        let body = match json_object(call.body()) {
            Ok(body) => body,
            Err(response) => return response,
        };
        let Some(wait_id) = body.get("wait_id").and_then(Value::as_str) else {
            return bad_request("wait_id is required");
        };
        let Some(values) = body.get("values") else {
            return bad_request("values is required");
        };
        if !values.is_object() {
            return bad_request("values must be a JSON object");
        }
        flow_rpc_accepted(
            self,
            call,
            "flow.runs.submit",
            json!({ "id": call.param("id"), "wait_id": wait_id, "values": values }),
        )
    }

    /// `POST /api/v1/runs/{id}/approve`：`{wait_id}`，批准一个 `gate`。
    pub(super) fn flow_approve(&self, call: &ApiCall<'_>) -> Response {
        let body = match json_object(call.body()) {
            Ok(body) => body,
            Err(response) => return response,
        };
        let Some(wait_id) = body.get("wait_id").and_then(Value::as_str) else {
            return bad_request("wait_id is required");
        };
        flow_rpc_accepted(
            self,
            call,
            "flow.runs.approve",
            json!({ "id": call.param("id"), "wait_id": wait_id }),
        )
    }

    /// `POST /api/v1/runs/{id}/signal`：`{wait_id, payload?}`，给一个 `wait` 节点
    /// 投递信号；payload 原样进事件，不解释。
    pub(super) fn flow_signal(&self, call: &ApiCall<'_>) -> Response {
        let body = match json_object(call.body()) {
            Ok(body) => body,
            Err(response) => return response,
        };
        let Some(wait_id) = body.get("wait_id").and_then(Value::as_str) else {
            return bad_request("wait_id is required");
        };
        flow_rpc_accepted(
            self,
            call,
            "flow.runs.signal",
            json!({
                "id": call.param("id"),
                "wait_id": wait_id,
                "payload": body.get("payload").cloned().unwrap_or(Value::Null),
            }),
        )
    }

    /// `POST /api/v1/runs/{id}/recover`：`{node, action, output?, note?}`。
    /// 只对 `paused(interrupted)` 的 run 有效，三种裁决由引擎执行。
    pub(super) fn flow_recover(&self, call: &ApiCall<'_>) -> Response {
        let body = match json_object(call.body()) {
            Ok(body) => body,
            Err(response) => return response,
        };
        let Some(node) = body.get("node").and_then(Value::as_str) else {
            return bad_request("node is required");
        };
        let Some(action) = body.get("action").and_then(Value::as_str) else {
            return bad_request("action is required: retry | fail | success");
        };
        let mut params = json!({
            "id": call.param("id"),
            "node": node,
            "action": action,
        });
        if let Some(output) = body.get("output") {
            params["output"] = output.clone();
        }
        if let Some(note) = body.get("note") {
            params["note"] = note.clone();
        }
        flow_rpc_accepted(self, call, "flow.runs.recover", params)
    }
}

/// A build without orchestration keeps the routes and answers 404, which is
/// what the console's probe reads to hide the tab.
#[cfg(not(feature = "flow"))]
impl ApiFace {
    pub(super) fn flow_list(&self, call: &ApiCall<'_>) -> Response {
        absent(call)
    }
    pub(super) fn flow_targets(&self, call: &ApiCall<'_>) -> Response {
        absent(call)
    }
    pub(super) fn flow_validate(&self, call: &ApiCall<'_>) -> Response {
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
    pub(super) fn flow_run_start(&self, call: &ApiCall<'_>) -> Response {
        absent(call)
    }
    pub(super) fn flow_runs(&self, call: &ApiCall<'_>) -> Response {
        absent(call)
    }
    pub(super) fn flow_run(&self, call: &ApiCall<'_>) -> Response {
        absent(call)
    }
    pub(super) fn flow_run_delete(&self, call: &ApiCall<'_>) -> Response {
        absent(call)
    }
    pub(super) fn flow_cancel(&self, call: &ApiCall<'_>) -> Response {
        absent(call)
    }
    pub(super) fn flow_submit(&self, call: &ApiCall<'_>) -> Response {
        absent(call)
    }
    pub(super) fn flow_approve(&self, call: &ApiCall<'_>) -> Response {
        absent(call)
    }
    pub(super) fn flow_signal(&self, call: &ApiCall<'_>) -> Response {
        absent(call)
    }
    pub(super) fn flow_recover(&self, call: &ApiCall<'_>) -> Response {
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

/// 起 run / 投递控制动作是异步的：202 表示「已接受」，结果看 run 投影。
#[cfg(feature = "flow")]
fn flow_rpc_accepted(face: &ApiFace, call: &ApiCall<'_>, method: &str, params: Value) -> Response {
    match face.rpc(call.budget(), method, params) {
        Ok(value) => Response::json(202, &value),
        Err(response) => response,
    }
}

#[cfg(feature = "flow")]
fn json_object(body: &[u8]) -> Result<Value, Response> {
    let value: Value =
        serde_json::from_slice(body).map_err(|_| bad_request("the body must be a JSON object"))?;
    if value.is_object() {
        Ok(value)
    } else {
        Err(bad_request("the body must be a JSON object"))
    }
}

#[cfg(feature = "flow")]
fn bad_request(message: &str) -> Response {
    error_response(400, "bad_request", message)
}

#[cfg(not(feature = "flow"))]
fn absent(_call: &ApiCall<'_>) -> Response {
    error_response(404, "not_found", "this build has no orchestration")
}
