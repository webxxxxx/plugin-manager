//! 从文档里推导 wait 节点的 signal payload schema（#828，从 `mod.rs` 拆出，#900）。

use serde_json::{json, Map, Value};

use crate::flow::doc::FlowDoc;
/// 父暂停在子 run 上时的 `run.paused` 内容；子暂停变化时调用方据此比对。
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
