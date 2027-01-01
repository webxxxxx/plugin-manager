//! `flow/2.0` 的加载期校验。
//!
//! 只做静态规则：文档形状、图引用、环、join/on 组合、节点约束、预算上限。
//! 能力存在性与 provider 绑定属于编译期/运行期。

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use serde::Serialize;
use serde_json::Value;

mod bindings;
mod form_schema;
mod legacy;
mod mapping;

use legacy::legacy;

use super::catalog::CapabilityCatalog;

use super::doc::{ActivityNode, Edge, EdgeOn, FlowDoc, Graph, Join, Node, RegionMode, TaskNode};
use super::stream::StreamPolicy;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Issue {
    pub path: String,
    pub code: String,
    pub detail: String,
}

impl Issue {
    pub fn new(
        path: impl Into<String>,
        code: impl Into<String>,
        detail: impl Into<String>,
    ) -> Self {
        Issue {
            path: path.into(),
            code: code.into(),
            detail: detail.into(),
        }
    }
}

/// 把一组 issue 压成一行：`<path> <code> (<detail>)`，多条用 `; ` 分隔。
///
/// `StoreError` 的 Display、run 起点的错误与调度日志共用这一种形状；不要在
/// 调用方各拼一份。
pub fn describe_issues(issues: &[Issue]) -> String {
    issues
        .iter()
        .map(|issue| format!("{} {} ({})", issue.path, issue.code, issue.detail))
        .collect::<Vec<_>>()
        .join("; ")
}

/// 反序列化 + 静态校验；失败时一次返回全部可发现的问题。
pub fn parse(value: Value) -> Result<FlowDoc, Vec<Issue>> {
    if let Some(issue) = legacy(&value) {
        return Err(vec![issue]);
    }
    let doc: FlowDoc = serde_json::from_value(value).map_err(|error| {
        vec![Issue::new(
            "$",
            "flow.schema",
            format!("flow/2.0 文档形状不合法：{error}"),
        )]
    })?;
    let issues = validate(&doc, &super::catalog::NoCapabilities);
    if issues.is_empty() {
        Ok(doc)
    } else {
        Err(issues)
    }
}

pub fn validate(doc: &FlowDoc, capabilities: &dyn CapabilityCatalog) -> Vec<Issue> {
    let mut issues = Vec::new();

    if !doc.supported() {
        issues.push(Issue::new(
            "/ir",
            "flow.ir",
            format!("只支持 flow/2.0，收到 {}", doc.ir),
        ));
    }
    if doc.id.trim().is_empty() {
        issues.push(Issue::new("/id", "flow.id", "id 不能为空"));
    }
    if doc.version.trim().is_empty() {
        issues.push(Issue::new("/version", "flow.version", "version 不能为空"));
    }
    validate_contract(doc, &mut issues);
    bindings::validate_bindings(doc, &mut issues);

    let mut total = 0usize;
    let mut max_depth = 0u32;
    let mut ids = BTreeSet::new();
    validate_graph(
        &doc.graph,
        "/graph",
        1,
        &mut total,
        &mut max_depth,
        &mut ids,
        &mut issues,
    );
    validate_recursion_subflows(&doc.graph, &doc.id, "/graph", false, &mut issues);

    if let Some(limit) = doc.contract.limits.max_nodes {
        if total > limit as usize {
            issues.push(Issue::new(
                "/graph",
                "flow.limit.nodes",
                format!("展开后节点数 {total} 超过 max_nodes {limit}"),
            ));
        }
    }
    if let Some(limit) = doc.contract.limits.max_depth {
        if max_depth > limit {
            issues.push(Issue::new(
                "/graph",
                "flow.limit.depth",
                format!("图深度 {max_depth} 超过 max_depth {limit}"),
            ));
        }
    }

    if let Some(entry) = &doc.interface.capability {
        if entry.name.trim().is_empty() {
            issues.push(Issue::new(
                "/interface/capability/name",
                "flow.entry",
                "capability name 不能为空",
            ));
        }
        if !graph_has(&doc.graph, &entry.entry) {
            issues.push(Issue::new(
                "/interface/capability/entry",
                "flow.entry",
                format!("入口节点 {} 不存在", entry.entry),
            ));
        }
        if let Some(output) = &entry.output {
            if !graph_has(&doc.graph, output) {
                issues.push(Issue::new(
                    "/interface/capability/output",
                    "flow.output",
                    format!("回复节点 {output} 不存在"),
                ));
            }
        }
    }

    let mut trigger_ids = BTreeSet::new();
    for trigger in &doc.interface.triggers {
        if trigger.id.trim().is_empty() {
            issues.push(Issue::new(
                "/interface/triggers",
                "flow.trigger",
                "trigger id 不能为空",
            ));
        } else if !trigger_ids.insert(trigger.id.clone()) {
            issues.push(Issue::new(
                "/interface/triggers",
                "flow.trigger",
                format!("trigger id {} 重复", trigger.id),
            ));
        }
        match super::trigger::parse(trigger) {
            Ok(_) => {}
            Err(super::trigger::Error::Kind(detail)) => issues.push(Issue::new(
                "/interface/triggers",
                "flow.trigger.kind",
                detail,
            )),
            Err(super::trigger::Error::Cron(detail)) => issues.push(Issue::new(
                "/interface/triggers",
                "flow.trigger.cron",
                detail,
            )),
            Err(super::trigger::Error::Interval(detail)) => issues.push(Issue::new(
                "/interface/triggers",
                "flow.trigger.interval",
                detail,
            )),
        }
        if trigger.kind == "cron" && trigger.cron.is_none() {
            issues.push(Issue::new(
                "/interface/triggers",
                "flow.trigger",
                format!("cron 触发器 {} 缺少表达式", trigger.id),
            ));
        }
        if trigger.kind == "interval" && trigger.every_secs.is_none() {
            issues.push(Issue::new(
                "/interface/triggers",
                "flow.trigger",
                format!("interval 触发器 {} 缺少 every_secs", trigger.id),
            ));
        }
    }

    mapping::validate(doc, capabilities, &mut issues);
    issues
}

fn validate_contract(doc: &FlowDoc, issues: &mut Vec<Issue>) {
    for (name, param) in &doc.contract.params {
        if name.trim().is_empty() {
            issues.push(Issue::new(
                "/contract/params",
                "flow.param",
                "参数名不能为空",
            ));
        }
        if !param.schema.is_object() {
            issues.push(Issue::new(
                format!("/contract/params/{name}/schema"),
                "flow.param",
                "参数 schema 必须是 JSON Schema 对象",
            ));
        }
    }
    let mut names = BTreeSet::new();
    for secret in &doc.contract.secrets {
        if secret.name.trim().is_empty() {
            issues.push(Issue::new(
                "/contract/secrets",
                "flow.secret",
                "secret name 不能为空",
            ));
        } else if !names.insert(secret.name.clone()) {
            issues.push(Issue::new(
                "/contract/secrets",
                "flow.secret",
                format!("secret name {} 重复", secret.name),
            ));
        }
    }
    if let Some(recursion) = &doc.contract.recursion {
        if recursion.measure.is_none() {
            issues.push(Issue::new(
                "/contract/recursion/measure",
                "flow.recursion.contract",
                "contract.recursion 必须声明 measure",
            ));
        }
        if recursion
            .group
            .as_deref()
            .is_some_and(|group| group.trim().is_empty())
        {
            issues.push(Issue::new(
                "/contract/recursion/group",
                "flow.recursion.contract",
                "recursion group 不能为空字符串",
            ));
        }
        match recursion.max_depth {
            None => issues.push(Issue::new(
                "/contract/recursion/max_depth",
                "flow.recursion.contract",
                "contract.recursion 必须声明 max_depth",
            )),
            Some(max_depth) if !(1..=64).contains(&max_depth) => issues.push(Issue::new(
                "/contract/recursion/max_depth",
                "flow.recursion.contract",
                format!("max_depth={max_depth} 必须在 1..=64"),
            )),
            Some(_) => {}
        }
        if let Some(max_calls) = recursion.max_calls {
            if !(1..=1_000_000).contains(&max_calls) {
                issues.push(Issue::new(
                    "/contract/recursion/max_calls",
                    "flow.recursion.contract",
                    format!("max_calls={max_calls} 必须在 1..=1000000"),
                ));
            }
        }
    }
}

/// 规格 §7.4.10 5.6：recursion.body 不能再 subflow 到同一 flow（自环递归与
/// 跨 flow 递归不要混用）。区域 body 也一起下钻。
fn validate_recursion_subflows(
    graph: &Graph,
    flow_id: &str,
    path: &str,
    in_recursion_body: bool,
    issues: &mut Vec<Issue>,
) {
    for node in &graph.nodes {
        let node_path = format!("{path}/nodes/{}", node.id());
        match node {
            Node::Recursion(recursion) => {
                validate_recursion_subflows(
                    &recursion.body,
                    flow_id,
                    &format!("{node_path}/body"),
                    true,
                    issues,
                );
            }
            Node::Region(region) => {
                validate_recursion_subflows(
                    &region.body,
                    flow_id,
                    &format!("{node_path}/body"),
                    in_recursion_body,
                    issues,
                );
            }
            Node::Subflow(subflow) if in_recursion_body && subflow.flow == flow_id => {
                issues.push(Issue::new(
                    format!("{node_path}/flow"),
                    "flow.recursion.body",
                    "recursion.body 不能 subflow 到同一 flow",
                ));
            }
            _ => {}
        }
    }
}

fn validate_graph(
    graph: &Graph,
    path: &str,
    depth: u32,
    total: &mut usize,
    max_depth: &mut u32,
    ids: &mut BTreeSet<String>,
    issues: &mut Vec<Issue>,
) {
    *max_depth = (*max_depth).max(depth);

    if graph.nodes.is_empty() {
        issues.push(Issue::new(
            format!("{path}/nodes"),
            "flow.graph.empty",
            "graph 至少需要一个节点",
        ));
        return;
    }

    for node in &graph.nodes {
        *total += 1;
        let id = node.id();
        if id.trim().is_empty() {
            issues.push(Issue::new(
                format!("{path}/nodes"),
                "flow.node.id",
                "节点 id 不能为空",
            ));
        } else if !ids.insert(id.to_string()) {
            issues.push(Issue::new(
                format!("{path}/nodes/{id}"),
                "flow.node.duplicate",
                format!("节点 id {id} 在整个定义里重复"),
            ));
        }
        validate_node(node, path, depth, total, max_depth, ids, issues);
    }

    let graph_ids: BTreeSet<&str> = graph.nodes.iter().map(Node::id).collect();
    let mut self_edges: BTreeMap<String, usize> = BTreeMap::new();

    for edge in &graph.edges {
        if !graph_ids.contains(edge.from.as_str()) {
            issues.push(Issue::new(
                format!("{path}/edges"),
                "flow.edge.from",
                format!("边引用不存在的源节点 {}", edge.from),
            ));
            continue;
        }
        if !graph_ids.contains(edge.to.as_str()) {
            issues.push(Issue::new(
                format!("{path}/edges"),
                "flow.edge.to",
                format!("边引用不存在的目标节点 {}", edge.to),
            ));
            continue;
        }
        if edge.from == edge.to {
            *self_edges.entry(edge.to.clone()).or_default() += 1;
        }
        validate_edge(edge, path, &graph.nodes, issues);
    }

    // quorum 必须落在 1..=入边数之间；否则节点永远（或无条件）准入。
    for node in &graph.nodes {
        if let Join::Quorum(n) = node.common().join {
            let incoming = graph
                .edges
                .iter()
                .filter(|edge| edge.to == node.id())
                .count();
            if n == 0 || n as usize > incoming {
                issues.push(Issue::new(
                    format!("{path}/nodes/{}", node.id()),
                    "flow.join.quorum",
                    format!("quorum({n}) 需要 1..={incoming} 条入边"),
                ));
            }
        }
    }

    for node in &graph.nodes {
        let id = node.id();
        if node.kind() == "recursion" {
            match self_edges.get(id).copied().unwrap_or(0) {
                1 => {}
                0 => issues.push(Issue::new(
                    format!("{path}/nodes/{id}"),
                    "flow.recursion.self_edge",
                    format!("recursion 节点 {id} 必须恰好有一条 self-edge"),
                )),
                n => issues.push(Issue::new(
                    format!("{path}/nodes/{id}"),
                    "flow.recursion.self_edge",
                    format!("recursion 节点 {id} 有 {n} 条 self-edge"),
                )),
            }
            // self-edge 不是调度边：只表达「继续下一轮/帧」，不参与 on/join/port。
            let self_edge = graph
                .edges
                .iter()
                .find(|edge| edge.from == id && edge.to == id);
            if let Some(edge) = self_edge {
                if edge.on != EdgeOn::Success {
                    issues.push(Issue::new(
                        format!("{path}/edges"),
                        "flow.recursion.self_edge",
                        "self-edge 不是调度边，on 只能是 success",
                    ));
                }
                if edge.port.is_some() {
                    issues.push(Issue::new(
                        format!("{path}/edges"),
                        "flow.recursion.self_edge",
                        "self-edge 不能带 port",
                    ));
                }
            }
            if let Node::Recursion(recursion) = node {
                if recursion.effective_mode() == super::doc::RecursionMode::Iterate {
                    let edge_when = self_edge.and_then(|edge| edge.when.as_ref());
                    match (recursion.until.as_ref(), edge_when) {
                        (Some(_), Some(_)) | (None, None) => issues.push(Issue::new(
                            format!("{path}/nodes/{id}"),
                            "flow.recursion.termination",
                            "iterate 的终止条件只能写一处：until 或 self-edge.when",
                        )),
                        _ => {}
                    }
                }
            }
        } else if self_edges.get(id).copied().unwrap_or(0) > 0 {
            issues.push(Issue::new(
                format!("{path}/nodes/{id}"),
                "flow.edge.self",
                format!("只有 recursion 节点允许 self-edge，{} 不是", node.kind()),
            ));
        }
    }

    let order = order(graph);
    // 环检测按去重后的 id 计数：重复 id 已经由 `flow.node.duplicate` 报过，
    // 不能在这里伪装成环（#873）。
    if order.len() != graph_ids.len() {
        issues.push(Issue::new(
            format!("{path}/edges"),
            "flow.edge.cycle",
            "图内存在环；只有 recursion 的 self-edge 允许",
        ));
    }
}

fn validate_node(
    node: &Node,
    path: &str,
    depth: u32,
    total: &mut usize,
    max_depth: &mut u32,
    ids: &mut BTreeSet<String>,
    issues: &mut Vec<Issue>,
) {
    let node_path = format!("{path}/nodes/{}", node.id());
    if !node.common().extra.is_empty() {
        let keys: Vec<&str> = node.common().extra.keys().map(String::as_str).collect();
        issues.push(Issue::new(
            node_path.clone(),
            "flow.schema",
            format!("节点 {} 有未知字段：{}", node.id(), keys.join(", ")),
        ));
    }
    match node {
        Node::Task(task) => validate_task(task, &node_path, issues),
        Node::Activity(activity) => validate_activity(activity, &node_path, issues),
        Node::Value(value) => {
            if !value.output.is_object() {
                issues.push(Issue::new(
                    format!("{node_path}/out"),
                    "flow.value.out",
                    "value 节点的 out 必须是对象映射",
                ));
            }
        }
        Node::Region(region) => {
            if let Some(activity) = first_activity(&region.body) {
                issues.push(Issue::new(
                    format!("{node_path}/body"),
                    "flow.activity.region",
                    format!(
                        "activity 节点 {activity} 不能在 region body 中；首期只支持根 run 顶层平铺图"
                    ),
                ));
            }
            match region.mode {
                RegionMode::Map if region.over.is_none() => issues.push(Issue::new(
                    format!("{node_path}/over"),
                    "flow.region.over",
                    "map 区域需要 over",
                )),
                RegionMode::Loop if region.until.is_none() => issues.push(Issue::new(
                    format!("{node_path}/until"),
                    "flow.region.until",
                    "loop 区域需要 until",
                )),
                _ => {}
            }
            if let Some(max) = region.max {
                if max == 0 || max > 1000 {
                    issues.push(Issue::new(
                        format!("{node_path}/max"),
                        "flow.region.max",
                        "max 必须在 1..=1000",
                    ));
                }
            }
            if let Some(parallel) = region.parallel {
                if parallel == 0 || parallel > 64 {
                    issues.push(Issue::new(
                        format!("{node_path}/parallel"),
                        "flow.region.parallel",
                        "parallel 必须在 1..=64",
                    ));
                }
            }
            validate_graph(
                &region.body,
                &format!("{node_path}/body"),
                depth + 1,
                total,
                max_depth,
                ids,
                issues,
            );
        }
        Node::Subflow(subflow) => {
            if subflow.flow.trim().is_empty() {
                issues.push(Issue::new(
                    format!("{node_path}/flow"),
                    "flow.subflow.flow",
                    "subflow.flow 不能为空",
                ));
            }
            if subflow.policy.cache.is_some() {
                issues.push(Issue::new(
                    format!("{node_path}/policy/cache"),
                    "flow.subflow.cache",
                    "subflow 不支持 cache（递归/子流同一 input 可能结果不同）",
                ));
            }
            if subflow.policy.gate {
                issues.push(Issue::new(
                    format!("{node_path}/policy/gate"),
                    "flow.subflow.policy",
                    "subflow 不支持 gate",
                ));
            }
            if subflow.policy.stream.is_some() {
                issues.push(Issue::new(
                    format!("{node_path}/policy/stream"),
                    "flow.subflow.policy",
                    "subflow 不是 capability 调用，不支持 stream",
                ));
            }
            if subflow.policy.timeout_secs == Some(0) {
                issues.push(Issue::new(
                    format!("{node_path}/policy/timeout_secs"),
                    "flow.subflow.policy",
                    "subflow 的 timeout_secs 必须大于 0",
                ));
            }
            if subflow
                .policy
                .retry
                .as_ref()
                .is_some_and(|retry| retry.attempts == Some(0))
            {
                issues.push(Issue::new(
                    format!("{node_path}/policy/retry/attempts"),
                    "flow.subflow.policy",
                    "subflow 的 retry.attempts 是总派发次数，至少为 1",
                ));
            }
        }
        Node::Recursion(recursion) => {
            if recursion.effective_mode() == super::doc::RecursionMode::Iterate {
                match recursion.max {
                    None => issues.push(Issue::new(
                        node_path.clone(),
                        "flow.recursion.bound",
                        "iterate 递归需要 max",
                    )),
                    Some(0) => issues.push(Issue::new(
                        format!("{node_path}/max"),
                        "flow.recursion.bound",
                        "iterate 的 max 必须在 1..=1000",
                    )),
                    Some(max) if max > 1000 => issues.push(Issue::new(
                        format!("{node_path}/max"),
                        "flow.recursion.bound",
                        format!("iterate 的 max={max} 超过 1000"),
                    )),
                    Some(_) => {}
                }
                for (field, present) in [
                    ("combine", recursion.combine.is_some()),
                    ("base", recursion.base.is_some()),
                    ("base_out", recursion.base_out.is_some()),
                    ("measure", recursion.measure.is_some()),
                ] {
                    if present {
                        issues.push(Issue::new(
                            format!("{node_path}/{field}"),
                            "flow.recursion.shape",
                            format!("iterate 递归不支持 {field}；它属于 recurse"),
                        ));
                    }
                }
            }
            if recursion.effective_mode() == super::doc::RecursionMode::Recurse {
                for (field, missing) in [
                    ("base", recursion.base.is_none()),
                    ("base_out", recursion.base_out.is_none()),
                    ("next", recursion.next.is_none()),
                    ("combine", recursion.combine.is_none()),
                    ("measure", recursion.measure.is_none()),
                ] {
                    if missing {
                        issues.push(Issue::new(
                            format!("{node_path}/{field}"),
                            "flow.recursion.shape",
                            format!("recurse 递归需要 {field}"),
                        ));
                    }
                }
                match recursion.max_depth {
                    None => issues.push(Issue::new(
                        format!("{node_path}/max_depth"),
                        "flow.recursion.shape",
                        "recurse 递归需要 max_depth",
                    )),
                    Some(0) | Some(65..) => issues.push(Issue::new(
                        format!("{node_path}/max_depth"),
                        "flow.recursion.shape",
                        "recurse 的 max_depth 必须在 1..=64",
                    )),
                    Some(_) => {}
                }
                if recursion.until.is_some() {
                    issues.push(Issue::new(
                        format!("{node_path}/until"),
                        "flow.recursion.shape",
                        "recurse 不支持 until；终止用 base",
                    ));
                }
                if recursion.max.is_some() {
                    issues.push(Issue::new(
                        format!("{node_path}/max"),
                        "flow.recursion.shape",
                        "recurse 用 max_depth，不是 max",
                    ));
                }
                if let Some(max_calls) = recursion.max_calls {
                    if !(1..=1_000_000).contains(&max_calls) {
                        issues.push(Issue::new(
                            format!("{node_path}/max_calls"),
                            "flow.recursion.shape",
                            format!("max_calls={max_calls} 必须在 1..=1000000"),
                        ));
                    }
                }
            }
            if recursion
                .body
                .nodes
                .iter()
                .any(|n| n.id() == recursion.common.id)
            {
                issues.push(Issue::new(
                    format!("{node_path}/body"),
                    "flow.recursion.body",
                    "recursion.body 不能再含该 recursion 节点自己",
                ));
            }
            // body 可以省略（iterate 缺省时是恒等）；只有非空才继续校验内部节点。
            if !recursion.body.nodes.is_empty() {
                validate_graph(
                    &recursion.body,
                    &format!("{node_path}/body"),
                    depth + 1,
                    total,
                    max_depth,
                    ids,
                    issues,
                );
            }
        }
        Node::Human(human) => form_schema::validate_human(human, &node_path, issues),
        Node::Wait(wait) => form_schema::validate_wait(wait, &node_path, issues),
        Node::Opaque(opaque) => {
            if opaque.origin.format.trim().is_empty() || opaque.origin.kind.trim().is_empty() {
                issues.push(Issue::new(
                    format!("{node_path}/origin"),
                    "flow.opaque.origin",
                    "opaque 节点需要 origin.format 与 origin.type",
                ));
            }
        }
    }
}

fn validate_task(task: &TaskNode, path: &str, issues: &mut Vec<Issue>) {
    if !validate_uses(&task.uses, path, issues) {
        return;
    }
    if task.policy.gate && task.policy.stream.is_some() {
        issues.push(Issue::new(
            format!("{path}/policy"),
            "flow.policy.gate_stream",
            "gate 与 stream 不能同时声明",
        ));
    }
    if task.policy.timeout_secs == Some(0) {
        issues.push(Issue::new(
            format!("{path}/policy/timeout_secs"),
            "flow.policy.timeout",
            "timeout_secs 必须大于 0",
        ));
    }
    if task.policy.cache.is_some() && task.policy.stream.is_some() {
        issues.push(Issue::new(
            format!("{path}/policy"),
            "flow.policy.cache_stream",
            "cache 与 stream 不能同时声明",
        ));
    }
    if let Some(stream) = &task.policy.stream {
        if let Err(error) = StreamPolicy::parse(stream) {
            issues.push(Issue::new(
                format!("{path}/policy/stream"),
                "flow.policy.stream",
                error.detail,
            ));
        }
    }
    if let Some(retry) = task.policy.retry {
        if retry.attempts == Some(0) {
            issues.push(Issue::new(
                format!("{path}/policy/retry/attempts"),
                "flow.policy.retry",
                "attempts 至少为 1",
            ));
        }
    }
}

fn validate_activity(activity: &ActivityNode, path: &str, issues: &mut Vec<Issue>) {
    if !validate_uses(&activity.uses, path, issues) {
        return;
    }
    if activity.policy.cache.is_some() {
        issues.push(Issue::new(
            format!("{path}/policy/cache"),
            "flow.activity.policy",
            "activity 不支持 cache",
        ));
    }
    if activity.policy.gate {
        issues.push(Issue::new(
            format!("{path}/policy/gate"),
            "flow.activity.policy",
            "activity 不支持 gate",
        ));
    }
    if activity.policy.stream.is_some() {
        issues.push(Issue::new(
            format!("{path}/policy/stream"),
            "flow.activity.policy",
            "activity 不支持 stream",
        ));
    }
    if activity.policy.timeout_secs == Some(0) {
        issues.push(Issue::new(
            format!("{path}/policy/timeout_secs"),
            "flow.activity.policy",
            "activity 的 timeout_secs 必须大于 0",
        ));
    }
    if activity
        .policy
        .retry
        .as_ref()
        .is_some_and(|retry| retry.attempts == Some(0))
    {
        issues.push(Issue::new(
            format!("{path}/policy/retry/attempts"),
            "flow.activity.policy",
            "activity 的 retry.attempts 至少为 1",
        ));
    }
}

fn validate_uses(uses: &str, path: &str, issues: &mut Vec<Issue>) -> bool {
    let Some((capability, major)) = uses.rsplit_once('@') else {
        issues.push(Issue::new(
            format!("{path}/uses"),
            "flow.uses",
            "uses 必须是 <capability>@<major>",
        ));
        return false;
    };
    if capability.trim().is_empty() || capability.chars().any(char::is_whitespace) {
        issues.push(Issue::new(
            format!("{path}/uses"),
            "flow.uses",
            "uses 的能力名不能为空或含空白",
        ));
    }
    if major.parse::<u32>().is_err() {
        issues.push(Issue::new(
            format!("{path}/uses"),
            "flow.uses",
            "uses 的 major 必须是整数",
        ));
    }
    true
}

/// region body 里出现 activity 就加载期拒绝；嵌套 region/recursion 一并看，
/// 因为首期只开放根 run 顶层平铺图。
fn first_activity(graph: &Graph) -> Option<&str> {
    for node in &graph.nodes {
        match node {
            Node::Activity(activity) => return Some(&activity.common.id),
            Node::Region(region) => {
                if let Some(id) = first_activity(&region.body) {
                    return Some(id);
                }
            }
            Node::Recursion(recursion) => {
                if let Some(id) = first_activity(&recursion.body) {
                    return Some(id);
                }
            }
            _ => {}
        }
    }
    None
}

fn validate_edge(edge: &Edge, path: &str, nodes: &[Node], issues: &mut Vec<Issue>) {
    let Some(target) = nodes.iter().find(|node| node.id() == edge.to) else {
        return;
    };
    match (target.common().join, edge.on) {
        (Join::All, EdgeOn::Success) => {}
        (Join::All, other) => issues.push(Issue::new(
            format!("{path}/edges"),
            "flow.join.edge",
            format!("join=all 不能接 on={other:?} 的边"),
        )),
        (Join::NoFailure, EdgeOn::Failure) => issues.push(Issue::new(
            format!("{path}/edges"),
            "flow.join.edge",
            "join=no_failure 不能接 failure 边",
        )),
        _ => {}
    }
    if let Some(port) = &edge.port {
        if port.trim().is_empty() {
            issues.push(Issue::new(
                format!("{path}/edges"),
                "flow.edge.port",
                "port 不能为空字符串",
            ));
        }
    }
    if let Some(when) = &edge.when {
        if !when.is_object() && !when.is_boolean() {
            issues.push(Issue::new(
                format!("{path}/edges"),
                "flow.edge.when",
                "when 必须是表达式对象或布尔值",
            ));
        }
    }
}

fn graph_has(graph: &Graph, id: &str) -> bool {
    graph.nodes.iter().any(|node| node.id() == id)
}

pub(crate) fn order(graph: &Graph) -> Vec<String> {
    let mut indegree: BTreeMap<&str, usize> =
        graph.nodes.iter().map(|node| (node.id(), 0)).collect();
    let mut outgoing: BTreeMap<&str, Vec<&str>> = BTreeMap::new();

    for edge in &graph.edges {
        if edge.from == edge.to {
            continue;
        }
        if !indegree.contains_key(edge.from.as_str()) || !indegree.contains_key(edge.to.as_str()) {
            continue;
        }
        *indegree.entry(&edge.to).or_default() += 1;
        outgoing.entry(&edge.from).or_default().push(&edge.to);
    }

    let mut ready: VecDeque<&str> = indegree
        .iter()
        .filter(|(_, degree)| **degree == 0)
        .map(|(id, _)| *id)
        .collect();
    let mut order = Vec::with_capacity(graph.nodes.len());
    while let Some(id) = ready.pop_front() {
        order.push(id.to_string());
        if let Some(children) = outgoing.get(id) {
            for child in children {
                if let Some(degree) = indegree.get_mut(child) {
                    *degree -= 1;
                    if *degree == 0 {
                        ready.push_back(child);
                    }
                }
            }
        }
    }
    order
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flow::compile;
    use serde_json::json;

    fn valid() -> Value {
        json!({
            "ir": "flow/2.0",
            "id": "demo",
            "version": "1.0.0",
            "contract": {},
            "interface": {},
            "graph": {
                "nodes": [
                    {"id": "fetch", "kind": "task", "uses": "http.get@1"},
                    {"id": "build", "kind": "value", "out": {"body": {"$from": "/nodes/fetch/out"}}}
                ],
                "edges": [{"from": "fetch", "to": "build"}]
            }
        })
    }

    #[test]
    fn the_editor_fixture_is_a_valid_flow_2_document() {
        // P2-A 的编辑器 fixture：JS 侧把这条线性图配出来并保存，这里证明
        // src/flow 的 load/validate/compile 接受同一份文档（跨语言往返）。
        let text = include_str!("../../tests/fixtures/editor-v4-linear.json");
        let value: Value = serde_json::from_str(text).expect("fixture json");
        let doc = parse(value).expect("editor fixture validates");
        let plan = compile::compile(&doc).expect("editor fixture compiles");
        assert_eq!(plan.order, ["fetch", "summary"]);
    }

    #[test]
    fn a_minimal_document_parses() {
        let doc = parse(valid()).expect("valid");
        assert_eq!(doc.id, "demo");
        assert!(doc.supported());
    }

    #[test]
    fn a_flow_1_document_is_rejected() {
        let mut value = valid();
        value["ir"] = json!("flow/1.9");
        let issues = parse(value).expect_err("v1");
        assert!(issues.iter().any(|issue| issue.code == "flow.ir"));
    }

    #[test]
    fn a_steps_document_without_ir_is_rejected_as_v1() {
        // v1 文档没有 `ir`：必须在 schema 之前就明确拒绝，
        // 不能报成「缺字段」那种让人以为补个字段就行的错误。
        let issues = parse(json!({
            "id": "legacy",
            "version": "1",
            "steps": [{"id": "s", "target": "svc.cap"}]
        }))
        .expect_err("v1");
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].code, "flow.ir");
        assert!(
            issues[0].detail.contains("v1 文档不再支持"),
            "{}",
            issues[0].detail
        );
    }

    #[test]
    fn a_document_without_ir_is_rejected() {
        let mut value = valid();
        value.as_object_mut().expect("object").remove("ir");
        let issues = parse(value).expect_err("no ir");
        assert!(issues.iter().any(|issue| issue.code == "flow.ir"));
    }

    #[test]
    fn join_serializes_back_into_the_form_that_parses() {
        // Join 的反序列化手写（小写字符串 + quorum 对象），序列化必须对称；
        // 否则控制面写出的文件自己读不回来。
        for (nodes, edges) in [
            (
                json!([{"id": "a", "kind": "task", "uses": "x@1", "join": "any"}]),
                json!([]),
            ),
            (
                json!([
                    {"id": "a", "kind": "task", "uses": "x@1"},
                    {"id": "b", "kind": "task", "uses": "x@1"},
                    {"id": "c", "kind": "task", "uses": "x@1", "join": {"mode": "quorum", "n": 2}}
                ]),
                json!([{"from": "a", "to": "c"}, {"from": "b", "to": "c"}]),
            ),
            (
                json!([{"id": "a", "kind": "task", "uses": "x@1"}]),
                json!([]),
            ),
        ] {
            let value = json!({
                "ir": "flow/2.0",
                "id": "demo",
                "version": "1.0.0",
                "contract": {},
                "interface": {},
                "graph": {"nodes": nodes, "edges": edges}
            });
            let doc = parse(value).expect("doc");
            let encoded = serde_json::to_value(&doc).expect("encode");
            let again = parse(encoded).expect("round trip");
            assert_eq!(again, doc);
        }
    }

    #[test]
    fn an_unknown_minor_is_rejected_until_it_is_supported() {
        let mut value = valid();
        value["ir"] = json!("flow/2.9");
        let issues = parse(value).expect_err("minor");
        assert!(issues.iter().any(|issue| issue.code == "flow.ir"));
    }

    #[test]
    fn duplicate_node_ids_are_rejected() {
        let mut value = valid();
        value["graph"]["nodes"] = json!([
            {"id": "same", "kind": "task", "uses": "http.get@1"},
            {"id": "same", "kind": "value", "out": {}}
        ]);
        value["graph"]["edges"] = json!([]);
        let issues = parse(value).expect_err("duplicate");
        assert!(issues
            .iter()
            .any(|issue| issue.code == "flow.node.duplicate"));
    }

    #[test]
    fn a_cycle_is_rejected() {
        let mut value = valid();
        value["graph"]["edges"] = json!([
            {"from": "fetch", "to": "build"},
            {"from": "build", "to": "fetch"}
        ]);
        let issues = parse(value).expect_err("cycle");
        assert!(issues.iter().any(|issue| issue.code == "flow.edge.cycle"));
    }

    #[test]
    fn uses_must_carry_an_integer_major() {
        let mut value = valid();
        value["graph"]["nodes"][0]["uses"] = json!("http.get");
        let issues = parse(value).expect_err("uses");
        assert!(issues.iter().any(|issue| issue.code == "flow.uses"));
    }

    #[test]
    fn a_recursion_node_needs_exactly_one_self_edge() {
        let mut value = valid();
        value["graph"]["nodes"].as_array_mut().unwrap().push(json!({
            "id": "again",
            "kind": "recursion",
            "mode": "iterate",
            "max": 3,
            "body": {"nodes": [], "edges": []}
        }));
        value["graph"]["edges"] = json!([
            {"from": "fetch", "to": "build"},
            {"from": "build", "to": "again"}
        ]);
        let issues = parse(value).expect_err("self edge");
        assert!(issues
            .iter()
            .any(|issue| issue.code == "flow.recursion.self_edge"));
    }

    #[test]
    fn quorum_join_is_accepted() {
        let mut value = valid();
        value["graph"]["nodes"][1]["join"] = json!({"mode": "quorum", "n": 1});
        parse(value).expect("quorum");
    }

    fn codes(value: Value) -> Vec<String> {
        parse(value)
            .expect_err("expected issues")
            .into_iter()
            .map(|issue| issue.code)
            .collect()
    }

    #[test]
    fn an_edge_to_a_missing_target_is_rejected() {
        let mut value = valid();
        value["graph"]["edges"] = json!([{"from": "fetch", "to": "ghost"}]);
        assert!(codes(value).iter().any(|code| code == "flow.edge.to"));
    }

    #[test]
    fn a_self_edge_on_a_task_is_rejected() {
        let mut value = valid();
        value["graph"]["edges"] = json!([{"from": "fetch", "to": "fetch"}]);
        assert!(codes(value).iter().any(|code| code == "flow.edge.self"));
    }

    #[test]
    fn an_empty_graph_is_rejected() {
        let mut value = valid();
        value["graph"] = json!({"nodes": [], "edges": []});
        assert!(codes(value).iter().any(|code| code == "flow.graph.empty"));
    }

    #[test]
    fn unknown_fields_are_rejected() {
        let mut value = valid();
        value["surprise"] = json!(true);
        assert!(codes(value).iter().any(|code| code == "flow.schema"));
    }

    #[test]
    fn a_value_node_needs_an_object_mapping() {
        let mut value = valid();
        value["graph"]["nodes"][1]["out"] = json!("body");
        assert!(codes(value).iter().any(|code| code == "flow.value.out"));
    }

    #[test]
    fn a_map_region_needs_over() {
        let mut value = valid();
        value["graph"]["nodes"].as_array_mut().unwrap().push(json!({
            "id": "each",
            "kind": "region",
            "mode": "map",
            "body": {"nodes": [{"id": "t", "kind": "task", "uses": "http.get@1"}], "edges": []}
        }));
        assert!(codes(value).iter().any(|code| code == "flow.region.over"));
    }

    #[test]
    fn a_human_node_needs_a_schema_object() {
        let mut value = valid();
        value["graph"]["nodes"][1] = json!({
            "id": "build",
            "kind": "human",
            "form": {"schema": true}
        });
        assert!(codes(value).iter().any(|code| code == "flow.human.form"));
    }

    #[test]
    fn a_zero_duration_wait_is_rejected() {
        let mut value = valid();
        value["graph"]["nodes"][1] = json!({
            "id": "build",
            "kind": "wait",
            "for": {"duration_ms": 0}
        });
        assert!(codes(value).iter().any(|code| code == "flow.wait.duration"));
    }

    #[test]
    fn a_schedule_trigger_needs_cron() {
        let mut value = valid();
        value["interface"] = json!({"triggers": [{"id": "nightly", "kind": "schedule"}]});
        let issues = parse(value).expect_err("missing cron");
        assert!(issues.iter().any(|issue| issue.code == "flow.trigger.cron"));
    }

    #[test]
    fn an_unknown_trigger_kind_is_rejected() {
        let mut value = valid();
        value["interface"] =
            json!({"triggers": [{"id": "nightly", "kind": "manual", "cron": "*/1 * * * * *"}]});
        assert!(codes(value).iter().any(|code| code == "flow.trigger.kind"));
    }

    #[test]
    fn a_broken_cron_is_rejected_with_the_parse_error() {
        let mut value = valid();
        value["interface"] =
            json!({"triggers": [{"id": "nightly", "kind": "schedule", "cron": "*/1 * * * *"}]});
        let issues = parse(value).expect_err("bad cron");
        let issue = issues
            .iter()
            .find(|issue| issue.code == "flow.trigger.cron")
            .expect("flow.trigger.cron");
        // detail 带解析器的原话，编辑器能直接告诉作者哪一段不对。
        assert!(issue.detail.contains("6 fields"), "{}", issue.detail);
    }

    #[test]
    fn an_interval_trigger_needs_a_positive_period() {
        let mut value = valid();
        value["interface"] = json!({"triggers": [
            {"id": "poll", "kind": "interval", "every_secs": 0},
            {"id": "with-cron", "kind": "interval", "every_secs": 5, "cron": "*/1 * * * * *"}
        ]});
        let issues = parse(value).expect_err("invalid intervals");
        assert_eq!(
            issues
                .iter()
                .filter(|issue| issue.code == "flow.trigger.interval")
                .count(),
            2
        );
    }

    #[test]
    fn an_interval_trigger_is_valid() {
        let mut value = valid();
        value["interface"] =
            json!({"triggers": [{"id": "poll", "kind": "interval", "every_secs": 5}]});
        assert!(parse(value).is_ok());
    }

    #[test]
    fn a_trigger_with_an_iana_time_zone_is_rejected() {
        let mut value = valid();
        value["interface"] = json!({"triggers": [{
            "id": "nightly",
            "kind": "schedule",
            "cron": "0 0 2 * * *",
            "tz": "Asia/Shanghai"
        }]});
        assert!(codes(value).iter().any(|code| code == "flow.trigger.cron"));
    }

    #[test]
    fn the_entry_node_must_exist() {
        let mut value = valid();
        value["interface"] = json!({"capability": {"name": "run", "entry": "ghost"}});
        assert!(codes(value).iter().any(|code| code == "flow.entry"));
    }

    #[test]
    fn the_node_budget_is_enforced() {
        let mut value = valid();
        value["contract"] = json!({"limits": {"max_nodes": 1}});
        assert!(codes(value).iter().any(|code| code == "flow.limit.nodes"));
    }

    #[test]
    fn unknown_node_fields_are_rejected_instead_of_dropped() {
        let mut value = valid();
        value["graph"]["nodes"][0]["surprise"] = json!(1);
        assert!(codes(value).iter().any(|code| code == "flow.schema"));
    }

    #[test]
    fn ids_are_unique_across_region_bodies() {
        let mut value = valid();
        value["graph"]["nodes"].as_array_mut().unwrap().push(json!({
            "id": "each",
            "kind": "region",
            "mode": "sequence",
            "body": {"nodes": [{"id": "fetch", "kind": "task", "uses": "http.get@1"}], "edges": []}
        }));
        assert!(codes(value)
            .iter()
            .any(|code| code == "flow.node.duplicate"));
    }

    #[test]
    fn iterate_recursion_needs_max() {
        let mut value = valid();
        value["graph"]["nodes"].as_array_mut().unwrap().push(json!({
            "id": "again",
            "kind": "recursion",
            "mode": "iterate",
            "until": {"$eq": [1, 1]},
            "body": {"nodes": [], "edges": []}
        }));
        value["graph"]["edges"] = json!([
            {"from": "fetch", "to": "build"},
            {"from": "build", "to": "again"},
            {"from": "again", "to": "again"}
        ]);
        assert!(codes(value)
            .iter()
            .any(|code| code == "flow.recursion.bound"));
    }

    #[test]
    fn iterate_rejects_recurse_fields() {
        let mut value = valid();
        value["graph"]["nodes"].as_array_mut().unwrap().push(json!({
            "id": "again",
            "kind": "recursion",
            "mode": "iterate",
            "max": 3,
            "until": {"$eq": [1, 1]},
            "combine": {"$add": [1, 2]},
            "body": {"nodes": [], "edges": []}
        }));
        value["graph"]["edges"] = json!([
            {"from": "fetch", "to": "build"},
            {"from": "build", "to": "again"},
            {"from": "again", "to": "again"}
        ]);
        assert!(codes(value)
            .iter()
            .any(|code| code == "flow.recursion.shape"));
    }

    #[test]
    fn a_self_edge_must_be_a_success_edge() {
        let mut value = valid();
        value["graph"]["nodes"].as_array_mut().unwrap().push(json!({
            "id": "again",
            "kind": "recursion",
            "mode": "iterate",
            "max": 3,
            "until": {"$eq": [1, 1]},
            "body": {"nodes": [], "edges": []}
        }));
        value["graph"]["edges"] = json!([
            {"from": "fetch", "to": "build"},
            {"from": "build", "to": "again"},
            {"from": "again", "to": "again", "on": "failure"}
        ]);
        assert!(codes(value)
            .iter()
            .any(|code| code == "flow.recursion.self_edge"));
    }

    #[test]
    fn iterate_termination_is_written_once() {
        let mut value = valid();
        value["graph"]["nodes"].as_array_mut().unwrap().push(json!({
            "id": "again",
            "kind": "recursion",
            "mode": "iterate",
            "max": 3,
            "until": {"$eq": [1, 1]},
            "body": {"nodes": [], "edges": []}
        }));
        value["graph"]["edges"] = json!([
            {"from": "fetch", "to": "build"},
            {"from": "build", "to": "again"},
            {"from": "again", "to": "again", "when": {"$eq": [1, 1]}}
        ]);
        assert!(codes(value)
            .iter()
            .any(|code| code == "flow.recursion.termination"));
    }

    #[test]
    fn recurse_requires_max_depth() {
        let mut value = valid();
        value["graph"]["nodes"].as_array_mut().unwrap().push(json!({
            "id": "again",
            "kind": "recursion",
            "mode": "recurse",
            "base": {"$eq": [1, 1]},
            "base_out": {"$from": "/input/x"},
            "next": {"x": 1},
            "combine": {"$add": [1, 2]},
            "measure": {"$from": "/input/x"},
            "body": {"nodes": [], "edges": []}
        }));
        value["graph"]["edges"] = json!([
            {"from": "fetch", "to": "build"},
            {"from": "build", "to": "again"},
            {"from": "again", "to": "again"}
        ]);
        assert!(codes(value)
            .iter()
            .any(|code| code == "flow.recursion.shape"));
    }

    #[test]
    fn contract_recursion_requires_measure() {
        let mut value = valid();
        value["contract"]["recursion"] = json!({"group": "g"});
        assert!(codes(value)
            .iter()
            .any(|code| code == "flow.recursion.contract"));
    }

    #[test]
    fn contract_recursion_bounds_are_checked() {
        let mut value = valid();
        value["contract"]["recursion"] = json!({
            "measure": {"$from": "/input/x"},
            "max_depth": 0,
            "max_calls": 0
        });
        let issues = codes(value);
        assert_eq!(
            issues
                .iter()
                .filter(|code| *code == "flow.recursion.contract")
                .count(),
            2
        );
    }

    #[test]
    fn recurse_needs_its_frame_fields() {
        let mut value = valid();
        value["graph"]["nodes"].as_array_mut().unwrap().push(json!({
            "id": "again",
            "kind": "recursion",
            "mode": "recurse",
            "body": {"nodes": [{"id": "t", "kind": "task", "uses": "http.get@1"}], "edges": []}
        }));
        value["graph"]["edges"] = json!([
            {"from": "fetch", "to": "build"},
            {"from": "build", "to": "again"},
            {"from": "again", "to": "again"}
        ]);
        let issues = codes(value);
        assert!(issues.iter().any(|code| code == "flow.recursion.shape"));
    }

    #[test]
    fn a_zero_timeout_is_rejected() {
        let mut value = valid();
        value["graph"]["nodes"][0]["policy"] = json!({"timeout_secs": 0});
        assert!(codes(value)
            .iter()
            .any(|code| code == "flow.policy.timeout"));
    }

    #[test]
    fn cache_and_stream_together_are_rejected_at_load() {
        let mut value = valid();
        value["graph"]["nodes"][0]["policy"] = json!({"cache": {}, "stream": {"mode": "collect"}});
        assert!(codes(value)
            .iter()
            .any(|code| code == "flow.policy.cache_stream"));
    }

    #[test]
    fn an_unknown_stream_field_is_rejected() {
        let mut value = valid();
        value["graph"]["nodes"][0]["policy"] = json!({"stream": {"mode": "collect", "drop": true}});
        assert!(codes(value).iter().any(|code| code == "flow.policy.stream"));
    }

    #[test]
    fn a_subflow_cache_is_rejected() {
        let mut value = valid();
        value["graph"]["nodes"].as_array_mut().unwrap().push(json!({
            "id": "call",
            "kind": "subflow",
            "flow": "other",
            "policy": {"cache": {"ttl_ms": 1000}}
        }));
        value["graph"]["edges"]
            .as_array_mut()
            .unwrap()
            .push(json!({"from": "build", "to": "call"}));
        assert!(codes(value).iter().any(|code| code == "flow.subflow.cache"));
    }

    #[test]
    fn subflow_timeout_and_attempts_must_be_positive() {
        let mut value = valid();
        value["graph"]["nodes"].as_array_mut().unwrap().push(json!({
            "id": "call",
            "kind": "subflow",
            "flow": "other",
            "policy": {"timeout_secs": 0, "retry": {"attempts": 0}}
        }));
        value["graph"]["edges"]
            .as_array_mut()
            .unwrap()
            .push(json!({"from": "build", "to": "call"}));
        assert_eq!(
            codes(value)
                .iter()
                .filter(|code| *code == "flow.subflow.policy")
                .count(),
            2
        );
    }
}
