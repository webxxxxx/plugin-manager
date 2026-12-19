//! 能力名的 argv 约束、投递规则与执行模式（#624）。
//!
//! 这三件事放在一起，是因为它们共享同一个判定输入：清单声明的 `modes` 决定
//! 一个能力可以有几条投递路径，以及省略 `hook` 时能否由 `exec` 生成默认动作。
//! 安装校验与启动扫描共用这里的函数，两条路径不会各写一份规则。

use super::*;

use crate::kernel::registry::valid_capability_name;

/// `modes` 列表的形态（#624）：非空，且每一项最多出现一次。未知值在反序列化
/// 时已经被 serde 拒绝，这里只处理“能解析成枚举但语义不合法”的列表。
pub(crate) fn check_modes(manifest: &Manifest) -> Result<(), ProblemError> {
    if manifest.modes.is_empty() {
        return Err(Problem::Invalid
            .error("modes must not be empty; omit it for the default [\"service\"]"));
    }
    let mut seen = BTreeSet::new();
    for mode in &manifest.modes {
        if !seen.insert(*mode) {
            return Err(Problem::Invalid.error(format!("duplicate mode: {}", mode.as_str())));
        }
    }
    Ok(())
}

/// 能力名同时是默认 hook 的 argv，所以必须是裸词（#624）：大写、点、斜杠、
/// 空白和以 `-` 开头都会变成不安全的命令行参数。
///
/// 这条收紧只适用于**可能省略 hook** 的包（`tool` / `remain_after_exit`，
/// 见 [`allows_default_hook`]）：只有它们会把能力名直接变成 `exec <name>` 的
/// 一个 argv。其余包沿用历史规则（非空、`svc.` 前缀、`start`、重名），所以
/// 旧包里的 `Ping` / `a.b` 仍可安装、仍会被 scan 收下（#632）。
pub(crate) fn check_capability_names(manifest: &Manifest) -> Result<(), ProblemError> {
    let safe_argv = allows_default_hook(manifest);
    let mut names = BTreeSet::new();
    for capability in &manifest.capabilities {
        if capability.name.is_empty() {
            return Err(Problem::Invalid.error("capability name must not be empty"));
        }
        if capability.name.starts_with("svc.") {
            return Err(Problem::Invalid.error(format!(
                "capability may not use the svc. prefix: {}",
                capability.name
            )));
        }
        if safe_argv && !valid_capability_name(&capability.name) {
            return Err(Problem::Invalid.error(format!(
                "capability name must match [a-z0-9][a-z0-9_-]*: {}",
                capability.name
            )));
        }
        if capability.name == "start" {
            return Err(Problem::Invalid
                .error("capability name \"start\" is reserved for the lifecycle tool"));
        }
        if !names.insert(&capability.name) {
            return Err(
                Problem::Invalid.error(format!("duplicate capability: {}", capability.name))
            );
        }
    }
    Ok(())
}

/// Whether an omitted capability hook gets the `exec` default (#624).
///
/// 两种 opt-in，都表示“这个能力由运行 `exec` 作答”：**工具型**包
/// （`["tool"]`）和 `remain_after_exit` 一次性包（它的进程本来就没有通道，
/// `exec <capability>` 是自然动作）。双模式包（`["service","tool"]`）必须
/// 逐个声明一次性能力：给所有能力自动生成 `exec <capability>` 会把
/// `wireguard.up` 之类变成第二次守护进程启动。
pub(crate) fn allows_default_hook(manifest: &Manifest) -> bool {
    let modes = crate::kernel::registry::Modes::from_declared(&manifest.modes);
    modes.is_tool_only() || manifest.remain_after_exit
}

/// 新打包的包必须为每个 capability 显式声明 `effect`；已安装的旧包仍按
/// `write` 兼容加载，并由扫描与 verify 报告缺失。
pub(crate) fn check_declared_capability_effects(manifest: &Manifest) -> Result<(), ProblemError> {
    for (index, capability) in manifest.capabilities.iter().enumerate() {
        if capability.effect.is_none() {
            return Err(Problem::Invalid.error(format!(
                "capabilities[{index}] ({}): effect is required and must be \"read\" or \"write\"",
                capability.name
            )));
        }
    }
    Ok(())
}

/// 包是否允许同时有协议通道和 hook（#624）：`tool` 包可以，普通服务不行（#342）。
pub(crate) fn allows_hook_beside_channel(manifest: &Manifest) -> bool {
    manifest.declares_tool() || manifest.remain_after_exit
}

/// One capability has exactly one delivery path (#342): the protocol channel for
/// a `notify`-ready plugin, a one-shot hook for a plugin with no channel.
///
/// `tool` (#624) opts into both: the host may choose per call, so a channel peer
/// may carry a hook, and an omitted hook falls back to the `exec` one-shot
/// default. Every other package keeps the historical rule verbatim.
///
/// The installer's verify step and the boot-time scan both read a manifest, so
/// this decision lives here once: a second copy drifts, and the two paths start
/// judging the same package differently.
pub(crate) fn check_capability_delivery(manifest: &Manifest) -> Result<(), ProblemError> {
    if manifest.capabilities.is_empty() {
        return Ok(());
    }
    // `tool` may mix both delivery paths, and an omitted hook falls back to the
    // `exec` default for tool-only/`remain_after_exit` — the requirement below
    // only applies where no default exists.
    if allows_hook_beside_channel(manifest) {
        return Ok(());
    }
    if !no_channel(manifest) {
        if manifest
            .capabilities
            .iter()
            .any(|capability| capability.hook.is_some())
        {
            return Err(Problem::Invalid.error(
                "a capability hook is only for a plugin with no protocol channel; \
                 exec.ready=notify already delivers the call",
            ));
        }
        return Ok(());
    }
    // No channel: every capability has to bring its own action, or it would be
    // listed as a tool that can never answer.
    if let Some(missing) = manifest
        .capabilities
        .iter()
        .find(|capability| capability.hook.is_none())
    {
        return Err(Problem::Invalid.error(format!(
            "exec.ready=exec/port has no protocol channel, so capability {} needs a hook",
            missing.name
        )));
    }
    Ok(())
}

fn no_channel(manifest: &Manifest) -> bool {
    matches!(
        manifest
            .exec
            .as_ref()
            .and_then(|exec| exec.ready.as_deref()),
        Some("exec") | Some("port")
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kernel::registry::Mode;
    use crate::manage::test_support::script_manifest;
    use serde_json::{json, Value};

    fn value() -> Value {
        let (bytes, _) = script_manifest();
        serde_json::from_slice(&bytes).expect("manifest json")
    }

    fn parse(value: &Value) -> Result<Manifest, ProblemError> {
        parse_manifest(&serde_json::to_vec(value).expect("json"))
    }

    #[test]
    fn a_manifest_without_modes_defaults_to_service() {
        let manifest = parse(&value()).expect("parse");
        assert_eq!(manifest.modes, [Mode::Service]);
        assert!(!manifest.declares_tool());
    }

    #[test]
    fn a_dual_mode_package_names_its_one_shot_capabilities() {
        let mut value = value();
        value["modes"] = json!(["service", "tool"]);
        value["exec"]["ready"] = json!("notify");
        value["capabilities"] = json!([{
            "name": "status", "desc": "", "inputSchema": {}
        }]);
        let manifest = parse(&value).expect("parse");
        // 对 `tool` 包来说，通道旁边带 hook 是合法的……
        validate_manifest(&manifest).expect("tool may mix delivery paths");
        assert!(allows_hook_beside_channel(&manifest));
        // ……但省略的 hook 不会变成 `exec status`：那等于伪装成第二次启动服务。
        assert!(!allows_default_hook(&manifest));
        let tool_only = parse(&{
            let mut value = value.clone();
            value["modes"] = json!(["tool"]);
            value
        })
        .expect("tool-only parses");
        assert!(allows_default_hook(&tool_only));
    }

    #[test]
    fn capability_effect_parses_read_write_and_defaults_legacy_to_write() {
        use crate::kernel::contract::Effect;
        use crate::manage::model::manifest::CapabilityEffect;

        let mut value = value();
        value["exec"]["ready"] = json!("notify");
        value["capabilities"] = json!([
            {"name": "status", "desc": "read", "inputSchema": {}, "effect": "read"},
            {"name": "up", "desc": "write", "inputSchema": {}, "effect": "write"},
            {"name": "legacy", "desc": "legacy", "inputSchema": {}}
        ]);
        let manifest = parse(&value).expect("parse");
        assert_eq!(
            manifest.capabilities[0].effect,
            Some(CapabilityEffect::Read)
        );
        assert_eq!(
            manifest.capabilities[1].effect,
            Some(CapabilityEffect::Write)
        );
        assert_eq!(manifest.capabilities[2].effect, None);
        assert_eq!(
            manifest.capabilities[0]
                .effect
                .map(CapabilityEffect::to_contract),
            Some(Effect::Read)
        );
        assert_eq!(
            manifest.capabilities[1]
                .effect
                .map(CapabilityEffect::to_contract),
            Some(Effect::Write)
        );
        assert_eq!(manifest.capabilities[0].kernel_effect(), Effect::Read);
        assert_eq!(manifest.capabilities[1].kernel_effect(), Effect::Write);
        assert_eq!(manifest.capabilities[2].kernel_effect(), Effect::Write);
        assert_eq!(
            manifest.capability_effect_warnings(),
            vec!["capability legacy has no effect; treating it as write".to_string()]
        );
        let error = check_declared_capability_effects(&manifest)
            .expect_err("new bundles require the effect field");
        assert!(error.detail().contains("effect is required"), "{error}");

        let mut invalid = value.clone();
        invalid["capabilities"][0]["effect"] = json!("admin");
        let error = parse(&invalid).expect_err("unknown effect");
        assert!(error.detail().contains("admin"), "{error}");
        assert!(error.detail().contains("read"), "{error}");
        assert!(error.detail().contains("write"), "{error}");

        let mut null = value;
        null["capabilities"][0]["effect"] = Value::Null;
        let error = parse(&null).expect_err("explicit null effect is not a value");
        assert!(error.detail().contains("read"), "{error}");
        assert!(error.detail().contains("write"), "{error}");
    }

    #[test]
    fn a_manifest_without_modes_keeps_the_channel_delivery_rule() {
        // The historical shape: a notify-ready plugin answers through the
        // channel and declares no hooks. Default modes must not change it.
        let mut value = value();
        value["exec"]["ready"] = json!("notify");
        value["capabilities"] = json!([{
            "name": "status", "desc": "status", "inputSchema": {}
        }]);
        validate_manifest(&parse(&value).expect("parse")).expect("channel delivers");
    }

    #[test]
    fn empty_duplicate_and_unknown_modes_are_rejected() {
        let empty = parse(&{
            let mut value = value();
            value["modes"] = json!([]);
            value
        })
        .expect_err("empty modes");
        assert!(
            empty.detail().contains("modes must not be empty"),
            "{empty}"
        );

        let duplicate = parse(&{
            let mut value = value();
            value["modes"] = json!(["service", "service"]);
            value
        })
        .expect_err("duplicate modes");
        assert!(duplicate.detail().contains("duplicate mode"), "{duplicate}");

        let unknown = parse(&{
            let mut value = value();
            value["modes"] = json!(["oneshot"]);
            value
        })
        .expect_err("unknown mode");
        assert!(unknown.detail().contains("unknown variant"), "{unknown}");
        assert!(unknown.detail().contains("oneshot"), "{unknown}");
        assert!(unknown.detail().contains("service"), "{unknown}");
        assert!(unknown.detail().contains("tool"), "{unknown}");
    }

    #[test]
    fn a_capability_name_must_be_a_safe_argv_word() {
        let mut value = value();
        value["modes"] = json!(["tool"]);
        value["capabilities"] = json!([{
            "name": "Ping", "desc": "ping", "inputSchema": {}
        }]);
        let error = validate_manifest(&parse(&value).expect("parse")).expect_err("unsafe name");
        assert!(error.detail().contains("[a-z0-9][a-z0-9_-]*"), "{error}");
        assert!(error.detail().contains("Ping"), "{error}");
    }

    /// #632: the tightened argv rule exists because an omitted hook becomes
    /// `exec <capability-name>`. A package that never takes that default keeps
    /// the pre-#624 name rules, so `Ping` / `a.b` still install.
    #[test]
    fn a_legacy_package_keeps_the_historical_capability_names() {
        let mut value = value();
        value["exec"]["ready"] = json!("notify");
        value["capabilities"] = json!([
            {"name": "Ping", "desc": "legacy", "inputSchema": {}},
            {"name": "a.b", "desc": "legacy", "inputSchema": {}}
        ]);
        validate_manifest(&parse(&value).expect("parse")).expect("legacy names still install");
    }

    /// `remain_after_exit` also opts into the default hook, so it gets the same
    /// safe-argv rule as `tool` (#632).
    #[test]
    fn a_remain_after_exit_package_rejects_an_unsafe_argv_name() {
        let mut value = value();
        value["remain_after_exit"] = json!(true);
        value["capabilities"] = json!([{
            "name": "Ping", "desc": "ping", "inputSchema": {}
        }]);
        let error =
            validate_manifest(&parse(&value).expect("parse")).expect_err("unsafe default hook");
        assert!(error.detail().contains("[a-z0-9][a-z0-9_-]*"), "{error}");
    }

    #[test]
    fn a_hook_beside_a_channel_needs_tool_mode() {
        let mut value = value();
        value["exec"]["ready"] = json!("notify");
        value["capabilities"] = json!([{
            "name": "status", "desc": "status", "inputSchema": {},
            "hook": {"path": "payload/bin/clock.sh"}
        }]);
        let error = validate_manifest(&parse(&value).expect("parse")).expect_err("channel + hook");
        assert!(error.detail().contains("already delivers"), "{error}");

        value["modes"] = json!(["service", "tool"]);
        validate_manifest(&parse(&value).expect("parse")).expect("tool may carry both");
    }

    #[test]
    fn a_remain_after_exit_capability_may_omit_its_hook() {
        let mut value = value();
        value["remain_after_exit"] = json!(true);
        value["capabilities"] = json!([{
            "name": "status", "desc": "status", "inputSchema": {}
        }]);
        validate_manifest(&parse(&value).expect("parse")).expect("default hook");

        // The default is an opt-in: without remain_after_exit the same manifest
        // keeps the #342 rule.
        value["remain_after_exit"] = json!(false);
        let error = validate_manifest(&parse(&value).expect("parse")).expect_err("needs a hook");
        assert!(error.detail().contains("needs a hook"), "{error}");
    }
}
