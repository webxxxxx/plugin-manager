//! wait 节点的显式表单与 signal payload schema（#828 / #951，从 `mod.rs` 拆出，#900）。

use serde_json::{json, Map, Value};

use crate::flow::doc::{FlowDoc, HumanNode, Node, WaitFor, WaitNode};
use crate::flow::form;
use crate::flow::run::RunError;

use super::{find_node, logical_node_id, EngineError};

pub(crate) fn human_node<'a>(doc: &'a FlowDoc, id: &str) -> Result<&'a HumanNode, EngineError> {
    match find_node(doc, logical_node_id(id)) {
        Some(Node::Human(human)) => Ok(human),
        _ => Err(EngineError::Invalid(format!("节点 {id} 不是 human"))),
    }
}

pub(crate) fn wait_node<'a>(doc: &'a FlowDoc, id: &str) -> Result<&'a WaitNode, EngineError> {
    match find_node(doc, logical_node_id(id)) {
        Some(Node::Wait(wait)) => Ok(wait),
        _ => Err(EngineError::Invalid(format!("节点 {id} 不是 wait"))),
    }
}

/// run 起点防御性校验 wait 的显式表单：只有 `for.signal` 可以声明，且必须落在
/// 共享表单子集内（加载期校验已经拦过，这里守住绕过校验直接跑引擎的入口）。
pub(crate) fn check_wait(wait: &WaitNode) -> Result<(), RunError> {
    let Some(form) = &wait.form else {
        return Ok(());
    };
    if !matches!(wait.wait_for, WaitFor::Signal { .. }) {
        return Err(RunError {
            class: "invalid_schema".into(),
            detail: format!(
                "节点 {} 只有 for.signal 的 wait 可以声明 form.schema",
                wait.common.id
            ),
        });
    }
    form::supported(&form.schema).map_err(|detail| RunError {
        class: "invalid_schema".into(),
        detail: format!("节点 {} 的 form.schema：{detail}", wait.common.id),
    })
}

/// 显式 signal 表单声明后的 payload 校验；未声明时保持原行为（不校验）。
pub(crate) fn check_signal(wait: &WaitNode, payload: &Value) -> Result<(), RunError> {
    let Some(form) = &wait.form else {
        return Ok(());
    };
    form::check(&form.schema, payload)
}

/// wait 暂停时写进 `run.paused` 的表单字段：显式 `form.schema` 优先，未声明时
/// 沿用下游引用推导的 `signal_schema`。
pub(crate) fn pause_schema(
    doc: &FlowDoc,
    node: &str,
    wait: &WaitNode,
) -> (Option<Value>, Option<Value>) {
    match &wait.form {
        Some(form) => (Some(form.schema.clone()), None),
        None => (None, signal_schema(doc, node)),
    }
}

/// 从文档里所有 `/nodes/<node>/out[/<field>...]` 引用推导 wait payload 的字段树
/// （#828）：下游怎么读，控制台就渲染哪些字段。字段本身不约束类型，控制台按
/// JSON 解析输入值；没有引用时返回 `None`，控制台保留裸 JSON 输入。
pub(crate) fn signal_schema(doc: &FlowDoc, node: &str) -> Option<Value> {
    let prefix = format!("/nodes/{node}/out");
    let document = serde_json::to_value(doc).ok()?;
    let mut fields = std::collections::BTreeSet::new();
    collect_references(&document, &prefix, &mut fields);
    if fields.is_empty() {
        return None;
    }
    let paths: Vec<Vec<String>> = fields.into_iter().collect();
    Some(json!({
        "type": "object",
        "properties": build_field_tree(&paths, 0),
    }))
}

fn collect_references(
    value: &Value,
    prefix: &str,
    out: &mut std::collections::BTreeSet<Vec<String>>,
) {
    match value {
        Value::String(text) => {
            if let Some(rest) = text.strip_prefix(prefix) {
                let field: Vec<String> = rest
                    .split('/')
                    .filter(|part| !part.is_empty())
                    .map(str::to_string)
                    .collect();
                if !field.is_empty() {
                    out.insert(field);
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_references(item, prefix, out);
            }
        }
        Value::Object(map) => {
            for item in map.values() {
                collect_references(item, prefix, out);
            }
        }
        _ => {}
    }
}

fn build_field_tree(paths: &[Vec<String>], depth: usize) -> Value {
    let mut properties = Map::new();
    let mut index = 0;
    while index < paths.len() {
        let head = paths[index][depth].clone();
        let mut end = index + 1;
        while end < paths.len() && paths[end][depth] == head {
            end += 1;
        }
        let deeper: Vec<Vec<String>> = paths[index..end]
            .iter()
            .filter(|path| path.len() > depth + 1)
            .cloned()
            .collect();
        let field = if deeper.is_empty() {
            json!({})
        } else {
            json!({
                "type": "object",
                "properties": build_field_tree(&deeper, depth + 1),
            })
        };
        properties.insert(head, field);
        index = end;
    }
    Value::Object(properties)
}
