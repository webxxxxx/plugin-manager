//! v4 flow/run 控制面路由（P4，#726）。
//!
//! 行入口 `/api/v1/flows`、`/api/v1/runs` 的字段按 `flow/2.0` 直接定形：
//! 定义是文件投影，run 是 journal 投影，控制动作直接落到 run 线程。这里是
//! v4 的完整路由表；`resume` 与手动触发随 v1 删除（v4 手动触发就是
//! `POST /api/v1/runs`），其余能力保留，包括编排日志、run 输入与操作员
//! 暂停/继续（ADR-0065 §8）。
//!
//! 这些行放在这个文件里而不是 `api.rs` 的宏表：那张表到行数预算了，而这里是
//! 数据。`ROUTES` 和 `HANDLERS` 相邻声明，路由与处理函数不会漂开；无 `flow`
//! feature 的构建保留路由，由 `flow_absent.rs` 逐个回 404（控制台据此隐藏页签）。

use super::*;

#[cfg(feature = "flow")]
mod wire;
#[cfg(feature = "flow")]
use self::wire::{
    bad_request, bad_request_field, flow_rpc, flow_rpc_accepted, flow_rpc_wait, json_object,
};

pub(super) static ROUTES: &[routes::ApiRouteDef] = &[
    routes::ApiRouteDef::api("GET", "/api/v1/flows", "flow_list", false),
    // 编排日志是 v4 运行时写的 `flows.log`；tail 与清空复用平台日志的写法。
    routes::ApiRouteDef::api("GET", "/api/v1/flows/logs", "flow_logs", false),
    routes::ApiRouteDef::api("DELETE", "/api/v1/flows/logs", "flow_logs_clear", false),
    // 编辑器要的能力目录：读 registry，不是 v1 的 flow 定义。
    routes::ApiRouteDef::api("GET", "/api/v1/flows/targets", "flow_targets", false),
    // 只读拖入描述符（#951）：插件能力 + 有效 flow 一次取全。
    routes::ApiRouteDef::api(
        "GET",
        "/api/v1/editor/descriptors",
        "editor_descriptors",
        false,
    ),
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
    // 原地改名：旧定义在新定义落盘成功后才删掉，目标已存在时 409。
    routes::ApiRouteDef::json(
        "POST",
        "/api/v1/flows/{id}/rename",
        "flow_definition_rename",
    ),
    // 触发器开关：每个 flow 一份 `<id>.config.json`。
    routes::ApiRouteDef::api("PUT", "/api/v1/flows/{id}/armed", "flow_armed", false),
    routes::ApiRouteDef::api("DELETE", "/api/v1/flows/{id}", "flow_delete", false),
    // 按流清空已结束 run 的运行数据。
    routes::ApiRouteDef::api(
        "DELETE",
        "/api/v1/flows/{id}/runs",
        "flow_runs_clear_flow",
        false,
    ),
    routes::ApiRouteDef::json("POST", "/api/v1/runs", "flow_run_start"),
    routes::ApiRouteDef::api("GET", "/api/v1/runs", "flow_runs", false),
    // 清空全部已结束 run 的运行数据（运行中的跳过）。
    routes::ApiRouteDef::api("DELETE", "/api/v1/runs", "flow_runs_clear", false),
    routes::ApiRouteDef::api("GET", "/api/v1/runs/{id}", "flow_run", false),
    routes::ApiRouteDef::api("DELETE", "/api/v1/runs/{id}", "flow_run_delete", false),
    routes::ApiRouteDef::api("GET", "/api/v1/runs/{id}/input", "flow_run_input", false),
    routes::ApiRouteDef::api(
        "GET",
        "/api/v1/runs/{id}/definition",
        "flow_run_definition",
        false,
    ),
    // 完整输出按需读回（#840）：视图只带 500 字符预览，完整文本走这里；
    // 大输出仍回去 /blobs/{digest}（复用现有静态文件服务）。
    routes::ApiRouteDef::api(
        "GET",
        "/api/v1/runs/{id}/content",
        "flow_run_content",
        false,
    ),
    // 输出 blob：按需读回完整值，不走控制帧（#798）。
    routes::ApiRouteDef::api(
        "GET",
        "/api/v1/runs/{id}/blobs/{digest}",
        "flow_run_blob",
        false,
    ),
    routes::ApiRouteDef::json("POST", "/api/v1/runs/{id}/cancel", "flow_cancel"),
    routes::ApiRouteDef::json("POST", "/api/v1/runs/{id}/pause", "flow_pause"),
    routes::ApiRouteDef::json("POST", "/api/v1/runs/{id}/continue", "flow_continue"),
    // 压缩 paused(journal_limit) 的 journal 并继续（#800）。
    routes::ApiRouteDef::json("POST", "/api/v1/runs/{id}/compact", "flow_compact"),
    routes::ApiRouteDef::json("POST", "/api/v1/runs/{id}/submit", "flow_submit"),
    routes::ApiRouteDef::json("POST", "/api/v1/runs/{id}/approve", "flow_approve"),
    routes::ApiRouteDef::json("POST", "/api/v1/runs/{id}/signal", "flow_signal"),
    routes::ApiRouteDef::json("POST", "/api/v1/runs/{id}/recover", "flow_recover"),
    routes::ApiRouteDef::json("POST", "/api/v1/runs/{id}/retry", "flow_retry"),
    // durable activity 的 Request 待办：operator 全局查询/回答，Worker 插件仍走
    // 保留服务 flow（不能经 HTTP 管理入口越权）。
    routes::ApiRouteDef::api("GET", "/api/v1/flow/requests", "flow_requests", false),
    routes::ApiRouteDef::api("GET", "/api/v1/flow/requests/{id}", "flow_request", false),
    routes::ApiRouteDef::json(
        "POST",
        "/api/v1/flow/requests/answer",
        "flow_request_answer",
    ),
];

/// 用文件流应答的 API handler：路由表仍把它们声明成普通 API 行（`ROUTES`），
/// `ApiFace::route` 再给这些 handler 的请求换成 streamed 路由——server 只允许
/// streamed 路由返回 `Exchange::Stream`。
pub(super) const STREAMED_HANDLERS: &[&str] = &["flow_run_blob"];

pub(super) static HANDLERS: &[(&str, HandlerKind)] = &[
    ("flow_list", HandlerKind::Response(ApiFace::flow_list)),
    ("flow_logs", HandlerKind::Response(ApiFace::flow_logs)),
    (
        "flow_logs_clear",
        HandlerKind::Response(ApiFace::flow_logs_clear),
    ),
    ("flow_targets", HandlerKind::Response(ApiFace::flow_targets)),
    (
        "editor_descriptors",
        HandlerKind::Response(ApiFace::editor_descriptors),
    ),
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
    (
        "flow_definition_rename",
        HandlerKind::Response(ApiFace::flow_definition_rename),
    ),
    ("flow_delete", HandlerKind::Response(ApiFace::flow_delete)),
    ("flow_armed", HandlerKind::Response(ApiFace::flow_armed)),
    (
        "flow_runs_clear_flow",
        HandlerKind::Response(ApiFace::flow_runs_clear_flow),
    ),
    (
        "flow_run_start",
        HandlerKind::Response(ApiFace::flow_run_start),
    ),
    ("flow_runs", HandlerKind::Response(ApiFace::flow_runs)),
    (
        "flow_runs_clear",
        HandlerKind::Response(ApiFace::flow_runs_clear),
    ),
    ("flow_run", HandlerKind::Response(ApiFace::flow_run)),
    (
        "flow_run_delete",
        HandlerKind::Response(ApiFace::flow_run_delete),
    ),
    (
        "flow_run_input",
        HandlerKind::Response(ApiFace::flow_run_input),
    ),
    (
        "flow_run_definition",
        HandlerKind::Response(ApiFace::flow_run_definition),
    ),
    ("flow_run_blob", HandlerKind::Stream(ApiFace::flow_run_blob)),
    (
        "flow_run_content",
        HandlerKind::Response(ApiFace::flow_run_content),
    ),
    ("flow_cancel", HandlerKind::Response(ApiFace::flow_cancel)),
    ("flow_pause", HandlerKind::Response(ApiFace::flow_pause)),
    (
        "flow_continue",
        HandlerKind::Response(ApiFace::flow_continue),
    ),
    ("flow_compact", HandlerKind::Response(ApiFace::flow_compact)),
    ("flow_submit", HandlerKind::Response(ApiFace::flow_submit)),
    ("flow_approve", HandlerKind::Response(ApiFace::flow_approve)),
    ("flow_signal", HandlerKind::Response(ApiFace::flow_signal)),
    ("flow_recover", HandlerKind::Response(ApiFace::flow_recover)),
    ("flow_retry", HandlerKind::Response(ApiFace::flow_retry)),
    (
        "flow_requests",
        HandlerKind::Response(ApiFace::flow_requests),
    ),
    (
        "flow_request_answer",
        HandlerKind::Response(ApiFace::flow_request_answer),
    ),
    ("flow_request", HandlerKind::Response(ApiFace::flow_request)),
];

#[cfg(feature = "flow")]
impl ApiFace {
    /// `GET /api/v1/flows`：flows 目录的 roster。
    pub(super) fn flow_list(&self, call: &ApiCall<'_>) -> Response {
        flow_rpc(self, call, "flow.defs", json!({}))
    }

    /// `GET /api/v1/flows/logs?lines=&level=`：v4 运行时写的 `flows.log`。
    /// 复用平台日志的 tail/过滤，与 `GET /api/v1/logs` 同一份行格式。
    pub(super) fn flow_logs(&self, call: &ApiCall<'_>) -> Response {
        self.tail_log_rpc("flows", call.query())
    }

    /// `DELETE /api/v1/flows/logs`：清空 `flows.log` 与轮转文件。清空动作
    /// 落在 v4 运行时的 sink 上，daemon 里已经打开的写端会跟着换新文件。
    pub(super) fn flow_logs_clear(&self, call: &ApiCall<'_>) -> Response {
        self.clear_log_rpc(call.budget(), "flow.logs.clear", json!({}), "flows")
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

    /// `GET /api/v1/editor/descriptors`：只读拖入描述符（#951），契约与共享
    /// 夹具见 `docs/editor-descriptor-contract.md`。
    pub(super) fn editor_descriptors(&self, call: &ApiCall<'_>) -> Response {
        flow_rpc(self, call, "flow.descriptors", json!({}))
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

    /// `POST /api/v1/flows/{id}/rename`：原地改名。body `{to, definition?}`，
    /// `If-Match` 或 body 里的 `revision` 只要一个。
    ///
    /// 带 `definition` 时「改 id + 改图」一次落盘（编辑器保存走这条）；不带就是
    /// 纯改名，旧文件原样搬过去。旧定义在新定义写成功后才删除，目标 id 已存在
    /// 时 409——改名不替代删除。
    pub(super) fn flow_definition_rename(&self, call: &ApiCall<'_>) -> Response {
        let from = call.param("id");
        let body = match json_object(call.body()) {
            Ok(body) => body,
            Err(response) => return response,
        };
        let Some(to) = body
            .get("to")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|to| !to.is_empty())
        else {
            return bad_request("to is required: the new flow id");
        };
        let definition = match body.get("definition") {
            Some(Value::Object(definition)) => Value::Object(definition.clone()),
            None | Some(Value::Null) => Value::Null,
            Some(_) => return bad_request("definition must be a JSON object"),
        };
        let revision = body
            .get("revision")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| {
                call.header("if-match")
                    .map(|value| value.trim().trim_matches('"').to_string())
                    .filter(|value| !value.is_empty())
            });
        flow_rpc(
            self,
            call,
            "flow.def.rename",
            json!({
                "from": from,
                "to": to,
                "definition": definition,
                "revision": revision,
            }),
        )
    }

    /// `DELETE /api/v1/flows/{id}`：删除定义与该 flow 的终态 run（journal、
    /// snapshot、parent 旁注、blob）；有未结束 run 时 409，定义与运行数据都不动。
    pub(super) fn flow_delete(&self, call: &ApiCall<'_>) -> Response {
        flow_rpc(
            self,
            call,
            "flow.def.delete",
            json!({ "id": call.param("id") }),
        )
    }

    /// `PUT /api/v1/flows/{id}/armed`：`{armed: bool}`。只写旁路配置，不碰
    /// 定义；停用后调度器重扫并移除已武装的触发，手动起 run 不受影响。
    pub(super) fn flow_armed(&self, call: &ApiCall<'_>) -> Response {
        let body = match json_object(call.body()) {
            Ok(body) => body,
            Err(response) => return response,
        };
        let Some(armed) = body.get("armed").and_then(Value::as_bool) else {
            return bad_request("armed is required: true | false");
        };
        flow_rpc(
            self,
            call,
            "flow.def.arm",
            json!({ "id": call.param("id"), "armed": armed }),
        )
    }

    /// `DELETE /api/v1/flows/{id}/runs`：清空这条 flow 的运行数据；默认只删
    /// 已结束的 run，`?include_active=true` 时未结束的 run 也先取消再删。
    pub(super) fn flow_runs_clear_flow(&self, call: &ApiCall<'_>) -> Response {
        let include_active = support::query_bool(call.query(), "include_active").unwrap_or(false);
        flow_rpc(
            self,
            call,
            "flow.runs.clear",
            json!({ "flow": call.param("id"), "include_active": include_active }),
        )
    }

    /// `POST /api/v1/runs`：`{flow, version?, input?, bindings?, trigger?}`。
    /// 普通 flow 的 `bindings` 必填（`uses → provider`），固定 bindings 的
    /// 应用 flow 可以省略；daemon 只解析不猜默认。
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
        let mut params = json!({ "flow": flow });
        if let Some(bindings) = body.get("bindings") {
            if !bindings.is_object() {
                return bad_request_field("bindings must be a JSON object", "/bindings");
            }
            params["bindings"] = bindings.clone();
        }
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
    /// 列表是 roster：只带状态、暂停元数据与触发器，不含节点表、输入与输出；
    /// 完整投影用 `GET /api/v1/runs/{id}`。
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

    /// `GET /api/v1/runs/{id}/input`：起跑时留下的完整输入（input、解析后的
    /// params、请求绑定与实际绑定、trigger）。
    pub(super) fn flow_run_input(&self, call: &ApiCall<'_>) -> Response {
        flow_rpc(
            self,
            call,
            "flow.runs.input",
            json!({ "id": call.param("id") }),
        )
    }

    /// `GET /api/v1/runs/{id}/definition`：起跑时冻结的文档快照与 revision
    /// （#953）。宿主当前 flow 更新/删除后快照不变。
    pub(super) fn flow_run_definition(&self, call: &ApiCall<'_>) -> Response {
        flow_rpc(
            self,
            call,
            "flow.runs.definition",
            json!({ "id": call.param("id") }),
        )
    }

    /// `GET /api/v1/runs/{id}/content?node=<event id>`：按需读回完整输出（#840）。
    ///
    /// 文本输出返回 `{"kind":"json","value":...}`；大输出（blob）返回
    /// `{"kind":"blob","digest":"..."}`，前端再走 `/blobs/{digest}`——复用现有
    /// 静态文件服务，不另造媒体端点。`node` 缺省时取 run 的最终输出。
    pub(super) fn flow_run_content(&self, call: &ApiCall<'_>) -> Response {
        let store = support::run_journal_store(&self.config);
        let run = call.param("id");
        let node = support::query_value(call.query(), "node");
        let view = match crate::flow::runlog::replay(&store, &run) {
            Ok(view) => view,
            Err(_) => return Response::json(404, &json!({"error": "no such run"})),
        };
        let (output, blob) = match node.as_deref() {
            Some(node) => match view.nodes.get(node) {
                Some(entry) => (entry.output.clone(), entry.blob.clone()),
                None => return Response::json(404, &json!({"error": "no such node"})),
            },
            None => (view.output.clone(), view.blob.clone()),
        };
        if let Some(blob) = blob {
            // 弹框要显示字节数（#863）：blob 大小只有读 metadata 才知道。
            let bytes = store
                .blob_file(&run, &blob.id)
                .map(|(_, metadata)| metadata.len())
                .unwrap_or(0);
            return Response::json(
                200,
                &json!({"kind": "blob", "digest": blob.id, "bytes": bytes}),
            );
        }
        match output {
            Some(value) => Response::json(200, &json!({"kind": "json", "value": value})),
            None => Response::json(200, &json!({"kind": "empty"})),
        }
    }

    /// `GET /api/v1/runs/{id}/blobs/{digest}`：按需读回一条输出 blob 的完整
    /// JSON。digest 是 64 位 hex，也接受带 `sha256:` 前缀的完整引用；face 直接
    /// 读 `<flow-runs-dir>/<run>/blobs/<hex>`，**不走控制帧**，所以大输出不受
    /// 本机管理帧限制。run id 与 digest 都先校验，路径穿越回 400。
    ///
    /// 响应走 `SendFile` 流式发送、不整块读入；`Range` 命中单段回 206 + `Content-Range`，越界/多段 416（#864）。
    pub(super) fn flow_run_blob(&self, call: &ApiCall<'_>) -> Exchange {
        use crate::flow::journal::Error as JournalError;
        let store = support::run_journal_store(&self.config);
        match store.blob_file(&call.param("id"), &call.param("digest")) {
            Ok((path, metadata)) => {
                let range = call.header("range");
                Exchange::Stream(Box::new(AssetStream::json_blob(&path, &metadata, range)))
            }
            // streamed 路由的应答也必须是 stream（server 的 exchange 契约），
            // 错误因此走同一个 AssetStream 的 JSON 错误体。
            Err(error @ (JournalError::InvalidRunId(_) | JournalError::InvalidBlobId(_))) => {
                Exchange::Stream(Box::new(AssetStream::error(
                    400,
                    "bad_request",
                    &error.to_string(),
                )))
            }
            Err(JournalError::NoBlob { .. }) => Exchange::Stream(Box::new(AssetStream::error(
                404,
                "not_found",
                "no such output blob",
            ))),
            Err(error) => Exchange::Stream(Box::new(AssetStream::error(
                500,
                "internal",
                &error.to_string(),
            ))),
        }
    }

    /// `DELETE /api/v1/runs`：清空全部 run 的运行数据；默认只删已结束的 run，
    /// `?include_active=true` 时未结束的 run 也先取消再删。
    pub(super) fn flow_runs_clear(&self, call: &ApiCall<'_>) -> Response {
        let include_active = support::query_bool(call.query(), "include_active").unwrap_or(false);
        flow_rpc(
            self,
            call,
            "flow.runs.clear",
            json!({ "include_active": include_active }),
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

    /// `POST /api/v1/runs/{id}/pause`：只有 `running` 的 run 可暂停；其它状态
    /// 是 daemon 的 409。202 只表示请求已接受，run 在下一个派发边界停成
    /// `paused(manual)`，客户端以 run 投影为准。已经派发的调用继续收尾。
    pub(super) fn flow_pause(&self, call: &ApiCall<'_>) -> Response {
        flow_rpc_accepted(
            self,
            call,
            "flow.runs.pause",
            json!({ "id": call.param("id") }),
        )
    }

    /// `POST /api/v1/runs/{id}/continue`：继续一条 `paused(manual)` 的 run；
    /// `paused(journal_limit)` 会先 compact 再继续。其它暂停原因（gate /
    /// wait_input / wait / interrupted）走各自入口，这里回 409；恢复不重跑
    /// 已完成节点。
    pub(super) fn flow_continue(&self, call: &ApiCall<'_>) -> Response {
        flow_rpc_accepted(
            self,
            call,
            "flow.runs.continue",
            json!({ "id": call.param("id") }),
        )
    }

    /// `POST /api/v1/runs/{id}/compact`：压缩一条 `paused(journal_limit)` 的
    /// journal 并继续；其它状态是 409。
    pub(super) fn flow_compact(&self, call: &ApiCall<'_>) -> Response {
        flow_rpc_accepted(
            self,
            call,
            "flow.runs.compact",
            json!({ "id": call.param("id") }),
        )
    }

    /// `POST /api/v1/runs/{id}/submit`：`{wait_id, values}`。暂停的 run 收到
    /// 提交后在 run 线程上继续；非法值同步回 400 + `{code, path, message}`，
    /// 重复 `wait_id` 幂等回 200 + 当前 RunView。
    pub(super) fn flow_submit(&self, call: &ApiCall<'_>) -> Response {
        let body = match json_object(call.body()) {
            Ok(body) => body,
            Err(response) => return response,
        };
        let Some(wait_id) = body.get("wait_id").and_then(Value::as_str) else {
            return bad_request_field("wait_id is required", "/wait_id");
        };
        let Some(values) = body.get("values") else {
            return bad_request_field("values is required", "/values");
        };
        if !values.is_object() {
            return bad_request_field("values must be a JSON object", "/values");
        }
        flow_rpc_wait(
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
            return bad_request_field("wait_id is required", "/wait_id");
        };
        flow_rpc_wait(
            self,
            call,
            "flow.runs.approve",
            json!({ "id": call.param("id"), "wait_id": wait_id }),
        )
    }

    /// `POST /api/v1/runs/{id}/signal`：`{wait_id, payload?}`，给一个 `wait` 节点
    /// 投递信号；声明了显式 `form.schema` 时同步校验 payload。
    pub(super) fn flow_signal(&self, call: &ApiCall<'_>) -> Response {
        let body = match json_object(call.body()) {
            Ok(body) => body,
            Err(response) => return response,
        };
        let Some(wait_id) = body.get("wait_id").and_then(Value::as_str) else {
            return bad_request_field("wait_id is required", "/wait_id");
        };
        flow_rpc_wait(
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

    /// `GET /api/v1/flow/requests?run=&flow=&kind=&provider=&status=&deadline=&work_unit_id=&cursor=&limit=`：
    /// durable activity 的全局 Request 待办。operator 可见全部；结果按
    /// `(deadline_ms, run_id, request_id)` 排序，`next` 是下一页的不透明游标。
    pub(super) fn flow_requests(&self, call: &ApiCall<'_>) -> Response {
        let params = match request_list_params(call.query()) {
            Ok(params) => params,
            Err(message) => return bad_request(message),
        };
        flow_rpc(self, call, "flow.requests.list", params)
    }

    /// `GET /api/v1/flow/requests/{id}?run=`：读取一条 Request；跨 run 重名时
    /// 必须带 `run`，否则 daemon 回 `ambiguous_request`。
    pub(super) fn flow_request(&self, call: &ApiCall<'_>) -> Response {
        let mut params = json!({ "id": call.param("id") });
        if let Some(run) = support::query_value(call.query(), "run") {
            params["run"] = json!(run);
        }
        flow_rpc(self, call, "flow.requests.get", params)
    }

    /// `POST /api/v1/flow/requests/answer`：`{group_id 或 request_id, run?,
    /// submission_id, answers}`。整组一次校验/一次 commit；`submission_id`
    /// 幂等，相同 id 与相同答案重放返回原结果，迟到或不同答案拒绝。
    pub(super) fn flow_request_answer(&self, call: &ApiCall<'_>) -> Response {
        let body = match json_object(call.body()) {
            Ok(body) => body,
            Err(response) => return response,
        };
        flow_rpc_accepted(
            self,
            call,
            "flow.requests.answer",
            request_answer_params(&body),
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

    /// `POST /api/v1/runs/{id}/retry`：`{node}`。从 failed 的顶层失败节点继续
    /// 同一条 run（#829）：重跑该节点及其下游，已成功节点不重跑。
    pub(super) fn flow_retry(&self, call: &ApiCall<'_>) -> Response {
        let body = match json_object(call.body()) {
            Ok(body) => body,
            Err(response) => return response,
        };
        let Some(node) = body.get("node").and_then(Value::as_str) else {
            return bad_request("node is required");
        };
        flow_rpc_accepted(
            self,
            call,
            "flow.runs.retry",
            json!({"id": call.param("id"), "node": node}),
        )
    }
}

/// `GET /api/v1/flow/requests` 的 query → `flow.requests.list` 参数。
/// 放在 impl 外，便于单测在无控制通道时校验全部过滤字段的类型投影。
#[cfg(feature = "flow")]
pub(super) fn request_list_params(query: &str) -> Result<Value, &'static str> {
    let mut params = serde_json::Map::new();
    for key in [
        "run",
        "flow",
        "kind",
        "provider",
        "status",
        "work_unit_id",
        "cursor",
    ] {
        if let Some(value) = support::query_value(query, key) {
            params.insert(key.to_string(), json!(value));
        }
    }
    if let Some(deadline) = support::query_value(query, "deadline") {
        let value = match deadline.as_str() {
            "true" => json!(true),
            "false" => json!(false),
            _ => match deadline.parse::<u64>() {
                Ok(deadline) => json!(deadline),
                Err(_) => return Err("deadline must be a non-negative integer or boolean"),
            },
        };
        params.insert("deadline".to_string(), value);
    }
    if let Some(limit) = support::query_value(query, "limit") {
        match limit.parse::<u64>() {
            Ok(limit) if (1..=1000).contains(&limit) => {
                params.insert("limit".to_string(), json!(limit));
            }
            _ => return Err("limit must be between 1 and 1000"),
        }
    }
    Ok(Value::Object(params))
}

/// `POST /api/v1/flow/requests/answer` 的 body → `flow.requests.answer` 参数。
/// 只投影方法认得的键（包含 `group`/`id`/`run_id` 这些别名），其余丢弃。
#[cfg(feature = "flow")]
pub(super) fn request_answer_params(body: &Value) -> Value {
    let mut params = serde_json::Map::new();
    for key in [
        "run",
        "run_id",
        "group_id",
        "group",
        "request_id",
        "id",
        "submission_id",
        "answers",
    ] {
        if let Some(value) = body.get(key) {
            params.insert(key.to_string(), value.clone());
        }
    }
    Value::Object(params)
}
