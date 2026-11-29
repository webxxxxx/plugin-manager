//! schema 解析共用的取值与键校验；v1 的扁平路径和 v2 的单段键都在这里。

use serde_json::Map;

use std::collections::BTreeSet;

use serde_json::Value;

use super::{ConfigFormat, ConfigOption, FieldType, MAX_OPTIONS};

pub(super) fn required_string(
    object: &Map<String, Value>,
    key: &str,
    context: &str,
    max: usize,
) -> Result<String, String> {
    optional_string(object, key, context, max)?
        .ok_or_else(|| format!("{context}.{key} is required"))
}

pub(super) fn optional_string(
    object: &Map<String, Value>,
    key: &str,
    context: &str,
    max: usize,
) -> Result<Option<String>, String> {
    match object.get(key) {
        None => Ok(None),
        Some(Value::String(text)) => {
            if text.len() > max {
                return Err(format!("{context}.{key} is too long"));
            }
            if text.chars().any(char::is_control) {
                return Err(format!(
                    "{context}.{key} must not contain control characters"
                ));
            }
            Ok(Some(text.clone()))
        }
        Some(_) => Err(format!("{context}.{key} must be a string")),
    }
}

pub(super) fn optional_bool(
    object: &Map<String, Value>,
    key: &str,
    context: &str,
) -> Result<Option<bool>, String> {
    match object.get(key) {
        None => Ok(None),
        Some(Value::Bool(value)) => Ok(Some(*value)),
        Some(_) => Err(format!("{context}.{key} must be a boolean")),
    }
}

pub(super) fn optional_number(
    object: &Map<String, Value>,
    key: &str,
    context: &str,
) -> Result<Option<f64>, String> {
    match object.get(key) {
        None => Ok(None),
        Some(value) => value
            .as_f64()
            .filter(|number| number.is_finite())
            .map(Some)
            .ok_or_else(|| format!("{context}.{key} must be a finite number")),
    }
}

pub(super) fn optional_usize(
    object: &Map<String, Value>,
    key: &str,
    context: &str,
) -> Result<Option<usize>, String> {
    match object.get(key) {
        None => Ok(None),
        Some(value) => value
            .as_u64()
            .and_then(|number| usize::try_from(number).ok())
            .map(Some)
            .ok_or_else(|| format!("{context}.{key} must be a non-negative integer")),
    }
}

pub(super) fn is_false(value: &bool) -> bool {
    !*value
}

/// v1 的键是点路径：ini 最多两段，其余格式不允许空段。
pub(super) fn validate_key(key: &str, format: ConfigFormat) -> Result<(), String> {
    if key.is_empty() {
        return Err("must not be empty".to_string());
    }
    if key.chars().any(char::is_control) {
        return Err("must not contain control characters".to_string());
    }
    match format {
        ConfigFormat::Ini => {
            if key.matches('.').count() > 1 {
                return Err("INI keys address at most one section: section.key".to_string());
            }
            if let Some((section, option)) = key.split_once('.') {
                if section.is_empty() || option.is_empty() {
                    return Err("section and option must both be non-empty".to_string());
                }
                if section.contains(['[', ']']) || option.contains(['[', ']']) {
                    return Err("section names must not contain brackets".to_string());
                }
            }
        }
        ConfigFormat::Json | ConfigFormat::Toml | ConfigFormat::Yaml => {
            if key.split('.').any(str::is_empty) {
                return Err("paths must not have empty segments".to_string());
            }
        }
        ConfigFormat::Text => {}
    }
    Ok(())
}

/// v2 的键是单段名；嵌套由结构表达，点号和数字下标都不再出现在键里。
pub(super) fn validate_node_key(key: &str) -> Result<(), String> {
    if key.is_empty() {
        return Err("must not be empty".to_string());
    }
    if key.len() > 64 {
        return Err("must not exceed 64 bytes".to_string());
    }
    if !key
        .chars()
        .all(|character| character.is_ascii_alphanumeric() || character == '_' || character == '-')
    {
        return Err(format!(
            "must be a single segment of ASCII letters, digits, '_' or '-', got {key:?}"
        ));
    }
    Ok(())
}

pub(super) fn parse_options(
    object: &Map<String, Value>,
    context: &str,
    kind: FieldType,
) -> Result<Vec<ConfigOption>, String> {
    let Some(value) = object.get("options") else {
        if kind.accepts_options() {
            return Err(format!(
                "{context}.options is required for {} fields",
                kind.code()
            ));
        }
        return Ok(Vec::new());
    };
    if !kind.accepts_options() {
        return Err(format!(
            "{context}.options is only valid for enum and multi fields"
        ));
    }
    let items = value
        .as_array()
        .ok_or_else(|| format!("{context}.options must be an array"))?;
    if items.is_empty() || items.len() > MAX_OPTIONS {
        return Err(format!(
            "{context}.options must hold between 1 and {MAX_OPTIONS} items"
        ));
    }
    let mut options = Vec::with_capacity(items.len());
    let mut seen = BTreeSet::new();
    for (index, item) in items.iter().enumerate() {
        let option_context = format!("{context}.options[{index}]");
        let (value, label) = match item {
            Value::String(text) if !text.is_empty() && text.len() <= 128 => {
                (text.clone(), text.clone())
            }
            Value::Object(entry) => {
                let value = required_string(entry, "value", &option_context, 128)?;
                let label = optional_string(entry, "label", &option_context, 128)?
                    .unwrap_or_else(|| value.clone());
                (value, label)
            }
            _ => {
                return Err(format!(
                    "{option_context} must be a non-empty string or an object with value/label"
                ))
            }
        };
        if value.is_empty() {
            return Err(format!("{option_context}.value must not be empty"));
        }
        if value.chars().any(char::is_control) || label.chars().any(char::is_control) {
            return Err(format!(
                "{option_context} must not contain control characters"
            ));
        }
        if !seen.insert(value.clone()) {
            return Err(format!("{option_context}.value is duplicated: {value}"));
        }
        options.push(ConfigOption { value, label });
    }
    Ok(options)
}
