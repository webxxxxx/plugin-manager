//! 插件访问宿主管制面的最小权限模型（S1 前置 spike）。
//!
//! 两处共用这一份判定：
//! - `svcd.call` 桥：插件主动调 `svcd.*` 管理工具；
//! - flow 的 `svcd.*` 步骤派发：按 flow 作者（插件）复查权限。
//!
//! 操作员（控制通道/HTTP 用户）与用户自建 flow（无 owner）不受插件权限限制；
//! Agent 插件保持 ADR-0071 的现有行为（不改无关权限）。普通插件默认不开放，
//! `webxui` 拿到 flow/job 控制面与自有 flow 的定义权限。
//!
//! 本 spike 同时落两样轻量持久物：
//! - `<data>/plugin-flow-owners.json`：插件自有 flow 的归属（升级/清理/运行期
//!   复查都以它为准；用户自建或应用安装的 flow 不在这里）；
//! - `<data>/audit/svcd-calls.jsonl`：每次经桥或 flow 派发的 `svcd.*` 调用
//!   的授权决定（谁、何时、flow/run、工具、tier、结果、原因）。
//!
//! 受限本地安装（未签名 `allow_insecure_install` 要 Admin 级 `svcd.install`）
//! 不在本 spike 的默认授权里：S3 接入工作区发布装配时再以工作区根 + 显式
//! 授权的方式开放，默认保持拒绝。

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use crate::platform::paths::Paths;
use crate::wire::control::channel::Endpoint;
use crate::wire::control::management::ManagementTool;

const OWNERS_FILE: &str = "plugin-flow-owners.json";
const AUDIT_DIR: &str = "audit";
const AUDIT_FILE: &str = "svcd-calls.jsonl";

/// 一次调用的主体。`Operator` 涵盖操作员控制通道、HTTP 用户，以及没有插件
/// owner 的用户自建 flow；`Plugin(id)` 是插件桥调用或插件自有 flow 的派发。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Principal {
    Operator,
    Plugin(String),
}

impl Principal {
    pub fn plugin(&self) -> Option<&str> {
        match self {
            Principal::Operator => None,
            Principal::Plugin(plugin) => Some(plugin),
        }
    }

    pub fn label(&self) -> String {
        match self {
            Principal::Operator => "operator".to_string(),
            Principal::Plugin(plugin) => format!("plugin:{plugin}"),
        }
    }
}

/// 一个插件是否可以获得某个宿主管理工具。高风险 Admin 工具一律不开放；
/// `webxui` 拿到它需要的 flow/job 控制面 + 自有 flow 定义写权限。
pub fn allowed_for(plugin: &str, tool: &ManagementTool) -> bool {
    match plugin {
        // Agent 的宿主工具目录沿用 ADR-0071 的现有排除规则（不改无关权限）。
        "agent" => super::tools::host_catalog_tool_allowed(tool.name),
        "webxui" => matches!(
            tool.name,
            // flow 定义：读 + 自有 flow 的写（归属在 flow_command 里校验）
            "svcd.flow_defs"
                | "svcd.flow_def"
                | "svcd.flow_def_validate"
                | "svcd.flow_def_put"
                | "svcd.flow_def_delete"
                | "svcd.flow_def_rename"
                | "svcd.flow_def_arm"
                | "svcd.flow_targets"
                | "svcd.flow_descriptors"
                | "svcd.flow_logs"
                // flow run：自有 flow 的运行与控制（归属在 flow_command 里校验）
                | "svcd.flow_runs_start"
                | "svcd.flow_runs_list"
                | "svcd.flow_run"
                | "svcd.flow_run_input"
                | "svcd.flow_run_definition"
                | "svcd.flow_run_submit"
                | "svcd.flow_run_approve"
                | "svcd.flow_run_signal"
                | "svcd.flow_run_recover"
                | "svcd.flow_run_retry"
                | "svcd.flow_cancel"
                | "svcd.flow_pause"
                | "svcd.flow_continue"
                | "svcd.flow_compact"
                // job：owner 隔离已由 JobOwner::Plugin 保证（只见自己的作业）
                | "svcd.job_start"
                | "svcd.job_wait"
                | "svcd.job_get"
                | "svcd.job_cancel"
                | "svcd.job_list"
                // 发布装配：读取其他插件的 manifest（含传递依赖，只读）
                | "svcd.plugin_manifest"
        ),
        _ => false,
    }
}

/// 统一授权判定：桥与 flow 派发都只走这一个函数。
pub fn svcd_tool_allowed(principal: &Principal, tool: &ManagementTool) -> bool {
    match principal {
        Principal::Operator => true,
        Principal::Plugin(plugin) => allowed_for(plugin, tool),
    }
}

/// 写审计用的 tier 文本。
pub fn tier_label(tool: &ManagementTool) -> &'static str {
    match tool.tier {
        Endpoint::User => "user",
        Endpoint::Admin => "admin",
    }
}

/// 取一条 flow 的作者插件。没有登记 = 用户自建（或应用安装）的 flow。
pub fn flow_owner(paths: &Paths, flow_id: &str) -> Option<String> {
    load_owners(paths).remove(flow_id)
}

/// flow 派发时的主体：有插件 owner 就用该插件，否则按操作员处理（不误伤
/// 用户自建/应用安装的 flow）。
pub fn principal_for_flow(paths: &Paths, flow_id: &str) -> Principal {
    match flow_owner(paths, flow_id) {
        Some(plugin) => Principal::Plugin(plugin),
        None => Principal::Operator,
    }
}

/// 登记一条插件自有 flow（新 flow 或插件更新自己的 flow）。
pub fn set_flow_owner(paths: &Paths, flow_id: &str, plugin: &str) -> Result<(), String> {
    let mut owners = load_owners(paths);
    let changed = owners.insert(flow_id.to_string(), plugin.to_string()) != Some(plugin.to_string());
    if changed {
        save_owners(paths, &owners)?;
    }
    Ok(())
}

/// 删除一条 flow 时清掉它的 owner（仅供 flow.def.delete 成功后调用）。
pub fn remove_flow_owner(paths: &Paths, flow_id: &str) -> Result<(), String> {
    let mut owners = load_owners(paths);
    if owners.remove(flow_id).is_some() {
        save_owners(paths, &owners)?;
    }
    Ok(())
}

/// flow 改名成功后把 owner 搬到新 id。
pub fn rename_flow_owner(paths: &Paths, from: &str, to: &str) -> Result<(), String> {
    let mut owners = load_owners(paths);
    let Some(plugin) = owners.remove(from) else {
        return Ok(());
    };
    owners.insert(to.to_string(), plugin);
    save_owners(paths, &owners)
}

fn owners_path(paths: &Paths) -> PathBuf {
    paths.data_dir.join(OWNERS_FILE)
}

fn load_owners(paths: &Paths) -> BTreeMap<String, String> {
    let path = owners_path(paths);
    let Ok(bytes) = fs::read(&path) else {
        return BTreeMap::new();
    };
    serde_json::from_slice::<BTreeMap<String, String>>(&bytes).unwrap_or_default()
}

fn save_owners(paths: &Paths, owners: &BTreeMap<String, String>) -> Result<(), String> {
    fs::create_dir_all(&paths.data_dir).map_err(|error| error.to_string())?;
    let path = owners_path(paths);
    let body = serde_json::to_vec_pretty(owners).map_err(|error| error.to_string())?;
    let temp = path.with_extension("json.tmp");
    {
        let mut file = fs::File::create(&temp).map_err(|error| error.to_string())?;
        file.write_all(&body).map_err(|error| error.to_string())?;
        file.sync_all().ok();
    }
    fs::rename(&temp, &path).map_err(|error| error.to_string())
}

/// 审计文件路径；平台日志之外一份可查询的 JSONL，供测试/运营核查。
pub fn audit_path(paths: &Paths) -> PathBuf {
    paths.data_dir.join(AUDIT_DIR).join(AUDIT_FILE)
}

/// 追加一条授权/派发审计。写失败不改变授权结果（平台日志另有错误轨迹）。
#[allow(clippy::too_many_arguments)]
pub fn audit(
    paths: &Paths,
    principal: &Principal,
    tool: &str,
    tier: &str,
    allowed: bool,
    reason: &str,
    flow: Option<&str>,
    run: Option<&str>,
) {
    let path = audit_path(paths);
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or(0);
    let entry = json!({
        "ts": now,
        "principal": principal.label(),
        "plugin": principal.plugin(),
        "tool": tool,
        "tier": tier,
        "allowed": allowed,
        "reason": reason,
        "flow": flow,
        "run": run,
    });
    if let Ok(mut file) = fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(file, "{entry}");
    }
}

/// 读回审计条目（按写入顺序）；坏行跳过。测试与运营查询共用。
#[cfg(test)]
pub fn audit_entries(paths: &Paths) -> Vec<Value> {
    let Ok(text) = fs::read_to_string(audit_path(paths)) else {
        return Vec::new();
    };
    text.lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .collect()
}

/// 检查一条绑定清单里的 `svcd.*` target 是否都在作者权限内。bundle 里
/// `bindings` 可能出现在 flow 定义（应用 flow）或起跑时传入；两处都调它。
pub fn check_bindings(
    plugin: &str,
    bindings: &crate::flow::binding::Bindings,
) -> Result<(), String> {
    for (uses, request) in &bindings.0 {
        if request.provider != crate::wire::control::management::SERVICE {
            continue;
        }
        let capability = uses
            .rsplit_once('@')
            .map(|(capability, _)| capability)
            .unwrap_or(uses.as_str());
        let short = capability
            .strip_prefix("svcd.")
            .unwrap_or(capability);
        let name = format!("svcd.{short}");
        let Some(tool) = crate::wire::control::management::named(&name) else {
            continue;
        };
        if !allowed_for(plugin, tool) {
            return Err(format!(
                "插件 {plugin} 无权在 flow 里使用 {name}（tier {}）",
                tier_label(tool)
            ));
        }
    }
    Ok(())
}

/// 取对象形式的 bindings 值并做 target 权限检查（没有 bindings 视为通过）。
pub fn check_bindings_value(plugin: &str, value: Option<&Value>) -> Result<(), String> {
    let Some(value) = value else {
        return Ok(());
    };
    if value.is_null() {
        return Ok(());
    }
    let parsed = crate::flow::binding::Bindings::parse(value)
        .map_err(|error| format!("bindings 形状不对：{}", error.detail))?;
    check_bindings(plugin, &parsed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::paths::Paths;
    use crate::wire::control::management;

    fn temp_paths() -> Paths {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let root = crate::platform::test_support::temp_dir().join(format!(
            "svcd-permission-unit-{}-{}",
            std::process::id(),
            nanos
        ));
        Paths::under(&root)
    }

    fn tool(name: &str) -> &'static ManagementTool {
        management::named(name).expect("tool exists")
    }

    #[test]
    fn operator_is_never_limited() {
        let principal = Principal::Operator;
        assert!(svcd_tool_allowed(&principal, tool("svcd.install")));
        assert!(svcd_tool_allowed(&principal, tool("svcd.flow_def_put")));
    }

    #[test]
    fn webxui_gets_flow_and_job_controls_but_not_admin_tools() {
        let principal = Principal::Plugin("webxui".into());
        for name in [
            "svcd.flow_def_put",
            "svcd.flow_defs",
            "svcd.flow_runs_start",
            "svcd.flow_run_signal",
            "svcd.job_start",
            "svcd.job_list",
        ] {
            assert!(svcd_tool_allowed(&principal, tool(name)), "{name}");
        }
        for name in [
            "svcd.install",
            "svcd.uninstall",
            "svcd.config_write",
            "svcd.shutdown",
            "svcd.flow_runs_clear",
        ] {
            assert!(!svcd_tool_allowed(&principal, tool(name)), "{name}");
        }
    }

    #[test]
    fn unknown_plugin_gets_nothing_and_agent_keeps_legacy_rules() {
        let unknown = Principal::Plugin("other".into());
        assert!(!svcd_tool_allowed(&unknown, tool("svcd.flow_defs")));
        let agent = Principal::Plugin("agent".into());
        assert!(svcd_tool_allowed(&agent, tool("svcd.flow_defs")));
        assert!(!svcd_tool_allowed(&agent, tool("svcd.install")));
    }

    #[test]
    fn flow_owners_round_trip_and_rename() {
        let paths = temp_paths();
        assert_eq!(flow_owner(&paths, "webxui.workbench_flow"), None);
        set_flow_owner(&paths, "webxui.workbench_flow", "webxui").unwrap();
        assert_eq!(
            flow_owner(&paths, "webxui.workbench_flow").as_deref(),
            Some("webxui")
        );
        rename_flow_owner(&paths, "webxui.workbench_flow", "webxui.renamed").unwrap();
        assert_eq!(flow_owner(&paths, "webxui.workbench_flow"), None);
        assert_eq!(
            flow_owner(&paths, "webxui.renamed").as_deref(),
            Some("webxui")
        );
        remove_flow_owner(&paths, "webxui.renamed").unwrap();
        assert_eq!(flow_owner(&paths, "webxui.renamed"), None);
        assert!(load_owners(&paths).is_empty());
    }

    #[test]
    fn flow_targets_use_the_same_policy_as_the_bridge() {
        let paths = temp_paths();
        set_flow_owner(&paths, "webxui.workbench_flow", "webxui").unwrap();
        let owned = principal_for_flow(&paths, "webxui.workbench_flow");
        // 自有 flow 调 Admin target 与桥一致地被拒；自有控制面 target 允许。
        assert!(!svcd_tool_allowed(&owned, tool("svcd.install")));
        assert!(!svcd_tool_allowed(&owned, tool("svcd.shutdown")));
        assert!(svcd_tool_allowed(&owned, tool("svcd.flow_run_signal")));
        assert!(svcd_tool_allowed(&owned, tool("svcd.flow_def_put")));
        // 用户自建 flow 不误伤。
        let user = principal_for_flow(&paths, "user.flow");
        assert!(svcd_tool_allowed(&user, tool("svcd.install")));
        assert!(svcd_tool_allowed(&user, tool("svcd.flow_def_put")));
    }

    #[test]
    fn flow_principal_uses_owner_or_operator_for_user_flows() {
        let paths = temp_paths();
        set_flow_owner(&paths, "webxui.workbench_flow", "webxui").unwrap();
        assert_eq!(
            principal_for_flow(&paths, "webxui.workbench_flow"),
            Principal::Plugin("webxui".into())
        );
        assert_eq!(
            principal_for_flow(&paths, "my.own.flow"),
            Principal::Operator
        );
    }

    #[test]
    fn bindings_with_admin_svcd_targets_are_refused_for_plugins() {
        let admin = serde_json::json!({
            "svcd.install@1": {"provider": "svcd"}
        });
        assert!(check_bindings_value("webxui", Some(&admin)).is_err());
        assert!(check_bindings_value("agent", Some(&admin)).is_err());

        let own = serde_json::json!({
            "svcd.flow_run_signal@1": {"provider": "svcd"}
        });
        assert!(check_bindings_value("webxui", Some(&own)).is_ok());

        // 用户自建 flow（Operator）没有插件 guard，不在这条检查里。
        assert!(check_bindings_value("webxui", Some(&serde_json::Value::Null)).is_ok());
    }

    #[test]
    fn audit_appends_readable_entries() {
        let paths = temp_paths();
        let principal = Principal::Plugin("webxui".into());
        audit(
            &paths,
            &principal,
            "svcd.install",
            "admin",
            false,
            "denied",
            None,
            None,
        );
        audit(
            &paths,
            &principal,
            "svcd.flow_def_put",
            "admin",
            true,
            "allowed",
            Some("webxui.workbench_flow"),
            None,
        );
        let entries = audit_entries(&paths);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0]["allowed"], json!(false));
        assert_eq!(entries[0]["tier"], "admin");
        assert_eq!(entries[1]["flow"], "webxui.workbench_flow");
        assert_eq!(entries[1]["principal"], "plugin:webxui");
    }
}
