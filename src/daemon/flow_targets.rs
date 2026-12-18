//! `flow.targets` 的投影（P4，#726）。
//!
//! 编辑器与服务目录都要知道「一条 `uses` 能命中什么」：服务名、能力、版本、
//! effect / 幂等 / stream 与入参出参 schema。v1 的这份投影长在
//! `supervise::ops::flow_admin::read` 里；v1 删除后搬到 daemon，直接读
//! `Supervisor` 的 registry，不再经过 flow 定义加载器。
//!
//! 管理工具（`svcd.*`）也在这里：它们经控制队列执行，是合法的步骤目标。

use std::path::Path;

use serde_json::{json, Value};

use crate::kernel::contract::Effect;
use crate::kernel::registry::{Kind, Registry};
use crate::supervise::ops::host::Supervisor;
use crate::wire::control::{channel::Endpoint, management};

/// 可被 flow 定义命名的步骤目标：每项能力一行，带步骤需要的事实（effect、
/// 幂等、入参与输出 schema）。
///
/// 宿主托管的工具（`svcd.*`）与注册表里的能力一起列出。`service` 为 `Some`
/// 时只投影该服务；不存在是空列表，不是错误。
pub(in crate::daemon) fn targets(host: &Supervisor, only: Option<&str>) -> Value {
    targets_of(&host.registry, only, Some(&host.config.paths.cores_dir))
}

/// `version` 的主版本号；解析不了返回 `None`（编辑器只拿它拼 uses）。
pub(super) fn major_of(version: &str) -> Option<u64> {
    version.split('.').next()?.parse().ok()
}

/// 校验用的能力目录快照（#873）：与 [`targets`] 同一份投影，只是只留 schema。
///
/// `uses` 的拼法与编辑器一致（`<service>.<capability>@<major>`）；管理工具也
/// 计入，因为 `/flows/targets` 把它们列成可命名的步骤目标。
pub(in crate::daemon) fn capabilities(host: &Supervisor) -> crate::flow::catalog::Capabilities {
    use crate::flow::catalog::{Capabilities, CapabilitySchema};

    let mut snapshot = Capabilities::default();
    for tool in management::all() {
        let Some(capability) = tool.name.strip_prefix("svcd.") else {
            continue;
        };
        snapshot.insert(
            format!(
                "{}.{capability}@{}",
                management::SERVICE,
                major_of(env!("CARGO_PKG_VERSION")).unwrap_or(1)
            ),
            CapabilitySchema {
                input: serde_json::from_str(tool.input_schema).ok(),
                output: None,
            },
        );
    }
    for service in host.registry.values() {
        for capability in service.contract.surface() {
            snapshot.insert(
                format!(
                    "{}.{}@{}",
                    service.id,
                    capability.name.as_str(),
                    major_of(&service.version).unwrap_or(1)
                ),
                CapabilitySchema {
                    input: capability.input_schema.clone(),
                    output: capability.output_schema.clone(),
                },
            );
        }
    }
    snapshot
}

/// [`targets`] 的纯函数部分。
fn targets_of(registry: &Registry, only: Option<&str>, cores: Option<&Path>) -> Value {
    let mut rows = Vec::new();
    if only.is_none_or(|only| only == management::SERVICE) {
        for tool in management::all() {
            let Some(capability) = tool.name.strip_prefix("svcd.") else {
                continue;
            };
            let mut row = json!({
                "service": management::SERVICE,
                "capability": capability,
                "version": env!("CARGO_PKG_VERSION"),
                "major": major_of(env!("CARGO_PKG_VERSION")).unwrap_or(1),
                "desc": tool.description,
                "effect": tool.effect.as_str(),
                "idempotent": tool.idempotent,
                "stream": false,
                "state": "tool",
                "kind": "core",
                "category": "builtin",
                "tier": match tool.tier {
                    Endpoint::User => "user",
                    Endpoint::Admin => "admin",
                },
                "hostManaged": false,
            });
            // The table is const and every schema is parsed by the MCP table
            // test; a malformed literal must fail loudly, not ship a different
            // shape to the editor.
            row["inputSchema"] = serde_json::from_str::<Value>(tool.input_schema)
                .expect("management tool schemas are JSON literals");
            rows.push(row);
        }
    }
    for service in registry.values() {
        if only.is_some_and(|only| only != service.id.as_str())
            || crate::supervise::ops::component::is_component_app(service)
        {
            continue;
        }
        // A tool-only package is a legal step target: the call path reaches its
        // one-shot hook exactly like MCP's `tools/call` does (#624). It has no
        // supervised state, so its row says `state: "tool"` instead of
        // inventing `stopped`/`running`.
        let state = if service.is_tool_only() {
            "tool"
        } else {
            service.state.as_str()
        };
        for capability in service.contract.surface() {
            let mut row = json!({
                "service": service.id,
                "capability": capability.name.as_str(),
                // v4 编辑器按 `<service>.<capability>@<major>` 生成 uses。
                "version": &service.version,
                "major": major_of(&service.version).unwrap_or(1),
                "desc": capability.desc,
                "effect": effect_str(capability.effect),
                "idempotent": capability.idempotent,
                "stream": capability.stream,
                "state": state,
                "kind": if service.kind == Kind::Plugin {
                    "plugin"
                } else {
                    "core"
                },
                "category": service.category_label(),
                // 宿主托管包（ADR-0050）：编辑器与设置页据此把它当系统组件。
                "hostManaged": service
                    .install_dir
                    .as_deref()
                    .is_some_and(|dir| cores.is_some_and(|cores| Path::new(dir).starts_with(cores))),
            });
            if let Some(input) = &capability.input_schema {
                row["inputSchema"] = input.clone();
            }
            if let Some(output) = &capability.output_schema {
                row["outputSchema"] = output.clone();
            }
            rows.push(row);
        }
    }
    rows.sort_by(|left, right| {
        (left["service"].as_str(), left["capability"].as_str())
            .cmp(&(right["service"].as_str(), right["capability"].as_str()))
    });
    json!({ "targets": rows })
}

fn effect_str(effect: Effect) -> &'static str {
    match effect {
        Effect::Pure => "pure",
        Effect::Read => "read",
        Effect::Write => "write",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kernel::contract::Capability;
    use crate::kernel::registry::{contract_for, Carrier, Kind, Service};

    fn plugin(id: &str, capability: &str) -> Service {
        let limits = crate::platform::limits::test_default();
        let contract = contract_for(
            id,
            "1.2.3",
            vec![Capability {
                name: crate::kernel::contract::CapabilityName::new(capability),
                desc: "test capability".into(),
                input_schema: Some(json!({"type": "object"})),
                output_schema: None,
                effect: Effect::Write,
                idempotent: false,
                stream: false,
            }],
            Carrier::Slot,
            &limits,
        );
        let mut service = Service::builtin_svc(&limits);
        service.id = id.into();
        service.version = "1.2.3".into();
        service.contract = contract;
        service.kind = Kind::Plugin;
        service.impl_ref = None;
        service
    }

    fn component_app(id: &str, capability: &str) -> Service {
        let mut service = plugin(id, capability);
        service.impl_ref = Some(crate::kernel::contract::ImplRef {
            tag: "component".into(),
            binding: json!({ "app": id }),
        });
        service
    }

    #[test]
    fn composite_app_capabilities_are_not_listed() {
        let limits = crate::platform::limits::test_default();
        let mut registry = Registry::with_builtin(&limits);
        registry.insert(plugin("plain", "run")).expect("plain");
        registry
            .insert(component_app("combo", "dep.run"))
            .expect("combo");
        let value = targets_of(&registry, None, None);
        let rows = value["targets"].as_array().expect("targets");
        assert!(rows.iter().any(|row| row["service"] == "plain"));
        assert!(!rows.iter().any(|row| row["service"] == "combo"));
    }

    #[test]
    fn a_plugin_capability_carries_the_binding_facts() {
        let limits = crate::platform::limits::test_default();
        let mut registry = Registry::with_builtin(&limits);
        registry.insert(plugin("stream", "push")).expect("insert");
        let value = targets_of(&registry, None, None);
        let rows = value["targets"].as_array().expect("targets");
        let push = rows
            .iter()
            .find(|row| row["service"] == "stream")
            .expect("stream row");
        assert_eq!(push["capability"], "push");
        assert_eq!(push["version"], "1.2.3");
        assert_eq!(push["major"], 1);
        assert_eq!(push["kind"], "plugin");
        assert_eq!(push["effect"], "write");
        assert_eq!(push["idempotent"], false);
        assert_eq!(push["stream"], false);
        assert!(push["inputSchema"].is_object(), "{push}");
    }

    #[test]
    fn filtering_by_service_keeps_only_that_service() {
        let limits = crate::platform::limits::test_default();
        let mut registry = Registry::with_builtin(&limits);
        registry.insert(plugin("stream", "push")).expect("insert");
        let value = targets_of(&registry, Some("stream"), None);
        let rows = value["targets"].as_array().expect("targets");
        assert_eq!(rows.len(), 1, "{value}");
        assert_eq!(rows[0]["service"], "stream");
        let none = targets_of(&registry, Some("nope"), None);
        assert_eq!(none["targets"], json!([]));
    }

    #[test]
    fn the_management_tools_are_targets_too() {
        let limits = crate::platform::limits::test_default();
        let registry = Registry::with_builtin(&limits);
        let value = targets_of(&registry, Some(management::SERVICE), None);
        let rows = value["targets"].as_array().expect("targets");
        assert!(!rows.is_empty());
        assert!(rows.iter().all(|row| row["state"] == "tool"));
        let listed = rows
            .iter()
            .find(|row| row["capability"] == "services")
            .expect("svcd.services");
        assert_eq!(listed["kind"], "core");
        assert_eq!(listed["category"], "builtin");
        assert!(listed["inputSchema"].is_object(), "{listed}");
    }

    #[test]
    fn builtin_rows_are_categorized_as_builtin() {
        let registry = Registry::with_builtin(&crate::platform::limits::test_default());
        let value = targets_of(&registry, None, None);
        let rows = value["targets"].as_array().expect("targets");
        for service in ["file", "script", "url", "svc"] {
            let row = rows
                .iter()
                .find(|row| row["service"] == service)
                .unwrap_or_else(|| panic!("{service} rows: {value}"));
            assert_eq!(row["category"], "builtin", "{service}: {row}");
        }
    }
}
