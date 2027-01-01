//! 能力目录映射校验（#873）：与 `console/editor-v4/mapping.js` 同源。
//!
//! 编辑器在保存前能做到的映射检查，这里全部有一份；`code` 与 `path` 是同一个
//! 口径（`flow.mapping.*`，指针越界沿用 `flow.pointer`），离线回退与在线校验
//! 才能互相替换。规则清单：
//!
//! - 算子形状：`$` 键必须整体是单键对象；未知算子、元数不对、`$if`/`$default`
//!   的操作数个数；
//! - 字面量类型 / 必填 / 未知字段 / enum：按目标 schema（能力目录或文档里
//!   声明的 `until` 布尔 schema）；
//! - JSON Pointer：根与可见域跟引擎的求值作用域一致（`/input /params /const
//!   /nodes /reply /item /index /state /frame /result /child`）；`/reply` 只在
//!   有回复的作用域（task/human/subflow 的 out），`/frame` 在 recursion 的
//!   控制映射与 body，`/state` 在 loop region，`/item`/`/index` 在 map region，
//!   `/result` 在 recursion 的 out，`/child` 在 combine；
//! - `/nodes/<id>` 的可见性：本图 + 祖先图 + 当前节点的 body，别把兄弟分支的
//!   节点当可见（与 `validate.js` 的 `flow.pointer` 同口径）。
//!
//! 后端仍是权威：daemon 用真实 registry 构造 `Capabilities`；没有能力目录的
//! 路径（单测、CLI）退化为只查文档自声明 schema 能覆盖的部分。

use std::collections::BTreeSet;

use serde_json::{json, Map, Value};

use crate::flow::catalog::CapabilityCatalog;
use crate::flow::doc::{FlowDoc, Graph, Node, RecursionNode};

use super::Issue;

mod expr;
mod schema;

use expr::{infer, validate_value};
use schema::{compatible, literal_schema};

/// 表达式可用的路径根；与 `src/flow/expr.rs::resolve` 的求值作用域一致。
pub(super) const ROOTS: [&str; 12] = [
    "input", "params", "const", "nodes", "reply", "item", "index", "state", "frame", "result",
    "child", "run_id",
];

pub(super) fn issue(path: &str, code: &str, detail: impl Into<String>) -> Issue {
    Issue::new(path, code, detail)
}

pub(super) fn join_path(path: &str, segment: &str) -> String {
    if segment.is_empty() {
        path.to_string()
    } else if path.is_empty() {
        segment.to_string()
    } else {
        format!("{path}/{segment}")
    }
}

pub(super) fn boolean_schema() -> Value {
    json!({ "type": "boolean" })
}

/// 当前映射额外可见的路径根。缺省（`None`）表示该根不在此作用域。
#[derive(Clone, Copy, Default)]
pub(super) struct Vars<'a> {
    pub reply: Option<&'a Value>,
    pub item: Option<&'a Value>,
    pub index: Option<&'a Value>,
    pub state: Option<&'a Value>,
    pub frame: Option<&'a Value>,
    pub result: Option<&'a Value>,
    pub child: Option<&'a Value>,
}

pub(super) struct Env<'a> {
    roots: &'a Roots,
    node_ids: &'a BTreeSet<String>,
    capabilities: &'a dyn CapabilityCatalog,
    vars: Vars<'a>,
}

impl<'a> Env<'a> {
    fn with_vars<'b>(&'b self, vars: Vars<'b>) -> Env<'b> {
        Env {
            roots: self.roots,
            node_ids: self.node_ids,
            capabilities: self.capabilities,
            vars,
        }
    }
}

pub(super) struct Inferred {
    pub type_name: String,
    pub issues: Vec<Issue>,
}

// ---- 文档遍历 -----------------------------------------------------------

struct Roots {
    input: Value,
    params: Value,
    constants: Value,
    nodes: Value,
}

fn object_schema(properties: Map<String, Value>) -> Value {
    json!({ "type": "object", "properties": properties })
}

fn output_schema(node: &Node, capabilities: &dyn CapabilityCatalog) -> Value {
    match node {
        Node::Task(task) => capabilities
            .schemas(&task.uses)
            .and_then(|schema| schema.output.clone())
            .unwrap_or_else(|| Value::Object(Map::new())),
        Node::Activity(activity) => capabilities
            .schemas(&activity.uses)
            .and_then(|schema| schema.output.clone())
            .unwrap_or_else(|| Value::Object(Map::new())),
        _ => Value::Object(Map::new()),
    }
}

fn all_node_ids(graph: &Graph) -> BTreeSet<String> {
    let mut ids = BTreeSet::new();
    fn walk(graph: &Graph, ids: &mut BTreeSet<String>) {
        for node in &graph.nodes {
            ids.insert(node.id().to_string());
            match node {
                Node::Region(region) => walk(&region.body, ids),
                Node::Recursion(recursion) => walk(&recursion.body, ids),
                _ => {}
            }
        }
    }
    walk(graph, &mut ids);
    ids
}

fn roots(doc: &FlowDoc, capabilities: &dyn CapabilityCatalog) -> Roots {
    let mut params = Map::new();
    for (name, param) in &doc.contract.params {
        params.insert(name.clone(), param.schema.clone());
    }
    let mut constants = Map::new();
    for (name, value) in &doc.constants {
        constants.insert(name.clone(), literal_schema(value));
    }
    let mut nodes = Map::new();
    fn walk(graph: &Graph, capabilities: &dyn CapabilityCatalog, nodes: &mut Map<String, Value>) {
        for node in &graph.nodes {
            let mut properties = Map::new();
            properties.insert("out".to_string(), output_schema(node, capabilities));
            properties.insert("error".to_string(), json!({}));
            nodes.insert(node.id().to_string(), object_schema(properties));
            match node {
                Node::Region(region) => walk(&region.body, capabilities, nodes),
                Node::Recursion(recursion) => walk(&recursion.body, capabilities, nodes),
                _ => {}
            }
        }
    }
    walk(&doc.graph, capabilities, &mut nodes);
    Roots {
        input: doc.contract.input.clone(),
        params: object_schema(params),
        constants: object_schema(constants),
        nodes: object_schema(nodes),
    }
}

/// 递归 body 的 `/frame`：`in` 的初值给具体类型（表达式按 any），`next` 新出现
/// 的键按 any；`depth`/`output`/`measure` 与引擎的 frame_object 对齐。
fn frame_value_schema(value: &Value) -> Value {
    let operator = value
        .as_object()
        .is_some_and(|map| map.keys().any(|key| key.starts_with('$')));
    if operator {
        json!({})
    } else {
        literal_schema(value)
    }
}

fn recursion_frame_schema(recursion: &RecursionNode) -> Value {
    let mut properties = Map::new();
    if let Value::Object(map) = &recursion.input {
        for (key, value) in map {
            properties.insert(key.clone(), frame_value_schema(value));
        }
    }
    if let Some(Value::Object(map)) = &recursion.next {
        for key in map.keys() {
            properties.entry(key.clone()).or_insert_with(|| json!({}));
        }
    }
    let mut outer = Map::new();
    outer.insert("input".to_string(), object_schema(properties));
    outer.insert("depth".to_string(), json!({ "type": "integer" }));
    outer.insert("output".to_string(), json!({}));
    outer.insert("measure".to_string(), json!({}));
    json!({ "type": "object", "properties": outer })
}

/// loop region 的 `/state`：首轮状态是 `region.state` 的字面量形状。
fn region_state_schema(region: &crate::flow::doc::RegionNode) -> Value {
    let mut properties = Map::new();
    if let Some(Value::Object(map)) = &region.state {
        for (key, value) in map {
            properties.insert(key.clone(), literal_schema(value));
        }
    }
    object_schema(properties)
}

fn collect_nested_ids(node: &Node, ids: &mut BTreeSet<String>) {
    let body = match node {
        Node::Region(region) => Some(&region.body),
        Node::Recursion(recursion) => Some(&recursion.body),
        _ => None,
    };
    if let Some(body) = body {
        for child in &body.nodes {
            ids.insert(child.id().to_string());
            collect_nested_ids(child, ids);
        }
    }
}

/// `/nodes/<id>` 的可见域：本图 + 祖先图 + 当前节点的 body（#872/#875）。
///
/// 只检查真正的指针位置（#887）：`$from` / `$exists` 的操作数，嵌在 `$if` /
/// `$default` 等算子分支里也算。普通字符串常量、`uses` 等即使以 `/nodes/`
/// 开头也不是指针，不能报悬空。
fn pointer_issues(
    value: &Value,
    node_path: &str,
    visible: &BTreeSet<String>,
    issues: &mut Vec<Issue>,
) {
    fn check_pointer(
        text: &str,
        node_path: &str,
        visible: &BTreeSet<String>,
        issues: &mut Vec<Issue>,
    ) {
        let Some(rest) = text.strip_prefix("/nodes/") else {
            return;
        };
        let id = rest.split('/').next().unwrap_or_default();
        if !id.is_empty() && !visible.contains(id) {
            issues.push(issue(
                node_path,
                "flow.pointer",
                format!("表达式引用不存在的节点 {id}"),
            ));
        }
    }
    fn walk(value: &Value, node_path: &str, visible: &BTreeSet<String>, issues: &mut Vec<Issue>) {
        match value {
            Value::Array(items) => {
                for item in items {
                    walk(item, node_path, visible, issues);
                }
            }
            Value::Object(map) => {
                for (key, item) in map {
                    // body 由各自的 walk_graph 负责。
                    if key == "body" {
                        continue;
                    }
                    if key == "$from" || key == "$exists" {
                        if let Some(text) = item.as_str() {
                            check_pointer(text, node_path, visible, issues);
                        }
                        continue;
                    }
                    walk(item, node_path, visible, issues);
                }
            }
            _ => {}
        }
    }
    walk(value, node_path, visible, issues);
}

fn check_mapping(
    value: &Value,
    expected: Option<&Value>,
    env: &Env,
    vars: Vars<'_>,
    path: &str,
    issues: &mut Vec<Issue>,
) {
    // 显式 null 与缺省同义：编辑器把「没填」写成 null/不写。
    if value.is_null() {
        return;
    }
    let env = env.with_vars(vars);
    issues.extend(validate_value(value, expected, &env, path));
}

fn node_mappings(node: &Node, node_path: &str, env: &Env, issues: &mut Vec<Issue>) {
    let at = |key: &str| format!("{node_path}/{key}");
    match node {
        Node::Task(task) => {
            let row = env.capabilities.schemas(&task.uses);
            let input = row.and_then(|schema| schema.input.as_ref());
            check_mapping(&task.input, input, env, env.vars, &at("in"), issues);
            let Some(output) = &task.output else {
                return;
            };
            let reply = row.and_then(|schema| schema.output.as_ref());
            let empty = Value::Object(Map::new());
            let vars = Vars {
                reply: Some(reply.unwrap_or(&empty)),
                ..env.vars
            };
            check_mapping(output, reply, env, vars, &at("out"), issues);
        }
        Node::Activity(activity) => {
            let row = env.capabilities.schemas(&activity.uses);
            let input = row.and_then(|schema| schema.input.as_ref());
            check_mapping(&activity.input, input, env, env.vars, &at("in"), issues);
            let Some(output) = &activity.output else {
                return;
            };
            let reply = row.and_then(|schema| schema.output.as_ref());
            let empty = Value::Object(Map::new());
            let vars = Vars {
                reply: Some(reply.unwrap_or(&empty)),
                ..env.vars
            };
            check_mapping(output, reply, env, vars, &at("out"), issues);
        }
        Node::Value(value) => check_mapping(&value.output, None, env, env.vars, &at("out"), issues),
        Node::Region(region) => {
            use crate::flow::doc::RegionMode;
            if let Some(over) = &region.over {
                check_mapping(over, None, env, env.vars, &at("over"), issues);
            }
            let state = region_state_schema(region);
            let loop_vars = Vars {
                state: Some(&state),
                ..env.vars
            };
            let empty_item = Value::Object(Map::new());
            let index = json!({ "type": "integer" });
            let map_vars = Vars {
                item: Some(&empty_item),
                index: Some(&index),
                ..env.vars
            };
            let until_vars = match region.mode {
                RegionMode::Loop => loop_vars,
                _ => env.vars,
            };
            if let Some(until) = &region.until {
                check_mapping(
                    until,
                    Some(&boolean_schema()),
                    env,
                    until_vars,
                    &at("until"),
                    issues,
                );
            }
            let next_vars = match region.mode {
                RegionMode::Loop => loop_vars,
                _ => env.vars,
            };
            let out_vars = match region.mode {
                RegionMode::Loop => loop_vars,
                RegionMode::Map => map_vars,
                RegionMode::Sequence | RegionMode::Parallel => env.vars,
            };
            if let Some(next) = &region.next {
                check_mapping(next, None, env, next_vars, &at("next"), issues);
            }
            if let Some(output) = &region.output {
                check_mapping(output, None, env, out_vars, &at("out"), issues);
            }
        }
        Node::Subflow(subflow) => {
            check_mapping(&subflow.input, None, env, env.vars, &at("in"), issues);
            if let Some(output) = &subflow.output {
                // subflow 的 out 读子 run 的 reply；形状由子流契约决定，按 any。
                let reply = Value::Object(Map::new());
                let vars = Vars {
                    reply: Some(&reply),
                    ..env.vars
                };
                check_mapping(output, None, env, vars, &at("out"), issues);
            }
        }
        Node::Recursion(recursion) => {
            // `in` 在进入这一轮之前求值，看到的是外层 frame；控制映射看到本节点
            // 的 frame（与引擎一致）。
            check_mapping(&recursion.input, None, env, env.vars, &at("in"), issues);
            let frame = recursion_frame_schema(recursion);
            let control = Vars {
                frame: Some(&frame),
                ..env.vars
            };
            let child = json!({ "type": "object", "properties": { "out": {} } });
            let result = Value::Object(Map::new());
            for (key, value) in [
                ("base", &recursion.base),
                ("base_out", &recursion.base_out),
                ("measure", &recursion.measure),
                ("next", &recursion.next),
            ] {
                if let Some(value) = value {
                    check_mapping(value, None, env, control, &at(key), issues);
                }
            }
            if let Some(until) = &recursion.until {
                check_mapping(
                    until,
                    Some(&boolean_schema()),
                    env,
                    control,
                    &at("until"),
                    issues,
                );
            }
            if let Some(combine) = &recursion.combine {
                let vars = Vars {
                    child: Some(&child),
                    ..control
                };
                check_mapping(combine, None, env, vars, &at("combine"), issues);
            }
            if let Some(output) = &recursion.output {
                let vars = Vars {
                    result: Some(&result),
                    ..env.vars
                };
                check_mapping(output, None, env, vars, &at("out"), issues);
            }
        }
        Node::Human(human) => {
            if let Some(output) = &human.output {
                let vars = Vars {
                    reply: Some(&human.form.schema),
                    ..env.vars
                };
                check_mapping(output, None, env, vars, &at("out"), issues);
            }
            if let Some(on_pause) = &human.on_pause {
                check_mapping(
                    &on_pause.input,
                    Some(&serde_json::json!({"type": "object"})),
                    env,
                    env.vars,
                    &at("on_pause/in"),
                    issues,
                );
            }
            for (field, expression) in &human.display {
                let field_path = if field.trim().is_empty() {
                    issues.push(Issue::new(
                        at("display"),
                        "flow.human.display",
                        "展示字段名不能为空",
                    ));
                    at("display")
                } else {
                    format!("{}/{}", at("display"), field)
                };
                check_mapping(expression, None, env, env.vars, &field_path, issues);
            }
        }
        Node::Wait(wait) => {
            if let Some(on_pause) = &wait.on_pause {
                check_mapping(
                    &on_pause.input,
                    Some(&serde_json::json!({"type": "object"})),
                    env,
                    env.vars,
                    &at("on_pause/in"),
                    issues,
                );
            }
        }
        Node::Opaque(_) => {}
    }
}

/// region body 的求值作用域：loop 看 `/state`，map 看 `/item`、`/index`。
fn walk_graph(
    graph: &Graph,
    path: &str,
    env: &Env,
    parent_scope: &BTreeSet<String>,
    issues: &mut Vec<Issue>,
) {
    let mut scope = parent_scope.clone();
    for node in &graph.nodes {
        scope.insert(node.id().to_string());
    }
    for node in &graph.nodes {
        let node_path = format!("{path}/nodes/{}", node.id());
        let mut visible = scope.clone();
        collect_nested_ids(node, &mut visible);
        if let Ok(value) = serde_json::to_value(node) {
            pointer_issues(&value, &node_path, &visible, issues);
        }
        node_mappings(node, &node_path, env, issues);
        match node {
            Node::Region(region) => {
                use crate::flow::doc::RegionMode;
                let state = region_state_schema(region);
                let empty_item = Value::Object(Map::new());
                let index = json!({ "type": "integer" });
                let vars = match region.mode {
                    RegionMode::Loop => Vars {
                        state: Some(&state),
                        ..env.vars
                    },
                    RegionMode::Map => Vars {
                        item: Some(&empty_item),
                        index: Some(&index),
                        ..env.vars
                    },
                    RegionMode::Sequence | RegionMode::Parallel => env.vars,
                };
                let body = env.with_vars(vars);
                walk_graph(
                    &region.body,
                    &format!("{node_path}/body"),
                    &body,
                    &scope,
                    issues,
                );
            }
            Node::Recursion(recursion) => {
                let frame = recursion_frame_schema(recursion);
                let vars = Vars {
                    frame: Some(&frame),
                    ..env.vars
                };
                let body = env.with_vars(vars);
                walk_graph(
                    &recursion.body,
                    &format!("{node_path}/body"),
                    &body,
                    &scope,
                    issues,
                );
            }
            _ => {}
        }
    }
    // `when` 的布尔性：非对象/非布尔由单文档规则报 `flow.edge.when @/edges`，
    // 这里只管表达式（本地 mapping.infer 的同一套规则）。self-edge 的 when 在
    // 这一轮 frame 里求值；普通边用所在图的 frame。
    for edge in &graph.edges {
        let Some(when) = &edge.when else {
            continue;
        };
        if when.is_null() || when.is_boolean() || !when.is_object() {
            continue;
        }
        let when_path = format!("{path}/edges/when");
        let self_frame = if edge.from == edge.to {
            graph
                .nodes
                .iter()
                .find(|node| node.id() == edge.from)
                .and_then(|node| match node {
                    Node::Recursion(recursion) => Some(recursion_frame_schema(recursion)),
                    _ => None,
                })
        } else {
            None
        };
        let inferred = match &self_frame {
            Some(frame) => {
                let edge_env = env.with_vars(Vars {
                    frame: Some(frame),
                    ..env.vars
                });
                infer(when, &edge_env, &when_path)
            }
            None => infer(when, env, &when_path),
        };
        issues.extend(inferred.issues);
        if !compatible(&inferred.type_name, &json!("boolean")) {
            issues.push(issue(&when_path, "flow.edge.when", "when 必须是布尔表达式"));
        }
    }
}

/// 整份文档的映射检查；由 [`super::validate`] 在单文档规则之后调用。
pub fn validate(doc: &FlowDoc, capabilities: &dyn CapabilityCatalog, issues: &mut Vec<Issue>) {
    let roots = roots(doc, capabilities);
    let node_ids = all_node_ids(&doc.graph);
    let env = Env {
        roots: &roots,
        node_ids: &node_ids,
        capabilities,
        vars: Vars::default(),
    };
    walk_graph(&doc.graph, "/graph", &env, &BTreeSet::new(), issues);
}

#[cfg(test)]
mod tests;
