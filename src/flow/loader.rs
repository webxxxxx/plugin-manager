//! loader 的跨 flow 递归组检查（P1-E）。
//!
//! `validate` 只看单文档；本模块把 `subflow` 引用图经 [`FlowCatalog`] 展开成
//! flow 级图，在强连通分量（SCC）上检查：
//!
//! - 组内每个成员都声明 `contract.recursion`，`group` 一致、`measure` 存在；
//! - 基例可达性：去掉组内 subflow 后，入口仍能到达 `interface.capability.output`；
//! - 版本 pin 闭环：`subflow.version` 必须解析到同版本文档；
//! - 引用的 flow 必须可解析（否则组检查不完整）。
//!
//! 非 SCC 的 flow 可以声明 `contract.recursion`（能力声明），不参与组检查。

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use super::catalog::{CapabilityCatalog, FlowCatalog};
use super::doc::{Effect, FlowDoc, Graph, Node};
use super::validate::{self, Issue};
use crate::platform::profile::DeploymentCaps;

/// 单文档校验 + 部署档上限检查 + 跨 flow 递归组检查；返回的 issue 为空才算通过。
/// 测试用：不带能力目录（daemon 走 [`validate_with_capabilities`]）。
#[cfg(test)]
pub fn validate_with_catalog(
    doc: &FlowDoc,
    catalog: &dyn FlowCatalog,
    deployment: &DeploymentCaps,
) -> Vec<Issue> {
    validate_with_capabilities(doc, catalog, &super::catalog::NoCapabilities, deployment)
}

/// 带上能力目录的同一条校验路径（daemon 用 registry 投影出 [`CapabilityCatalog`]）。
pub fn validate_with_capabilities(
    doc: &FlowDoc,
    catalog: &dyn FlowCatalog,
    capabilities: &dyn CapabilityCatalog,
    deployment: &DeploymentCaps,
) -> Vec<Issue> {
    let mut issues = validate::validate(doc, capabilities);
    issues.extend(super::deployment::check(doc, deployment));
    if !issues.is_empty() {
        return issues;
    }
    let mut docs = BTreeMap::new();
    let mut edges = BTreeMap::new();
    collect(doc, catalog, &mut docs, &mut edges, &mut issues);
    let mut groups: BTreeMap<String, usize> = BTreeMap::new();
    for (index, component) in components(&edges).into_iter().enumerate() {
        check_component(&component, &docs, &edges, &mut groups, index, &mut issues);
    }
    issues
}

fn issue(detail: impl Into<String>) -> Issue {
    Issue::new("/graph", "flow.recursion", detail)
}

/// 递归展开引用图；同一 flow 只展开一次，边照常记录。
fn collect(
    doc: &FlowDoc,
    catalog: &dyn FlowCatalog,
    docs: &mut BTreeMap<String, FlowDoc>,
    edges: &mut BTreeMap<String, BTreeSet<String>>,
    issues: &mut Vec<Issue>,
) {
    if docs.contains_key(&doc.id) {
        return;
    }
    docs.insert(doc.id.clone(), doc.clone());
    let mut calls = Vec::new();
    subflow_calls(&doc.graph, &mut calls);
    let mut out = BTreeSet::new();
    for (flow, version) in calls {
        match catalog.resolve(&flow, version.as_deref()) {
            Some(child) => {
                if child.id != flow {
                    issues.push(issue(format!(
                        "catalog 把 flow {flow} 解析成了 {}",
                        child.id
                    )));
                }
                if let Some(pin) = &version {
                    if &child.version != pin {
                        issues.push(issue(format!(
                            "版本 pin 不闭环：{flow}@{pin} 解析到 {}",
                            child.version
                        )));
                    }
                }
                out.insert(child.id.clone());
                collect(&child, catalog, docs, edges, issues);
            }
            None => issues.push(issue(format!(
                "subflow 目标 {flow} 无法解析，递归组检查不完整"
            ))),
        }
    }
    edges.insert(doc.id.clone(), out);
}

fn subflow_calls(graph: &Graph, out: &mut Vec<(String, Option<String>)>) {
    for node in &graph.nodes {
        match node {
            Node::Subflow(subflow) => out.push((subflow.flow.clone(), subflow.version.clone())),
            Node::Region(region) => subflow_calls(&region.body, out),
            Node::Recursion(recursion) => subflow_calls(&recursion.body, out),
            _ => {}
        }
    }
}

fn check_component(
    members: &[String],
    docs: &BTreeMap<String, FlowDoc>,
    edges: &BTreeMap<String, BTreeSet<String>>,
    groups: &mut BTreeMap<String, usize>,
    index: usize,
    issues: &mut Vec<Issue>,
) {
    let self_loop = members.len() == 1
        && edges
            .get(&members[0])
            .is_some_and(|out| out.contains(&members[0]));
    if members.len() == 1 && !self_loop {
        return;
    }
    let path = cycle_path(members);
    let mut component_group: Option<String> = None;
    for member in members {
        let Some(doc) = docs.get(member) else {
            continue;
        };
        let Some(decl) = doc.contract.recursion.as_ref() else {
            issues.push(issue(format!(
                "递归组成员 {member} 未声明 contract.recursion（环：{path}）"
            )));
            continue;
        };
        let name = decl.group.clone().unwrap_or_else(|| doc.id.clone());
        match &component_group {
            None => component_group = Some(name),
            Some(existing) if existing != &name => issues.push(issue(format!(
                "递归组 group 不一致：{existing} vs {name}（成员 {member}）"
            ))),
            _ => {}
        }
        if decl.measure.is_none() {
            issues.push(issue(format!("递归组成员 {member} 缺少 measure")));
        }
        if decl.max_depth.is_none() {
            issues.push(issue(format!("递归组成员 {member} 缺少 max_depth")));
        }
        if !has_base_case(doc, members) {
            issues.push(issue(format!(
                "flow {member} 去掉组内 subflow 后入口到不了 output（无基例路径）"
            )));
        }
        check_group_calls(doc, members, docs, issues);
    }
    if let Some(group) = component_group {
        if let Some(previous) = groups.insert(group.clone(), index) {
            if previous != index {
                issues.push(issue(format!(
                    "group {group} 同时出现在两个递归 SCC；一个 group 只能对应一个环"
                )));
            }
        }
    }
}

/// 组内调用的 policy 门：cache 禁用；写目标必须幂等或 retry:0。
fn check_group_calls(
    doc: &FlowDoc,
    group: &[String],
    docs: &BTreeMap<String, FlowDoc>,
    issues: &mut Vec<Issue>,
) {
    fn walk(
        graph: &Graph,
        group: &[String],
        docs: &BTreeMap<String, FlowDoc>,
        issues: &mut Vec<Issue>,
    ) {
        for node in &graph.nodes {
            match node {
                Node::Subflow(subflow) if group.contains(&subflow.flow) => {
                    if subflow.policy.cache.is_some() {
                        issues.push(issue(format!(
                            "递归调用 {} -> {} 不支持 cache",
                            node.id(),
                            subflow.flow
                        )));
                    }
                    // `attempts` 是总派发次数：缺省/1 = 不重试，>1 才是重试。
                    // 写目标非幂等时不允许重试（引擎也会防御）。
                    let retries = subflow
                        .policy
                        .retry
                        .as_ref()
                        .and_then(|retry| retry.attempts)
                        .unwrap_or(1);
                    if retries > 1
                        && docs.get(&subflow.flow).is_some_and(|child| {
                            child.contract.effect == Effect::Write && !child.contract.idempotent
                        })
                    {
                        issues.push(issue(format!(
                            "写子流 {} -> {} 需要幂等或关闭 retry",
                            node.id(),
                            subflow.flow
                        )));
                    }
                }
                Node::Region(region) => walk(&region.body, group, docs, issues),
                Node::Recursion(recursion) => walk(&recursion.body, group, docs, issues),
                _ => {}
            }
        }
    }
    walk(&doc.graph, group, docs, issues);
}

fn cycle_path(members: &[String]) -> String {
    let mut path = members.join(" -> ");
    if let Some(first) = members.first() {
        path.push_str(" -> ");
        path.push_str(first);
    }
    path
}

/// 基例可达性：把「子树里出现组内 subflow」的顶层节点当成不存在，看入口还能
/// 不能到 `interface.capability.output`。
///
/// 这是保守近似：region/recursion 的 body 里只要出现组内调用，整个容器节点就
/// 不参与基例计算；静态上无法判断该调用是否一定执行，宁严勿松。
fn has_base_case(doc: &FlowDoc, group: &[String]) -> bool {
    let Some(capability) = &doc.interface.capability else {
        return false;
    };
    let Some(output) = &capability.output else {
        return false;
    };
    let removed: BTreeSet<&str> = doc
        .graph
        .nodes
        .iter()
        .filter(|node| contains_group_call(node, group))
        .map(|node| node.id())
        .collect();
    if removed.contains(capability.entry.as_str()) {
        return false;
    }
    let mut seen = BTreeSet::new();
    let mut queue = VecDeque::new();
    queue.push_back(capability.entry.as_str());
    while let Some(id) = queue.pop_front() {
        if !seen.insert(id) {
            continue;
        }
        if id == output {
            return true;
        }
        for edge in &doc.graph.edges {
            if edge.from == id && edge.from != edge.to && !removed.contains(edge.to.as_str()) {
                queue.push_back(edge.to.as_str());
            }
        }
    }
    false
}

/// 节点的子树里是否出现指向组内的 subflow。
fn contains_group_call(node: &Node, group: &[String]) -> bool {
    match node {
        Node::Subflow(subflow) => group.contains(&subflow.flow),
        Node::Region(region) => region
            .body
            .nodes
            .iter()
            .any(|node| contains_group_call(node, group)),
        Node::Recursion(recursion) => recursion
            .body
            .nodes
            .iter()
            .any(|node| contains_group_call(node, group)),
        _ => false,
    }
}

struct Tarjan<'a> {
    edges: &'a BTreeMap<String, BTreeSet<String>>,
    index: usize,
    indices: BTreeMap<String, usize>,
    low: BTreeMap<String, usize>,
    stack: Vec<String>,
    on_stack: BTreeSet<String>,
    components: Vec<Vec<String>>,
}

fn strong_connect(state: &mut Tarjan<'_>, node: &str) {
    let id = node.to_string();
    state.indices.insert(id.clone(), state.index);
    state.low.insert(id.clone(), state.index);
    state.index += 1;
    state.stack.push(id.clone());
    state.on_stack.insert(id.clone());

    if let Some(children) = state.edges.get(&id) {
        for child in children {
            if !state.indices.contains_key(child) {
                strong_connect(state, child);
                let child_low = state.low[child];
                let low = state.low.get_mut(&id).expect("low");
                *low = (*low).min(child_low);
            } else if state.on_stack.contains(child) {
                let child_index = state.indices[child];
                let low = state.low.get_mut(&id).expect("low");
                *low = (*low).min(child_index);
            }
        }
    }

    if state.low[&id] == state.indices[&id] {
        let mut component = Vec::new();
        loop {
            let member = state.stack.pop().expect("tarjan stack");
            state.on_stack.remove(&member);
            component.push(member.clone());
            if member == id {
                break;
            }
        }
        state.components.push(component);
    }
}

fn components(edges: &BTreeMap<String, BTreeSet<String>>) -> Vec<Vec<String>> {
    let mut state = Tarjan {
        edges,
        index: 0,
        indices: BTreeMap::new(),
        low: BTreeMap::new(),
        stack: Vec::new(),
        on_stack: BTreeSet::new(),
        components: Vec::new(),
    };
    for node in edges.keys() {
        if !state.indices.contains_key(node) {
            strong_connect(&mut state, node);
        }
    }
    state.components
}

#[cfg(test)]
mod tests;
