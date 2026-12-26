//! 映射的目标 schema 走查与 JSON Pointer 解析（#873）。
//!
//! 与 `editor-v4/mapping.js` 的 `schemaAt` / `pointerSchema` / 类型兼容判断
//! 一一对应：编辑器只实现 JSON Schema 的编辑器子集，后端也只认这一份。

use serde_json::{json, Map, Value};

use super::super::Issue;
use super::{issue, Env, ROOTS};

pub(super) fn literal_type(value: &Value) -> String {
    match value {
        Value::Null => "null".to_string(),
        Value::Bool(_) => "boolean".to_string(),
        Value::Number(number) => {
            if number.is_i64() || number.is_u64() {
                "integer".to_string()
            } else {
                "number".to_string()
            }
        }
        Value::String(_) => "string".to_string(),
        Value::Array(_) => "array".to_string(),
        Value::Object(_) => "object".to_string(),
    }
}

pub(super) fn literal_schema(value: &Value) -> Value {
    json!({ "type": literal_type(value) })
}

/// schema 的标量类型；数组型 `type` 退化成 any（与编辑器一致）。
pub(super) fn type_of_schema(schema: &Value) -> String {
    let Some(map) = schema.as_object() else {
        return "any".to_string();
    };
    match map.get("type") {
        Some(Value::String(name)) => name.clone(),
        Some(Value::Array(items)) => {
            let concrete: Vec<&str> = items
                .iter()
                .filter_map(Value::as_str)
                .filter(|name| *name != "null")
                .collect();
            match concrete.len() {
                1 => concrete[0].to_string(),
                0 => "null".to_string(),
                _ => "any".to_string(),
            }
        }
        _ => "any".to_string(),
    }
}

pub(super) fn compatible(actual: &str, expected: &Value) -> bool {
    if actual == "any" || expected == "any" {
        return true;
    }
    let names: Vec<&str> = match expected {
        Value::Array(items) => items.iter().filter_map(Value::as_str).collect(),
        Value::String(name) => vec![name.as_str()],
        _ => return false,
    };
    if names.contains(&"any") {
        return true;
    }
    if actual == "integer" && names.contains(&"number") {
        return true;
    }
    if actual == "number" && names.contains(&"integer") {
        return false;
    }
    names.contains(&actual)
}

pub(super) fn check_type(actual: &str, schema: &Value, path: &str) -> Vec<Issue> {
    let Some(map) = schema.as_object() else {
        return Vec::new();
    };
    if map.get("enum").is_some() && actual == "any" {
        return Vec::new();
    }
    let Some(expected) = map.get("type") else {
        return Vec::new();
    };
    if compatible(actual, expected) {
        return Vec::new();
    }
    vec![issue(
        path,
        "flow.mapping.type",
        format!("期望 {expected}，实际是 {actual}"),
    )]
}

pub(super) fn union_type(left: &str, right: &str) -> String {
    if left == "any" || right == "any" {
        return "any".to_string();
    }
    if left == right {
        return left.to_string();
    }
    let numeric = |name: &str| name == "integer" || name == "number";
    if numeric(left) && numeric(right) {
        return "number".to_string();
    }
    "any".to_string()
}

fn pointer_tokens(pointer: &str) -> Option<Vec<String>> {
    if !pointer.starts_with('/') {
        return None;
    }
    Some(
        pointer[1..]
            .split('/')
            .map(|token| token.replace("~1", "/").replace("~0", "~"))
            .collect(),
    )
}

pub(super) fn schema_at(root: &Value, tokens: &[String]) -> (Value, bool) {
    let mut schema = root.clone();
    for (index, token) in tokens.iter().enumerate() {
        if !schema.is_object() {
            return (Value::Object(Map::new()), false);
        }
        let branches = schema
            .get("oneOf")
            .or_else(|| schema.get("anyOf"))
            .and_then(Value::as_array)
            .filter(|branches| !branches.is_empty())
            .cloned();
        if let Some(branches) = branches {
            for branch in &branches {
                let (resolved, missing) = schema_at(branch, &tokens[index..]);
                if !missing {
                    return (resolved, false);
                }
            }
            return (Value::Object(Map::new()), false);
        }
        let properties = schema.get("properties");
        if let Some(next) = properties.and_then(|properties| properties.get(token)) {
            schema = next.clone();
            continue;
        }
        if let Some(items) = schema.get("items") {
            schema = items.clone();
            continue;
        }
        if let Some(additional) = schema.get("additionalProperties") {
            if additional.is_object() {
                schema = additional.clone();
                continue;
            }
        }
        if properties.is_some() || schema.get("additionalProperties") == Some(&Value::Bool(false)) {
            return (Value::Object(Map::new()), true);
        }
        return (Value::Object(Map::new()), false);
    }
    (schema, false)
}

pub(super) struct PointerResult {
    pub schema: Value,
    pub issues: Vec<Issue>,
}

fn out_of_scope(root: &str, path: &str) -> PointerResult {
    PointerResult {
        schema: Value::Object(Map::new()),
        issues: vec![issue(
            path,
            "flow.mapping.pointer",
            format!("/{root} 不在此映射作用域"),
        )],
    }
}

pub(super) fn pointer_schema(pointer: &str, env: &Env, path: &str) -> PointerResult {
    let tokens = match pointer_tokens(pointer) {
        Some(tokens) if !tokens.is_empty() => tokens,
        _ => {
            return PointerResult {
                schema: Value::Object(Map::new()),
                issues: vec![issue(
                    path,
                    "flow.mapping.pointer",
                    "pointer 必须以 / 开头的 JSON Pointer",
                )],
            }
        }
    };
    let root_name = tokens[0].clone();
    if !ROOTS.contains(&root_name.as_str()) {
        return PointerResult {
            schema: Value::Object(Map::new()),
            issues: vec![issue(
                path,
                "flow.mapping.pointer",
                format!("不认识的路径根 {root_name}（可用：{}）", ROOTS.join(", ")),
            )],
        };
    }
    if root_name == "nodes" {
        if tokens.len() < 3 || (tokens[2] != "out" && tokens[2] != "error") {
            return PointerResult {
                schema: Value::Object(Map::new()),
                issues: vec![issue(
                    path,
                    "flow.mapping.pointer",
                    "/nodes 只能是 /nodes/<id>/out|error/...",
                )],
            };
        }
        if !env.node_ids.contains(&tokens[1]) {
            return PointerResult {
                schema: Value::Object(Map::new()),
                issues: vec![issue(
                    path,
                    "flow.mapping.pointer",
                    format!("节点 {} 不存在", tokens[1]),
                )],
            };
        }
    }
    if root_name == "run_id" {
        if tokens.len() > 1 {
            return PointerResult {
                schema: Value::Object(Map::new()),
                issues: vec![issue(
                    path,
                    "flow.mapping.pointer",
                    "/run_id 没有子路径",
                )],
            };
        }
        return PointerResult {
            schema: serde_json::json!({"type": "string"}),
            issues: Vec::new(),
        };
    }
    let root_schema = match root_name.as_str() {
        "input" => &env.roots.input,
        "params" => &env.roots.params,
        "const" => &env.roots.constants,
        "nodes" => &env.roots.nodes,
        "reply" => match env.vars.reply {
            Some(schema) => schema,
            None => return out_of_scope(&root_name, path),
        },
        "item" => match env.vars.item {
            Some(schema) => schema,
            None => return out_of_scope(&root_name, path),
        },
        "index" => match env.vars.index {
            Some(schema) => schema,
            None => return out_of_scope(&root_name, path),
        },
        "state" => match env.vars.state {
            Some(schema) => schema,
            None => return out_of_scope(&root_name, path),
        },
        "frame" => match env.vars.frame {
            Some(schema) => schema,
            None => return out_of_scope(&root_name, path),
        },
        "result" => match env.vars.result {
            Some(schema) => schema,
            None => return out_of_scope(&root_name, path),
        },
        _ => match env.vars.child {
            Some(schema) => schema,
            None => return out_of_scope(&root_name, path),
        },
    };
    let (schema, missing) = schema_at(root_schema, &tokens[1..]);
    if missing {
        return PointerResult {
            schema: Value::Object(Map::new()),
            issues: vec![issue(
                path,
                "flow.mapping.pointer",
                format!("路径 {pointer} 在目标 schema 里不存在"),
            )],
        };
    }
    PointerResult {
        schema,
        issues: Vec::new(),
    }
}
