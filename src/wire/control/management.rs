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
        name: "svcd.plugin_manifest",
        description: "Read one plugin's manifest view, including its declared dependencies.",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]}"#,
        method: "plugin.manifest",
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
    ManagementTool {
        name: "svcd.job_start",
        description: "启动一次能力调用的调用作业，返回作业视图（id/state）。可选 timeout_ms 是执行预算；可选 purpose 标记内部作业，内部作业不出现在插件/flow 的列表中。",
        input_schema: r#"{"type":"object","properties":{"service":{"type":"string"},"capability":{"type":"string"},"arguments":{"type":"object"},"timeout_ms":{"type":"integer","minimum":1},"purpose":{"type":"string","minLength":1}},"required":["service","capability"]}"#,
        method: "svcd.job_start",
        tier: Endpoint::User,
        effect: ToolEffect::Write,
        idempotent: false,
    },
    ManagementTool {
        name: "svcd.job_wait",
        description: "Wait for the same call job for up to wait_ms (capped at 30 seconds and by the caller's wait budget); returns the terminal view or a running view.",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"},"wait_ms":{"type":"integer","minimum":0,"maximum":30000}},"required":["id"]}"#,
        method: "svcd.job_wait",
        tier: Endpoint::User,
        effect: ToolEffect::Read,
        idempotent: true,
    },
    ManagementTool {
        name: "svcd.job_get",
        description: "Read a call job's current view (state, result, failure, timestamps) immediately.",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]}"#,
        method: "svcd.job_get",
        tier: Endpoint::User,
        effect: ToolEffect::Read,
        idempotent: true,
    },
    ManagementTool {
        name: "svcd.job_cancel",
        description: "Request cancellation of a call job; notifies the carrier and marks the job cancelled.",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]}"#,
        method: "svcd.job_cancel",
        tier: Endpoint::User,
        effect: ToolEffect::Write,
        idempotent: false,
    },
    ManagementTool {
        name: "svcd.job_list",
        description: "列出调用方可见的调用作业（可按 state/service 过滤并限制条数）。operator 的列表包含内部作业；插件/flow 的列表隐藏内部作业，但 owner 仍可按 id 查询、等待或取消。",
        input_schema: r#"{"type":"object","properties":{"state":{"type":"string","enum":["running","completed","failed","cancelled","interrupted"]},"service":{"type":"string"},"limit":{"type":"integer","minimum":1}}}"#,
        method: "svcd.job_list",
        tier: Endpoint::User,
        effect: ToolEffect::Read,
        idempotent: true,
    },
];

/// Flow tools (#726): v4 控制面的每一步都是 MCP 工具，也是 flow 步骤目标。
/// 它们与主表分开，lean 构建不会列出没有解析分支的方法。
#[cfg(feature = "flow")]
pub const FLOW_TOOLS: &[ManagementTool] = &[
    ManagementTool {
        name: "svcd.flow_defs",
        description: "列出 data/flows 里的 flow/2.0 定义：版本、是否合法与 issues、触发器、revision 与 armed。",
        input_schema: r#"{"type":"object","properties":{}}"#,
        method: "flow.defs",
        tier: Endpoint::User,
        effect: ToolEffect::Read,
        idempotent: true,
    },
    ManagementTool {
        name: "svcd.flow_def",
        description: "读取一份 flow/2.0 定义原文与 revision 令牌，供编辑器修改。",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]}"#,
        method: "flow.def",
        tier: Endpoint::User,
        effect: ToolEffect::Read,
        idempotent: true,
    },
    ManagementTool {
        name: "svcd.flow_def_put",
        description: "校验后原子替换一份 flow/2.0 定义；revision 是乐观并发令牌。",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"},"definition":{"type":"object"},"revision":{"type":"string"}},"required":["id","definition"]}"#,
        method: "flow.def.put",
        tier: Endpoint::Admin,
        effect: ToolEffect::Write,
        idempotent: false,
    },
    ManagementTool {
        name: "svcd.flow_def_delete",
        description: "删除一份 flow/2.0 定义及其全部 run 的 journal/快照/blob；未结束的 run 会先取消再删除。",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]}"#,
        method: "flow.def.delete",
        tier: Endpoint::Admin,
        effect: ToolEffect::Write,
        idempotent: false,
    },
    ManagementTool {
        name: "svcd.flow_def_rename",
        description: "原地改名一条 flow/2.0 定义：带 definition 时内容与 id 一次落盘，旧定义在新定义写成功后删除；目标 id 已存在时拒绝。",
        input_schema: r#"{"type":"object","properties":{"from":{"type":"string"},"to":{"type":"string"},"definition":{"type":"object"},"revision":{"type":"string"}},"required":["from","to"]}"#,
        method: "flow.def.rename",
        tier: Endpoint::Admin,
        effect: ToolEffect::Write,
        idempotent: false,
    },
    ManagementTool {
        name: "svcd.flow_def_validate",
        description: "只校验一份 flow/2.0 定义、不落盘；返回全部 issue，合法时附编译后的 Plan。",
        input_schema: r#"{"type":"object","properties":{"definition":{"type":"object"}},"required":["definition"]}"#,
        method: "flow.def.validate",
        tier: Endpoint::User,
        effect: ToolEffect::Read,
        idempotent: true,
    },
    ManagementTool {
        name: "svcd.flow_def_arm",
        description: "启用或停用一条 flow 的触发器开关；停用后不再进调度，手动起 run 不受影响。",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"},"armed":{"type":"boolean"}},"required":["id","armed"]}"#,
        method: "flow.def.arm",
        tier: Endpoint::Admin,
        effect: ToolEffect::Write,
        idempotent: false,
    },
    ManagementTool {
        name: "svcd.flow_targets",
        description: "列出 flow 节点可以调用的目标：effect、幂等、stream 与入参 schema。",
        input_schema: r#"{"type":"object","properties":{"service":{"type":"string"}}}"#,
        method: "flow.targets",
        tier: Endpoint::User,
        effect: ToolEffect::Read,
        idempotent: true,
    },
    ManagementTool {
        name: "svcd.flow_descriptors",
        description: "一次返回编辑器可拖入的只读描述符：插件能力与有效 flow 的 schema、动作地址、bindings、依赖闭包与平台支持。",
        input_schema: r#"{"type":"object","properties":{}}"#,
        method: "flow.descriptors",
        tier: Endpoint::User,
        effect: ToolEffect::Read,
        idempotent: true,
    },
    ManagementTool {
        name: "svcd.flow_logs",
        description: "读取 v4 运行时写的 flows.log：run 起点、暂停/继续/取消/恢复被接受、触发器开火与被跳过、恢复跳过；可按级别过滤。",
        input_schema: r#"{"type":"object","properties":{"lines":{"type":"integer","minimum":0,"maximum":2000},"level":{"type":"string","enum":["error","warn","info","debug","trace"]}}}"#,
        method: "flow.logs",
        tier: Endpoint::User,
        effect: ToolEffect::Read,
        idempotent: true,
    },
    ManagementTool {
        name: "svcd.flow_logs_clear",
        description: "清空 flows.log 与轮转文件：关句柄、删文件、重新打开；不写审计行，清空结果只回控制面。",
        input_schema: r#"{"type":"object","properties":{}}"#,
        method: "flow.logs.clear",
        tier: Endpoint::Admin,
        effect: ToolEffect::Write,
        idempotent: false,
    },
    ManagementTool {
        name: "svcd.flow_runs_start",
        description: "起一条 flow/2.0 run，返回 run id；普通 flow 必须带 uses→provider bindings（无外部调用时可为空对象），固定 bindings 的应用 flow 可省略。",
        input_schema: r#"{"type":"object","properties":{"flow":{"type":"string"},"version":{"type":"string"},"input":{"type":"object"},"params":{"type":"object"},"bindings":{"type":"object"},"trigger":{"type":"object"}},"required":["flow"]}"#,
        method: "flow.runs.start",
        tier: Endpoint::User,
        effect: ToolEffect::Write,
        idempotent: false,
    },
    ManagementTool {
        name: "svcd.flow_runs_list",
        description: "列出最近的 run（roster：状态、暂停元数据与触发器，不含节点表、输入与输出；完整投影用 svcd.flow_run）。",
        input_schema: r#"{"type":"object","properties":{"flow":{"type":"string"},"limit":{"type":"integer","minimum":1,"maximum":1000}}}"#,
        method: "flow.runs.list",
        tier: Endpoint::User,
        effect: ToolEffect::Read,
        idempotent: true,
    },
    ManagementTool {
        name: "svcd.flow_run",
        description: "按 id 读取一条 run 的完整投影。",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]}"#,
        method: "flow.runs.get",
        tier: Endpoint::User,
        effect: ToolEffect::Read,
        idempotent: true,
    },
    ManagementTool {
        name: "svcd.flow_run_input",
        description: "读取一条 run 起跑时留下的完整输入；被截断的输入从 blob 读回。",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]}"#,
        method: "flow.runs.input",
        tier: Endpoint::User,
        effect: ToolEffect::Read,
        idempotent: true,
    },
    ManagementTool {
        name: "svcd.flow_run_definition",
        description: "读取一条 run 起跑时冻结的文档快照与 revision；宿主当前 flow 变更/删除不影响它。",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]}"#,
        method: "flow.runs.definition",
        tier: Endpoint::User,
        effect: ToolEffect::Read,
        idempotent: true,
    },
    ManagementTool {
        name: "svcd.flow_run_submit",
        description: "向暂停 run 的一个等待中人工节点提交表单值。",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"},"wait_id":{"type":"string"},"values":{"type":"object"}},"required":["id","wait_id","values"]}"#,
        method: "flow.runs.submit",
        tier: Endpoint::User,
        effect: ToolEffect::Write,
        idempotent: false,
    },
    ManagementTool {
        name: "svcd.flow_run_approve",
        description: "批准暂停 run 的一个等待中人工闸门。",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"},"wait_id":{"type":"string"}},"required":["id","wait_id"]}"#,
        method: "flow.runs.approve",
        tier: Endpoint::User,
        effect: ToolEffect::Write,
        idempotent: false,
    },
    ManagementTool {
        name: "svcd.flow_run_signal",
        description: "向 run 投递信号：带 wait_id 定向当前等待；或按 name/signal（缺省取 payload.signal）投递 per-run 持久事件信箱（早到不丢、FIFO、key 去重）。",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"},"wait_id":{"type":"string"},"name":{"type":"string"},"signal":{"type":"string"},"key":{"type":"string"},"payload":{}},"required":["id"]}"#,
        method: "flow.runs.signal",
        tier: Endpoint::User,
        effect: ToolEffect::Write,
        idempotent: false,
    },
    ManagementTool {
        name: "svcd.flow_run_recover",
        description: "裁决暂停 run 的一个未知在飞节点：retry、fail，或接受操作员给出的 output（success 允许显式 null）。",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"},"node":{"type":"string"},"action":{"type":"string","enum":["retry","fail","success"]},"output":{},"note":{"type":"string"}},"required":["id","node","action"]}"#,
        method: "flow.runs.recover",
        tier: Endpoint::User,
        effect: ToolEffect::Write,
        idempotent: false,
    },
    ManagementTool {
        name: "svcd.flow_run_retry",
        description: "从失败节点继续一条 failed run：重跑该节点及其下游，已成功节点不重跑。",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"},"node":{"type":"string"}},"required":["id","node"]}"#,
        method: "flow.runs.retry",
        tier: Endpoint::User,
        effect: ToolEffect::Write,
        idempotent: false,
    },
    ManagementTool {
        name: "svcd.flow_cancel",
        description: "取消一条运行中或已暂停的 run。",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"},"reason":{"type":"string"}},"required":["id"]}"#,
        method: "flow.runs.cancel",
        tier: Endpoint::User,
        effect: ToolEffect::Write,
        idempotent: false,
    },
    ManagementTool {
        name: "svcd.flow_pause",
        description: "在已派发调用收尾后暂停一条运行中的 run；后续节点等 flow_continue。",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]}"#,
        method: "flow.runs.pause",
        tier: Endpoint::User,
        effect: ToolEffect::Write,
        idempotent: false,
    },
    ManagementTool {
        name: "svcd.flow_continue",
        description: "继续一条暂停的 run，不重跑已完成节点：manual 暂停直接继续，journal_limit 暂停先 compact journal 再继续。",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]}"#,
        method: "flow.runs.continue",
        tier: Endpoint::User,
        effect: ToolEffect::Write,
        idempotent: false,
    },
    ManagementTool {
        name: "svcd.flow_compact",
        description: "压缩一条停在 journal 上限的 run 的 journal 并继续；其它状态是 409。",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]}"#,
        method: "flow.runs.compact",
        tier: Endpoint::User,
        effect: ToolEffect::Write,
        idempotent: false,
    },
    ManagementTool {
        name: "svcd.flow_run_delete",
        description: "删除一条已结束 run 的记录；运行中的是 409。",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]}"#,
        method: "flow.runs.delete",
        tier: Endpoint::Admin,
        effect: ToolEffect::Write,
        idempotent: false,
    },
    ManagementTool {
        name: "svcd.flow_runs_clear",
        description: "删除一条 flow（省略 flow 时全部 flow）run 的运行数据；include_active 为 true 时未结束的 run 也先取消再删除，默认只删已结束的。",
        input_schema: r#"{"type":"object","properties":{"flow":{"type":"string"},"include_active":{"type":"boolean"}}}"#,
        method: "flow.runs.clear",
        tier: Endpoint::Admin,
        effect: ToolEffect::Write,
        idempotent: false,
    },
    ManagementTool {
        name: "svcd.flow_requests_list",
        description: "全局查询 durable activity 的 Request 待办：按 run/flow/kind/provider/status/deadline/work_unit_id 过滤，稳定游标分页；operator 可见全部并可按待办回答。",
        input_schema: r#"{"type":"object","properties":{"run":{"type":"string"},"flow":{"type":"string"},"kind":{"type":"string","enum":["question","approval","gate","recovery"]},"provider":{"type":"string"},"status":{"type":"string","enum":["pending","open","resolved","cancelled","closed","all"]},"deadline":{"oneOf":[{"type":"integer","minimum":0},{"type":"boolean"}]},"work_unit_id":{"type":"string"},"cursor":{"type":"string"},"limit":{"type":"integer","minimum":1,"maximum":1000}}}"#,
        method: "flow.requests.list",
        tier: Endpoint::User,
        effect: ToolEffect::Read,
        idempotent: true,
    },
    ManagementTool {
        name: "svcd.flow_request",
        description: "按 request id 读取一条 durable activity Request；跨 run 重名时带 run。",
        input_schema: r#"{"type":"object","properties":{"id":{"type":"string"},"run":{"type":"string"}},"required":["id"]}"#,
        method: "flow.requests.get",
        tier: Endpoint::User,
        effect: ToolEffect::Read,
        idempotent: true,
    },
    ManagementTool {
        name: "svcd.flow_request_answer",
        description: "回答一个 RequestGroup（group_id 或 request_id 二选一）并原子提交全部答案；submission_id 是幂等键，recovery 组只能由 operator 裁决。",
        input_schema: r#"{"type":"object","properties":{"run":{"type":"string"},"group_id":{"type":"string"},"request_id":{"type":"string"},"submission_id":{"type":"string"},"answers":{"type":"object"}},"required":["submission_id","answers"]}"#,
        method: "flow.requests.answer",
        tier: Endpoint::User,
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
