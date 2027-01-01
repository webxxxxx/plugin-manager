//! MCP 面的协议投影：能力面 → `tools`，一次调用结果 → MCP envelope。
//!
//! 按 ADR-0025 的二分，值投影归内核、**协议投影归面**。`tools` 的
//! `inputSchema`，四个 envelope 函数的 `content[0].text` / `isError` /
//! `data.class` / `data.kind`，以及 JSON-RPC 码（`-32000` / `-32602`）都在这里
//! 成形，组合根只做装配与分发。
//!
//! 桥客户端（`run_stdio` / `Bridge` / era 装饰 / legacy 握手）仍留在
//! [`crate::face::mcp`]：它要 stdio、mpsc 与 socket，不属于投影。

use crate::kernel::call::CallId;
use crate::kernel::failure::{Class, Failure, Rejection};
use crate::kernel::registry::{Kind, Registry};
// 本文件唯一一条 face → server 依赖：`content[0].text` 的字面形状单源在
// `server/mcp/result.rs`（HTTP 会话那边也要用），它的模块注释点名了 face →
// server 这个方向。face 里 api.rs 等也引 server，这条不是全局唯一。
use crate::server::mcp::result::{merge_meta, result_value};
#[cfg(test)]
use crate::wire::control::channel::Endpoint;
use crate::wire::message::rpc;
use serde_json::{json, Value};

/// Whether this service's implementation is compiled into the build. The
/// `url` service is always registered, but its whole HTTP/TLS client follows
/// the `flow` feature; a lean build must not advertise tools that can only
/// fail.
fn compiled(service: &str) -> bool {
    #[cfg(not(feature = "flow"))]
    if service == "url" {
        return false;
    }
    let _ = service;
    true
}

/// Project the current plugin tool surface.
///
/// The daemon supplies the live predicate because the registry snapshot alone
/// cannot distinguish a crashed plugin from a running one. A dead plugin still
/// exposes its <id>.start tool so it can be brought back; a tool-only package
/// has no lifecycle at all, so it exposes only its capabilities (#632).
pub fn tools<F>(reg: &Registry, is_live: F) -> Vec<Value>
where
    F: Fn(&str) -> bool,
{
    let mut out = Vec::new();
    // The capability surface, not the kind, decides whether a service exposes
    // tools: the builtin `svc` is a core service with tools. Only plugins get a
    // `<id>.start` tool, because only a supervised process can be dead.
    for svc in reg.values().filter(|svc| {
        compiled(svc.id.as_str())
            && (svc.kind == Kind::Plugin || !svc.contract.surface().is_empty())
            // 复合应用包的能力是宿主内部路由面，不投进 MCP 能力列表。
            && !crate::supervise::ops::component::is_component_app(svc)
    }) {
        let live = is_live(&svc.id);
        // A tool-only package is never `live` (it has no supervised slot), but
        // its capabilities are callable: each call is one short-lived hook
        // process. Hide them from `tools/list` and an MCP client cannot find
        // the very surface the package exists for (#624).
        let tool_only = svc.is_tool_only();
        // It also has no lifecycle to start, so the `<id>.start` management tool
        // would only ever answer `NotAService`; do not advertise it (#632).
        // Every other plugin keeps the stopped-service shape.
        if !tool_only && (svc.kind == Kind::Plugin || !live) {
            out.push(json!({
                "name": format!("{}.start", svc.id),
                "description": format!("Start service {}", svc.id),
                "inputSchema": {"type": "object", "properties": {}},
                "annotations": {"readOnlyHint": false}
            }));
        }
        // 停着的双模式包（`modes: ["service", "tool"]`）仍能通过 hook 作答；
        // 之前把它藏起来，恰好把唯一可用的路径藏掉了。停着且没有 `tool` 的包
        // 不可调，继续隐藏。
        let tool_ready = !live
            && !tool_only
            && svc.exec.as_ref().is_some_and(|exec| exec.modes.tool)
            && !svc.capability_hooks.is_empty();
        if live || tool_only || tool_ready {
            for cap in svc.contract.surface() {
                let name = cap.name.as_str();
                if tool_ready && !svc.capability_hooks.contains_key(name) {
                    continue;
                }
                let description = if cap.desc.is_empty() {
                    format!("{} on {}", name, svc.id)
                } else {
                    cap.desc.clone()
                };
                let input_schema = cap.input_schema.clone().unwrap_or(Value::Null);
                let mut tool = json!({
                    "name": format!("{}.{}", svc.id, name),
                    "description": description,
                    "inputSchema": input_schema,
                    "annotations": {
                        "readOnlyHint": cap.effect == crate::kernel::contract::Effect::Read
                    }
                });
                // Undeclared stays absent: a `null` outputSchema would claim the
                // capability has no output, which is a different statement
                // (#260).
                if let Some(output_schema) = &cap.output_schema {
                    tool["outputSchema"] = output_schema.clone();
                }
                out.push(tool);
            }
        }
    }
    out.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    out
}

/// The management-tool table now lives in `wire/control/management.rs` so the
/// flow loader and the MCP face share one spelling (#636). The MCP face only
/// re-exports it and projects it into `tools/list`.
pub use crate::wire::control::management::ManagementTool;

/// The size of the projected management table, for the tools/list page math.
#[cfg(test)]
pub fn management_tool_count() -> usize {
    crate::wire::control::management::all().count()
}

/// The management tool named `name`, if the daemon exposes one.
pub fn management_tool(name: &str) -> Option<&'static ManagementTool> {
    crate::wire::control::management::named(name)
}

/// Project the management table into `tools/list` entries.
pub fn management_tools() -> Vec<Value> {
    crate::wire::control::management::all()
        .map(|tool| {
            json!({
                "name": tool.name,
                "description": tool.description,
                "inputSchema": serde_json::from_str::<Value>(tool.input_schema)
                    .expect("management tool schemas are JSON literals"),
                "annotations": {
                    "readOnlyHint": matches!(
                        tool.effect,
                        crate::wire::control::management::ToolEffect::Read
                    )
                },
            })
        })
        .collect()
}

#[cfg(test)]
fn all_management_tools() -> impl Iterator<Item = &'static ManagementTool> {
    crate::wire::control::management::all()
}

/// The `_meta` key that names the call a failed tool result belongs to (#347).
/// Reverse-DNS, like every other key this server writes.
pub(crate) const CALL_META: &str = "io.svcd/call";

fn call_meta(call: CallId) -> Value {
    let mut meta = serde_json::Map::new();
    meta.insert(CALL_META.to_string(), json!(call));
    Value::Object(meta)
}

/// Name the call on a JSON-RPC error. The control channel already uses the bare
/// `call` key in `error.data` (`stamp_call`), so the MCP surface relays that
/// shape unchanged; `_meta` is protocol metadata and gets the namespaced key.
pub(crate) fn named_error(mut response: rpc::Response, call: CallId) -> rpc::Response {
    if let Some(error) = response.error.as_mut() {
        let data = error.data.get_or_insert_with(|| json!({}));
        if let Value::Object(map) = data {
            map.insert("call".to_string(), json!(call));
        }
    }
    response
}

/// Build one MCP tool result. Both the aggregation layer and the plugin slot
/// use this shape, so the envelope lives here rather than in each caller.
///
/// A failed result names the call, so a client can connect "this tool failed"
/// to the `svcd.log` line that wrote it down (#347). A successful result
/// carries nothing (ADR-0033).
pub fn tool_result(id: Option<Value>, text: String, is_error: bool, call: CallId) -> rpc::Response {
    let mut value = result_value(text, is_error);
    if is_error {
        merge_meta(&mut value, call_meta(call));
    }
    rpc::ok(id, value)
}

/// A tool execution failure (plugin error, crash, timeout, protocol violation).
pub fn tool_error(id: Option<Value>, message: &str, call: CallId) -> rpc::Response {
    tool_result(id, message.to_string(), true, call)
}

/// Face-side projection of a completed slot call. The slot only emits a
/// `Result<Value, Failure>`; MCP codes/strings live here. Only
/// [`project_slot_outcome`] needs the structured frame; the assembly point
/// consumes the serialized line.
fn project_slot_response(
    external_id: Option<Value>,
    outcome: Result<Value, Failure>,
    call: CallId,
) -> rpc::Response {
    match outcome {
        Ok(value) => rpc::ok(external_id, value),
        Err(failure) => match failure.class {
            Class::Busy => named_error(
                rpc::err_data(
                    external_id,
                    -32000,
                    "busy: too many in-flight tool calls",
                    json!({ "class": failure.class.as_str() }),
                ),
                call,
            ),
            Class::FrameTooLarge => named_error(
                rpc::err_data(
                    external_id,
                    -32602,
                    "tools/call request exceeds the 1 MiB frame limit",
                    json!({ "class": failure.class.as_str() }),
                ),
                call,
            ),
            Class::NotRunning | Class::WriteFailed => {
                tool_result(external_id, failure.detail, true, call)
            }
            _ => tool_error(external_id, &failure.detail, call),
        },
    }
}

pub fn project_slot_outcome(
    external_id: Option<Value>,
    outcome: Result<Value, Failure>,
    call: CallId,
) -> String {
    rpc::to_line(&project_slot_response(external_id, outcome, call))
}

/// Face-side projection of an immediate `Instance::call` rejection: the call was
/// never attempted, so it has no [`Failure`]. The wire shapes stay the ones the
/// old `rejection_failure` path produced (BadArguments through the frame-limit
/// error, UnknownCapability through the isError tool result); only the
/// structured `data.kind` is added to the JSON-RPC error.
pub fn project_rejection(
    external_id: Option<Value>,
    rejection: Rejection,
    call: CallId,
) -> rpc::Response {
    let kind = rejection.as_str();
    match rejection {
        Rejection::BadArguments { .. } => named_error(
            rpc::err_data(
                external_id,
                -32602,
                "tools/call request exceeds the 1 MiB frame limit",
                json!({ "kind": kind }),
            ),
            call,
        ),
        Rejection::UnknownCapability { capability } => tool_error(
            external_id,
            &format!("unknown capability {capability}"),
            call,
        ),
    }
}

/// Project a builtin call the same way the MCP face projects a slot call:
/// success becomes a text tool result, failures keep the classified envelope.
pub fn project_builtin_outcome(
    external_id: Option<Value>,
    outcome: Result<Value, Failure>,
    call: CallId,
) -> String {
    match outcome {
        Ok(value) => rpc::to_line(&tool_result(external_id, value.to_string(), false, call)),
        Err(failure) => project_slot_outcome(external_id, Err(failure), call),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kernel::contract::{Capability as KernelCapability, CapabilityName, Effect};
    use crate::kernel::failure::Retry;
    use crate::kernel::registry::{Exec, Ready, Service, State};

    fn capability(name: &str) -> KernelCapability {
        KernelCapability {
            name: CapabilityName::new(name),
            stream: false,
            desc: format!("{} description", name),
            input_schema: Some(
                json!({"type": "object", "properties": {"input": {"type": "string"}}}),
            ),
            output_schema: None,
            effect: Effect::Write,
            idempotent: false,
        }
    }

    fn service(id: &str, kind: Kind, caps: &[&str]) -> Service {
        let caps = caps.iter().map(|cap| capability(cap)).collect();
        let contract = crate::kernel::registry::contract_for(
            id,
            "1.0.0",
            caps,
            crate::kernel::registry::Carrier::Slot,
            &crate::platform::limits::test_default(),
        );
        Service {
            category: None,
            id: id.into(),
            kind,
            version: "1.0.0".into(),
            protocol: 1,
            desc: "test".into(),
            display_name: None,
            deps: Vec::new(),
            contract,
            impl_ref: None,
            exec: Some(Exec {
                modes: Default::default(),
                path: "/bin/true".into(),
                args: Vec::new(),
                env: Default::default(),
                ready: Ready::Exec,
                interpreter: None,
            }),
            lifecycle: None,
            capability_hooks: Default::default(),
            enabled: true,
            restart: crate::kernel::registry::Restart::Never,
            remain_after_exit: false,
            compat: None,
            state: State::Running,
            pid: None,
            since: None,
            ready_since: None,
            next_at: None,
            failures: 0,
            last_exit: None,
            config: None,
            install_dir: None,
            agent_extensions: None,
        }
    }

    fn names(tools: &[Value]) -> Vec<String> {
        tools
            .iter()
            .filter_map(|tool| tool["name"].as_str().map(str::to_string))
            .collect()
    }

    #[test]
    fn the_capability_surface_not_the_kind_decides_the_tool_projection() {
        let mut registry = Registry::new();
        registry
            .insert(service("core", Kind::Core, &["status"]))
            .expect("core");
        registry
            .insert(service("lifecycle", Kind::Core, &[]))
            .expect("lifecycle");
        registry
            .insert(service("plug", Kind::Plugin, &["status"]))
            .expect("plugin");

        let names = names(&tools(&registry, |_| true));

        assert!(names.contains(&"core.status".to_string()), "{names:?}");
        assert!(
            !names.iter().any(|name| name.starts_with("lifecycle.")),
            "{names:?}"
        );
        assert!(!names.contains(&"core.start".to_string()), "{names:?}");
        assert!(names.contains(&"plug.status".to_string()), "{names:?}");
    }

    #[test]
    fn a_live_builtin_service_publishes_its_capabilities_without_start() {
        let registry = Registry::with_builtin(&crate::platform::limits::test_default());

        let names = names(&tools(&registry, |_| true));

        let mut expected = vec![
            "file.list".to_string(),
            "file.read".to_string(),
            "file.write".to_string(),
            "script.run".to_string(),
            "svc.health".to_string(),
            "svc.version".to_string(),
        ];
        if cfg!(feature = "flow") {
            expected.extend([
                "url.get".to_string(),
                "url.head".to_string(),
                "url.post".to_string(),
                "url.put".to_string(),
                "url.sse".to_string(),
                "url.ws".to_string(),
            ]);
        }
        expected.sort();
        assert_eq!(names, expected);
    }

    #[test]
    fn the_management_table_is_well_formed() {
        let mut names: Vec<&str> = all_management_tools().map(|tool| tool.name).collect();
        let seen = names.len();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), seen, "management tool names must be unique");

        for tool in all_management_tools() {
            assert!(
                tool.name.starts_with("svcd."),
                "{} escapes the daemon namespace",
                tool.name
            );
            assert_eq!(
                management_tool(tool.name).map(|found| found.method),
                Some(tool.method)
            );
            assert_eq!(
                Endpoint::for_method(tool.method),
                tool.tier,
                "{} tier disagrees with the control channel",
                tool.name
            );
            // A renamed or dropped control method must fail here, not at call
            // time: the table and the wire parser are two spellings of one
            // capability set.
            let base = std::env::temp_dir().join("svcd-mcp-table");
            let mut params = json!({
                "id": "demo",
                "path": "demo.spk",
                "password": "p",
                "dir": base.join("src").to_string_lossy().to_string(),
                "out": base.join("demo.spkb").to_string_lossy().to_string(),
                "pubkey": "release.pem",
                "text": "x=1",
                "strategy": "replace",
                "flow": "demo",
                // 改名：旧 id 与新 id 都是必填。
                "from": "demo",
                "to": "demo-renamed",
                "older_than_days": 1,
                "definition": {},
                // v4 控制方法的必填参数。
                "action": "retry",
                "wait_id": "w-1",
                "node": "call",
                "armed": true,
                "bindings": {"svc.version@1": {"provider": "svc"}},
                "values": {},
                "submission_id": "sub-1",
                "answers": {},
                // svcd.job_* 的必填/可选参数。
                "service": "demo",
                "capability": "version",
                "timeout_ms": 1000,
                "wait_ms": 1000,
                "limit": 10
            });
            if tool.method == "flow.requests.answer" {
                // answer 的 id 是 request_id 的别名，和 group_id 二选一。
                params.as_object_mut().expect("object").remove("id");
                params["group_id"] = json!("g-1");
            }
            let request = rpc::Request {
                jsonrpc: "2.0".into(),
                id: Some(json!(1)),
                method: tool.method.into(),
                params,
            };
            crate::face::control::parse(request)
                .unwrap_or_else(|error| panic!("{} -> {}: {error:?}", tool.name, tool.method));
            serde_json::from_str::<Value>(tool.input_schema)
                .unwrap_or_else(|error| panic!("{} schema: {error}", tool.name));
        }
    }

    #[test]
    fn the_management_projection_carries_name_description_and_schema() {
        let projected = management_tools();
        assert_eq!(projected.len(), management_tool_count());

        let services = projected
            .iter()
            .find(|tool| tool["name"] == "svcd.services")
            .expect("svcd.services");
        assert!(services["description"]
            .as_str()
            .is_some_and(|text| !text.is_empty()));
        assert_eq!(services["inputSchema"]["type"], "object");
        assert_eq!(services["annotations"]["readOnlyHint"], true);

        let stop = projected
            .iter()
            .find(|tool| tool["name"] == "svcd.stop")
            .expect("svcd.stop");
        assert_eq!(stop["annotations"]["readOnlyHint"], false);

        for (name, read_only) in [
            ("svcd.flow_requests_list", true),
            ("svcd.flow_request", true),
            ("svcd.flow_request_answer", false),
        ] {
            let tool = projected
                .iter()
                .find(|tool| tool["name"] == name)
                .unwrap_or_else(|| panic!("missing {name}"));
            assert_eq!(tool["inputSchema"]["type"], "object", "{name}");
            assert_eq!(tool["annotations"]["readOnlyHint"], read_only, "{name}");
        }

        // 表中每个工具的 effect 与投影的 readOnlyHint 必须一一对应。
        for tool in all_management_tools() {
            let projected = projected
                .iter()
                .find(|value| value["name"] == tool.name)
                .unwrap_or_else(|| panic!("missing projected tool {}", tool.name));
            assert_eq!(
                projected["annotations"]["readOnlyHint"],
                tool.effect == crate::wire::control::management::ToolEffect::Read,
                "{} effect disagrees with readOnlyHint",
                tool.name
            );
        }
    }

    #[test]
    fn capability_tools_project_read_only_annotations() {
        let mut registry = Registry::new();
        let mut read = capability("status");
        read.effect = Effect::Read;
        let mut write = capability("up");
        write.effect = Effect::Write;
        let contract = crate::kernel::registry::contract_for(
            "plug",
            "1.0.0",
            vec![read, write],
            crate::kernel::registry::Carrier::Slot,
            &crate::platform::limits::test_default(),
        );
        let mut plugin = service("plug", Kind::Plugin, &[]);
        plugin.contract = contract;
        registry.insert(plugin).expect("plugin");
        let mut dead = service("dead", Kind::Plugin, &["status"]);
        dead.exec.as_mut().expect("exec").modes = Default::default();
        registry.insert(dead).expect("dead plugin");

        let projected = tools(&registry, |id| id == "plug");
        let tool = |name: &str| {
            projected
                .iter()
                .find(|tool| tool["name"] == name)
                .unwrap_or_else(|| panic!("missing tool {name}"))
        };
        assert_eq!(tool("plug.status")["annotations"]["readOnlyHint"], true);
        assert_eq!(tool("plug.up")["annotations"]["readOnlyHint"], false);
        assert_eq!(tool("dead.start")["annotations"]["readOnlyHint"], false);
    }

    #[test]
    fn a_dead_core_with_capabilities_only_exposes_start() {
        let mut registry = Registry::new();
        registry
            .insert(service("core", Kind::Core, &["status"]))
            .expect("core");

        let names = names(&tools(&registry, |_| false));

        assert_eq!(names, vec!["core.start".to_string()]);
    }

    #[test]
    fn a_dead_plugin_only_exposes_start() {
        let mut registry = Registry::new();
        registry
            .insert(service("plug", Kind::Plugin, &["status"]))
            .expect("plugin");

        let names = names(&tools(&registry, |_| false));

        assert_eq!(names, vec!["plug.start".to_string()]);
    }

    #[test]
    fn output_schema_is_projected_only_when_the_capability_declares_one() {
        let mut registry = Registry::new();
        let mut declared = capability("declared");
        declared.output_schema =
            Some(json!({"type": "object", "properties": {"ok": {"type": "boolean"}}}));
        let contract = crate::kernel::registry::contract_for(
            "plug",
            "1.0.0",
            vec![declared, capability("bare")],
            crate::kernel::registry::Carrier::Slot,
            &crate::platform::limits::test_default(),
        );
        let mut plugin = service("plug", Kind::Plugin, &[]);
        plugin.contract = contract;
        registry.insert(plugin).expect("plugin");

        let projected = tools(&registry, |_| true);
        let tool = |name: &str| {
            projected
                .iter()
                .find(|tool| tool["name"] == name)
                .unwrap_or_else(|| panic!("missing tool {name}"))
                .clone()
        };
        assert_eq!(
            tool("plug.declared")["outputSchema"],
            json!({"type": "object", "properties": {"ok": {"type": "boolean"}}})
        );
        // Undeclared is absent, not `null`: `null` would claim "no output".
        assert!(tool("plug.bare").get("outputSchema").is_none());

        // 每个内置能力都声明了回复形状（#607），所以 MCP 工具表里它们也都带
        // outputSchema。
        let registry = Registry::with_builtin(&crate::platform::limits::test_default());
        for tool in tools(&registry, |_| true) {
            assert!(tool.get("outputSchema").is_some(), "{tool}");
        }
    }

    #[test]
    fn a_live_plugin_exposes_manifest_descriptions_and_schemas() {
        let mut registry = Registry::new();
        registry
            .insert(service("plug", Kind::Plugin, &["status"]))
            .expect("plugin");

        let projected = tools(&registry, |_| true);
        let status = projected
            .iter()
            .find(|tool| tool["name"] == "plug.status")
            .expect("status tool");

        assert_eq!(status["description"], "status description");
        assert_eq!(status["inputSchema"]["type"], "object");
        assert_eq!(
            status["inputSchema"]["properties"]["input"]["type"],
            "string"
        );
    }

    #[test]
    fn composite_app_services_are_not_in_mcp_tools() {
        let mut registry = Registry::new();
        let mut app = service("combo", Kind::Plugin, &["dep.run"]);
        app.impl_ref = Some(crate::kernel::contract::ImplRef {
            tag: "component".into(),
            binding: json!({ "app": "combo" }),
        });
        app.exec = None;
        registry.insert(app).expect("combo");
        registry
            .insert(service("plain", Kind::Plugin, &["run"]))
            .expect("plain");
        let names = names(&tools(&registry, |_| true));
        assert!(names.contains(&"plain.run".to_string()));
        assert!(!names.iter().any(|name| name.starts_with("combo.")));
    }

    #[test]
    fn tools_are_sorted_by_name() {
        let mut registry = Registry::new();
        registry
            .insert(service("z", Kind::Plugin, &["alpha"]))
            .expect("z");
        registry
            .insert(service("a", Kind::Plugin, &["zeta"]))
            .expect("a");

        let names = names(&tools(&registry, |_| true));

        let mut sorted = names.clone();
        sorted.sort();
        assert_eq!(names, sorted);
    }

    #[test]
    fn the_builtin_outcome_projects_values_and_failures() {
        let ok = project_builtin_outcome(
            Some(json!(1)),
            Ok(json!({"version": "1.2.3"})),
            CallId::FIRST,
        );
        let response: rpc::Response = serde_json::from_str(&ok).expect("ok json");
        let result = response.result.expect("result");
        assert_eq!(result["isError"], false);
        assert_eq!(result["content"][0]["text"], "{\"version\":\"1.2.3\"}");

        let failed = project_builtin_outcome(
            Some(json!(2)),
            Err(Failure::new(Class::Busy, Retry::Never, "busy")),
            CallId::FIRST.next(),
        );
        let response: rpc::Response = serde_json::from_str(&failed).expect("error json");
        let error = response.error.expect("error");
        assert_eq!(error.code, -32000);
        let data = error.data.expect("data");
        assert_eq!(data["class"], "busy");
        // The failure names the call, so a client can find it in svcd.log (#347).
        assert_eq!(data["call"], 2);
    }

    #[test]
    fn the_slot_response_keeps_all_eight_class_shapes() {
        for class in Class::ALL {
            let detail = format!("detail {}", class.as_str());
            let response = project_slot_response(
                Some(json!(1)),
                Err(Failure::new(class, class.default_retry(), detail.clone())),
                CallId::FIRST,
            );
            match class {
                Class::Busy => {
                    let error = response.error.expect("busy error");
                    assert_eq!(error.code, -32000);
                    assert_eq!(error.message, "busy: too many in-flight tool calls");
                    let data = error.data.expect("data");
                    assert_eq!(data["class"], "busy");
                    assert_eq!(data["call"], 1);
                }
                Class::FrameTooLarge => {
                    let error = response.error.expect("frame error");
                    assert_eq!(error.code, -32602);
                    assert_eq!(
                        error.message,
                        "tools/call request exceeds the 1 MiB frame limit"
                    );
                    let data = error.data.expect("data");
                    assert_eq!(data["class"], "frame_too_large");
                    assert_eq!(data["call"], 1);
                }
                _ => {
                    let result = response.result.expect("isError result");
                    assert_eq!(result["isError"], true);
                    assert_eq!(result["content"][0]["text"], detail);
                    assert_eq!(result["_meta"][CALL_META], 1);
                }
            }
        }
    }

    #[test]
    fn an_immediate_rejection_projects_its_kind_without_changing_the_message() {
        let response = project_rejection(
            Some(json!(5)),
            Rejection::BadArguments {
                detail: "arguments are too large".into(),
            },
            CallId::FIRST,
        );
        let error = response.error.expect("bad arguments error");
        assert_eq!(error.code, -32602);
        assert_eq!(
            error.message,
            "tools/call request exceeds the 1 MiB frame limit"
        );
        let data = error.data.expect("data");
        assert_eq!(data["kind"], "bad_arguments");
        assert_eq!(data["call"], 1);

        let response = project_rejection(
            Some(json!(6)),
            Rejection::UnknownCapability {
                capability: "nope".into(),
            },
            CallId::FIRST,
        );
        let result = response.result.expect("unknown capability result");
        assert_eq!(result["isError"], true);
        assert_eq!(result["content"][0]["text"], "unknown capability nope");
        assert_eq!(result["_meta"][CALL_META], 1);
    }

    /// ADR-0033: only failures are named. A successful tool result keeps the
    /// shape it had before the number existed.
    #[test]
    fn a_successful_tool_result_carries_no_call_number() {
        let response = tool_result(Some(json!(1)), "ok".into(), false, CallId::FIRST);
        let result = response.result.expect("result");
        assert!(result.get("_meta").is_none(), "{result}");
    }
}
