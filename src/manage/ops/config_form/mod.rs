//! 配置表单：把 schema、活动配置和四种文本格式接在一起。
//!
//! 读路径返回字段值和原文；写路径先按 schema 校验，再写回原格式，最后交给
//! 既有 [`replace_config`] 跑 `configCheck` 和原子替换。格式解析不了一律
//! `available=false` 回退原文，不尝试「尽量猜」。

mod apply;
mod json;
mod lines;
mod toml;
mod toml_replace;
mod yaml;
mod yaml_seq;

use std::collections::BTreeMap;
use std::fs;

use serde_json::{json, Value};

use crate::kernel::failure::{Problem, ProblemError};
use crate::kernel::layout::check_path;
use crate::manage::model::config_schema::{
    parse_schema, schema_path, ConfigField, ConfigFormat, ConfigSchema, FieldType, MAX_DEPTH,
};
use crate::manage::model::layout::{active_config, package_version};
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
}

impl FormView {
    pub fn to_json(&self) -> Value {
        json!({
            "available": self.available,
            "reason": self.reason,
            "format": self.schema.format.code(),
            "schema": self.schema,
            "values": self.values,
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

#[cfg(test)]
pub use apply::apply_form;
pub use apply::apply_form_with;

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
                Err(FormError::Schema(reason)) => {
                    let fallback = ConfigSchema {
                        schema: 1,
                        format: ConfigFormat::Text,
                        title: None,
                        fields: Vec::new(),
                    };
                    return Ok(unavailable(
                        fallback,
                        &format!("配置 schema 不可用：{reason}"),
                    ));
                }
                Err(error) => return Err(error),
            };
            return Ok(unavailable(schema, "配置文件不是 UTF-8，只能用原文编辑器"));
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
                &format!("配置 schema 不可用：{reason}"),
            ));
        }
        Err(error) => return Err(error),
    };
    let counts = match discover_counts(schema.format, &text, &schema) {
        Ok(counts) => counts,
        Err(reason) => return Ok(unavailable(schema, &reason)),
    };
    let fields = match schema.expand(&counts) {
        Ok(fields) => fields,
        Err(reason) => return Ok(unavailable(schema, &reason)),
    };
    match read_values(schema.format, &text, &fields) {
        Ok(values) => Ok(FormView {
            available: true,
            reason: None,
            schema,
            values: ConfigSchema::unflatten(&values),
        }),
        Err(reason) => Ok(unavailable(schema, &reason)),
    }
}

fn unavailable(schema: ConfigSchema, reason: &str) -> FormView {
    FormView {
        available: false,
        reason: Some(reason.to_string()),
        schema,
        values: Value::Object(Default::default()),
    }
}

/// 反复问适配器要数组长度，直到元素里的嵌套数组也被覆盖。
pub(super) fn discover_counts(
    format: ConfigFormat,
    text: &str,
    schema: &ConfigSchema,
) -> Result<BTreeMap<String, usize>, String> {
    let mut counts = BTreeMap::new();
    let mut pending = schema.array_paths();
    for _ in 0..MAX_DEPTH {
        if pending.is_empty() {
            break;
        }
        let found = counts_for(format, text, &pending)?;
        counts.extend(found);
        let (_, arrays) = schema.expand_with_paths(&counts)?;
        pending = arrays
            .into_iter()
            .filter(|path| !counts.contains_key(path))
            .collect();
    }
    Ok(counts)
}

pub(super) fn counts_for(
    format: ConfigFormat,
    text: &str,
    paths: &[String],
) -> Result<BTreeMap<String, usize>, String> {
    if !matches!(format, ConfigFormat::Json)
        && paths.iter().any(|path| {
            path.split('.')
                .any(|segment| segment.parse::<usize>().is_ok())
        })
    {
        return Err("当前格式不支持数组元素里的嵌套数组，请用原文编辑器".to_string());
    }
    match format {
        ConfigFormat::Json => json::counts(text, paths),
        ConfigFormat::Ini | ConfigFormat::Text => lines::counts(text, paths),
        ConfigFormat::Yaml => yaml::counts(text, paths),
        ConfigFormat::Toml => toml::counts(text, paths),
    }
}

pub(super) fn load_schema(paths: &Paths, id: &str) -> Result<Option<ConfigSchema>, FormError> {
    let Some((root, version)) = package_version(paths, id) else {
        return Ok(None);
    };
    let directory = root.join(version);
    let manifest = read_manifest(&directory)?;
    let Some(path) = schema_path(&manifest, |candidate| directory.join(candidate).is_file()) else {
        return Ok(None);
    };
    check_path(&path).map_err(|error| FormError::Schema(error.detail().to_string()))?;
    let bytes = fs::read(directory.join(&path))
        .map_err(|error| Problem::Internal.error(format!("read config schema: {}", error)))?;
    parse_schema(&bytes).map(Some).map_err(FormError::Schema)
}

pub(super) fn read_values(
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

pub(super) fn write_values(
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
    space_before: bool,
    space_after: bool,
) -> Option<String> {
    let index = body.find(separator)?;
    let (left, after) = body.split_at(index);
    let rest = &after[separator.len_utf8()..];
    let comment = comment_start
        .and_then(|start| rest.get(start..))
        .unwrap_or("");
    let mut out = String::with_capacity(body.len() + value.len());
    out.push_str(left.trim_end());
    if space_before {
        out.push(' ');
    }
    out.push(separator);
    if space_after {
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
pub(crate) fn expanded_fields(value: Value) -> Vec<ConfigField> {
    let schema = parse_schema(&serde_json::to_vec(&value).expect("json")).expect("schema");
    let counts: BTreeMap<String, usize> = schema
        .array_paths()
        .into_iter()
        .map(|path| (path, 4))
        .collect();
    schema.expand(&counts).expect("expand")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kernel::failure::Problem;
    use crate::manage::test_support::{make_core_package, make_plugin, paths};
    use serde_json::json;

    fn write_schema(id: &str, schema: Value) {
        let version_dir = crate::kernel::layout::plugin_dir(paths(), id).join("1.0.0");
        write_schema_at(&version_dir, schema);
    }

    fn write_core_schema(id: &str, schema: Value) {
        let version_dir = paths().cores_dir.join(id).join("1.0.0");
        write_schema_at(&version_dir, schema);
    }

    fn write_schema_at(version_dir: &std::path::Path, schema: Value) {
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
    fn a_schema_form_works_for_a_core_package() {
        make_core_package("core-form", "{\"servers\":[]}", false);
        write_core_schema(
            "core-form",
            json!({
                "format": "json",
                "fields": [{"key": "cache_ttl_s", "type": "integer"}]
            }),
        );
        let view = read_form(paths(), "core-form").expect("view");
        assert!(view.available);
        assert_eq!(view.schema.format, ConfigFormat::Json);
        apply_form(paths(), "core-form", &body(json!({"cache_ttl_s": 60})))
            .expect("apply core form");
        let active = active_config(paths(), "core-form").expect("active");
        let value: Value =
            serde_json::from_str(&std::fs::read_to_string(active).expect("read active"))
                .expect("json");
        assert_eq!(value["cache_ttl_s"], json!(60));
        assert_eq!(value["servers"], json!([]));
    }

    #[test]
    fn a_guarded_form_write_is_refused_before_it_touches_the_active_or_last_good_config() {
        make_plugin("form-guarded", "{\"bind\":\"good\"}", false);
        write_schema(
            "form-guarded",
            json!({
                "format": "json",
                "fields": [{"key": "bind", "type": "string", "required": true}]
            }),
        );
        apply_form(paths(), "form-guarded", &body(json!({"bind": "second"}))).expect("first write");
        let directory = crate::kernel::layout::plugin_dir(paths(), "form-guarded");
        let active = directory.join("config");
        let last_good = directory.join("config.last-good");
        let active_before = std::fs::read(&active).expect("active");
        let last_good_before = std::fs::read(&last_good).expect("last good");

        let refusal = apply_form_with(
            paths(),
            "form-guarded",
            &body(json!({"bind": "bad"})),
            &|_| Err(Problem::Conflict.error("refused by the guard")),
        )
        .expect_err("guard refuses");
        match refusal {
            FormError::Problem(error) => assert_eq!(error.problem, Problem::Conflict),
            other => panic!("unexpected error: {other:?}"),
        }
        assert_eq!(std::fs::read(&active).expect("active"), active_before);
        assert_eq!(
            std::fs::read(&last_good).expect("last good"),
            last_good_before,
            "a refused write must not promote the candidate to last-good"
        );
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
    #[test]
    fn nested_arrays_are_counted_and_expanded() {
        let schema = crate::manage::model::config_schema::parse_schema(
            &serde_json::to_vec(&json!({
                "schema": 2,
                "format": "json",
                "fields": [{
                    "key": "inbounds", "type": "array", "minItems": 1,
                    "items": {"type": "object", "fields": [
                        {"key": "listen_port", "type": "integer", "required": true},
                        {"key": "users", "type": "array", "minItems": 1,
                         "items": {"type": "object", "fields": [
                            {"key": "name", "type": "string", "required": true}
                        ]}}
                    ]}
                }]
            }))
            .expect("json"),
        )
        .expect("schema");
        let text = r#"{"inbounds":[{"listen_port":8443,"users":[{"name":"0"},{"name":"1"}]}]}"#;
        let counts = discover_counts(ConfigFormat::Json, text, &schema).expect("counts");
        assert_eq!(counts["inbounds"], 1);
        assert_eq!(counts["inbounds.0.users"], 2);
        let fields = schema.expand(&counts).expect("expand");
        let keys: Vec<&str> = fields.iter().map(|field| field.key.as_str()).collect();
        assert!(keys.contains(&"inbounds.0.users.1.name"), "{keys:?}");
    }
}
