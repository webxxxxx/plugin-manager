//! 配置表单：把 schema、活动配置和四种文本格式接在一起。
//!
//! 读路径返回字段值和原文；写路径先按 schema 校验，再写回原格式，最后交给
//! 既有 [`replace_config`] 跑 `configCheck` 和原子替换。格式解析不了一律
//! `available=false` 回退原文，不尝试「尽量猜」。

mod json;
mod lines;
mod toml;
mod yaml;

use std::collections::BTreeMap;
use std::fs;

use serde_json::{json, Value};

use crate::kernel::failure::{Problem, ProblemError};
use crate::kernel::layout::{check_path, plugin_dir};
use crate::manage::model::config_schema::{
    effective_value, normalize_value, parse_schema, required_satisfied, schema_path, ConfigField,
    ConfigFormat, ConfigSchema, FieldType,
};
use crate::manage::model::layout::{active_config, current_version};
use crate::manage::ops::config::replace_config;
use crate::manage::ops::scan::read_manifest;
use crate::platform::paths::Paths;

/// schema 表单的一次读取结果。`available=false` 时 `reason` 说明为什么只能
/// 用原文编辑器，`raw` 已经带上了当前内容。
#[derive(Debug)]
pub struct FormView {
    pub available: bool,
    pub reason: Option<String>,
    pub schema: ConfigSchema,
    pub values: Value,
    pub raw: String,
}

impl FormView {
    pub fn to_json(&self) -> Value {
        json!({
            "available": self.available,
            "reason": self.reason,
            "format": self.schema.format.code(),
            "schema": self.schema,
            "values": self.values,
            "raw": self.raw,
        })
    }
}

#[derive(Debug)]
pub struct FieldIssue {
    pub key: String,
    pub kind: &'static str,
    pub message: String,
}

#[derive(Debug)]
pub enum FormError {
    /// No `config` template, or the plugin is unknown.
    NoConfig,
    /// The package carries no schema: the console falls back to raw text.
    NoSchema,
    /// The schema file exists but cannot be used.
    Schema(String),
    BadRequest {
        message: String,
        fields: Vec<FieldIssue>,
    },
    Problem(ProblemError),
}

impl From<ProblemError> for FormError {
    fn from(error: ProblemError) -> FormError {
        FormError::Problem(error)
    }
}

pub fn read_form(paths: &Paths, id: &str) -> Result<FormView, FormError> {
    let Some(path) = active_config(paths, id) else {
        return Err(FormError::NoConfig);
    };
    let raw = fs::read(&path)
        .map_err(|error| Problem::Internal.error(format!("read config: {}", error)))?;
    let text = match String::from_utf8(raw) {
        Ok(text) => text,
        Err(_) => {
            let schema = match load_schema(paths, id) {
                Ok(Some(schema)) => schema,
                Ok(None) => return Err(FormError::NoSchema),
                Err(FormError::Schema(reason)) => return Err(FormError::Schema(reason)),
                Err(error) => return Err(error),
            };
            return Ok(unavailable(
                schema,
                String::from_utf8_lossy(&fs::read(path).unwrap_or_default()).into_owned(),
                "配置文件不是 UTF-8，只能用原文编辑器",
            ));
        }
    };
    let schema = match load_schema(paths, id) {
        Ok(Some(schema)) => schema,
        Ok(None) => return Err(FormError::NoSchema),
        Err(FormError::Schema(reason)) => {
            let fallback = ConfigSchema {
                schema: 1,
                format: ConfigFormat::Text,
                title: None,
                fields: Vec::new(),
            };
            return Ok(unavailable(
                fallback,
                text,
                &format!("配置 schema 不可用：{reason}"),
            ));
        }
        Err(error) => return Err(error),
    };
    let counts = match counts_for(schema.format, &text, &schema.array_paths()) {
        Ok(counts) => counts,
        Err(reason) => return Ok(unavailable(schema, text, &reason)),
    };
    let fields = match schema.expand(&counts) {
        Ok(fields) => fields,
        Err(reason) => return Ok(unavailable(schema, text, &reason)),
    };
    match read_values(schema.format, &text, &fields) {
        Ok(values) => Ok(FormView {
            available: true,
            reason: None,
            schema,
            values: ConfigSchema::unflatten(&values),
            raw: text,
        }),
        Err(reason) => Ok(unavailable(schema, text, &reason)),
    }
}

fn unavailable(schema: ConfigSchema, raw: String, reason: &str) -> FormView {
    FormView {
        available: false,
        reason: Some(reason.to_string()),
        schema,
        values: Value::Object(Default::default()),
        raw,
    }
}

fn counts_for(
    format: ConfigFormat,
    text: &str,
    paths: &[String],
) -> Result<BTreeMap<String, usize>, String> {
    match format {
        ConfigFormat::Json => json::counts(text, paths),
        ConfigFormat::Ini | ConfigFormat::Text => lines::counts(text, paths),
        ConfigFormat::Yaml => yaml::counts(text, paths),
        ConfigFormat::Toml => toml::counts(text, paths),
    }
}

/// Apply one `{"values": {...}}` body. Returns how many keys the caller asked
/// to change; a missing key leaves the document as it was, `null` removes it.
pub fn apply_form(paths: &Paths, id: &str, body: &[u8]) -> Result<usize, FormError> {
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

    let value: Value = serde_json::from_slice(body)
        .map_err(|_| bad("请求体必须是 JSON：{\"values\": {\"字段\": 值}}"))?;
    let values = value
        .get("values")
        .and_then(Value::as_object)
        .ok_or_else(|| bad("请求体必须包含 values 对象"))?;

    let counts = counts_for(schema.format, &text, &schema.array_paths()).map_err(|reason| {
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
            if !fields.iter().any(|known| known.key == field.key) {
                extras.push(field.clone());
            }
            collect_change(&field, Some(value), &mut changes, &mut issues);
        }
    } else {
        for field in &fields {
            if let Some(value) = value_at(&patch, &field.key) {
                collect_change(field, Some(value), &mut changes, &mut issues);
            }
        }
        let mut paths = Vec::new();
        patch_paths(&patch, "", &mut paths);
        for path in paths {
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
    if changes.is_empty() {
        return Ok(0);
    }

    let current =
        read_values(schema.format, &text, &all_fields).map_err(|reason| FormError::BadRequest {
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
    for field in &all_fields {
        if !field.required {
            continue;
        }
        let value = effective_value(field, merged.get(&field.key));
        if !required_satisfied(field, value) {
            issues.push(issue(
                &field.key,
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

    let next = write_values(schema.format, &text, &all_fields, &changes)
        .map_err(|reason| bad(&format!("写回配置失败：{reason}")))?;
    replace_config(paths, id, next.as_bytes(), true)?;
    Ok(changes.len())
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

fn load_schema(paths: &Paths, id: &str) -> Result<Option<ConfigSchema>, FormError> {
    let Some(version) = current_version(paths, id) else {
        return Ok(None);
    };
    let directory = plugin_dir(paths, id).join(version);
    let manifest = read_manifest(&directory)?;
    let Some(path) = schema_path(&manifest, |candidate| directory.join(candidate).is_file()) else {
        return Ok(None);
    };
    check_path(&path).map_err(|error| FormError::Schema(error.detail().to_string()))?;
    let bytes = fs::read(directory.join(&path))
        .map_err(|error| Problem::Internal.error(format!("read config schema: {}", error)))?;
    parse_schema(&bytes).map(Some).map_err(FormError::Schema)
}

fn read_values(
    format: ConfigFormat,
    text: &str,
    fields: &[ConfigField],
) -> Result<BTreeMap<String, Value>, String> {
    let values = match format {
        ConfigFormat::Json => json::read(text, fields),
        ConfigFormat::Ini | ConfigFormat::Text => lines::read(format, text, fields),
        ConfigFormat::Yaml => yaml::read(text, fields),
        ConfigFormat::Toml => toml::read(text, fields),
    }?;
    // A select/checkbox cannot represent a value outside its options without
    // silently changing it on the next save. Refuse the form and let the raw
    // editor handle it instead.
    for field in fields {
        let Some(value) = values.get(&field.key) else {
            continue;
        };
        match field.kind {
            FieldType::Enum => {
                let text = value.as_str().unwrap_or_default();
                if !field.options.iter().any(|option| option.value == text) {
                    return Err(format!(
                        "字段 {} 的当前值不在 schema options 里，请用原文编辑器",
                        field.key
                    ));
                }
            }
            FieldType::Multi => {
                let allowed = |text: &str| field.options.iter().any(|option| option.value == text);
                if !value
                    .as_array()
                    .is_some_and(|items| items.iter().filter_map(Value::as_str).all(allowed))
                {
                    return Err(format!(
                        "字段 {} 的当前值不在 schema options 里，请用原文编辑器",
                        field.key
                    ));
                }
            }
            _ => {}
        }
    }
    Ok(values)
}

fn write_values(
    format: ConfigFormat,
    text: &str,
    fields: &[ConfigField],
    changes: &BTreeMap<String, Option<Value>>,
) -> Result<String, String> {
    match format {
        ConfigFormat::Json => json::write(text, fields, changes),
        ConfigFormat::Ini | ConfigFormat::Text => lines::write(format, text, fields, changes),
        ConfigFormat::Yaml => yaml::write(text, fields, changes),
        ConfigFormat::Toml => toml::write(text, fields, changes),
    }
}

// Shared by the line-oriented adapters. The YAML adapter has its own key
// grammar, so it only reuses the physical line split/join.

pub(super) struct Line {
    pub body: String,
    pub terminator: String,
}

pub(super) fn split_lines(text: &str) -> (bool, Vec<Line>) {
    let (bom, body) = match text.strip_prefix('\u{feff}') {
        Some(rest) => (true, rest),
        None => (false, text),
    };
    let mut lines = Vec::new();
    for segment in body.split_inclusive('\n') {
        let (line, terminator) = if let Some(rest) = segment.strip_suffix("\r\n") {
            (rest, "\r\n")
        } else if let Some(rest) = segment.strip_suffix('\n') {
            (rest, "\n")
        } else {
            (segment, "")
        };
        lines.push(Line {
            body: line.to_string(),
            terminator: terminator.to_string(),
        });
    }
    (bom, lines)
}

pub(super) fn join_lines(bom: bool, lines: &[Line]) -> String {
    let mut text = String::new();
    if bom {
        text.push('\u{feff}');
    }
    for line in lines {
        text.push_str(&line.body);
        text.push_str(&line.terminator);
    }
    text
}

pub(super) fn newline_of(lines: &[Line]) -> &'static str {
    lines
        .iter()
        .find_map(|line| match line.terminator.as_str() {
            "\r\n" => Some("\r\n"),
            "\n" => Some("\n"),
            _ => None,
        })
        .unwrap_or("\n")
}

/// Replace the last value segment of a `key = value` or `key: value` line
/// without touching the comment. Returns `None` when the line does not have
/// the expected separator.
pub(super) fn replace_after_separator(
    body: &str,
    separator: char,
    value: &str,
    comment_start: Option<usize>,
) -> Option<String> {
    let index = body.find(separator)?;
    let (left, after) = body.split_at(index);
    let rest = &after[separator.len_utf8()..];
    let comment = comment_start
        .and_then(|start| rest.get(start..))
        .unwrap_or("");
    let source = &rest[..rest.len().saturating_sub(comment.len())];
    let had_space = source.chars().next().is_some_and(char::is_whitespace);
    let mut out = String::with_capacity(body.len() + value.len());
    out.push_str(left.trim_end());
    if separator == '=' {
        out.push(' ');
    }
    out.push(separator);
    if had_space || !value.is_empty() {
        out.push(' ');
    }
    out.push_str(value);
    if !comment.is_empty() && !comment.starts_with(char::is_whitespace) {
        out.push(' ');
    }
    out.push_str(comment);
    Some(out)
}

/// The byte index where a comment starts in a value, honoring quotes.
pub(super) fn comment_start(value: &str, hash: bool, semicolon: bool) -> Option<usize> {
    let mut quote = None;
    let mut escaped = false;
    let mut skip_doubled = false;
    let mut previous_space = true;
    for (index, character) in value.char_indices() {
        if let Some(active) = quote {
            if skip_doubled {
                skip_doubled = false;
                previous_space = character.is_whitespace();
                continue;
            }
            if active == '"' && escaped {
                escaped = false;
            } else if active == '"' && character == '\\' {
                escaped = true;
            } else if character == active {
                if active == '\'' && value[index + 1..].starts_with('\'') {
                    skip_doubled = true;
                    previous_space = false;
                    continue;
                }
                quote = None;
            }
            previous_space = character.is_whitespace();
            continue;
        }
        if character == '"' || character == '\'' {
            quote = Some(character);
            previous_space = false;
            continue;
        }
        if previous_space && ((hash && character == '#') || (semicolon && character == ';')) {
            return Some(index);
        }
        previous_space = character.is_whitespace();
    }
    None
}

/// Parse one scalar from a line-oriented file. `yaml` changes comment markers
/// and quoting rules; both formats accept a single line only.
pub(super) fn parse_scalar(value: &str, yaml: bool) -> Result<String, String> {
    let value = value.trim();
    let comments = comment_start(value, true, !yaml);
    let end = comments.unwrap_or(value.len());
    let raw = value[..end].trim();
    if raw.len() >= 2 {
        if raw.starts_with('"') {
            if !raw.ends_with('"') {
                return Err("unterminated double-quoted value".to_string());
            }
            return unescape_double(&raw[1..raw.len() - 1]);
        }
        if raw.starts_with('\'') {
            if !raw.ends_with('\'') {
                return Err("unterminated single-quoted value".to_string());
            }
            return Ok(raw[1..raw.len() - 1].replace("''", "'"));
        }
    }
    Ok(raw.to_string())
}

pub(super) fn quote_if_needed(value: &str) -> String {
    let needs_quote = value.is_empty()
        || value != value.trim()
        || value.contains(['\n', '\r', '\t', '\0', '"', '\\'])
        || value.contains(" #")
        || value.contains(" ;")
        || value.contains(": ")
        || value.ends_with(':')
        || value.starts_with([
            '#', ';', '[', '{', '-', '&', '*', '!', '|', '>', '\'', '"', '%', '@', '`',
        ]);
    if !needs_quote {
        return value.to_string();
    }
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for character in value.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\0' => out.push_str("\\0"),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

fn unescape_double(raw: &str) -> Result<String, String> {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(character) = chars.next() {
        if character != '\\' {
            out.push(character);
            continue;
        }
        let Some(escaped) = chars.next() else {
            return Err("trailing backslash in quoted value".to_string());
        };
        match escaped {
            '"' => out.push('"'),
            '\\' => out.push('\\'),
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            't' => out.push('\t'),
            '0' => out.push('\0'),
            'u' => {
                let mut hex = String::new();
                for _ in 0..4 {
                    hex.push(chars.next().ok_or_else(|| "bad \\u escape".to_string())?);
                }
                let code = u32::from_str_radix(&hex, 16)
                    .map_err(|_| format!("bad \\u escape: \\u{hex}"))?;
                let character =
                    char::from_u32(code).ok_or_else(|| format!("bad \\u escape: \\u{hex}"))?;
                out.push(character);
            }
            other => out.push(other),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kernel::failure::Problem;
    use crate::manage::test_support::{make_plugin, paths};
    use serde_json::json;

    fn write_schema(id: &str, schema: Value) {
        let version_dir = plugin_dir(paths(), id).join("1.0.0");
        std::fs::create_dir_all(version_dir.join("config")).expect("schema dir");
        std::fs::write(
            version_dir.join("config/config.schema.json"),
            serde_json::to_vec(&schema).expect("schema"),
        )
        .expect("write schema");
    }

    fn body(values: Value) -> Vec<u8> {
        serde_json::to_vec(&json!({ "values": values })).expect("body")
    }

    #[test]
    fn a_schema_drives_a_json_form_and_the_write_keeps_unknown_keys() {
        make_plugin(
            "form-json",
            "{\"bind\":\"old\",\"keep\":1,\"flag\":false}",
            false,
        );
        write_schema(
            "form-json",
            json!({
                "format": "json",
                "fields": [
                    {"key": "bind", "type": "string", "required": true},
                    {"key": "mode", "type": "enum", "options": ["fast", "slow"], "default": "slow"},
                    {"key": "flag", "type": "bool"}
                ]
            }),
        );
        let view = read_form(paths(), "form-json").expect("view");
        assert!(view.available);
        assert_eq!(view.schema.format, ConfigFormat::Json);
        assert_eq!(view.values["bind"], json!("old"));
        assert_eq!(view.values["flag"], json!(false));
        assert!(view.values.get("mode").is_none());

        apply_form(
            paths(),
            "form-json",
            &body(json!({"bind": "new", "mode": "fast", "flag": true})),
        )
        .expect("apply");
        let active = active_config(paths(), "form-json").expect("active");
        let value: Value =
            serde_json::from_str(&std::fs::read_to_string(active).expect("read active"))
                .expect("json");
        assert_eq!(value["bind"], json!("new"));
        assert_eq!(value["mode"], json!("fast"));
        assert_eq!(value["flag"], json!(true));
        assert_eq!(value["keep"], json!(1));
    }

    #[test]
    fn a_config_check_refusal_keeps_the_active_file() {
        make_plugin("form-checked", "{\"bind\":\"good\"}", true);
        write_schema(
            "form-checked",
            json!({
                "format": "json",
                "fields": [{"key": "bind", "type": "string", "required": true}]
            }),
        );
        let error = apply_form(paths(), "form-checked", &body(json!({"bind": "bad"})))
            .expect_err("configCheck refuses");
        match error {
            FormError::Problem(error) => assert_eq!(error.problem, Problem::Conflict),
            other => panic!("unexpected error: {other:?}"),
        }
        let active = active_config(paths(), "form-checked").expect("active");
        assert_eq!(
            std::fs::read_to_string(active).expect("read active"),
            "{\"bind\":\"good\"}"
        );
    }

    #[test]
    fn a_required_field_and_unknown_keys_are_rejected_before_writing() {
        make_plugin("form-required", "{\"bind\":\"good\"}", false);
        write_schema(
            "form-required",
            json!({
                "format": "json",
                "fields": [{"key": "bind", "type": "string", "required": true}]
            }),
        );
        let error =
            apply_form(paths(), "form-required", &body(json!({"bind": ""}))).expect_err("required");
        match error {
            FormError::BadRequest { fields, .. } => {
                assert_eq!(fields.len(), 1);
                assert_eq!(fields[0].kind, "required");
            }
            other => panic!("unexpected error: {other:?}"),
        }
        let error =
            apply_form(paths(), "form-required", &body(json!({"nope": "x"}))).expect_err("unknown");
        match error {
            FormError::BadRequest { fields, .. } => {
                assert_eq!(fields[0].kind, "unknown");
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[test]
    fn a_missing_schema_is_not_an_error_and_an_unsupported_shape_falls_back() {
        make_plugin("form-none", "x", false);
        assert!(matches!(
            read_form(paths(), "form-none"),
            Err(FormError::NoSchema)
        ));

        make_plugin("form-yaml", "{\"bind\": \"x\"}", false);
        write_schema(
            "form-yaml",
            json!({
                "format": "yaml",
                "fields": [{"key": "bind", "type": "string"}]
            }),
        );
        let view = read_form(paths(), "form-yaml").expect("view");
        assert!(!view.available);
        assert!(!view.reason.as_deref().unwrap_or("").is_empty());
        assert_eq!(view.raw, "{\"bind\": \"x\"}");
    }

    #[test]
    fn read_only_and_empty_values_are_normalized() {
        make_plugin("form-readonly", "{\"bind\":\"x\",\"body\":\"old\"}", false);
        write_schema(
            "form-readonly",
            json!({
                "format": "json",
                "fields": [
                    {"key": "bind", "type": "string", "editable": false},
                    {"key": "body", "type": "text"}
                ]
            }),
        );
        let view = read_form(paths(), "form-readonly").expect("view");
        assert_eq!(view.values["bind"], json!("x"));
        let error = apply_form(paths(), "form-readonly", &body(json!({"bind": "y"})))
            .expect_err("read-only");
        match error {
            FormError::BadRequest { fields, .. } => {
                assert_eq!(fields[0].kind, "editable");
            }
            other => panic!("unexpected error: {other:?}"),
        }
        apply_form(paths(), "form-readonly", &body(json!({"body": null})))
            .expect("remove optional");
        let active = active_config(paths(), "form-readonly").expect("active");
        let value: Value =
            serde_json::from_str(&std::fs::read_to_string(active).expect("read active"))
                .expect("json");
        assert!(value.get("body").is_none());
    }
}
