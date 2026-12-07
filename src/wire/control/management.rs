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
    /// Default step timeout when the definition does not set one.
    #[cfg_attr(not(feature = "flow"), allow(dead_code))]
    pub timeout_secs: u64,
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
        timeout_secs: 30,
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
        timeout_secs: 60,
    },
    ManagementTool {
        name: "svcd.start",
        description: "Start a service and wait for it to become ready.",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]}"#,
        method: "svc.start",
        tier: Endpoint::User,
        effect: ToolEffect::Write,
        idempotent: false,
        timeout_secs: 120,
    },
    ManagementTool {
        name: "svcd.stop",
        description: "Stop a service, politely first and then by force.",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]}"#,
        method: "svc.stop",
        tier: Endpoint::User,
        effect: ToolEffect::Write,
        idempotent: false,
        timeout_secs: 120,
    },
    ManagementTool {
        name: "svcd.restart",
        description: "Restart a service.",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]}"#,
        method: "svc.restart",
        tier: Endpoint::User,
        effect: ToolEffect::Write,
        idempotent: false,
        timeout_secs: 120,
    },
    ManagementTool {
        name: "svcd.enable",
        description: "Enable boot start for a service (`[auto]` in svc list).",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]}"#,
        method: "svc.enable",
        tier: Endpoint::Admin,
        effect: ToolEffect::Write,
        idempotent: false,
        timeout_secs: 30,
    },
    ManagementTool {
        name: "svcd.disable",
        description: "Disable boot start for a service.",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]}"#,
        method: "svc.disable",
        tier: Endpoint::Admin,
        effect: ToolEffect::Write,
        idempotent: false,
        timeout_secs: 30,
    },
    ManagementTool {
        name: "svcd.reload",
        description: "Reload service definitions from disk and reconcile the running set.",
        input_schema: r#"{"type":"object","properties":{}}"#,
        method: "svc.reload",
        tier: Endpoint::User,
        effect: ToolEffect::Write,
        idempotent: false,
        timeout_secs: 120,
    },
    ManagementTool {
        name: "svcd.install",
        description: "Install a signed .spk or .spkb package from a local path.",
        input_schema: r#"{"type":"object","properties":{"path":{"type":"string"},"strategy":{"type":"string","enum":["replace","keep-old"]},"allowHooks":{"type":"boolean"},"root":{"type":"string"}},"required":["path"]}"#,
        method: "plugin.install",
        tier: Endpoint::Admin,
        effect: ToolEffect::Write,
        idempotent: false,
        timeout_secs: 300,
    },
    ManagementTool {
        name: "svcd.uninstall",
        description: "Uninstall a plugin, optionally purging its data.",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"},"purge":{"type":"boolean"},"force":{"type":"boolean"}},"required":["id"]}"#,
        method: "plugin.uninstall",
        tier: Endpoint::Admin,
        effect: ToolEffect::Write,
        idempotent: false,
        timeout_secs: 120,
    },
    ManagementTool {
        name: "svcd.logs",
        description: "Read a log tail. Omit `id` to merge every service log by timestamp.",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"},"lines":{"type":"integer","minimum":0,"maximum":2000},"level":{"type":"string","enum":["error","warn","info","debug","trace"]}}}"#,
        method: "svc.logs",
        tier: Endpoint::User,
        effect: ToolEffect::Read,
        idempotent: true,
        timeout_secs: 30,
    },
    ManagementTool {
        name: "svcd.logs_clear",
        description: "Delete the daemon log, or one service's logs when `id` is given.",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"}}}"#,
        method: "svc.logs.clear",
        tier: Endpoint::Admin,
        effect: ToolEffect::Write,
        idempotent: false,
        timeout_secs: 30,
    },
    ManagementTool {
        name: "svcd.where",
        description: "Locate a plugin's install root and report whether that volume is present.",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]}"#,
        method: "plugin.where",
        tier: Endpoint::User,
        effect: ToolEffect::Read,
        idempotent: true,
        timeout_secs: 30,
    },
    ManagementTool {
        name: "svcd.config",
        description: "Read a plugin's active config text.",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]}"#,
        method: "plugin.config",
        tier: Endpoint::User,
        effect: ToolEffect::Read,
        idempotent: true,
        timeout_secs: 30,
    },
    ManagementTool {
        name: "svcd.config_write",
        description: "Replace a plugin's config from inline text or a local file, or reset it to the packaged template. Exactly one of text, file, reset.",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"},"text":{"type":"string"},"file":{"type":"string"},"reset":{"type":"boolean"}},"required":["id"]}"#,
        method: "plugin.config.write",
        tier: Endpoint::Admin,
        effect: ToolEffect::Write,
        idempotent: false,
        timeout_secs: 60,
    },
    ManagementTool {
        name: "svcd.export",
        description: "Write a plugin's .spkb backup, or just its config, to an absolute path.",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"},"configOnly":{"type":"boolean"},"out":{"type":"string"}},"required":["id","out"]}"#,
        method: "plugin.export",
        tier: Endpoint::Admin,
        effect: ToolEffect::Write,
        idempotent: false,
        timeout_secs: 300,
    },
    ManagementTool {
        name: "svcd.verify",
        description: "Verify a .spk package and report its manifest, signature state and host match.",
        input_schema: r#"{"type":"object","properties":{"path":{"type":"string"},"pubkey":{"type":"string"}},"required":["path"]}"#,
        method: "plugin.verify",
        tier: Endpoint::Admin,
        effect: ToolEffect::Read,
        idempotent: true,
        timeout_secs: 300,
    },
    ManagementTool {
        name: "svcd.bundle",
        description: "Pack a local directory into a signed .spk. `dir`, `out` and `key` must be absolute paths; the key must live outside the bundle directory.",
        input_schema: r#"{"type":"object","properties":{"dir":{"type":"string"},"out":{"type":"string"},"key":{"type":"string"},"keyId":{"type":"string"},"id":{"type":"string"},"name":{"type":"string"},"version":{"type":"string"},"exec":{"type":"string"},"desc":{"type":"string"},"fromCore":{"type":"boolean"},"interpreter":{"type":"string"},"interpreterVersion":{"type":"string"},"interpreterArgs":{"type":"array","items":{"type":"string"}},"compat":{"type":"array","items":{"type":"string"}},"platform":{"type":"string"},"unsigned":{"type":"boolean"}},"required":["dir","out"]}"#,
        method: "plugin.bundle",
        tier: Endpoint::Admin,
        effect: ToolEffect::Write,
        idempotent: false,
        timeout_secs: 300,
    },
    ManagementTool {
        name: "svcd.compat",
        description: "Report the host platform and the schemas this daemon accepts.",
        input_schema: r#"{"type":"object","properties":{}}"#,
        method: "svcd.compat",
        tier: Endpoint::User,
        effect: ToolEffect::Read,
        idempotent: true,
        timeout_secs: 30,
    },
    ManagementTool {
        name: "svcd.auth_status",
        description: "Report LAN access state and whether a password is set.",
        input_schema: r#"{"type":"object","properties":{}}"#,
        method: "auth.status",
        tier: Endpoint::User,
        effect: ToolEffect::Read,
        idempotent: true,
        timeout_secs: 30,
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
        timeout_secs: 30,
    },
    ManagementTool {
        name: "svcd.restart_daemon",
        description: "Restart svcd itself (user mode), or report how to restart it.",
        input_schema: r#"{"type":"object","properties":{}}"#,
        method: "svcd.restart",
        tier: Endpoint::Admin,
        effect: ToolEffect::Write,
        idempotent: false,
        timeout_secs: 60,
    },
    ManagementTool {
        name: "svcd.shutdown",
        description: "Stop svcd and every service it supervises.",
        input_schema: r#"{"type":"object","properties":{}}"#,
        method: "svcd.shutdown",
        tier: Endpoint::Admin,
        effect: ToolEffect::Write,
        idempotent: false,
        timeout_secs: 30,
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
        effect: ToolEffect::Read,
        idempotent: true,
        timeout_secs: 30,
    },
    ManagementTool {
        name: "svcd.flow_get",
        description: "Show one stored flow definition and its file, for editing.",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]}"#,
        method: "flow.get",
        tier: Endpoint::User,
        effect: ToolEffect::Read,
        idempotent: true,
        timeout_secs: 30,
    },
    ManagementTool {
        name: "svcd.flow_runs",
        description: "List flow runs: active runs plus the recent ring; filter by flow, state and limit.",
        input_schema: r#"{"type":"object","properties":{"flow":{"type":"string"},"state":{"type":"string","enum":["queued","running","paused","succeeded","failed","cancelled"]},"limit":{"type":"integer","minimum":1,"maximum":1000}}}"#,
        method: "flow.runs",
        tier: Endpoint::User,
        effect: ToolEffect::Read,
        idempotent: true,
        timeout_secs: 30,
    },
    ManagementTool {
        name: "svcd.flow_run",
        description: "Show one flow run record by id.",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]}"#,
        method: "flow.run",
        tier: Endpoint::User,
        effect: ToolEffect::Read,
        idempotent: true,
        timeout_secs: 30,
    },
    ManagementTool {
        name: "svcd.flow_estimate",
        description: "Dry-run estimate: static fan-out, target and budget check for a flow definition.",
        input_schema: r#"{"type":"object","properties":{"definition":{"type":"object"}},"required":["definition"]}"#,
        method: "flow.estimate",
        tier: Endpoint::User,
        effect: ToolEffect::Read,
        idempotent: true,
        timeout_secs: 60,
    },
    ManagementTool {
        name: "svcd.flow_stats",
        description: "Read-only aggregates per flow and per target over the retained run window.",
        input_schema: r#"{"type":"object","properties":{"flow":{"type":"string"},"since_secs":{"type":"integer"}}}"#,
        method: "flow.stats",
        tier: Endpoint::User,
        effect: ToolEffect::Read,
        idempotent: true,
        timeout_secs: 30,
    },
    ManagementTool {
        name: "svcd.flow_run_input",
        description: "Show the full input of one flow run; a truncated input is read back from its blob.",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]}"#,
        method: "flow.run.input",
        tier: Endpoint::User,
        effect: ToolEffect::Read,
        idempotent: true,
        timeout_secs: 30,
    },
    ManagementTool {
        name: "svcd.flow_run_delete",
        description: "Delete one finished flow run record; an active run is a conflict.",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]}"#,
        method: "flow.run.delete",
        tier: Endpoint::Admin,
        effect: ToolEffect::Write,
        idempotent: false,
        timeout_secs: 30,
    },
    ManagementTool {
        name: "svcd.flow_runs_clear",
        description: "Delete every finished run record of one flow; active runs stay.",
        input_schema: r#"{"type":"object","properties":{"flow":{"type":"string"}},"required":["flow"]}"#,
        method: "flow.runs.clear",
        tier: Endpoint::Admin,
        effect: ToolEffect::Write,
        idempotent: false,
        timeout_secs: 60,
    },
    ManagementTool {
        name: "svcd.flow_cancel",
        description: "Cancel a queued or running flow run.",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]}"#,
        method: "flow.cancel",
        tier: Endpoint::User,
        effect: ToolEffect::Write,
        idempotent: false,
        timeout_secs: 30,
    },
    ManagementTool {
        name: "svcd.flow_trigger",
        description: "Create one manual flow run; returns its run id and state.",
        input_schema: r#"{"type":"object","properties":{"flow":{"type":"string"},"input":{"type":"object"}},"required":["flow"]}"#,
        method: "flow.trigger",
        tier: Endpoint::User,
        effect: ToolEffect::Write,
        idempotent: false,
        timeout_secs: 60,
    },
    ManagementTool {
        name: "svcd.flow_validate",
        description: "Validate a flow definition without writing it; returns ok plus every flow.<code> issue.",
        input_schema: r#"{"type":"object","properties":{"definition":{"type":"object"}},"required":["definition"]}"#,
        method: "flow.validate",
        tier: Endpoint::User,
        effect: ToolEffect::Read,
        idempotent: true,
        timeout_secs: 60,
    },
    ManagementTool {
        name: "svcd.flow_targets",
        description: "List the step targets a flow may call, with effect, idempotency and input schemas.",
        input_schema: r#"{"type":"object","properties":{"service":{"type":"string"}}}"#,
        method: "flow.targets",
        tier: Endpoint::User,
        effect: ToolEffect::Read,
        idempotent: true,
        timeout_secs: 30,
    },
    ManagementTool {
        name: "svcd.flow_logs",
        description: "Tail the engine log (flows.log): schedule, steps and completion notifications.",
        input_schema: r#"{"type":"object","properties":{"lines":{"type":"integer","minimum":0,"maximum":2000},"level":{"type":"string","enum":["error","warn","info","debug","trace"]}}}"#,
        method: "flow.logs",
        tier: Endpoint::User,
        effect: ToolEffect::Read,
        idempotent: true,
        timeout_secs: 30,
    },
    ManagementTool {
        name: "svcd.flow_logs_clear",
        description: "Delete the engine log (flows.log) and its rotations; the reset writes a fresh audit line.",
        input_schema: r#"{"type":"object","properties":{}}"#,
        method: "flow.logs.clear",
        tier: Endpoint::Admin,
        effect: ToolEffect::Write,
        idempotent: false,
        timeout_secs: 30,
    },
    ManagementTool {
        name: "svcd.flow_upsert",
        description: "Write a flow definition into data/flows and reload; the previous definition comes back if the loader rejects it.",
        input_schema: r#"{"type":"object","properties":{"definition":{"type":"object"}},"required":["definition"]}"#,
        method: "flow.upsert",
        tier: Endpoint::Admin,
        effect: ToolEffect::Write,
        idempotent: false,
        timeout_secs: 120,
    },
    ManagementTool {
        name: "svcd.flow_delete",
        description: "Delete a flow definition from data/flows (and any legacy services.d copy) and reload; force cancels its active runs first.",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"},"force":{"type":"boolean"}},"required":["id"]}"#,
        method: "flow.delete",
        tier: Endpoint::Admin,
        effect: ToolEffect::Write,
        idempotent: false,
        timeout_secs: 60,
    },
    ManagementTool {
        name: "svcd.flow_migrate",
        description: "Move flow definitions from services.d to data/flows; dry-run by default, apply deletes a legacy file only after the new copy parses.",
        input_schema: r#"{"type":"object","properties":{"apply":{"type":"boolean"}}}"#,
        method: "flow.migrate",
        tier: Endpoint::Admin,
        effect: ToolEffect::Write,
        idempotent: false,
        timeout_secs: 60,
    },
    ManagementTool {
        name: "svcd.flow_resume",
        description: "Continue a finished run from its checkpoint; force allows a non-idempotent write step.",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"},"run":{"type":"string"},"from":{"type":"string"},"force":{"type":"boolean"}},"anyOf":[{"required":["id"]},{"required":["run"]}]}"#,
        method: "flow.resume",
        tier: Endpoint::User,
        effect: ToolEffect::Write,
        idempotent: false,
        timeout_secs: 60,
    },
    ManagementTool {
        name: "svcd.flow_recover",
        description: "Resolve an unknown in-flight step of a paused run: retry, fail, or accept an operator-supplied mapped output (success requires output; explicit null allowed).",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"},"run":{"type":"string"},"step":{"type":"string"},"action":{"type":"string","enum":["retry","fail","success"]},"output":{},"note":{"type":"string"}},"required":["action"],"anyOf":[{"required":["id"]},{"required":["run"]}]}"#,
        method: "flow.recover",
        tier: Endpoint::User,
        effect: ToolEffect::Write,
        idempotent: false,
        timeout_secs: 60,
    },
    ManagementTool {
        name: "svcd.flow_journal_compact",
        description: "Compact a paused run's journal: write a snapshot, start a new segment and drop the covered segments, then continue the run.",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"},"run":{"type":"string"}},"anyOf":[{"required":["id"]},{"required":["run"]}]}"#,
        method: "flow.journal.compact",
        tier: Endpoint::User,
        effect: ToolEffect::Write,
        idempotent: false,
        timeout_secs: 120,
    },
    ManagementTool {
        name: "svcd.flow_replay",
        description: "Read-only replay of one run: the journal timeline, plus --verify recomputing input/output mappings and reporting replay drift.",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"},"run":{"type":"string"},"verify":{"type":"boolean"}},"anyOf":[{"required":["id"]},{"required":["run"]}]}"#,
        method: "flow.replay",
        tier: Endpoint::User,
        effect: ToolEffect::Read,
        idempotent: true,
        timeout_secs: 30,
    },
    ManagementTool {
        name: "svcd.flow_checkpoints",
        description: "List the checkpoints on disk: run, flow, mode and timestamps.",
        input_schema: r#"{"type":"object","properties":{"flow":{"type":"string"}}}"#,
        method: "flow.checkpoints",
        tier: Endpoint::User,
        effect: ToolEffect::Read,
        idempotent: true,
        timeout_secs: 30,
    },
    ManagementTool {
        name: "svcd.flow_checkpoint_clean",
        description: "Remove finished checkpoints by flow and age, or all of them.",
        input_schema: r#"{"type":"object","properties":{"flow":{"type":"string"},"older_than_days":{"type":"integer"},"older_than":{"type":"integer"},"all":{"type":"boolean"}},"anyOf":[{"required":["older_than_days"]},{"required":["older_than"]},{"required":["all"]}]}"#,
        method: "flow.checkpoint.clean",
        tier: Endpoint::Admin,
        effect: ToolEffect::Write,
        idempotent: false,
        timeout_secs: 120,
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
