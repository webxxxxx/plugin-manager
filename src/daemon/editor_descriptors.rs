//! 只读“拖入描述符”投影（#951）：一次返回可拖入的插件能力与有效 flow。
//!
//! 契约字段与共享夹具见 `docs/editor-descriptor-contract.md`。这里只读
//! registry / flow store 的现有投影，不新增注册表或第二份 flow 文件。

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde_json::{json, Value};

use crate::flow::binding;
use crate::flow::catalog::Catalog;
use crate::flow::doc::{FlowDoc, Graph, Node, WaitFor};
use crate::flow::engine::pause_schema;
use crate::flow::loader;
use crate::flow::store::FlowStore;
use crate::kernel::contract::CapabilityName;
use crate::kernel::registry::{Kind, Service};
use crate::platform::profile::DeploymentCaps;
use crate::supervise::ops::host::Supervisor;
use crate::wire::control::management;

use super::flow_targets::major_of;

/// `GET /api/v1/editor/descriptors` 的完整响应；只列已注册的插件能力与通过
/// 校验的 flow，无效 flow 仍留在 `/api/v1/flows` 的 roster 里带 issues。
pub(in crate::daemon) fn descriptors(
    host: &Supervisor,
    flows: &FlowStore,
    deployment: &DeploymentCaps,
) -> Value {
    let capabilities_catalog = super::flow_targets::capabilities(host);
    let docs = flows.documents();
    let mut catalog = Catalog::new();
    for doc in docs.values() {
        catalog.insert(doc.clone());
    }
    let mut flow_rows = Vec::new();
    for doc in docs.values() {
        let issues =
            loader::validate_with_capabilities(doc, &catalog, &capabilities_catalog, deployment);
        if !issues.is_empty() {
            continue;
        }
        flow_rows.push(flow_descriptor(host, doc, &docs));
    }
    json!({
        "version": 1,
        "platform": crate::platform::target(),
        "capabilities": capability_descriptors(host),
        "flows": flow_rows,
    })
}

fn capability_descriptors(host: &Supervisor) -> Vec<Value> {
    let mut rows = Vec::new();
    for service in host.registry.values() {
        if service.kind != Kind::Plugin
            || crate::supervise::ops::component::is_component_app(service)
        {
            continue;
        }
        let platforms = service_platforms(service);
        let major = major_of(&service.version).unwrap_or(1);
        for capability in service.contract.surface() {
            let name = capability.name.as_str();
            let address = format!("{}.{}", service.id, name);
            rows.push(json!({
                "kind": "capability",
                "plugin": service.id,
                "pluginName": service.display_name.clone().unwrap_or_else(|| service.id.clone()),
                "name": name,
                "desc": capability.desc,
                "version": service.version,
                "uses": format!("{address}@{major}"),
                "address": address,
                "inputSchema": capability.input_schema.clone().unwrap_or(Value::Null),
                "outputSchema": capability.output_schema.clone().unwrap_or(Value::Null),
                "action": {
                    "function": "capability.invoke",
                    "method": "POST",
                    "path": "/api/v1/call",
                    "address": address,
                },
                "platforms": platforms,
            }));
        }
    }
    rows.sort_by(|left, right| {
        (left["plugin"].as_str(), left["name"].as_str())
            .cmp(&(right["plugin"].as_str(), right["name"].as_str()))
    });
    rows
}

fn flow_descriptor(host: &Supervisor, doc: &FlowDoc, docs: &BTreeMap<String, FlowDoc>) -> Value {
    let (dependencies, platforms) = dependencies_for_flow(host, doc, docs);
    let meta = doc.meta.as_ref();
    let name = meta
        .map(|meta| meta.title.clone())
        .filter(|title| !title.trim().is_empty())
        .unwrap_or_else(|| doc.id.clone());
    let desc = meta.map(|meta| meta.desc.clone()).unwrap_or_default();
    // 固定 bindings 的 flow 在描述符里不再暴露客户端绑定输入：`bindings` 为空，
    // 固定值放在 `fixedBindings`；客户端起 run 时省略 bindings 或传空对象。
    let bindings = if doc.bindings.is_some() {
        Vec::new()
    } else {
        flow_bindings(host, doc)
    };
    let mut descriptor = json!({
        "kind": "flow",
        "id": doc.id,
        "version": doc.version,
        "name": name,
        "desc": desc,
        "entry": { "input": doc.contract.input.clone() },
        "forms": flow_forms(doc),
        "action": {
            "function": "flow.start",
            "method": "POST",
            "path": "/api/v1/runs",
            "address": doc.id,
            "version": doc.version,
        },
        "bindings": bindings,
        "dependencies": dependencies,
        "platforms": platforms,
    });
    if let Some(fixed) = &doc.bindings {
        descriptor["fixedBindings"] = json!(fixed);
    }
    descriptor
}

fn flow_forms(doc: &FlowDoc) -> Value {
    let mut human = Vec::new();
    let mut wait = Vec::new();
    collect_forms(doc, &doc.graph, &mut human, &mut wait);
    json!({ "human": human, "wait": wait })
}

fn collect_forms(doc: &FlowDoc, graph: &Graph, human: &mut Vec<Value>, wait: &mut Vec<Value>) {
    for node in &graph.nodes {
        match node {
            Node::Human(node) => human.push(json!({
                "node": node.common.id,
                "schema": node.form.schema,
            })),
            Node::Wait(node) => {
                if let WaitFor::Signal { signal } = &node.wait_for {
                    let derived = node.form.is_none();
                    let (explicit, derived_schema) = pause_schema(doc, &node.common.id, node);
                    let schema = explicit.or(derived_schema);
                    wait.push(json!({
                        "node": node.common.id,
                        "signal": signal,
                        "schema": schema.unwrap_or(Value::Null),
                        "derived": derived,
                    }));
                }
            }
            Node::Region(region) => collect_forms(doc, &region.body, human, wait),
            Node::Recursion(recursion) => collect_forms(doc, &recursion.body, human, wait),
            _ => {}
        }
    }
}

fn flow_bindings(host: &Supervisor, doc: &FlowDoc) -> Vec<Value> {
    binding::requirements(doc)
        .into_iter()
        .map(|uses| {
            let mut providers: Vec<String> = provider_candidates(host, &uses)
                .into_iter()
                .map(|provider| provider.service)
                .collect();
            providers.sort();
            providers.dedup();
            let default = if providers.len() == 1 {
                json!({ "provider": providers[0] })
            } else {
                Value::Null
            };
            json!({
                "uses": uses,
                "providers": providers,
                "default": default,
            })
        })
        .collect()
}

#[derive(Clone)]
struct Provider {
    service: String,
    kind: &'static str,
    version: String,
    capability: String,
    platforms: Vec<String>,
}

fn provider_candidates(host: &Supervisor, uses: &str) -> Vec<Provider> {
    let Some((declared, major)) = uses.rsplit_once('@') else {
        return Vec::new();
    };
    let Ok(major) = major.parse::<u64>() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    if major_of(env!("CARGO_PKG_VERSION")) == Some(major) {
        let name = normalize_capability(management::SERVICE, declared);
        if management::find(name).is_some() {
            out.push(Provider {
                service: management::SERVICE.into(),
                kind: "management",
                version: env!("CARGO_PKG_VERSION").into(),
                capability: name.into(),
                platforms: vec![crate::platform::target().to_string()],
            });
        }
    }
    for service in host.registry.values() {
        if major_of(&service.version) != Some(major) {
            continue;
        }
        let name = normalize_capability(&service.id, declared);
        if service
            .contract
            .capability(&CapabilityName::new(name))
            .is_none()
        {
            continue;
        }
        out.push(Provider {
            service: service.id.clone(),
            kind: service_kind(service),
            version: service.version.clone(),
            capability: name.to_string(),
            platforms: service_platforms(service),
        });
    }
    out.sort_by(|left, right| left.service.cmp(&right.service));
    out
}

fn normalize_capability<'a>(provider: &str, capability: &'a str) -> &'a str {
    capability
        .strip_prefix(provider)
        .and_then(|rest| rest.strip_prefix('.'))
        .filter(|rest| !rest.is_empty())
        .unwrap_or(capability)
}

fn service_kind(service: &Service) -> &'static str {
    if service.is_builtin() {
        "builtin"
    } else if service.kind == Kind::Plugin {
        "plugin"
    } else {
        "core"
    }
}

fn service_platforms(service: &Service) -> Vec<String> {
    if let Some(directory) = service.install_dir.as_deref() {
        let directory = Path::new(directory);
        if let Some(version) = crate::manage::model::layout::current_version_at(directory) {
            if let Ok(manifest) = crate::manage::ops::scan::read_manifest(&directory.join(version))
            {
                return vec![manifest.platform];
            }
        }
    }
    vec![crate::platform::target().to_string()]
}

fn dependencies_for_flow(
    host: &Supervisor,
    root: &FlowDoc,
    docs: &BTreeMap<String, FlowDoc>,
) -> (Vec<Value>, Vec<String>) {
    let mut deps = BTreeMap::new();
    let mut memo = BTreeMap::new();
    let mut visiting = BTreeSet::new();
    let platforms = collect_flow_deps(host, root, docs, &mut deps, &mut memo, &mut visiting);
    (deps.into_values().collect(), platforms)
}

fn collect_flow_deps(
    host: &Supervisor,
    doc: &FlowDoc,
    docs: &BTreeMap<String, FlowDoc>,
    deps: &mut BTreeMap<String, Value>,
    memo: &mut BTreeMap<String, Vec<String>>,
    visiting: &mut BTreeSet<String>,
) -> Vec<String> {
    let flow_key = format!("{}@{}", doc.id, doc.version);
    if let Some(platforms) = memo.get(&flow_key) {
        return platforms.clone();
    }
    if !visiting.insert(flow_key.clone()) {
        return vec![crate::platform::target().to_string()];
    }
    let mut constraints: Vec<BTreeSet<String>> = Vec::new();
    for uses in binding::requirements(doc) {
        for provider in provider_candidates(host, &uses) {
            let dep_key = format!("capability:{uses}:{}", provider.service);
            if !deps.contains_key(&dep_key) {
                deps.insert(
                    dep_key,
                    json!({
                        "kind": "capability",
                        "uses": uses,
                        "service": provider.service,
                        "serviceKind": provider.kind,
                        "capability": provider.capability,
                        "version": provider.version,
                        "platforms": provider.platforms,
                    }),
                );
            }
            if provider.kind == "plugin" && !provider.platforms.is_empty() {
                constraints.push(provider.platforms.iter().cloned().collect());
            }
            if provider.kind == "plugin" {
                collect_service_deps(host, &provider.service, deps, &mut constraints);
            }
        }
    }
    for (flow, version) in subflow_references(&doc.graph) {
        let Some(child) = docs.get(&flow).filter(|child| {
            version
                .as_deref()
                .is_none_or(|pinned| pinned == child.version.as_str())
        }) else {
            continue;
        };
        let child_platforms = collect_flow_deps(host, child, docs, deps, memo, visiting);
        let dep_key = format!("flow:{}@{}", child.id, child.version);
        if !deps.contains_key(&dep_key) {
            deps.insert(
                dep_key,
                json!({
                    "kind": "flow",
                    "id": child.id,
                    "version": child.version,
                    "platforms": child_platforms,
                }),
            );
        }
        constraints.push(child_platforms.iter().cloned().collect());
    }
    visiting.remove(&flow_key);
    let platforms = intersect_constraints(constraints);
    memo.insert(flow_key, platforms.clone());
    platforms
}

fn collect_service_deps(
    host: &Supervisor,
    service_id: &str,
    deps: &mut BTreeMap<String, Value>,
    constraints: &mut Vec<BTreeSet<String>>,
) {
    let mut queue = vec![service_id.to_string()];
    let mut seen = BTreeSet::new();
    while let Some(id) = queue.pop() {
        if !seen.insert(id.clone()) {
            continue;
        }
        let Some(service) = host.registry.get(&id) else {
            continue;
        };
        for dependency in &service.deps {
            queue.push(dependency.clone());
            let dep_key = format!("plugin:{dependency}");
            if deps.contains_key(&dep_key) {
                continue;
            }
            if let Some(dep_service) = host.registry.get(dependency) {
                let platforms = service_platforms(dep_service);
                let kind = service_kind(dep_service);
                if kind == "plugin" && !platforms.is_empty() {
                    constraints.push(platforms.iter().cloned().collect());
                }
                deps.insert(
                    dep_key,
                    json!({
                        "kind": "plugin",
                        "id": dependency,
                        "serviceKind": kind,
                        "version": dep_service.version,
                        "platforms": platforms,
                        "available": true,
                    }),
                );
            } else {
                deps.insert(
                    dep_key,
                    json!({
                        "kind": "plugin",
                        "id": dependency,
                        "version": Value::Null,
                        "platforms": [],
                        "available": false,
                    }),
                );
            }
        }
    }
}

fn subflow_references(graph: &Graph) -> BTreeSet<(String, Option<String>)> {
    let mut found = BTreeSet::new();
    collect_subflows(graph, &mut found);
    found
}

fn collect_subflows(graph: &Graph, found: &mut BTreeSet<(String, Option<String>)>) {
    for node in &graph.nodes {
        match node {
            Node::Subflow(subflow) => {
                found.insert((subflow.flow.clone(), subflow.version.clone()));
            }
            Node::Region(region) => collect_subflows(&region.body, found),
            Node::Recursion(recursion) => collect_subflows(&recursion.body, found),
            _ => {}
        }
    }
}

fn intersect_constraints(constraints: Vec<BTreeSet<String>>) -> Vec<String> {
    let mut iter = constraints.into_iter();
    let Some(mut intersection) = iter.next() else {
        return vec![crate::platform::target().to_string()];
    };
    for next in iter {
        intersection.retain(|platform| next.contains(platform));
    }
    intersection.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn platforms(items: &[&str]) -> BTreeSet<String> {
        items.iter().map(|item| item.to_string()).collect()
    }

    #[test]
    fn platform_constraints_intersect_or_fall_back_to_the_host() {
        assert_eq!(
            intersect_constraints(Vec::new()),
            vec![crate::platform::target().to_string()]
        );
        let both = platforms(&["windows", "linux"]);
        let linux = platforms(&["linux"]);
        assert_eq!(
            intersect_constraints(vec![both.clone(), linux.clone()]),
            vec!["linux".to_string()]
        );
        assert!(intersect_constraints(vec![both, platforms(&["macos"])]).is_empty());
    }
}
