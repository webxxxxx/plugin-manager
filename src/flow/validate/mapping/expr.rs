//! 表达式结构与类型推理（#873），与 `editor-v4/mapping.js` 的 `infer` /
//! `validate` 一一对应。
//!
//! 只做编辑器能在保存前判断的静态规则：算子形状、操作数元数、字面量类型与
//! 目标 schema 的兼容性。运行期的动态类型（集合算子的逐项类型）不猜。

use serde_json::Value;

use super::super::Issue;
use super::schema::{check_type, literal_type, pointer_schema, type_of_schema, union_type};
use super::{boolean_schema, issue, join_path, Env, Inferred};

const COMPARISONS: [&str; 6] = ["$eq", "$ne", "$lt", "$le", "$gt", "$ge"];
const LOGIC: [&str; 3] = ["$and", "$or", "$not"];
const ARITHMETIC: [&str; 5] = ["$add", "$sub", "$mul", "$div", "$mod"];
/// 集合算子只认形状：逐项类型由引擎/运行期决定，编辑器不猜，后端也不报。
const COLLECTIONS: [&str; 6] = ["$map", "$filter", "$reduce", "$flatten", "$join", "$concat"];

struct Operator<'a> {
    name: &'a str,
    arity: usize,
}

fn operator_of(value: &Value) -> Option<Operator<'_>> {
    let map = value.as_object()?;
    let name = map.keys().find(|key| key.starts_with('$'))?;
    Some(Operator {
        name: name.as_str(),
        arity: map.len(),
    })
}

fn operator_names(value: &Value) -> Vec<&str> {
    match value.as_object() {
        Some(map) => map
            .keys()
            .filter(|key| key.starts_with('$'))
            .map(String::as_str)
            .collect(),
        None => Vec::new(),
    }
}

fn has_operator_key(value: &Value) -> bool {
    value
        .as_object()
        .is_some_and(|map| map.keys().any(|key| key.starts_with('$')))
}

pub(super) fn infer(value: &Value, env: &Env, path: &str) -> Inferred {
    let Some(operator) = operator_of(value) else {
        if value.is_array() {
            return Inferred {
                type_name: "array".to_string(),
                issues: infer_syntax_only(value, env, path),
            };
        }
        if value.is_object() {
            return Inferred {
                type_name: "object".to_string(),
                issues: infer_syntax_only(value, env, path),
            };
        }
        return Inferred {
            type_name: literal_type(value),
            issues: Vec::new(),
        };
    };
    if operator.arity != 1 {
        return Inferred {
            type_name: "any".to_string(),
            issues: vec![issue(
                path,
                "flow.mapping.operator",
                format!("算子 {} 必须是单键对象", operator.name),
            )],
        };
    }
    infer_operator(operator.name, &value[operator.name], env, path)
}

/// 字面量容器里仍可能嵌表达式：只做语法/指针检查，不猜整块类型。
fn infer_syntax_only(value: &Value, env: &Env, path: &str) -> Vec<Issue> {
    let mut found = Vec::new();
    match value {
        Value::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                found.extend(infer_nested(
                    item,
                    env,
                    &join_path(path, &index.to_string()),
                ));
            }
        }
        Value::Object(map) => {
            for (key, item) in map {
                found.extend(infer_nested(item, env, &join_path(path, key)));
            }
        }
        _ => {}
    }
    found
}

fn infer_nested(value: &Value, env: &Env, path: &str) -> Vec<Issue> {
    if has_operator_key(value) {
        infer(value, env, path).issues
    } else if value.is_object() || value.is_array() {
        infer_syntax_only(value, env, path)
    } else {
        Vec::new()
    }
}

fn operand_array(operand: &Value, arity: usize, name: &str, path: &str) -> Option<Vec<Issue>> {
    match operand.as_array() {
        Some(items) if items.len() == arity => None,
        _ => Some(vec![issue(
            path,
            "flow.mapping.operator",
            format!("{name} 需要 {arity} 个操作数的数组"),
        )]),
    }
}

fn infer_operator(name: &str, operand: &Value, env: &Env, path: &str) -> Inferred {
    if COLLECTIONS.contains(&name) {
        if !operand.is_array() && name != "$flatten" {
            return Inferred {
                type_name: "any".to_string(),
                issues: vec![issue(
                    path,
                    "flow.mapping.operator",
                    format!("{name} 的操作数必须是数组"),
                )],
            };
        }
        return Inferred {
            type_name: "any".to_string(),
            issues: Vec::new(),
        };
    }
    match name {
        "$split" => {
            if let Some(issues) = operand_array(operand, 2, "$split", path) {
                return Inferred {
                    type_name: "array".to_string(),
                    issues,
                };
            }
            let items = operand.as_array().expect("arity checked");
            let mut issues = infer(&items[0], env, &join_path(path, "$split/0")).issues;
            issues.extend(infer(&items[1], env, &join_path(path, "$split/1")).issues);
            Inferred {
                type_name: "array".to_string(),
                issues,
            }
        }
        "$number" => Inferred {
            type_name: "number".to_string(),
            issues: infer(operand, env, &join_path(path, "$number")).issues,
        },
        "$from" => {
            let Some(pointer) = operand.as_str() else {
                return Inferred {
                    type_name: "any".to_string(),
                    issues: vec![issue(
                        path,
                        "flow.mapping.operator",
                        "$from 需要 JSON Pointer 字符串",
                    )],
                };
            };
            let pointer = pointer_schema(pointer, env, &join_path(path, "$from"));
            Inferred {
                type_name: type_of_schema(&pointer.schema),
                issues: pointer.issues,
            }
        }
        "$exists" => {
            let Some(pointer) = operand.as_str() else {
                return Inferred {
                    type_name: "boolean".to_string(),
                    issues: vec![issue(
                        path,
                        "flow.mapping.operator",
                        "$exists 需要 JSON Pointer 字符串",
                    )],
                };
            };
            Inferred {
                type_name: "boolean".to_string(),
                issues: pointer_schema(pointer, env, &join_path(path, "$exists")).issues,
            }
        }
        "$len" => {
            let inner = infer(operand, env, &join_path(path, "$len"));
            // 操作数是不是数组/字符串由运行期决定，静态侧只透传表达式自身问题。
            Inferred {
                type_name: "integer".to_string(),
                issues: inner.issues,
            }
        }
        "$if" => {
            if let Some(issues) = operand_array(operand, 3, "$if", path) {
                return Inferred {
                    type_name: "any".to_string(),
                    issues,
                };
            }
            let items = operand.as_array().expect("arity checked");
            let condition = infer(&items[0], env, &join_path(path, "$if/0"));
            let then_value = infer(&items[1], env, &join_path(path, "$if/1"));
            let else_value = infer(&items[2], env, &join_path(path, "$if/2"));
            let mut issues = condition.issues;
            issues.extend(check_type(
                &condition.type_name,
                &boolean_schema(),
                &join_path(path, "$if/0"),
            ));
            issues.extend(then_value.issues);
            issues.extend(else_value.issues);
            Inferred {
                type_name: union_type(&then_value.type_name, &else_value.type_name),
                issues,
            }
        }
        "$default" => {
            if let Some(issues) = operand_array(operand, 2, "$default", path) {
                return Inferred {
                    type_name: "any".to_string(),
                    issues,
                };
            }
            let items = operand.as_array().expect("arity checked");
            let primary = infer(&items[0], env, &join_path(path, "$default/0"));
            let fallback = infer(&items[1], env, &join_path(path, "$default/1"));
            let mut issues = primary.issues;
            issues.extend(fallback.issues);
            Inferred {
                type_name: union_type(&primary.type_name, &fallback.type_name),
                issues,
            }
        }
        _ if COMPARISONS.contains(&name) => {
            if let Some(issues) = operand_array(operand, 2, name, path) {
                return Inferred {
                    type_name: "boolean".to_string(),
                    issues,
                };
            }
            let items = operand.as_array().expect("arity checked");
            let left = infer(&items[0], env, &join_path(path, &format!("{name}/0")));
            let right = infer(&items[1], env, &join_path(path, &format!("{name}/1")));
            let mut issues = left.issues;
            issues.extend(right.issues);
            // 操作数的动态类型由引擎求值决定；静态侧不报「$add 需要数字」，
            // 否则会拒绝引擎允许、运行期才失败的文档。
            Inferred {
                type_name: "boolean".to_string(),
                issues,
            }
        }
        _ if LOGIC.contains(&name) => {
            // 引擎的 $and/$or/$not 都把操作数放在数组里；$not 恰好一个。
            let Some(items) = operand.as_array().filter(|items| !items.is_empty()) else {
                return Inferred {
                    type_name: "boolean".to_string(),
                    issues: vec![issue(
                        path,
                        "flow.mapping.operator",
                        format!("{name} 需要非空操作数数组"),
                    )],
                };
            };
            if name == "$not" && items.len() != 1 {
                return Inferred {
                    type_name: "boolean".to_string(),
                    issues: vec![issue(path, "flow.mapping.operator", "$not 需要一个操作数")],
                };
            }
            let mut issues = Vec::new();
            for (index, item) in items.iter().enumerate() {
                let child = join_path(path, &format!("{name}/{index}"));
                let inferred = infer(item, env, &child);
                issues.extend(inferred.issues);
                issues.extend(check_type(&inferred.type_name, &boolean_schema(), &child));
            }
            Inferred {
                type_name: "boolean".to_string(),
                issues,
            }
        }
        _ if ARITHMETIC.contains(&name) => {
            if let Some(issues) = operand_array(operand, 2, name, path) {
                return Inferred {
                    type_name: "number".to_string(),
                    issues,
                };
            }
            let items = operand.as_array().expect("arity checked");
            let mut issues = Vec::new();
            for (index, item) in items.iter().enumerate() {
                let side = infer(item, env, &join_path(path, &format!("{name}/{index}")));
                issues.extend(side.issues);
            }
            Inferred {
                type_name: "number".to_string(),
                issues,
            }
        }
        _ => Inferred {
            type_name: "any".to_string(),
            issues: vec![issue(
                path,
                "flow.mapping.operator",
                format!("不认识的算子 {name}"),
            )],
        },
    }
}

/// `$if` / `$default` 的每个值分支都要满足目标 schema：只看联合类型会把
/// 「一个分支合法、另一个分支非法」放过去。
fn branch_type(value: &Value, schema: &Value, env: &Env, path: &str, segment: &str) -> Vec<Issue> {
    let inferred = infer(value, env, &join_path(path, segment));
    check_type(&inferred.type_name, schema, &join_path(path, segment))
}

pub(super) fn validate_value(
    value: &Value,
    schema: Option<&Value>,
    env: &Env,
    path: &str,
) -> Vec<Issue> {
    let Some(schema) = schema else {
        return infer(value, env, path).issues;
    };
    if let Some(operator) = operator_of(value) {
        let inferred = infer(value, env, path);
        let mut issues = inferred.issues;
        issues.extend(check_type(&inferred.type_name, schema, path));
        if operator.arity == 1 && operator.name == "$default" {
            if let Some(items) = value.get("$default").and_then(Value::as_array) {
                if items.len() == 2 {
                    issues.extend(branch_type(&items[0], schema, env, path, "$default/0"));
                    issues.extend(branch_type(&items[1], schema, env, path, "$default/1"));
                }
            }
        }
        if operator.arity == 1 && operator.name == "$if" {
            if let Some(items) = value.get("$if").and_then(Value::as_array) {
                if items.len() == 3 {
                    issues.extend(branch_type(&items[1], schema, env, path, "$if/1"));
                    issues.extend(branch_type(&items[2], schema, env, path, "$if/2"));
                }
            }
        }
        return issues;
    }
    let names = operator_names(value);
    if !names.is_empty() {
        return vec![issue(
            path,
            "flow.mapping.operator",
            format!(
                "对象里出现 $ 键时必须整体是单键算子，收到 {}",
                names.join(", ")
            ),
        )];
    }
    let object_schema = schema.get("type").and_then(Value::as_str) == Some("object")
        || schema.get("properties").is_some();
    if object_schema {
        let Some(map) = value.as_object() else {
            return check_type(&literal_type(value), schema, path);
        };
        let mut issues = Vec::new();
        if let Some(required) = schema.get("required").and_then(Value::as_array) {
            for key in required.iter().filter_map(Value::as_str) {
                if !map.contains_key(key) {
                    issues.push(issue(
                        &join_path(path, key),
                        "flow.mapping.required",
                        format!("缺少必填字段 {key}"),
                    ));
                }
            }
        }
        let properties = schema.get("properties").and_then(Value::as_object);
        let additional_false = schema.get("additionalProperties") == Some(&Value::Bool(false));
        for (key, item) in map {
            let child = join_path(path, key);
            if let Some(prop) = properties.and_then(|properties| properties.get(key)) {
                issues.extend(validate_value(item, Some(prop), env, &child));
            } else if additional_false {
                issues.push(issue(
                    &child,
                    "flow.mapping.unknown",
                    format!("schema 不接受字段 {key}"),
                ));
            } else if item.is_object() || item.is_array() {
                issues.extend(validate_value(item, None, env, &child));
            }
        }
        return issues;
    }
    if schema.get("type").and_then(Value::as_str) == Some("array") {
        if let Some(items) = value.as_array() {
            let mut issues = Vec::new();
            for (index, item) in items.iter().enumerate() {
                issues.extend(validate_value(
                    item,
                    schema.get("items"),
                    env,
                    &join_path(path, &index.to_string()),
                ));
            }
            return issues;
        }
    }
    let scalar = infer(value, env, path);
    let mut issues = scalar.issues;
    issues.extend(check_type(&scalar.type_name, schema, path));
    if let Some(allowed) = schema.get("enum") {
        if value.is_object() || value.is_array() {
            return issues;
        }
        let permitted = allowed
            .as_array()
            .is_some_and(|list| list.iter().any(|candidate| candidate == value));
        if !permitted {
            issues.push(issue(
                path,
                "flow.mapping.enum",
                format!("只能是 {allowed}"),
            ));
        }
    }
    issues
}
