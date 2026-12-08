//! The control surface's management-tool table: the one spelling shared by the
//! MCP face and the flow target catalog.
//!
//! The table used to live in `face/mcp_tools.rs`. Flow now accepts every
//! `svcd.*` tool as a step target (#636), and the loader must validate those
//! targets without importing `face`, so the table moved down to `wire`. The
//! namespace is `svcd.`, not `svc.`: `svc.*` stays the builtin service's own
//! contract surface, and `svc.start` would otherwise collide with the
//! `<id>.start` lifecycle tool (ADR-0038).
//!
//! `effect` / `idempotent` / `timeout_secs` are the facts flow needs. They live
//! beside the method and schema so a new tool cannot be added without deciding
//! how a flow step will treat it.

use super::channel::Endpoint;

/// The flow-facing service name for the management tools. They are not a
/// registry service, but a flow target still spells them `svcd.<tool>`.
#[cfg_attr(not(feature = "flow"), allow(dead_code))]
pub const SERVICE: &str = "svcd";

/// Whether a management tool changes state.
///
/// This is deliberately its own tiny enum, not `kernel::contract::Effect`:
/// `wire` is the bottom-most protocol layer and must not depend on the kernel's
/// domain vocabulary. The orchestration boundary converts it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolEffect {
    Read,
    Write,
}

impl ToolEffect {
    #[cfg_attr(not(feature = "flow"), allow(dead_code))]
    pub fn as_str(self) -> &'static str {
        match self {
            ToolEffect::Read => "read",
            ToolEffect::Write => "write",
        }
    }
}

/// One daemon management command exposed as an MCP tool and a flow target.
pub struct ManagementTool {
    pub name: &'static str,
    pub description: &'static str,
    /// JSON Schema, kept as a string so the table stays a `const`.
    pub input_schema: &'static str,
    /// The control-channel method the tool translates to.
    pub method: &'static str,
    /// The control endpoint the method lives on. `Endpoint::for_method` is the
    /// authority; this field exists so the table can be tested against it.
    pub tier: Endpoint,
    /// The effect a flow step declares for the target (`read` / `write`).
    #[cfg_attr(not(feature = "flow"), allow(dead_code))]
    pub effect: ToolEffect,
    /// Whether repeating the same call is safe for a flow cache/idempotency
    /// claim. Conservative: every operation with a side effect is `false`.
    #[cfg_attr(not(feature = "flow"), allow(dead_code))]
    pub idempotent: bool,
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
        effect: ToolEffect::Read,
        idempotent: true,
    },
    ManagementTool {
        name: "svcd.describe",
        description:
            "Describe one service: summary and details, optionally probing its status action.",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"},"probe":{"type":"boolean"}},"required":["id"]}"#,
        method: "svc.status",
        tier: Endpoint::User,
        effect: ToolEffect::Read,
        idempotent: true,
    },
    ManagementTool {
        name: "svcd.start",
        description: "Start a service and wait for it to become ready.",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]}"#,
        method: "svc.start",
        tier: Endpoint::User,
        effect: ToolEffect::Write,
        idempotent: false,
    },
    ManagementTool {
        name: "svcd.stop",
        description: "Stop a service, politely first and then by force.",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]}"#,
        method: "svc.stop",
        tier: Endpoint::User,
        effect: ToolEffect::Write,
        idempotent: false,
    },
    ManagementTool {
        name: "svcd.restart",
        description: "Restart a service.",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]}"#,
        method: "svc.restart",
        tier: Endpoint::User,
        effect: ToolEffect::Write,
        idempotent: false,
    },
    ManagementTool {
        name: "svcd.enable",
        description: "Enable boot start for a service (`[auto]` in svc list).",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]}"#,
        method: "svc.enable",
        tier: Endpoint::Admin,
        effect: ToolEffect::Write,
        idempotent: false,
    },
    ManagementTool {
        name: "svcd.disable",
        description: "Disable boot start for a service.",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]}"#,
        method: "svc.disable",
        tier: Endpoint::Admin,
        effect: ToolEffect::Write,
        idempotent: false,
    },
    ManagementTool {
        name: "svcd.reload",
        description: "Reload service definitions from disk and reconcile the running set.",
        input_schema: r#"{"type":"object","properties":{}}"#,
        method: "svc.reload",
        tier: Endpoint::User,
        effect: ToolEffect::Write,
        idempotent: false,
    },
    ManagementTool {
        name: "svcd.install",
        description: "Install a signed .spk or .spkb package from a local path.",
        input_schema: r#"{"type":"object","properties":{"path":{"type":"string"},"strategy":{"type":"string","enum":["replace","keep-old"]},"allowHooks":{"type":"boolean"},"root":{"type":"string"}},"required":["path"]}"#,
        method: "plugin.install",
        tier: Endpoint::Admin,
        effect: ToolEffect::Write,
        idempotent: false,
    },
    ManagementTool {
        name: "svcd.uninstall",
        description: "Uninstall a plugin, optionally purging its data.",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"},"purge":{"type":"boolean"},"force":{"type":"boolean"}},"required":["id"]}"#,
        method: "plugin.uninstall",
        tier: Endpoint::Admin,
        effect: ToolEffect::Write,
        idempotent: false,
    },
    ManagementTool {
        name: "svcd.logs",
        description: "Read a log tail. Omit `id` to merge every service log by timestamp.",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"},"lines":{"type":"integer","minimum":0,"maximum":2000},"level":{"type":"string","enum":["error","warn","info","debug","trace"]}}}"#,
        method: "svc.logs",
        tier: Endpoint::User,
        effect: ToolEffect::Read,
        idempotent: true,
    },
    ManagementTool {
        name: "svcd.logs_clear",
        description: "Delete the daemon log, or one service's logs when `id` is given.",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"}}}"#,
        method: "svc.logs.clear",
        tier: Endpoint::Admin,
        effect: ToolEffect::Write,
        idempotent: false,
    },
    ManagementTool {
        name: "svcd.where",
        description: "Locate a plugin's install root and report whether that volume is present.",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]}"#,
        method: "plugin.where",
        tier: Endpoint::User,
        effect: ToolEffect::Read,
        idempotent: true,
    },
    ManagementTool {
        name: "svcd.config",
        description: "Read a plugin's active config text.",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]}"#,
        method: "plugin.config",
        tier: Endpoint::User,
        effect: ToolEffect::Read,
        idempotent: true,
    },
    ManagementTool {
        name: "svcd.config_write",
        description: "Replace a plugin's config from inline text or a local file, or reset it to the packaged template. Exactly one of text, file, reset.",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"},"text":{"type":"string"},"file":{"type":"string"},"reset":{"type":"boolean"}},"required":["id"]}"#,
        method: "plugin.config.write",
        tier: Endpoint::Admin,
        effect: ToolEffect::Write,
        idempotent: false,
    },
    ManagementTool {
        name: "svcd.export",
        description: "Write a plugin's .spkb backup, or just its config, to an absolute path.",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"},"configOnly":{"type":"boolean"},"out":{"type":"string"}},"required":["id","out"]}"#,
        method: "plugin.export",
        tier: Endpoint::Admin,
        effect: ToolEffect::Write,
        idempotent: false,
    },
    ManagementTool {
        name: "svcd.verify",
        description: "Verify a .spk package and report its manifest, signature state and host match.",
        input_schema: r#"{"type":"object","properties":{"path":{"type":"string"},"pubkey":{"type":"string"}},"required":["path"]}"#,
        method: "plugin.verify",
        tier: Endpoint::Admin,
        effect: ToolEffect::Read,
        idempotent: true,
    },
    ManagementTool {
        name: "svcd.bundle",
        description: "Pack a local directory into a signed .spk. `dir`, `out` and `key` must be absolute paths; the key must live outside the bundle directory.",
        input_schema: r#"{"type":"object","properties":{"dir":{"type":"string"},"out":{"type":"string"},"key":{"type":"string"},"keyId":{"type":"string"},"id":{"type":"string"},"name":{"type":"string"},"version":{"type":"string"},"exec":{"type":"string"},"desc":{"type":"string"},"fromCore":{"type":"boolean"},"interpreter":{"type":"string"},"interpreterVersion":{"type":"string"},"interpreterArgs":{"type":"array","items":{"type":"string"}},"compat":{"type":"array","items":{"type":"string"}},"platform":{"type":"string"},"unsigned":{"type":"boolean"}},"required":["dir","out"]}"#,
        method: "plugin.bundle",
        tier: Endpoint::Admin,
        effect: ToolEffect::Write,
        idempotent: false,
    },
    ManagementTool {
        name: "svcd.compat",
        description: "Report the host platform and the schemas this daemon accepts.",
        input_schema: r#"{"type":"object","properties":{}}"#,
        method: "svcd.compat",
        tier: Endpoint::User,
        effect: ToolEffect::Read,
        idempotent: true,
    },
    ManagementTool {
        name: "svcd.auth_status",
        description: "Report LAN access state and whether a password is set.",
        input_schema: r#"{"type":"object","properties":{}}"#,
        method: "auth.status",
        tier: Endpoint::User,
        effect: ToolEffect::Read,
        idempotent: true,
    },
    ManagementTool {
        name: "svcd.auth_password",
        description:
            "Set the LAN access password (an empty string clears it and stops the listener).",
        input_schema: r#"{"type":"object","properties":{"password":{"type":"string"}},"required":["password"]}"#,
        method: "auth.passwd",
        tier: Endpoint::Admin,
        effect: ToolEffect::Write,
        idempotent: false,
    },
    ManagementTool {
        name: "svcd.restart_daemon",
        description: "Restart svcd itself (user mode), or report how to restart it.",
        input_schema: r#"{"type":"object","properties":{}}"#,
        method: "svcd.restart",
        tier: Endpoint::Admin,
        effect: ToolEffect::Write,
        idempotent: false,
    },
    ManagementTool {
        name: "svcd.shutdown",
        description: "Stop svcd and every service it supervises.",
        input_schema: r#"{"type":"object","properties":{}}"#,
        method: "svcd.shutdown",
        tier: Endpoint::Admin,
        effect: ToolEffect::Write,
        idempotent: false,
    },
];

/// Flow tools (#726): v4 控制面的每一步都是 MCP 工具，也是 flow 步骤目标。
/// 它们与主表分开，lean 构建不会列出没有解析分支的方法。
#[cfg(feature = "flow")]
pub const FLOW_TOOLS: &[ManagementTool] = &[
    ManagementTool {
        name: "svcd.flow_defs",
        description: "List the flow/2.0 definitions in data/flows: version, validity, triggers, revision and armed state.",
        input_schema: r#"{"type":"object","properties":{}}"#,
        method: "flow.defs",
        tier: Endpoint::User,
        effect: ToolEffect::Read,
        idempotent: true,
    },
    ManagementTool {
        name: "svcd.flow_def",
        description: "Show one flow/2.0 definition document and its revision token, for editing.",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]}"#,
        method: "flow.def",
        tier: Endpoint::User,
        effect: ToolEffect::Read,
        idempotent: true,
    },
    ManagementTool {
        name: "svcd.flow_def_put",
        description: "Validate and atomically replace one flow/2.0 definition; revision is the optimistic concurrency token.",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"},"definition":{"type":"object"},"revision":{"type":"string"}},"required":["id","definition"]}"#,
        method: "flow.def.put",
        tier: Endpoint::Admin,
        effect: ToolEffect::Write,
        idempotent: false,
    },
    ManagementTool {
        name: "svcd.flow_def_delete",
        description: "Delete one flow/2.0 definition from data/flows; active runs keep their pinned document.",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]}"#,
        method: "flow.def.delete",
        tier: Endpoint::Admin,
        effect: ToolEffect::Write,
        idempotent: false,
    },
    ManagementTool {
        name: "svcd.flow_def_validate",
        description: "Validate a flow/2.0 definition without writing it; returns every issue and, when valid, the compiled plan.",
        input_schema: r#"{"type":"object","properties":{"definition":{"type":"object"}},"required":["definition"]}"#,
        method: "flow.def.validate",
        tier: Endpoint::User,
        effect: ToolEffect::Read,
        idempotent: true,
    },
    ManagementTool {
        name: "svcd.flow_def_arm",
        description: "Arm or disarm one flow's triggers; a disarmed flow stays out of the schedule.",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"},"armed":{"type":"boolean"}},"required":["id","armed"]}"#,
        method: "flow.def.arm",
        tier: Endpoint::Admin,
        effect: ToolEffect::Write,
        idempotent: false,
    },
    ManagementTool {
        name: "svcd.flow_targets",
        description: "List the step targets a flow may call, with effect, idempotency and input schemas.",
        input_schema: r#"{"type":"object","properties":{"service":{"type":"string"}}}"#,
        method: "flow.targets",
        tier: Endpoint::User,
        effect: ToolEffect::Read,
        idempotent: true,
    },
    ManagementTool {
        name: "svcd.flow_logs",
        description: "Tail the engine log (flows.log): schedule, steps and completion notifications.",
        input_schema: r#"{"type":"object","properties":{"lines":{"type":"integer","minimum":0,"maximum":2000},"level":{"type":"string","enum":["error","warn","info","debug","trace"]}}}"#,
        method: "flow.logs",
        tier: Endpoint::User,
        effect: ToolEffect::Read,
        idempotent: true,
    },
    ManagementTool {
        name: "svcd.flow_logs_clear",
        description: "Delete the engine log (flows.log) and its rotations; the reset writes a fresh audit line.",
        input_schema: r#"{"type":"object","properties":{}}"#,
        method: "flow.logs.clear",
        tier: Endpoint::Admin,
        effect: ToolEffect::Write,
        idempotent: false,
    },
    ManagementTool {
        name: "svcd.flow_runs_start",
        description: "Start one flow/2.0 run with explicit uses-to-provider bindings; returns its run id.",
        input_schema: r#"{"type":"object","properties":{"flow":{"type":"string"},"version":{"type":"string"},"input":{"type":"object"},"params":{"type":"object"},"bindings":{"type":"object"},"trigger":{"type":"object"}},"required":["flow","bindings"]}"#,
        method: "flow.runs.start",
        tier: Endpoint::User,
        effect: ToolEffect::Write,
        idempotent: false,
    },
    ManagementTool {
        name: "svcd.flow_runs_list",
        description: "List recent flow runs, optionally filtered by flow and capped by limit.",
        input_schema: r#"{"type":"object","properties":{"flow":{"type":"string"},"limit":{"type":"integer","minimum":1,"maximum":1000}}}"#,
        method: "flow.runs.list",
        tier: Endpoint::User,
        effect: ToolEffect::Read,
        idempotent: true,
    },
    ManagementTool {
        name: "svcd.flow_run",
        description: "Show one flow run record by id.",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]}"#,
        method: "flow.runs.get",
        tier: Endpoint::User,
        effect: ToolEffect::Read,
        idempotent: true,
    },
    ManagementTool {
        name: "svcd.flow_run_input",
        description: "Show the full input of one flow run; a truncated input is read back from its blob.",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]}"#,
        method: "flow.runs.input",
        tier: Endpoint::User,
        effect: ToolEffect::Read,
        idempotent: true,
    },
    ManagementTool {
        name: "svcd.flow_run_submit",
        description: "Submit form values to one waiting human node of a paused run.",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"},"wait_id":{"type":"string"},"values":{"type":"object"}},"required":["id","wait_id","values"]}"#,
        method: "flow.runs.submit",
        tier: Endpoint::User,
        effect: ToolEffect::Write,
        idempotent: false,
    },
    ManagementTool {
        name: "svcd.flow_run_approve",
        description: "Approve one waiting human gate of a paused run.",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"},"wait_id":{"type":"string"}},"required":["id","wait_id"]}"#,
        method: "flow.runs.approve",
        tier: Endpoint::User,
        effect: ToolEffect::Write,
        idempotent: false,
    },
    ManagementTool {
        name: "svcd.flow_run_signal",
        description: "Deliver a signal payload to one waiting node of a paused run.",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"},"wait_id":{"type":"string"},"payload":{}},"required":["id","wait_id"]}"#,
        method: "flow.runs.signal",
        tier: Endpoint::User,
        effect: ToolEffect::Write,
        idempotent: false,
    },
    ManagementTool {
        name: "svcd.flow_run_recover",
        description: "Resolve an unknown in-flight node of a paused run: retry, fail, or accept an operator-supplied output (success allows an explicit null).",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"},"node":{"type":"string"},"action":{"type":"string","enum":["retry","fail","success"]},"output":{},"note":{"type":"string"}},"required":["id","node","action"]}"#,
        method: "flow.runs.recover",
        tier: Endpoint::User,
        effect: ToolEffect::Write,
        idempotent: false,
    },
    ManagementTool {
        name: "svcd.flow_cancel",
        description: "Cancel a running or paused flow run.",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"},"reason":{"type":"string"}},"required":["id"]}"#,
        method: "flow.runs.cancel",
        tier: Endpoint::User,
        effect: ToolEffect::Write,
        idempotent: false,
    },
    ManagementTool {
        name: "svcd.flow_pause",
        description: "Pause a running flow run after its in-flight calls settle; later nodes wait for flow_continue.",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]}"#,
        method: "flow.runs.pause",
        tier: Endpoint::User,
        effect: ToolEffect::Write,
        idempotent: false,
    },
    ManagementTool {
        name: "svcd.flow_continue",
        description: "Continue a run paused by an operator without re-running completed nodes.",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]}"#,
        method: "flow.runs.continue",
        tier: Endpoint::User,
        effect: ToolEffect::Write,
        idempotent: false,
    },
    ManagementTool {
        name: "svcd.flow_run_delete",
        description: "Delete one finished flow run record; an active run is a conflict.",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]}"#,
        method: "flow.runs.delete",
        tier: Endpoint::Admin,
        effect: ToolEffect::Write,
        idempotent: false,
    },
    ManagementTool {
        name: "svcd.flow_runs_clear",
        description: "Delete every finished run of one flow, or of every flow when flow is omitted; active runs stay.",
        input_schema: r#"{"type":"object","properties":{"flow":{"type":"string"}}}"#,
        method: "flow.runs.clear",
        tier: Endpoint::Admin,
        effect: ToolEffect::Write,
        idempotent: false,
    },
];

#[cfg(not(feature = "flow"))]
pub const FLOW_TOOLS: &[ManagementTool] = &[];

pub fn all() -> impl Iterator<Item = &'static ManagementTool> {
    MANAGEMENT_TOOLS.iter().chain(FLOW_TOOLS)
}

/// The flow target named `capability` (the short name after `svcd.`), if one
/// exists.
#[cfg_attr(not(feature = "flow"), allow(dead_code))]
pub fn find(capability: &str) -> Option<&'static ManagementTool> {
    all().find(|tool| {
        tool.name
            .strip_prefix("svcd.")
            .is_some_and(|short| short == capability)
    })
}

/// The management tool named `name` (the full `svcd.*` spelling).
pub fn named(name: &str) -> Option<&'static ManagementTool> {
    all().find(|tool| tool.name == name)
}
