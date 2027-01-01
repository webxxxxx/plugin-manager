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
//! 受限本地安装：`webxui` 可以调用 `svcd.install`，但宿主必须开启
//! `allow_insecure_install`，且安装包路径必须落在允许的本地根内（catalog、
//! webxui 数据目录或工作台登记的工作区），具体见 [`install_allowed`]。
//! Admin 的其它工具（卸载、配置写入、关停等）仍对插件拒绝。

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use crate::platform::paths::Paths;
use crate::wire::control::channel::Endpoint;
use crate::wire::control::management::ManagementTool;

#[cfg_attr(not(feature = "flow"), allow(dead_code))]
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
                // 受限本地安装：是否放行由运行期 [`install_allowed`] 再按路径
                // 与 `allow_insecure_install` 判定（桥与 flow 派发都校验）。
                | "svcd.install"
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
#[cfg_attr(not(feature = "flow"), allow(dead_code))]
pub fn flow_owner(paths: &Paths, flow_id: &str) -> Option<String> {
    load_owners(paths).remove(flow_id)
}

/// flow 派发时的主体：有插件 owner 就用该插件，否则按操作员处理（不误伤
/// 用户自建/应用安装的 flow）。
#[cfg_attr(not(feature = "flow"), allow(dead_code))]
pub fn principal_for_flow(paths: &Paths, flow_id: &str) -> Principal {
    match flow_owner(paths, flow_id) {
        Some(plugin) => Principal::Plugin(plugin),
        None => Principal::Operator,
    }
}

/// 登记一条插件自有 flow（新 flow 或插件更新自己的 flow）。
#[cfg_attr(not(feature = "flow"), allow(dead_code))]
pub fn set_flow_owner(paths: &Paths, flow_id: &str, plugin: &str) -> Result<(), String> {
    let mut owners = load_owners(paths);
    let changed = owners.insert(flow_id.to_string(), plugin.to_string()) != Some(plugin.to_string());
    if changed {
        save_owners(paths, &owners)?;
    }
    Ok(())
}

/// 删除一条 flow 时清掉它的 owner（仅供 flow.def.delete 成功后调用）。
#[cfg_attr(not(feature = "flow"), allow(dead_code))]
pub fn remove_flow_owner(paths: &Paths, flow_id: &str) -> Result<(), String> {
    let mut owners = load_owners(paths);
    if owners.remove(flow_id).is_some() {
        save_owners(paths, &owners)?;
    }
    Ok(())
}

/// flow 改名成功后把 owner 搬到新 id。
#[cfg_attr(not(feature = "flow"), allow(dead_code))]
pub fn rename_flow_owner(paths: &Paths, from: &str, to: &str) -> Result<(), String> {
    let mut owners = load_owners(paths);
    let Some(plugin) = owners.remove(from) else {
        return Ok(());
    };
    owners.insert(to.to_string(), plugin);
    save_owners(paths, &owners)
}

#[cfg_attr(not(feature = "flow"), allow(dead_code))]
fn owners_path(paths: &Paths) -> PathBuf {
    paths.data_dir.join(OWNERS_FILE)
}

#[cfg_attr(not(feature = "flow"), allow(dead_code))]
fn load_owners(paths: &Paths) -> BTreeMap<String, String> {
    let path = owners_path(paths);
    let Ok(bytes) = fs::read(&path) else {
        return BTreeMap::new();
    };
    serde_json::from_slice::<BTreeMap<String, String>>(&bytes).unwrap_or_default()
}

#[cfg_attr(not(feature = "flow"), allow(dead_code))]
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

/// 一条授权/派发审计事件。字段一一对应审计 JSONL 的键。
pub struct AuditEvent<'a> {
    pub principal: &'a Principal,
    pub tool: &'a str,
    pub tier: &'a str,
    pub allowed: bool,
    pub reason: &'a str,
    pub flow: Option<&'a str>,
    pub run: Option<&'a str>,
}

/// 追加一条授权/派发审计。写失败不改变授权结果（平台日志另有错误轨迹）。
pub fn audit(paths: &Paths, event: AuditEvent<'_>) {
    let AuditEvent {
        principal,
        tool,
        tier,
        allowed,
        reason,
        flow,
        run,
    } = event;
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

/// webxui 插件数据目录：`<data>/plugins/webxui/data`。
fn webxui_data_dir(paths: &Paths) -> PathBuf {
    paths
        .data_dir
        .join("plugins")
        .join("webxui")
        .join("data")
}

/// 读 webxui 工作台项目注册表（`<data>/plugins/webxui/data/workbench/projects.json`），
/// 返回已登记的工作区根。注册表缺失或不可解析时视为没有额外根（失败即收紧）。
fn workspace_roots(paths: &Paths) -> Vec<PathBuf> {
    let registry = webxui_data_dir(paths)
        .join("workbench")
        .join("projects.json");
    let Ok(bytes) = fs::read(&registry) else {
        return Vec::new();
    };
    let Ok(value) = serde_json::from_slice::<Value>(&bytes) else {
        return Vec::new();
    };
    let Some(projects) = value.get("projects").and_then(Value::as_object) else {
        return Vec::new();
    };
    projects
        .values()
        .filter_map(|project| project.get("workspace").and_then(Value::as_str))
        .map(PathBuf::from)
        .collect()
}

/// webxui 的受限本地安装策略。
///
/// 未签名/开发验证包只在宿主显式开启 `allow_insecure_install` 时才允许安装。
/// 安装参数 `path` 必须是存在的字符串路径，canonicalize 后必须位于以下允许的
/// 本地根之内（根同样先 canonicalize 再比较，拒绝 `..` 穿越与根外路径）：
/// - `<data>/catalog`：宿主本地发布产物；
/// - `<data>/plugins/webxui/data`：webxui 插件自己的数据目录（本地构建输出）；
/// - 工作台项目注册表里登记的每个 `workspace` 根（JSON 形如
///   `{version:1, projects:{<id>:{workspace:"..."}}}`）。
///
/// 桥与 flow 派发共用这一份判定；返回 `Err` 的文本就是拒绝原因。
pub fn install_allowed(
    paths: &Paths,
    arguments: &Value,
    allow_insecure_install: bool,
) -> Result<(), String> {
    if !allow_insecure_install {
        return Err("宿主未开启 allow_insecure_install，拒绝未签名本地安装".to_string());
    }
    let Some(raw) = arguments.get("path").and_then(Value::as_str) else {
        return Err("svcd.install 需要字符串参数 path".to_string());
    };
    let canonical = PathBuf::from(raw)
        .canonicalize()
        .map_err(|error| format!("安装包路径 {raw} 不存在或不可用：{error}"))?;
    let mut roots = vec![paths.data_dir.join("catalog"), webxui_data_dir(paths)];
    roots.extend(workspace_roots(paths));
    let allowed = roots
        .iter()
        .filter_map(|root| root.canonicalize().ok())
        .any(|root| canonical.starts_with(root));
    if allowed {
        return Ok(());
    }
    Err(format!(
        "安装包路径 {} 不在 webxui 允许的本地安装根内（catalog、webxui 数据目录或已登记工作区）",
        canonical.display()
    ))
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
#[cfg(feature = "flow")]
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
#[cfg(feature = "flow")]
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
            // svcd.install 在允许清单里，但运行期还要过本地安装路径策略。
            "svcd.install",
        ] {
            assert!(svcd_tool_allowed(&principal, tool(name)), "{name}");
        }
        for name in [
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
    fn request_management_tools_are_operator_only() {
        let operator = Principal::Operator;
        for name in [
            "svcd.flow_requests_list",
            "svcd.flow_request",
            "svcd.flow_request_answer",
        ] {
            assert!(svcd_tool_allowed(&operator, tool(name)), "{name}");
            for plugin in ["webxui", "agent", "other"] {
                assert!(
                    !svcd_tool_allowed(&Principal::Plugin(plugin.into()), tool(name)),
                    "{plugin} must not use {name}"
                );
            }
        }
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
        // 自有 flow 调 svcd.install 在允许清单里（路径策略由 host 派发时另查），
        // 其它 Admin target 与桥一致地被拒；自有控制面 target 允许。
        assert!(svcd_tool_allowed(&owned, tool("svcd.install")));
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

    #[cfg(feature = "flow")]
    #[test]
    fn bindings_with_admin_svcd_targets_are_refused_for_plugins() {
        // webxui 可以绑定 svcd.install（运行期再按本地安装路径策略校验）；
        // Agent 仍然在绑定期就被拒。
        let install = serde_json::json!({
            "svcd.install@1": {"provider": "svcd"}
        });
        assert!(check_bindings_value("webxui", Some(&install)).is_ok());
        assert!(check_bindings_value("agent", Some(&install)).is_err());

        let admin = serde_json::json!({
            "svcd.uninstall@1": {"provider": "svcd"}
        });
        assert!(check_bindings_value("webxui", Some(&admin)).is_err());

        let own = serde_json::json!({
            "svcd.flow_run_signal@1": {"provider": "svcd"}
        });
        assert!(check_bindings_value("webxui", Some(&own)).is_ok());

        // 用户自建 flow（Operator）没有插件 guard，不在这条检查里。
        assert!(check_bindings_value("webxui", Some(&serde_json::Value::Null)).is_ok());
    }

    fn write_package(path: &std::path::Path) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, b"spk").unwrap();
    }

    fn write_project_registry(paths: &Paths, workspaces: &[(&str, &std::path::Path)]) {
        let projects: serde_json::Map<String, Value> = workspaces
            .iter()
            .map(|(id, workspace)| {
                (
                    (*id).to_string(),
                    json!({ "workspace": workspace.to_string_lossy() }),
                )
            })
            .collect();
        let registry = paths
            .data_dir
            .join("plugins")
            .join("webxui")
            .join("data")
            .join("workbench")
            .join("projects.json");
        fs::create_dir_all(registry.parent().unwrap()).unwrap();
        fs::write(
            &registry,
            serde_json::to_vec(&json!({ "version": 1, "projects": projects })).unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn local_install_is_allowed_inside_catalog_and_registered_workspaces() {
        let paths = temp_paths();
        let catalog_pkg = paths.data_dir.join("catalog").join("app.spk");
        write_package(&catalog_pkg);
        assert!(install_allowed(
            &paths,
            &json!({"path": catalog_pkg.to_string_lossy()}),
            true
        )
        .is_ok());

        // webxui 自己的数据目录（本地构建输出）也在允许根内。
        let data_pkg = paths
            .data_dir
            .join("plugins")
            .join("webxui")
            .join("data")
            .join("build")
            .join("app.spk");
        write_package(&data_pkg);
        assert!(install_allowed(
            &paths,
            &json!({"path": data_pkg.to_string_lossy()}),
            true
        )
        .is_ok());

        let workspace = paths.data_dir.join("workspace");
        let workspace_pkg = workspace.join("build").join("app.spk");
        write_package(&workspace_pkg);
        // 工作区还没登记时不在允许根内。
        assert!(install_allowed(
            &paths,
            &json!({"path": workspace_pkg.to_string_lossy()}),
            true
        )
        .is_err());
        write_project_registry(&paths, &[("proj", &workspace)]);
        assert!(install_allowed(
            &paths,
            &json!({"path": workspace_pkg.to_string_lossy()}),
            true
        )
        .is_ok());

        // 用 `..` 穿越出工作区后仍然被拒。
        let outside = paths.data_dir.join("outside.spk");
        write_package(&outside);
        let traversal = workspace.join("..").join("outside.spk");
        assert!(install_allowed(
            &paths,
            &json!({"path": traversal.to_string_lossy()}),
            true
        )
        .is_err());
    }

    #[test]
    fn local_install_requires_the_host_flag_and_an_existing_package() {
        let paths = temp_paths();
        let pkg = paths.data_dir.join("catalog").join("app.spk");
        write_package(&pkg);
        let error = install_allowed(&paths, &json!({"path": pkg.to_string_lossy()}), false)
            .expect_err("未签名安装必须要求 allow_insecure_install");
        assert!(error.contains("allow_insecure_install"), "{error}");

        let missing = paths.data_dir.join("catalog").join("missing.spk");
        assert!(install_allowed(
            &paths,
            &json!({"path": missing.to_string_lossy()}),
            true
        )
        .is_err());
        assert!(install_allowed(&paths, &json!({}), true).is_err());
    }

    #[test]
    fn audit_appends_readable_entries() {
        let paths = temp_paths();
        let principal = Principal::Plugin("webxui".into());
        audit(
            &paths,
            AuditEvent {
                principal: &principal,
                tool: "svcd.install",
                tier: "admin",
                allowed: false,
                reason: "denied",
                flow: None,
                run: None,
            },
        );
        audit(
            &paths,
            AuditEvent {
                principal: &principal,
                tool: "svcd.flow_def_put",
                tier: "admin",
                allowed: true,
                reason: "allowed",
                flow: Some("webxui.workbench_flow"),
                run: None,
            },
        );
        let entries = audit_entries(&paths);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0]["allowed"], json!(false));
        assert_eq!(entries[0]["tier"], "admin");
        assert_eq!(entries[1]["flow"], "webxui.workbench_flow");
        assert_eq!(entries[1]["principal"], "plugin:webxui");
    }
}
