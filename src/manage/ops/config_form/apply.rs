//! 表单保存：嵌套补丁 → 扁平字段/数组整组替换，校验后交给适配器写回。

use std::collections::BTreeMap;
use std::fs;

use serde_json::Value;

use super::{
    discover_counts, json, load_schema, read_values, toml_replace, write_values, yaml, FieldIssue,
    FormError,
};
use crate::kernel::failure::Problem;
use crate::manage::model::config_schema::{
    effective_value, normalize_value, required_satisfied, ConfigField, ConfigFormat, ConfigSchema,
    FieldType,
};
use crate::manage::model::layout::active_config;
use crate::manage::ops::config::replace_config;
use crate::platform::paths::Paths;

/// Apply one `{"values": {...}}` body with no pre-write guard. Test-only: the
/// production write path always passes the MCP loopback guard.
#[cfg(test)]
pub fn apply_form(paths: &Paths, id: &str, body: &[u8]) -> Result<usize, FormError> {
    apply_form_with(paths, id, body, &|_| Ok(()))
}

/// [`apply_form`] with a pre-write guard over the resulting document. The guard
/// sees the exact bytes that would be written, so a refusal leaves both the
/// active config and `config.last-good` untouched (the MCP loopback rule uses
/// this, ADR-0050).
pub fn apply_form_with(
    paths: &Paths,
    id: &str,
    body: &[u8],
    guard: &dyn Fn(&[u8]) -> Result<(), crate::kernel::failure::ProblemError>,
) -> Result<usize, FormError> {
    let schema = match load_schema(paths, id) {
        Ok(Some(schema)) => schema,
        Ok(None) => return Err(FormError::NoSchema),
        Err(error) => return Err(error),
    };
    let Some(path) = active_config(paths, id) else {
        return Err(FormError::NoConfig);
    };
    let raw = fs::read(&path)
        .map_err(|error| Problem::Internal.error(format!("read config: {}", error)))?;
    let text =
        String::from_utf8(raw).map_err(|_| bad("配置文件不是 UTF-8，不能用 schema 表单保存"))?;
    let (next, changed) = apply_form_text(&schema, &text, body)?;
    guard(next.as_bytes())?;
    replace_config(paths, id, next.as_bytes(), true)?;
    Ok(changed)
}

/// 把一份 `{"values": …}` 表单补丁应用到配置原文上，只做 schema 校验与
/// 文本改写，不落盘；组件配置 tab 与普通插件表单共用这一条写入计算。
pub fn apply_form_text(
    schema: &ConfigSchema,
    text: &str,
    body: &[u8],
) -> Result<(String, usize), FormError> {
    let value: Value = serde_json::from_slice(body)
        .map_err(|_| bad("请求体必须是 JSON：{\"values\": {\"字段\": 值}}"))?;
    let values = value
        .get("values")
        .and_then(Value::as_object)
        .ok_or_else(|| bad("请求体必须包含 values 对象"))?;

    let counts = discover_counts(schema.format, text, schema).map_err(|reason| {
        bad(&format!(
            "当前配置无法按 schema 解析，请先用原文编辑器修正：{reason}"
        ))
    })?;
    let fields = schema.expand(&counts).map_err(|reason| bad(&reason))?;
    let patch = Value::Object(values.clone());
    let legacy = values.keys().any(|key| key.contains('.'));

    let mut changes: BTreeMap<String, Option<Value>> = BTreeMap::new();
    let mut issues = Vec::new();
    let mut extras: Vec<ConfigField> = Vec::new();
    let mut replaced: Vec<String> = Vec::new();
    let mut replacements: Vec<(String, Vec<Value>, ConfigField)> = Vec::new();
    for path in schema.array_paths() {
        let Some(value) = value_at(&patch, &path) else {
            continue;
        };
        let Some(node) = schema.array_node(&path).cloned() else {
            continue;
        };
        let elements = validate_elements(&node, value, &mut issues);
        replaced.push(path.clone());
        replacements.push((path, elements, node));
    }
    if legacy {
        for (key, value) in values {
            let field = fields
                .iter()
                .find(|field| field.key == *key)
                .cloned()
                .or_else(|| schema.leaf_field(key));
            let Some(field) = field else {
                issues.push(issue(key, "unknown", "schema 里没有这个字段"));
                continue;
            };
            if under(&field.key, &replaced) {
                continue;
            }
            if !fields.iter().any(|known| known.key == field.key) {
                extras.push(field.clone());
            }
            collect_change(&field, Some(value), &mut changes, &mut issues);
        }
    } else {
        for field in &fields {
            if under(&field.key, &replaced) {
                continue;
            }
            if let Some(value) = value_at(&patch, &field.key) {
                collect_change(field, Some(value), &mut changes, &mut issues);
            }
        }
        let mut paths = Vec::new();
        patch_paths(&patch, "", &mut paths);
        for path in paths {
            if under(&path, &replaced) || under_scalar_array(&path, &fields) {
                continue;
            }
            if fields.iter().any(|field| field.key == path) {
                continue;
            }
            match schema.leaf_field(&path) {
                Some(field) => extras.push(field),
                None => issues.push(issue(&path, "unknown", "schema 里没有这个字段")),
            }
        }
    }
    let mut all_fields = fields.clone();
    for field in &extras {
        if !all_fields.iter().any(|known| known.key == field.key) {
            all_fields.push(field.clone());
        }
    }
    if !issues.is_empty() {
        return Err(FormError::BadRequest {
            message: join_issues(&issues),
            fields: issues,
        });
    }
    if changes.is_empty() && replacements.is_empty() {
        return Ok((text.to_string(), 0));
    }

    let current =
        read_values(schema.format, text, &all_fields).map_err(|reason| FormError::BadRequest {
            message: format!("当前配置无法按 schema 解析，请先用原文编辑器修正：{reason}"),
            fields: Vec::new(),
        })?;
    let mut merged = current;
    for (key, value) in &changes {
        match value {
            Some(value) => {
                merged.insert(key.clone(), value.clone());
            }
            None => {
                merged.remove(key);
            }
        }
    }
    for key in changes.keys() {
        let Some(field) = all_fields.iter().find(|field| field.key == *key) else {
            continue;
        };
        if !field.required {
            continue;
        }
        let value = effective_value(field, merged.get(key));
        if !required_satisfied(field, value) {
            issues.push(issue(
                key,
                "required",
                "必填字段不能为空（也没有可用的默认值）",
            ));
        }
    }
    if !issues.is_empty() {
        return Err(FormError::BadRequest {
            message: join_issues(&issues),
            fields: issues,
        });
    }

    let mut next = if changes.is_empty() {
        text.to_string()
    } else {
        write_values(schema.format, text, &all_fields, &changes)
            .map_err(|reason| bad(&format!("写回配置失败：{reason}")))?
    };
    for (path, elements, node) in &replacements {
        next = replace_array_values(schema.format, &next, path, elements, node)
            .map_err(|reason| bad(&format!("写回配置失败：{reason}")))?;
    }
    Ok((next, changes.len() + replacements.len()))
}

fn under_scalar_array(path: &str, fields: &[ConfigField]) -> bool {
    fields.iter().any(|field| {
        let scalar_list = field.kind == FieldType::Multi
            || (field.kind == FieldType::Array
                && field
                    .items
                    .as_deref()
                    .is_some_and(|item| item.kind != FieldType::Object));
        scalar_list
            && path
                .strip_prefix(&field.key)
                .is_some_and(|rest| rest.starts_with('.'))
    })
}

fn under(path: &str, roots: &[String]) -> bool {
    roots.iter().any(|root| {
        path == root
            || path
                .strip_prefix(root)
                .is_some_and(|rest| rest.starts_with('.'))
    })
}

fn validate_elements(
    field: &ConfigField,
    value: &Value,
    issues: &mut Vec<FieldIssue>,
) -> Vec<Value> {
    let Some(array) = value.as_array() else {
        issues.push(issue(&field.key, "type", "必须是数组"));
        return Vec::new();
    };
    validate_array(field, array, &field.key, issues)
}

fn validate_array(
    field: &ConfigField,
    array: &[Value],
    prefix: &str,
    issues: &mut Vec<FieldIssue>,
) -> Vec<Value> {
    let Some(items) = field.items.as_deref() else {
        issues.push(issue(prefix, "schema", "数组缺少 items 模板"));
        return Vec::new();
    };
    if let Some(max) = field.max_items {
        if array.len() > max {
            issues.push(issue(prefix, "maxItems", &format!("最多只能有 {max} 项")));
        }
    }
    let mut out = Vec::new();
    for (index, element) in array.iter().enumerate() {
        let element_path = format!("{prefix}.{index}");
        let Some(object) = element.as_object() else {
            issues.push(issue(&element_path, "type", "数组元素必须是对象"));
            continue;
        };
        let normalized = validate_object(&items.fields, object, &element_path, issues);
        if normalized.is_empty() {
            continue;
        }
        out.push(Value::Object(normalized));
    }
    if let Some(min) = field.min_items {
        if out.len() < min {
            issues.push(issue(prefix, "minItems", &format!("至少需要 {min} 项")));
        }
    }
    out
}

fn validate_object(
    fields: &[ConfigField],
    object: &serde_json::Map<String, Value>,
    prefix: &str,
    issues: &mut Vec<FieldIssue>,
) -> serde_json::Map<String, Value> {
    let mut normalized = serde_json::Map::new();
    for (key, value) in object {
        let Some(child) = fields.iter().find(|child| child.key == *key) else {
            issues.push(issue(
                &format!("{prefix}.{key}"),
                "unknown",
                "schema 里没有这个字段",
            ));
            continue;
        };
        let child_path = format!("{prefix}.{key}");
        if !child.editable {
            issues.push(issue(&child_path, "editable", "这个字段在控制台不可修改"));
            continue;
        }
        if child.kind == FieldType::Object {
            let Some(nested) = value.as_object() else {
                issues.push(issue(&child_path, "type", "必须是对象"));
                continue;
            };
            normalized.insert(
                key.clone(),
                Value::Object(validate_object(&child.fields, nested, &child_path, issues)),
            );
            continue;
        }
        let nested = child
            .items
            .as_deref()
            .is_some_and(|item| item.kind == FieldType::Object);
        if child.kind == FieldType::Array && nested {
            let Some(child_array) = value.as_array() else {
                issues.push(issue(&child_path, "type", "必须是数组"));
                continue;
            };
            normalized.insert(
                key.clone(),
                Value::Array(validate_array(child, child_array, &child_path, issues)),
            );
            continue;
        }
        match normalize_value(child, Some(value)) {
            Ok(Some(value)) => {
                normalized.insert(key.clone(), value);
            }
            Ok(None) => {}
            Err(message) => issues.push(issue(&child_path, "type", &message)),
        }
    }
    for child in fields {
        if child.required && !normalized.contains_key(&child.key) && child.default.is_none() {
            issues.push(issue(
                &format!("{prefix}.{}", child.key),
                "required",
                "必填字段不能为空（也没有可用的默认值）",
            ));
        }
    }
    normalized
}

fn replace_array_values(
    format: ConfigFormat,
    text: &str,
    path: &str,
    elements: &[Value],
    node: &ConfigField,
) -> Result<String, String> {
    match format {
        ConfigFormat::Json => json::replace_array(text, path, elements),
        ConfigFormat::Toml => toml_replace::replace_array(text, path, elements, node),
        ConfigFormat::Yaml => yaml::replace_array(text, path, elements, node),
        ConfigFormat::Ini | ConfigFormat::Text => Err("该格式不支持数组字段".to_string()),
    }
}

fn collect_change(
    field: &ConfigField,
    value: Option<&Value>,
    changes: &mut BTreeMap<String, Option<Value>>,
    issues: &mut Vec<FieldIssue>,
) {
    if !field.editable {
        issues.push(issue(&field.key, "editable", "这个字段在控制台不可修改"));
        return;
    }
    match normalize_value(field, value) {
        Ok(normalized) => {
            changes.insert(field.key.clone(), clear_empty(field, normalized));
        }
        Err(message) => issues.push(issue(&field.key, "type", &message)),
    }
}

fn value_at<'a>(value: &'a Value, path: &str) -> Option<&'a Value> {
    let mut current = value;
    for segment in path.split('.') {
        current = match segment.parse::<usize>() {
            Ok(index) => current.as_array()?.get(index)?,
            Err(_) => current.as_object()?.get(segment)?,
        };
    }
    Some(current)
}

fn patch_paths(value: &Value, prefix: &str, out: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            for (key, child) in map {
                let path = if prefix.is_empty() {
                    key.clone()
                } else {
                    format!("{prefix}.{key}")
                };
                patch_paths(child, &path, out);
            }
        }
        Value::Array(items) => {
            for (index, child) in items.iter().enumerate() {
                patch_paths(child, &format!("{prefix}.{index}"), out);
            }
        }
        _ => out.push(prefix.to_string()),
    }
}

fn clear_empty(field: &ConfigField, value: Option<Value>) -> Option<Value> {
    match value {
        Some(Value::String(text)) if text.is_empty() && field.kind != FieldType::String => None,
        Some(Value::Array(items)) if items.is_empty() => None,
        other => other,
    }
}

fn bad(message: &str) -> FormError {
    FormError::BadRequest {
        message: message.to_string(),
        fields: Vec::new(),
    }
}

fn issue(key: &str, kind: &'static str, message: &str) -> FieldIssue {
    FieldIssue {
        key: key.to_string(),
        kind,
        message: message.to_string(),
    }
}

fn join_issues(issues: &[FieldIssue]) -> String {
    issues
        .iter()
        .map(|issue| format!("{}: {}", issue.key, issue.message))
        .collect::<Vec<_>>()
        .join("；")
}
