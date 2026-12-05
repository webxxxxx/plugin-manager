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
use crate::kernel::registry::{Carrier, Kind, Registry};
// 本文件唯一一条 face → server 依赖：`content[0].text` 的字面形状单源在
// `server/mcp/result.rs`（HTTP 会话那边也要用），它的模块注释点名了 face →
// server 这个方向。face 里 api.rs 等也引 server，这条不是全局唯一。
use crate::server::mcp::result::{merge_meta, result_value};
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
    }) {
        let live = is_live(&svc.id);
        // A tool-only package is never `live` (it has no supervised slot), but
        // its capabilities are callable: each call is one short-lived hook
        // process. Hide them from `tools/list` and an MCP client cannot find
        // the very surface the package exists for (#624).
        let tool_only = matches!(svc.carrier(), Ok(Carrier::Tool));
        // It also has no lifecycle to start, so the `<id>.start` management tool
        // would only ever answer `NotAService`; do not advertise it (#632).
        // Every other plugin keeps the stopped-service shape.
        if !tool_only && (svc.kind == Kind::Plugin || !live) {
            out.push(json!({
                "name": format!("{}.start", svc.id),
                "description": format!("Start service {}", svc.id),
                "inputSchema": {"type": "object", "properties": {}}
            }));
        }
        if live || tool_only {
            for cap in svc.contract.surface() {
                let name = cap.name.as_str();
                let description = if cap.desc.is_empty() {
                    format!("{} on {}", name, svc.id)
                } else {
                    cap.desc.clone()
                };
                let input_schema = cap.input_schema.clone().unwrap_or(Value::Null);
                let mut tool = json!({
                    "name": format!("{}.{}", svc.id, name),
                    "description": description,
                    "inputSchema": input_schema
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

/// One daemon management command exposed as an MCP tool (#420).
///
/// The table is the only place the MCP spelling of a management command lives:
/// the daemon projects it into `tools/list`, and [`crate::face::mcp`] hands the
/// call's arguments to the same control method the CLI and HTTP faces use. The
/// namespace is `svcd.`, not `svc.`: `svc.` stays the builtin service's own
/// contract surface, and `svc.start` would otherwise collide with the
/// `<id>.start` lifecycle tool (#420).
pub struct ManagementTool {
    pub name: &'static str,
    pub description: &'static str,
    /// JSON Schema, kept as a string so the table stays a `const`.
    pub input_schema: &'static str,
    /// The control-channel method the tool translates to.
    pub method: &'static str,
    /// The control endpoint the method lives on. `Endpoint::for_method` is
    /// the authority; this field exists so the table can be tested against it.
    pub tier: Endpoint,
}

/// Every management capability the MCP faces expose. Internal plumbing
/// (`tools/list`, `tools/call`, `registry.version`, `plugin.install_staged`,
/// `plugin.import`, `svcd.ping`) is deliberately absent: those are transport
/// machinery or a client-side composition, not operations a caller chooses
/// (ADR-0038 / ADR-0039).
pub const MANAGEMENT_TOOLS: &[ManagementTool] = &[
    ManagementTool {
        name: "svcd.services",
        description: "List managed services with their live state and details.",
        input_schema: r#"{"type":"object","properties":{}}"#,
        method: "svc.list",
        tier: Endpoint::User,
    },
    ManagementTool {
        name: "svcd.describe",
        description:
            "Describe one service: summary and details, optionally probing its status action.",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"},"probe":{"type":"boolean"}},"required":["id"]}"#,
        method: "svc.status",
        tier: Endpoint::User,
    },
    ManagementTool {
        name: "svcd.start",
        description: "Start a service and wait for it to become ready.",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]}"#,
        method: "svc.start",
        tier: Endpoint::User,
    },
    ManagementTool {
        name: "svcd.stop",
        description: "Stop a service, politely first and then by force.",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]}"#,
        method: "svc.stop",
        tier: Endpoint::User,
    },
    ManagementTool {
        name: "svcd.restart",
        description: "Restart a service.",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]}"#,
        method: "svc.restart",
        tier: Endpoint::User,
    },
    ManagementTool {
        name: "svcd.enable",
        description: "Enable boot start for a service (`[auto]` in svc list).",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]}"#,
        method: "svc.enable",
        tier: Endpoint::Admin,
    },
    ManagementTool {
        name: "svcd.disable",
        description: "Disable boot start for a service.",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]}"#,
        method: "svc.disable",
        tier: Endpoint::Admin,
    },
    ManagementTool {
        name: "svcd.reload",
        description: "Reload service definitions from disk and reconcile the running set.",
        input_schema: r#"{"type":"object","properties":{}}"#,
        method: "svc.reload",
        tier: Endpoint::User,
    },
    ManagementTool {
        name: "svcd.install",
        description: "Install a signed .spk or .spkb package from a local path.",
        input_schema: r#"{"type":"object","properties":{"path":{"type":"string"},"strategy":{"type":"string","enum":["replace","keep-old"]},"allowHooks":{"type":"boolean"},"root":{"type":"string"}},"required":["path"]}"#,
        method: "plugin.install",
        tier: Endpoint::Admin,
    },
    ManagementTool {
        name: "svcd.uninstall",
        description: "Uninstall a plugin, optionally purging its data.",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"},"purge":{"type":"boolean"},"force":{"type":"boolean"}},"required":["id"]}"#,
        method: "plugin.uninstall",
        tier: Endpoint::Admin,
    },
    ManagementTool {
        name: "svcd.logs",
        description: "Read a log tail. Omit `id` to merge every service log by timestamp.",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"},"lines":{"type":"integer","minimum":0,"maximum":2000},"level":{"type":"string","enum":["error","warn","info","debug","trace"]}}}"#,
        method: "svc.logs",
        tier: Endpoint::User,
    },
    ManagementTool {
        name: "svcd.logs_clear",
        description: "Delete the daemon log, or one service's logs when `id` is given.",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"}}}"#,
        method: "svc.logs.clear",
        tier: Endpoint::Admin,
    },
    ManagementTool {
        name: "svcd.where",
        description: "Locate a plugin's install root and report whether that volume is present.",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]}"#,
        method: "plugin.where",
        tier: Endpoint::User,
    },
    ManagementTool {
        name: "svcd.config",
        description: "Read a plugin's active config text.",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]}"#,
        method: "plugin.config",
        tier: Endpoint::User,
    },
    ManagementTool {
        name: "svcd.config_write",
        description: "Replace a plugin's config from inline text or a local file, or reset it to the packaged template. Exactly one of text, file, reset.",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"},"text":{"type":"string"},"file":{"type":"string"},"reset":{"type":"boolean"}},"required":["id"]}"#,
        method: "plugin.config.write",
        tier: Endpoint::Admin,
    },
    ManagementTool {
        name: "svcd.export",
        description: "Write a plugin's .spkb backup, or just its config, to an absolute path.",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"},"configOnly":{"type":"boolean"},"out":{"type":"string"}},"required":["id","out"]}"#,
        method: "plugin.export",
        tier: Endpoint::Admin,
    },
    ManagementTool {
        name: "svcd.verify",
        description: "Verify a .spk package and report its manifest, signature state and host match.",
        input_schema: r#"{"type":"object","properties":{"path":{"type":"string"},"pubkey":{"type":"string"}},"required":["path"]}"#,
        method: "plugin.verify",
        tier: Endpoint::Admin,
    },
    ManagementTool {
        name: "svcd.bundle",
        description: "Pack a local directory into a signed .spk. `dir`, `out` and `key` must be absolute paths; the key must live outside the bundle directory.",
        input_schema: r#"{"type":"object","properties":{"dir":{"type":"string"},"out":{"type":"string"},"key":{"type":"string"},"keyId":{"type":"string"},"id":{"type":"string"},"name":{"type":"string"},"version":{"type":"string"},"exec":{"type":"string"},"desc":{"type":"string"},"fromCore":{"type":"boolean"},"interpreter":{"type":"string"},"interpreterVersion":{"type":"string"},"interpreterArgs":{"type":"array","items":{"type":"string"}},"compat":{"type":"array","items":{"type":"string"}},"platform":{"type":"string"},"unsigned":{"type":"boolean"}},"required":["dir","out"]}"#,
        method: "plugin.bundle",
        tier: Endpoint::Admin,
    },
    ManagementTool {
        name: "svcd.compat",
        description: "Report the host platform and the schemas this daemon accepts.",
        input_schema: r#"{"type":"object","properties":{}}"#,
        method: "svcd.compat",
        tier: Endpoint::User,
    },
    ManagementTool {
        name: "svcd.auth_status",
        description: "Report LAN access state and whether a password is set.",
        input_schema: r#"{"type":"object","properties":{}}"#,
        method: "auth.status",
        tier: Endpoint::User,
    },
    ManagementTool {
        name: "svcd.auth_password",
        description:
            "Set the LAN access password (an empty string clears it and stops the listener).",
        input_schema: r#"{"type":"object","properties":{"password":{"type":"string"}},"required":["password"]}"#,
        method: "auth.passwd",
        tier: Endpoint::Admin,
    },
    ManagementTool {
        name: "svcd.restart_daemon",
        description: "Restart svcd itself (user mode), or report how to restart it.",
        input_schema: r#"{"type":"object","properties":{}}"#,
        method: "svcd.restart",
        tier: Endpoint::Admin,
    },
    ManagementTool {
        name: "svcd.shutdown",
        description: "Stop svcd and every service it supervises.",
        input_schema: r#"{"type":"object","properties":{}}"#,
        method: "svcd.shutdown",
        tier: Endpoint::Admin,
    },
];

/// Flow tools (#498). They are split from the main table so a lean build does
/// not list a method its control parser does not have.
#[cfg(feature = "flow")]
pub const FLOW_TOOLS: &[ManagementTool] = &[
    ManagementTool {
        name: "svcd.flow_list",
        description: "List the flow definitions the daemon runs: state, triggers and entry.",
        input_schema: r#"{"type":"object","properties":{}}"#,
        method: "flow.list",
        tier: Endpoint::User,
    },
    ManagementTool {
        name: "svcd.flow_get",
        description: "Show one stored flow definition and its file, for editing.",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]}"#,
        method: "flow.get",
        tier: Endpoint::User,
    },
    ManagementTool {
        name: "svcd.flow_runs",
        description: "List flow runs: active runs plus the recent ring; filter by flow, state and limit.",
        input_schema: r#"{"type":"object","properties":{"flow":{"type":"string"},"state":{"type":"string","enum":["queued","running","paused","succeeded","failed","cancelled"]},"limit":{"type":"integer","minimum":1,"maximum":1000}}}"#,
        method: "flow.runs",
        tier: Endpoint::User,
    },
    ManagementTool {
        name: "svcd.flow_run",
        description: "Show one flow run record by id.",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]}"#,
        method: "flow.run",
        tier: Endpoint::User,
    },
    ManagementTool {
        name: "svcd.flow_estimate",
        description: "Dry-run estimate: static fan-out, target and budget check for a flow definition.",
        input_schema: r#"{"type":"object","properties":{"definition":{"type":"object"}},"required":["definition"]}"#,
        method: "flow.estimate",
        tier: Endpoint::User,
    },
    ManagementTool {
        name: "svcd.flow_stats",
        description: "Read-only aggregates per flow and per target over the retained run window.",
        input_schema: r#"{"type":"object","properties":{"flow":{"type":"string"},"since_secs":{"type":"integer"}}}"#,
        method: "flow.stats",
        tier: Endpoint::User,
    },
    ManagementTool {
        name: "svcd.flow_run_input",
        description: "Show the full input of one flow run; a truncated input is read back from its blob.",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]}"#,
        method: "flow.run.input",
        tier: Endpoint::User,
    },
    ManagementTool {
        name: "svcd.flow_run_delete",
        description: "Delete one finished flow run record; an active run is a conflict.",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]}"#,
        method: "flow.run.delete",
        tier: Endpoint::Admin,
    },
    ManagementTool {
        name: "svcd.flow_runs_clear",
        description: "Delete every finished run record of one flow; active runs stay.",
        input_schema: r#"{"type":"object","properties":{"flow":{"type":"string"}},"required":["flow"]}"#,
        method: "flow.runs.clear",
        tier: Endpoint::Admin,
    },
    ManagementTool {
        name: "svcd.flow_cancel",
        description: "Cancel a queued or running flow run.",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]}"#,
        method: "flow.cancel",
        tier: Endpoint::User,
    },
    ManagementTool {
        name: "svcd.flow_trigger",
        description: "Create one manual flow run; returns its run id and state.",
        input_schema: r#"{"type":"object","properties":{"flow":{"type":"string"},"input":{"type":"object"}},"required":["flow"]}"#,
        method: "flow.trigger",
        tier: Endpoint::User,
    },
    ManagementTool {
        name: "svcd.flow_validate",
        description: "Validate a flow definition without writing it; returns ok plus every flow.<code> issue.",
        input_schema: r#"{"type":"object","properties":{"definition":{"type":"object"}},"required":["definition"]}"#,
        method: "flow.validate",
        tier: Endpoint::User,
    },
    ManagementTool {
        name: "svcd.flow_targets",
        description: "List the step targets a flow may call, with effect, idempotency and input schemas.",
        input_schema: r#"{"type":"object","properties":{"service":{"type":"string"}}}"#,
        method: "flow.targets",
        tier: Endpoint::User,
    },
    ManagementTool {
        name: "svcd.flow_logs",
        description: "Tail the engine log (flows.log): schedule, steps and completion notifications.",
        input_schema: r#"{"type":"object","properties":{"lines":{"type":"integer","minimum":0,"maximum":2000},"level":{"type":"string","enum":["error","warn","info","debug","trace"]}}}"#,
        method: "flow.logs",
        tier: Endpoint::User,
    },
    ManagementTool {
        name: "svcd.flow_logs_clear",
        description: "Delete the engine log (flows.log) and its rotations; the reset writes a fresh audit line.",
        input_schema: r#"{"type":"object","properties":{}}"#,
        method: "flow.logs.clear",
        tier: Endpoint::Admin,
    },
    ManagementTool {
        name: "svcd.flow_upsert",
        description: "Write a flow definition into services.d and reload; the previous definition comes back if the loader rejects it.",
        input_schema: r#"{"type":"object","properties":{"definition":{"type":"object"}},"required":["definition"]}"#,
        method: "flow.upsert",
        tier: Endpoint::Admin,
    },
    ManagementTool {
        name: "svcd.flow_delete",
        description: "Delete a flow definition from services.d and reload; force cancels its active runs first.",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"},"force":{"type":"boolean"}},"required":["id"]}"#,
        method: "flow.delete",
        tier: Endpoint::Admin,
    },
    ManagementTool {
        name: "svcd.flow_resume",
        description: "Continue a finished run from its checkpoint; force allows a non-idempotent write step.",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"},"run":{"type":"string"},"from":{"type":"string"},"force":{"type":"boolean"}},"anyOf":[{"required":["id"]},{"required":["run"]}]}"#,
        method: "flow.resume",
        tier: Endpoint::User,
    },
    ManagementTool {
        name: "svcd.flow_checkpoints",
        description: "List the checkpoints on disk: run, flow, mode and timestamps.",
        input_schema: r#"{"type":"object","properties":{"flow":{"type":"string"}}}"#,
        method: "flow.checkpoints",
        tier: Endpoint::User,
    },
    ManagementTool {
        name: "svcd.flow_checkpoint_clean",
        description: "Remove finished checkpoints by flow and age, or all of them.",
        input_schema: r#"{"type":"object","properties":{"flow":{"type":"string"},"older_than_days":{"type":"integer"},"older_than":{"type":"integer"},"all":{"type":"boolean"}},"anyOf":[{"required":["older_than_days"]},{"required":["older_than"]},{"required":["all"]}]}"#,
        method: "flow.checkpoint.clean",
        tier: Endpoint::Admin,
    },
];

#[cfg(not(feature = "flow"))]
pub const FLOW_TOOLS: &[ManagementTool] = &[];

fn all_management_tools() -> impl Iterator<Item = &'static ManagementTool> {
    MANAGEMENT_TOOLS.iter().chain(FLOW_TOOLS)
}

/// The size of the projected management table, for the tools/list page math.
#[cfg(test)]
pub fn management_tool_count() -> usize {
    all_management_tools().count()
}

/// The management tool named `name`, if the daemon exposes one.
pub fn management_tool(name: &str) -> Option<&'static ManagementTool> {
    all_management_tools().find(|tool| tool.name == name)
}

/// Project the management table into `tools/list` entries.
pub fn management_tools() -> Vec<Value> {
    all_management_tools()
        .map(|tool| {
            json!({
                "name": tool.name,
                "description": tool.description,
                "inputSchema": serde_json::from_str::<Value>(tool.input_schema)
                    .expect("management tool schemas are JSON literals"),
            })
        })
        .collect()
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
            let request = rpc::Request {
                jsonrpc: "2.0".into(),
                id: Some(json!(1)),
                method: tool.method.into(),
                params: {
                    let base = std::env::temp_dir().join("svcd-mcp-table");
                    json!({
                        "id": "demo",
                        "path": "demo.spk",
                        "password": "p",
                        "dir": base.join("src").to_string_lossy().to_string(),
                        "out": base.join("demo.spkb").to_string_lossy().to_string(),
                        "pubkey": "release.pem",
                        "text": "x=1",
                        "strategy": "replace",
                        "flow": "demo",
                        "older_than_days": 1,
                        "definition": {}
                    })
                },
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
