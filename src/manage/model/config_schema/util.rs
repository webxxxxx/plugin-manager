//! schema 解析共用的取值与键校验；v1 的扁平路径和 v2 的单段键都在这里。

use serde_json::{Map, Value};

use super::ConfigFormat;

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
        ConfigFormat::Json => {
            if key.split('.').any(str::is_empty) {
                return Err("JSON paths must not have empty segments".to_string());
            }
        }
        ConfigFormat::Toml => {
            if key.split('.').any(str::is_empty) {
                return Err("TOML paths must not have empty segments".to_string());
            }
        }
        ConfigFormat::Yaml => {
            if key.split('.').any(str::is_empty) {
                return Err("YAML paths must not have empty segments".to_string());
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
