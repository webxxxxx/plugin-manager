//! 插件配置的 schema：字段元数据、格式声明与值校验；解析不了就回退原文，不替代 configCheck。

use std::collections::BTreeSet;

use serde::Serialize;
use serde_json::{Map, Value};

use crate::kernel::failure::{Problem, ProblemError};
use crate::manage::model::manifest::{FileData, Manifest};

pub const MAX_SCHEMA_BYTES: usize = 64 * 1024; // 字段清单不需要跟着配置变大。
pub const MAX_FIELDS: usize = 256;
pub const MAX_OPTIONS: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ConfigFormat {
    Json,
    Ini,
    Yaml,
    Text,
    Toml,
}

impl ConfigFormat {
    pub fn parse(text: &str) -> Option<ConfigFormat> {
        match text {
            "json" => Some(ConfigFormat::Json),
            "ini" => Some(ConfigFormat::Ini),
            "yaml" | "yml" => Some(ConfigFormat::Yaml),
            "text" => Some(ConfigFormat::Text),
            "toml" => Some(ConfigFormat::Toml),
            _ => None,
        }
    }

    #[cfg_attr(not(feature = "http"), allow(dead_code))]
    pub fn code(self) -> &'static str {
        match self {
            ConfigFormat::Json => "json",
            ConfigFormat::Ini => "ini",
            ConfigFormat::Yaml => "yaml",
            ConfigFormat::Text => "text",
            ConfigFormat::Toml => "toml",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FieldType {
    String,
    Text,
    Bool,
    Enum,
    Multi,
    Integer,
    Number,
}

impl FieldType {
    pub fn parse(text: &str) -> Option<FieldType> {
        match text {
            "string" => Some(FieldType::String),
            "text" => Some(FieldType::Text),
            "bool" => Some(FieldType::Bool),
            "enum" => Some(FieldType::Enum),
            "multi" => Some(FieldType::Multi),
            "integer" => Some(FieldType::Integer),
            "number" => Some(FieldType::Number),
            _ => None,
        }
    }

    pub fn code(self) -> &'static str {
        match self {
            FieldType::String => "string",
            FieldType::Text => "text",
            FieldType::Bool => "bool",
            FieldType::Enum => "enum",
            FieldType::Multi => "multi",
            FieldType::Integer => "integer",
            FieldType::Number => "number",
        }
    }

    fn accepts_options(self) -> bool {
        matches!(self, FieldType::Enum | FieldType::Multi)
    }

    fn numeric(self) -> bool {
        matches!(self, FieldType::Integer | FieldType::Number)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ConfigOption {
    pub value: String,
    pub label: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigField {
    pub key: String,
    pub label: String,
    #[serde(rename = "type")]
    pub kind: FieldType,
    pub required: bool,
    pub editable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<Value>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<ConfigOption>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub secret: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub placeholder: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_length: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub separator: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ConfigSchema {
    pub schema: u32,
    pub format: ConfigFormat,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub fields: Vec<ConfigField>,
}

impl ConfigSchema {
    #[cfg_attr(not(feature = "http"), allow(dead_code))]
    pub fn field(&self, key: &str) -> Option<&ConfigField> {
        self.fields.iter().find(|field| field.key == key)
    }

    /// The field a submitted key names, including the typo case: the caller
    /// needs to answer 400 for a key the schema does not know.
    #[cfg_attr(not(feature = "http"), allow(dead_code))]
    pub fn known_field(&self, key: &str) -> Option<&ConfigField> {
        self.field(key)
    }
}

/// Resolve the schema a package carries.
///
/// Explicit `configSchema` wins. Otherwise the sidecar convention is
/// `<config>.schema.json`, then `config.schema.json`. The predicate is supplied
/// by the caller so install-time validation and the installed layout agree.
pub fn schema_path(manifest: &Manifest, has_file: impl Fn(&str) -> bool) -> Option<String> {
    if let Some(path) = &manifest.config_schema {
        return Some(path.clone());
    }
    let config = manifest.config.as_deref().unwrap_or("config/config");
    let sidecar = format!("{}.schema.json", config);
    if has_file(&sidecar) {
        return Some(sidecar);
    }
    if has_file("config.schema.json") {
        return Some("config.schema.json".to_string());
    }
    None
}

/// Validate the schema bytes an installer just verified. Kept here so the
/// streamed and in-memory install paths cannot disagree about what a valid
/// schema is.
pub fn validate_schema_bytes(path: &str, bytes: &[u8]) -> Result<(), ProblemError> {
    if bytes.len() > MAX_SCHEMA_BYTES {
        return Err(Problem::Invalid.error(format!("config schema is too large: {}", path)));
    }
    parse_schema(bytes)
        .map(|_| ())
        .map_err(|error| Problem::Invalid.error(format!("config schema {}: {}", path, error)))
}

pub fn validate_packaged(manifest: &Manifest, files: &[FileData]) -> Result<(), ProblemError> {
    let Some(path) = schema_path(manifest, |candidate| {
        files.iter().any(|file| file.path == candidate)
    }) else {
        return Ok(());
    };
    let file = files.iter().find(|file| file.path == path).ok_or_else(|| {
        Problem::Invalid.error(format!("config schema is not in files[]: {}", path))
    })?;
    validate_schema_bytes(&path, &file.data)
}

/// Parse and validate one schema document. Errors are human-facing because the
/// same text reaches the plugin author at bundle/install time.
pub fn parse_schema(bytes: &[u8]) -> Result<ConfigSchema, String> {
    if bytes.len() > MAX_SCHEMA_BYTES {
        return Err(format!(
            "config schema exceeds {} KiB",
            MAX_SCHEMA_BYTES / 1024
        ));
    }
    let text = std::str::from_utf8(bytes).map_err(|_| "config schema is not UTF-8".to_string())?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let value: Value = serde_json::from_str(text)
        .map_err(|error| format!("config schema is not JSON: {error}"))?;
    let object = value
        .as_object()
        .ok_or_else(|| "config schema must be a JSON object".to_string())?;

    let schema = match object.get("schema") {
        None => 1,
        Some(value) => value
            .as_u64()
            .filter(|version| *version == 1)
            .ok_or_else(|| "config schema version must be 1".to_string())?
            as u32,
    };
    let format_text = required_string(object, "format", "schema", 32)?;
    let format = ConfigFormat::parse(&format_text).ok_or_else(|| {
        format!(
            "config schema format must be json, ini, yaml, text or toml, got {:?}",
            format_text
        )
    })?;
    let title = optional_string(object, "title", "schema", 128)?;
    let fields_value = match object.get("fields") {
        None => Vec::new(),
        Some(Value::Array(items)) => items.clone(),
        Some(_) => return Err("config schema fields must be an array".to_string()),
    };
    if fields_value.len() > MAX_FIELDS {
        return Err(format!("config schema has more than {MAX_FIELDS} fields"));
    }
    let mut seen = BTreeSet::new();
    let mut fields = Vec::with_capacity(fields_value.len());
    for (index, item) in fields_value.iter().enumerate() {
        let field = parse_field(item, index, format, &mut seen)?;
        fields.push(field);
    }
    Ok(ConfigSchema {
        schema,
        format,
        title,
        fields,
    })
}

fn parse_field(
    value: &Value,
    index: usize,
    format: ConfigFormat,
    seen: &mut BTreeSet<String>,
) -> Result<ConfigField, String> {
    let context = format!("fields[{index}]");
    let object = value
        .as_object()
        .ok_or_else(|| format!("{context} must be an object"))?;
    let key = required_string(object, "key", &context, 128)?;
    validate_key(&key, format).map_err(|error| format!("{context}.key: {error}"))?;
    if !seen.insert(key.clone()) {
        return Err(format!("{context}.key is duplicated: {key}"));
    }
    let label = optional_string(object, "label", &context, 128)?.unwrap_or_else(|| key.clone());
    let type_text = required_string(object, "type", &context, 32)?;
    let kind = FieldType::parse(&type_text).ok_or_else(|| {
        format!(
            "{context}.type must be string, text, bool, enum, multi, integer or number, got {:?}",
            type_text
        )
    })?;
    if kind == FieldType::Text
        && matches!(
            format,
            ConfigFormat::Ini | ConfigFormat::Text | ConfigFormat::Toml
        )
    {
        return Err(format!(
            "{context}.type=text needs format json or yaml; {format:?} stores one value per line"
        ));
    }
    let required = optional_bool(object, "required", &context)?.unwrap_or(false);
    let editable = optional_bool(object, "editable", &context)?.unwrap_or(true);
    let description = optional_string(object, "description", &context, 4096)?;
    let group = optional_string(object, "group", &context, 128)?;
    let secret = optional_bool(object, "secret", &context)?.unwrap_or(false);
    if secret && !matches!(kind, FieldType::String | FieldType::Text) {
        return Err(format!(
            "{context}.secret is only valid for string and text fields"
        ));
    }
    let placeholder = optional_string(object, "placeholder", &context, 1024)?;
    let options = parse_options(object, &context, kind)?;

    let min = optional_number(object, "min", &context)?;
    let max = optional_number(object, "max", &context)?;
    if (min.is_some() || max.is_some()) && !kind.numeric() {
        return Err(format!(
            "{context}.min/max are only valid for integer and number fields"
        ));
    }
    if let (Some(min), Some(max)) = (min, max) {
        if min > max {
            return Err(format!("{context}.min must not exceed max"));
        }
    }
    let max_length = optional_usize(object, "maxLength", &context)?;
    if let Some(max_length) = max_length {
        if !matches!(kind, FieldType::String | FieldType::Text) {
            return Err(format!(
                "{context}.maxLength is only valid for string and text fields"
            ));
        }
        if max_length == 0 || max_length > 1024 * 1024 {
            return Err(format!("{context}.maxLength must be between 1 and 1048576"));
        }
    }
    let separator = optional_string(object, "separator", &context, 8)?;
    if let Some(separator) = &separator {
        if kind != FieldType::Multi {
            return Err(format!(
                "{context}.separator is only valid for multi fields"
            ));
        }
        if separator.is_empty()
            || separator
                .chars()
                .any(|character| character == '\n' || character == '\r' || character == '\0')
        {
            return Err(format!(
                "{context}.separator must be a single-line separator"
            ));
        }
    }

    let mut field = ConfigField {
        key,
        label,
        kind,
        required,
        editable,
        default: None,
        options,
        description,
        group,
        secret,
        placeholder,
        min,
        max,
        max_length,
        separator: (kind == FieldType::Multi).then(|| separator.unwrap_or_else(|| ",".to_string())),
    };
    if let Some(default) = object.get("default") {
        let normalized = normalize_value(&field, Some(default))
            .map_err(|error| format!("{context}.default: {error}"))?;
        field.default = normalized;
    }
    Ok(field)
}

fn parse_options(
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

fn validate_key(key: &str, format: ConfigFormat) -> Result<(), String> {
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

/// Normalize one submitted/read value. `None` and `null` both mean "not set".
pub fn normalize_value(
    field: &ConfigField,
    value: Option<&Value>,
) -> Result<Option<Value>, String> {
    let Some(value) = value else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    match field.kind {
        FieldType::String | FieldType::Text => {
            let text = value
                .as_str()
                .ok_or_else(|| format!("{} must be a string", field.key))?;
            if text.contains('\0') {
                return Err(format!("{} must not contain NUL", field.key));
            }
            if field.kind == FieldType::String && text.contains(['\n', '\r']) {
                return Err(format!("{} must be a single line", field.key));
            }
            if let Some(max) = field.max_length {
                if text.chars().count() > max {
                    return Err(format!("{} must be at most {} characters", field.key, max));
                }
            }
            Ok(Some(Value::String(text.to_string())))
        }
        FieldType::Bool => {
            let parsed = match value {
                Value::Bool(inner) => *inner,
                Value::String(text) => parse_bool(text)
                    .ok_or_else(|| format!("{} must be true or false", field.key))?,
                _ => return Err(format!("{} must be a boolean", field.key)),
            };
            Ok(Some(Value::Bool(parsed)))
        }
        FieldType::Integer => {
            let parsed = match value {
                Value::Number(number) => number
                    .as_i64()
                    .or_else(|| number.as_u64().and_then(|inner| i64::try_from(inner).ok()))
                    .ok_or_else(|| format!("{} must be an integer", field.key))?,
                Value::String(text) => text
                    .trim()
                    .parse::<i64>()
                    .map_err(|_| format!("{} must be an integer", field.key))?,
                _ => return Err(format!("{} must be an integer", field.key)),
            };
            check_numeric_range(field, parsed as f64)?;
            Ok(Some(Value::Number(parsed.into())))
        }
        FieldType::Number => {
            let parsed = match value {
                Value::Number(number) => number
                    .as_f64()
                    .ok_or_else(|| format!("{} must be a number", field.key))?,
                Value::String(text) => text
                    .trim()
                    .parse::<f64>()
                    .map_err(|_| format!("{} must be a number", field.key))?,
                _ => return Err(format!("{} must be a number", field.key)),
            };
            if !parsed.is_finite() {
                return Err(format!("{} must be a finite number", field.key));
            }
            check_numeric_range(field, parsed)?;
            let number = serde_json::Number::from_f64(parsed)
                .ok_or_else(|| format!("{} must be a finite number", field.key))?;
            Ok(Some(Value::Number(number)))
        }
        FieldType::Enum => {
            let text = value
                .as_str()
                .ok_or_else(|| format!("{} must be a string", field.key))?;
            if !field.options.iter().any(|option| option.value == text) {
                return Err(format!(
                    "{} is not one of the declared options: {}",
                    field.key, text
                ));
            }
            Ok(Some(Value::String(text.to_string())))
        }
        FieldType::Multi => {
            let items = value
                .as_array()
                .ok_or_else(|| format!("{} must be an array", field.key))?;
            let mut out = Vec::with_capacity(items.len());
            let mut seen = BTreeSet::new();
            for item in items {
                let text = item
                    .as_str()
                    .ok_or_else(|| format!("{} items must be strings", field.key))?;
                if !field.options.iter().any(|option| option.value == text) {
                    return Err(format!(
                        "{} has a value that is not one of the declared options: {}",
                        field.key, text
                    ));
                }
                if !seen.insert(text.to_string()) {
                    return Err(format!("{} lists {} more than once", field.key, text));
                }
                out.push(Value::String(text.to_string()));
            }
            Ok(Some(Value::Array(out)))
        }
    }
}

fn check_numeric_range(field: &ConfigField, value: f64) -> Result<(), String> {
    if let Some(min) = field.min {
        if value < min {
            return Err(format!("{} must be at least {}", field.key, min));
        }
    }
    if let Some(max) = field.max {
        if value > max {
            return Err(format!("{} must be at most {}", field.key, max));
        }
    }
    Ok(())
}

/// A required field is satisfied by a non-empty value. `false` and `0` are
/// valid; an empty string, empty list, `null` and absent are not.
#[cfg_attr(not(feature = "http"), allow(dead_code))]
pub fn required_satisfied(_field: &ConfigField, value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Array(items)) => !items.is_empty(),
        Some(_) => true,
    }
}

/// The effective value for requirement checks: the document's value, or the
/// schema default when the document says nothing.
#[cfg_attr(not(feature = "http"), allow(dead_code))]
pub fn effective_value<'a>(field: &'a ConfigField, value: Option<&'a Value>) -> Option<&'a Value> {
    value.or(field.default.as_ref())
}

pub fn parse_bool(text: &str) -> Option<bool> {
    match text.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "on" | "yes" => Some(true),
        "false" | "0" | "off" | "no" => Some(false),
        _ => None,
    }
}

fn required_string(
    object: &Map<String, Value>,
    key: &str,
    context: &str,
    max: usize,
) -> Result<String, String> {
    optional_string(object, key, context, max)?
        .ok_or_else(|| format!("{context}.{key} is required"))
}

fn optional_string(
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

fn optional_bool(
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

fn optional_number(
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

fn optional_usize(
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

fn is_false(value: &bool) -> bool {
    !*value
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn schema(value: Value) -> Result<ConfigSchema, String> {
        parse_schema(&serde_json::to_vec(&value).expect("json"))
    }

    #[test]
    fn parses_fields_and_accepts_string_or_object_options() {
        let parsed = schema(json!({
            "schema": 1,
            "title": "面板",
            "format": "json",
            "fields": [
                {"key": "bind", "label": "监听地址", "type": "string", "required": true, "maxLength": 64},
                {"key": "mode", "type": "enum", "options": ["a", {"value": "b", "label": "B"}]},
                {"key": "items", "type": "multi", "options": ["x", "y"], "default": ["x"]},
                {"key": "on", "type": "bool", "default": false},
                {"key": "count", "type": "integer", "min": 1, "max": 5}
            ]
        }))
        .expect("schema");
        assert_eq!(parsed.schema, 1);
        assert_eq!(parsed.format, ConfigFormat::Json);
        assert_eq!(parsed.fields.len(), 5);
        assert_eq!(parsed.fields[0].label, "监听地址");
        assert_eq!(parsed.fields[1].options[1].label, "B");
        assert_eq!(parsed.fields[2].separator.as_deref(), Some(","));
        assert_eq!(parsed.fields[3].default, Some(Value::Bool(false)));
        assert_eq!(parsed.fields[4].max, Some(5.0));
    }

    #[test]
    fn group_and_secret_are_optional_and_secret_is_limited_to_text_fields() {
        let parsed = schema(json!({
            "format": "toml",
            "fields": [
                {"key": "provider.0.token", "type": "string", "group": "服务商", "secret": true},
                {"key": "provider.0.ttl", "type": "integer", "group": "服务商"}
            ]
        }))
        .expect("schema");
        assert_eq!(parsed.format, ConfigFormat::Toml);
        assert_eq!(parsed.fields[0].group.as_deref(), Some("服务商"));
        assert!(parsed.fields[0].secret);
        assert!(!parsed.fields[1].secret);
        let error = schema(json!({
            "format": "json",
            "fields": [{"key": "flag", "type": "bool", "secret": true}]
        }))
        .expect_err("boolean secret");
        assert!(error.contains("secret is only valid"));
    }

    #[test]
    fn rejects_constructor_mistakes_before_the_console_sees_them() {
        for (format, fields, needle) in [
            (
                "ini",
                json!([{"key": "a.b.c", "type": "string"}]),
                "at most one section",
            ),
            (
                "json",
                json!([{"key": "a..b", "type": "string"}]),
                "empty segments",
            ),
            (
                "ini",
                json!([{"key": "body", "type": "text"}]),
                "needs format json or yaml",
            ),
            (
                "json",
                json!([{"key": "mode", "type": "enum"}]),
                "options is required",
            ),
            (
                "json",
                json!([
                    {"key": "same", "type": "string"},
                    {"key": "same", "type": "string"}
                ]),
                "duplicated",
            ),
            (
                "json",
                json!([{"key": "mode", "type": "enum", "options": ["a", "a"]}]),
                "duplicated",
            ),
            (
                "json",
                json!([{"key": "count", "type": "integer", "min": 5, "max": 1}]),
                "min must not exceed max",
            ),
        ] {
            let error =
                schema(json!({"format": format, "fields": fields})).expect_err("bad schema");
            assert!(error.contains(needle), "{format}: {error}");
        }
    }

    #[test]
    fn normalizes_and_checks_values_by_type() {
        let parsed = schema(json!({
            "format": "json",
            "fields": [
                {"key": "name", "type": "string", "maxLength": 4},
                {"key": "on", "type": "bool"},
                {"key": "count", "type": "integer", "min": 1, "max": 5},
                {"key": "ratio", "type": "number"},
                {"key": "mode", "type": "enum", "options": ["a", "b"]},
                {"key": "items", "type": "multi", "options": ["x", "y"]},
                {"key": "body", "type": "text"}
            ]
        }))
        .expect("schema");
        let field = |key: &str| parsed.field(key).expect("field");
        assert_eq!(
            normalize_value(field("on"), Some(&json!("yes"))),
            Ok(Some(Value::Bool(true)))
        );
        assert_eq!(
            normalize_value(field("count"), Some(&json!("3"))),
            Ok(Some(Value::Number(3.into())))
        );
        assert_eq!(
            normalize_value(field("count"), Some(&json!(6))),
            Err("count must be at most 5".to_string())
        );
        assert!(normalize_value(field("ratio"), Some(&json!("nan"))).is_err());
        assert!(normalize_value(field("name"), Some(&json!("abcde"))).is_err());
        assert!(normalize_value(field("mode"), Some(&json!("c"))).is_err());
        assert!(normalize_value(field("items"), Some(&json!(["x", "z"]))).is_err());
        assert!(normalize_value(field("items"), Some(&json!(["x", "x"]))).is_err());
        assert_eq!(
            normalize_value(field("body"), Some(&json!("a\nb"))),
            Ok(Some(Value::String("a\nb".to_string())))
        );
        assert_eq!(normalize_value(field("name"), None), Ok(None));
        assert_eq!(normalize_value(field("name"), Some(&Value::Null)), Ok(None));
    }

    #[test]
    fn required_is_satisfied_by_false_and_zero_but_not_empty_values() {
        let parsed = schema(json!({
            "format": "json",
            "fields": [
                {"key": "on", "type": "bool", "required": true},
                {"key": "count", "type": "integer", "required": true},
                {"key": "name", "type": "string", "required": true},
                {"key": "items", "type": "multi", "options": ["x"], "required": true}
            ]
        }))
        .expect("schema");
        assert!(required_satisfied(
            parsed.field("on").unwrap(),
            Some(&Value::Bool(false))
        ));
        assert!(required_satisfied(
            parsed.field("count").unwrap(),
            Some(&Value::Number(0.into()))
        ));
        assert!(!required_satisfied(
            parsed.field("name").unwrap(),
            Some(&Value::String(String::new()))
        ));
        assert!(!required_satisfied(
            parsed.field("items").unwrap(),
            Some(&Value::Array(Vec::new()))
        ));
        assert!(!required_satisfied(parsed.field("name").unwrap(), None));
    }

    #[test]
    fn schema_path_prefers_explicit_then_sidecar_then_root() {
        let manifest = manifest_with(None, None);
        assert_eq!(
            schema_path(&manifest, |_| true),
            Some("config/config.schema.json".to_string())
        );
        assert_eq!(
            schema_path(&manifest, |path| path == "config.schema.json"),
            Some("config.schema.json".to_string())
        );
        let explicit = manifest_with(Some("meta/form.json"), None);
        assert_eq!(
            schema_path(&explicit, |_| false),
            Some("meta/form.json".to_string())
        );
        let custom = manifest_with(None, Some("config/panel.json"));
        assert_eq!(
            schema_path(&custom, |path| path == "config/panel.json.schema.json"),
            Some("config/panel.json.schema.json".to_string())
        );
    }

    fn manifest_with(schema: Option<&str>, config: Option<&str>) -> Manifest {
        let mut value = json!({
            "schema": 1,
            "id": "demo",
            "name": "Demo",
            "version": "1.0.0",
            "desc": "demo",
            "platform": crate::platform::target(),
            "protocol": 1,
            "exec": {"path": "payload/bin/demo"},
            "files": [
                {"path": "payload/bin/demo", "size": 1, "sha256": "00", "mode": 493},
                {"path": "config/config", "size": 1, "sha256": "00", "mode": 420}
            ]
        });
        if let Some(schema) = schema {
            value["configSchema"] = Value::String(schema.to_string());
        }
        if let Some(config) = config {
            value["config"] = Value::String(config.to_string());
        }
        serde_json::from_value(value).expect("manifest")
    }
}
