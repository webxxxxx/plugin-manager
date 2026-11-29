//! TOML 适配器：按行保留注释、未知表与未知键，只改字段命中的标量。
//!
//! 字段路径用 `.` 分隔，数字段是数组表下标：`scheduler.cron`、`detect.0.url`、
//! `provider.0.zone`。支持标量与单行内联数组；多行数组、内联表、点号键、
//! 带引号的键都不在表单支持范围内，解析到就回退原文。

use std::collections::BTreeMap;

use serde_json::Value;

use super::{join_lines, newline_of, split_lines, Line};
use crate::manage::model::config_schema::{ConfigField, FieldType};

#[derive(Debug, Clone)]
pub(super) struct Section {
    pub(super) index: usize,
    path: Vec<String>,
    pub(super) array: bool,
}

#[derive(Debug, Clone)]
struct Entry {
    index: usize,
    start: usize,
    end: usize,
}

pub(super) struct Doc {
    bom: bool,
    lines: Vec<Line>,
    pub(super) sections: BTreeMap<String, Section>,
    entries: BTreeMap<String, Entry>,
    arrays: BTreeMap<String, usize>,
}

pub(super) fn counts(text: &str, paths: &[String]) -> Result<BTreeMap<String, usize>, String> {
    let doc = Doc::parse(text)?;
    Ok(paths
        .iter()
        .filter_map(|path| doc.arrays.get(path).map(|count| (path.clone(), *count)))
        .collect())
}

impl Doc {
    pub(super) fn parse(text: &str) -> Result<Doc, String> {
        let (bom, lines) = split_lines(text);
        let mut sections: BTreeMap<String, Section> = BTreeMap::new();
        let mut entries: BTreeMap<String, Entry> = BTreeMap::new();
        let mut current: Vec<String> = Vec::new();
        let mut array_counts: BTreeMap<String, usize> = BTreeMap::new();
        for (index, line) in lines.iter().enumerate() {
            let trimmed = line.body.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            if trimmed.starts_with('[') {
                let (path, array) = parse_section(trimmed, index + 1)?;
                let path = if array {
                    let base = path.join(".");
                    let count = array_counts.entry(base).or_insert(0);
                    let mut path = path;
                    path.push(count.to_string());
                    *count += 1;
                    path
                } else {
                    path
                };
                let key = path.join(".");
                if sections.contains_key(&key) {
                    return Err(format!("重复的 TOML 表：{key}"));
                }
                sections.insert(
                    key,
                    Section {
                        index,
                        path: path.clone(),
                        array,
                    },
                );
                current = path;
                continue;
            }
            let equal = find_unquoted(&line.body, '=')
                .ok_or_else(|| format!("第 {} 行不是 key = value", index + 1))?;
            let key = parse_key(line.body[..equal].trim(), index + 1)?;
            if key.is_empty() {
                return Err(format!("第 {} 行的键为空", index + 1));
            }
            let mut path = current.clone();
            path.extend(key);
            let full = path.join(".");
            if entries.contains_key(&full) {
                return Err(format!("重复的 TOML 键：{full}"));
            }
            let value = &line.body[equal + 1..];
            let comment = toml_comment(value);
            let value = &value[..comment.unwrap_or(value.len())];
            let start = equal + 1 + (value.len() - value.trim_start().len());
            let end = start + value.trim().len();
            if starts_multiline(&line.body[start..end]) {
                return Err(format!("第 {} 行的 TOML 值跨多行，表单不支持", index + 1));
            }
            entries.insert(full, Entry { index, start, end });
        }
        Ok(Doc {
            bom,
            lines,
            sections,
            entries,
            arrays: array_counts,
        })
    }

    fn entry(&self, key: &str) -> Option<&Entry> {
        self.entries.get(key)
    }

    fn raw(&self, key: &str) -> Option<&str> {
        let entry = self.entry(key)?;
        Some(&self.lines[entry.index].body[entry.start..entry.end])
    }

    fn refresh(&mut self) -> Result<(), String> {
        *self = Doc::parse(&join_lines(self.bom, &self.lines))?;
        Ok(())
    }

    fn ensure_section(&mut self, path: &str) -> Result<(), String> {
        if self.sections.contains_key(path) {
            return Ok(());
        }
        let parts: Vec<String> = path.split('.').map(str::to_string).collect();
        if parts.is_empty() || parts.iter().any(String::is_empty) {
            return Err(format!("TOML 表路径无效：{path}"));
        }
        if let Some(last) = parts.last().filter(|last| is_index(last)) {
            let index = last
                .parse::<usize>()
                .map_err(|_| format!("TOML 数组下标超出范围：{path}"))?;
            let base = parts[..parts.len() - 1].join(".");
            let existing = self
                .sections
                .values()
                .filter(|section| {
                    section.array
                        && section.path.len() == parts.len()
                        && section.path[..parts.len() - 1].join(".") == base
                })
                .count();
            if index != existing {
                return Err(format!(
                    "TOML 数组表 {} 只能追加，不能跳着创建下标 {index}",
                    base
                ));
            }
            self.append_section(&parts[..parts.len() - 1], true)?;
        } else {
            self.append_section(&parts, false)?;
        }
        self.refresh()
    }

    fn append_section(&mut self, path: &[String], array: bool) -> Result<(), String> {
        let newline = newline_of(&self.lines);
        prepare_append(&mut self.lines, newline);
        let name = path.join(".");
        let body = if array {
            format!("[[{name}]]")
        } else {
            format!("[{name}]")
        };
        self.lines.push(Line {
            body,
            terminator: newline.to_string(),
        });
        Ok(())
    }

    fn insert(&mut self, section: Option<&str>, key: &str, value: &str) -> Result<(), String> {
        let newline = newline_of(&self.lines);
        let index = match section {
            Some(section) => {
                let section = self
                    .sections
                    .get(section)
                    .ok_or_else(|| format!("找不到 TOML 表 [{section}]"))?;
                let prefix = format!("{}.", section.path.join("."));
                let end = self
                    .entries
                    .iter()
                    .filter(|(key, _)| {
                        key.strip_prefix(&prefix)
                            .is_some_and(|rest| !rest.contains('.'))
                    })
                    .map(|(_, entry)| entry.index + 1)
                    .max()
                    .unwrap_or(section.index + 1);
                end
            }
            None => {
                let first_section = self
                    .sections
                    .values()
                    .map(|section| section.index)
                    .min()
                    .unwrap_or(self.lines.len());
                self.entries
                    .values()
                    .filter(|entry| entry.index < first_section)
                    .map(|entry| entry.index + 1)
                    .max()
                    .unwrap_or(first_section)
            }
        };
        if index > 0 && self.lines[index - 1].terminator.is_empty() {
            self.lines[index - 1].terminator = newline.to_string();
        }
        let body = format!("{} = {}", toml_key(key), value);
        self.lines.insert(
            index,
            Line {
                body,
                terminator: newline.to_string(),
            },
        );
        // Re-parsing rebuilds every table and key index so the next change in
        // the same save sees this line.
        self.refresh()
    }

    fn remove(&mut self, key: &str) -> Result<(), String> {
        if let Some(entry) = self.entries.get(key) {
            self.lines.remove(entry.index);
            self.refresh()?;
        }
        Ok(())
    }

    fn render(self) -> String {
        join_lines(self.bom, &self.lines)
    }
}

pub(super) fn read(text: &str, fields: &[ConfigField]) -> Result<BTreeMap<String, Value>, String> {
    let doc = Doc::parse(text)?;
    let mut values = BTreeMap::new();
    for field in fields {
        let Some(raw) = doc.raw(&field.key) else {
            continue;
        };
        let Some(value) = parse_field(field, raw)? else {
            continue;
        };
        values.insert(field.key.clone(), value);
    }
    Ok(values)
}

pub(super) fn write(
    text: &str,
    fields: &[ConfigField],
    changes: &BTreeMap<String, Option<Value>>,
) -> Result<String, String> {
    let mut doc = Doc::parse(text)?;
    for (key, value) in changes {
        let field = fields
            .iter()
            .find(|field| field.key == *key)
            .ok_or_else(|| format!("schema 里没有字段 {key}"))?;
        match value {
            Some(value) => {
                let encoded = format_field(field, value)?;
                if let Some(entry) = doc.entries.get(key).cloned() {
                    let body = &doc.lines[entry.index].body;
                    doc.lines[entry.index].body =
                        format!("{}{}{}", &body[..entry.start], encoded, &body[entry.end..]);
                } else if let Some((parent, leaf)) = key.rsplit_once('.') {
                    doc.ensure_section(parent)?;
                    doc.insert(Some(parent), leaf, &encoded)?;
                } else {
                    doc.insert(None, key, &encoded)?;
                }
            }
            None => doc.remove(key)?,
        }
    }
    Ok(doc.render())
}

fn parse_section(line: &str, line_number: usize) -> Result<(Vec<String>, bool), String> {
    let (inner, array) = if let Some(inner) = line.strip_prefix("[[") {
        (inner, true)
    } else if let Some(inner) = line.strip_prefix('[') {
        (inner, false)
    } else {
        return Err(format!("第 {line_number} 行不是 TOML 表"));
    };
    let close = if array { "]]" } else { "]" };
    let end = inner
        .find(close)
        .ok_or_else(|| format!("第 {line_number} 行的 TOML 表没有闭合"))?;
    let rest = inner[end + close.len()..].trim();
    if !rest.is_empty() && !rest.starts_with('#') {
        return Err(format!("第 {line_number} 行的 TOML 表后有内容"));
    }
    let path = parse_key(&inner[..end], line_number)?;
    if path.is_empty() {
        return Err(format!("第 {line_number} 行的 TOML 表为空"));
    }
    Ok((path, array))
}

fn parse_key(text: &str, line_number: usize) -> Result<Vec<String>, String> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut quote = None;
    let mut escaped = false;
    for (index, character) in text.char_indices() {
        if let Some(active) = quote {
            if active == '"' && escaped {
                escaped = false;
            } else if active == '"' && character == '\\' {
                escaped = true;
            } else if character == active {
                quote = None;
            }
            continue;
        }
        match character {
            '"' | '\'' => quote = Some(character),
            '.' => {
                parts.push(text[start..index].trim().to_string());
                start = index + 1;
            }
            _ => {}
        }
    }
    if quote.is_some() {
        return Err(format!("第 {line_number} 行的键引号没有闭合"));
    }
    parts.push(text[start..].trim().to_string());
    if parts.iter().any(String::is_empty) {
        return Err(format!("第 {line_number} 行的键有空段"));
    }
    for part in &parts {
        if part.starts_with('"') || part.starts_with('\'') {
            return Err(format!("第 {line_number} 行使用了带引号的键，表单不支持"));
        }
        if !part
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '_' | '-'))
        {
            return Err(format!("第 {line_number} 行的键含不支持的字符：{part}"));
        }
    }
    Ok(parts)
}

fn is_index(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit())
}

fn find_unquoted(text: &str, needle: char) -> Option<usize> {
    let mut quote = None;
    let mut escaped = false;
    for (index, character) in text.char_indices() {
        if let Some(active) = quote {
            if active == '"' && escaped {
                escaped = false;
            } else if active == '"' && character == '\\' {
                escaped = true;
            } else if character == active {
                quote = None;
            }
            continue;
        }
        if character == '"' || character == '\'' {
            quote = Some(character);
        } else if character == needle {
            return Some(index);
        }
    }
    None
}

fn toml_comment(value: &str) -> Option<usize> {
    let mut quote = None;
    let mut escaped = false;
    for (index, character) in value.char_indices() {
        if let Some(active) = quote {
            if active == '"' && escaped {
                escaped = false;
            } else if active == '"' && character == '\\' {
                escaped = true;
            } else if character == active {
                quote = None;
            }
            continue;
        }
        if character == '"' || character == '\'' {
            quote = Some(character);
        } else if character == '#' {
            return Some(index);
        }
    }
    None
}

fn starts_multiline(value: &str) -> bool {
    let trimmed = value.trim();
    if trimmed.starts_with("\"\"\"") || trimmed.starts_with("'''") {
        return true;
    }
    if trimmed.starts_with('[') && !trimmed.ends_with(']') {
        return true;
    }
    false
}

fn parse_field(field: &ConfigField, raw: &str) -> Result<Option<Value>, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(None);
    }
    match field.kind {
        FieldType::String | FieldType::Enum => Ok(Some(Value::String(toml_string(raw, field)?))),
        FieldType::Text => Err(format!(
            "字段 {} 是多行文本，不能放在 TOML 单行值里",
            field.key
        )),
        FieldType::Array => {
            let items = field
                .items
                .as_deref()
                .ok_or_else(|| format!("字段 {} 的数组缺少 items", field.key))?;
            if !matches!(items.kind, FieldType::String | FieldType::Enum) {
                return Err(format!(
                    "字段 {} 的数组元素类型暂不支持 TOML 表单",
                    field.key
                ));
            }
            Ok(Some(Value::Array(
                parse_array(field, raw)?
                    .into_iter()
                    .map(Value::String)
                    .collect(),
            )))
        }
        FieldType::Object => Err(format!("字段 {} 是对象，不能当作 TOML 标量", field.key)),
        FieldType::Bool => match raw {
            "true" => Ok(Some(Value::Bool(true))),
            "false" => Ok(Some(Value::Bool(false))),
            _ => Err(format!("字段 {} 不是布尔值：{raw}", field.key)),
        },
        FieldType::Integer => raw
            .replace('_', "")
            .parse::<i64>()
            .map(|value| Some(Value::Number(value.into())))
            .map_err(|_| format!("字段 {} 不是整数：{raw}", field.key)),
        FieldType::Number => {
            let value = raw
                .replace('_', "")
                .parse::<f64>()
                .map_err(|_| format!("字段 {} 不是数字：{raw}", field.key))?;
            if !value.is_finite() {
                return Err(format!("字段 {} 不是有限数字：{raw}", field.key));
            }
            let number = serde_json::Number::from_f64(value)
                .ok_or_else(|| format!("字段 {} 不是有限数字：{raw}", field.key))?;
            Ok(Some(Value::Number(number)))
        }
        FieldType::Multi => Ok(Some(Value::Array(
            parse_array(field, raw)?
                .into_iter()
                .map(Value::String)
                .collect(),
        ))),
    }
}

fn toml_string(raw: &str, field: &ConfigField) -> Result<String, String> {
    if raw.len() >= 2 && raw.starts_with('"') && raw.ends_with('"') {
        return super::unescape_double(&raw[1..raw.len() - 1]);
    }
    if raw.len() >= 2 && raw.starts_with('\'') && raw.ends_with('\'') {
        return Ok(raw[1..raw.len() - 1].to_string());
    }
    Err(format!("字段 {} 必须是 TOML 字符串：{raw}", field.key))
}

fn parse_array(field: &ConfigField, raw: &str) -> Result<Vec<String>, String> {
    let inner = raw
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .ok_or_else(|| format!("字段 {} 必须是单行 TOML 数组", field.key))?;
    if inner.trim().is_empty() {
        return Ok(Vec::new());
    }
    let mut items = Vec::new();
    let mut start = 0;
    let mut quote = None;
    let mut escaped = false;
    for (index, character) in inner.char_indices() {
        if let Some(active) = quote {
            if active == '"' && escaped {
                escaped = false;
            } else if active == '"' && character == '\\' {
                escaped = true;
            } else if character == active {
                quote = None;
            }
            continue;
        }
        match character {
            '"' | '\'' => quote = Some(character),
            '[' | '{' => return Err(format!("字段 {} 的数组里有嵌套集合", field.key)),
            ',' => {
                items.push(toml_string(inner[start..index].trim(), field)?);
                start = index + 1;
            }
            _ => {}
        }
    }
    if quote.is_some() {
        return Err(format!("字段 {} 的数组引号没有闭合", field.key));
    }
    if !inner[start..].trim().is_empty() {
        items.push(toml_string(inner[start..].trim(), field)?);
    }
    Ok(items)
}

pub(super) fn format_field(field: &ConfigField, value: &Value) -> Result<String, String> {
    match field.kind {
        FieldType::String | FieldType::Enum => {
            let text = value
                .as_str()
                .ok_or_else(|| format!("字段 {} 必须是字符串", field.key))?;
            if text.contains(['\n', '\r', '\0']) {
                return Err(format!("字段 {} 只能是单行", field.key));
            }
            Ok(quote_toml(text))
        }
        FieldType::Text => Err(format!(
            "字段 {} 是多行文本，不能放在 TOML 单行值里",
            field.key
        )),
        FieldType::Array => {
            let items = field
                .items
                .as_deref()
                .ok_or_else(|| format!("字段 {} 的数组缺少 items", field.key))?;
            if !matches!(items.kind, FieldType::String | FieldType::Enum) {
                return Err(format!(
                    "字段 {} 的数组元素类型暂不支持 TOML 表单",
                    field.key
                ));
            }
            let items = value
                .as_array()
                .ok_or_else(|| format!("字段 {} 必须是数组", field.key))?;
            let parts = items
                .iter()
                .map(|item| {
                    item.as_str()
                        .map(quote_toml)
                        .ok_or_else(|| format!("字段 {} 的数组元素必须是字符串", field.key))
                })
                .collect::<Result<Vec<_>, _>>()?;
            Ok(format!("[{}]", parts.join(", ")))
        }
        FieldType::Object => Err(format!("字段 {} 是对象，不能当作 TOML 标量", field.key)),
        FieldType::Bool => value
            .as_bool()
            .map(|value| if value { "true" } else { "false" }.to_string())
            .ok_or_else(|| format!("字段 {} 必须是布尔值", field.key)),
        FieldType::Integer => value
            .as_i64()
            .map(|value| value.to_string())
            .or_else(|| value.as_u64().map(|value| value.to_string()))
            .ok_or_else(|| format!("字段 {} 必须是整数", field.key)),
        FieldType::Number => value
            .as_f64()
            .map(|value| {
                if value.fract() == 0.0 && value.abs() < 9_007_199_254_740_992.0 {
                    format!("{}", value as i64)
                } else {
                    value.to_string()
                }
            })
            .ok_or_else(|| format!("字段 {} 必须是数字", field.key)),
        FieldType::Multi => {
            let items = value
                .as_array()
                .ok_or_else(|| format!("字段 {} 必须是数组", field.key))?;
            let parts = items
                .iter()
                .map(|item| {
                    item.as_str()
                        .map(quote_toml)
                        .ok_or_else(|| format!("字段 {} 的选项必须是字符串", field.key))
                })
                .collect::<Result<Vec<_>, _>>()?;
            Ok(format!("[{}]", parts.join(", ")))
        }
    }
}

fn quote_toml(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for character in value.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            character if character.is_control() => {
                out.push_str(&format!("\\u{:04X}", character as u32));
            }
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

pub(super) fn toml_key(key: &str) -> String {
    if !key.is_empty()
        && key
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '_' | '-'))
    {
        key.to_string()
    } else {
        quote_toml(key)
    }
}

fn prepare_append(lines: &mut [Line], newline: &str) {
    if let Some(last) = lines.last_mut() {
        if last.terminator.is_empty() {
            last.terminator = newline.to_string();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manage::model::config_schema::parse_schema;
    use crate::manage::ops::config_form::toml_replace::replace_array;
    use serde_json::json;

    fn fields(value: Value) -> Vec<ConfigField> {
        super::super::expanded_fields(value)
    }

    const TEMPLATE: &str = "# head\n[scheduler]\ncron = \"0 */5 * * * *\" # keep\n\n\
[[detect]]\npriority = 10\nkind = \"http\"\nurl = \"https://ipinfo.io/ip\"\n\n\
[[detect]]\npriority = 20\nkind = \"http\"\nurl = \"https://api.ipify.org\"\n";

    #[test]
    fn reads_tables_and_array_tables() {
        let fields = fields(json!({
            "format": "toml",
            "fields": [
                {"key": "scheduler.cron", "type": "string"},
                {"key": "detect.0.url", "type": "string"},
                {"key": "detect.0.priority", "type": "integer"},
                {"key": "detect.1.url", "type": "string"},
                {"key": "detect.1.priority", "type": "integer"},
                {"key": "detect.2.url", "type": "string"},
                {"key": "detect.2.priority", "type": "integer"}
            ]
        }));
        let values = read(TEMPLATE, &fields).expect("read");
        assert_eq!(values["scheduler.cron"], json!("0 */5 * * * *"));
        assert_eq!(values["detect.0.url"], json!("https://ipinfo.io/ip"));
        assert_eq!(values["detect.1.priority"], json!(20));
        assert!(!values.contains_key("detect.2.url"));
    }

    #[test]
    fn replaces_an_array_table_as_a_whole() {
        let schema = parse_schema(
            &serde_json::to_vec(&json!({
                "format": "toml",
                "fields": [
                    {"key": "detect.0.url", "type": "string"},
                    {"key": "detect.0.priority", "type": "integer"}
                ]
            }))
            .expect("json"),
        )
        .expect("schema");
        let node = schema.array_node("detect").expect("array");
        let next = replace_array(
            TEMPLATE,
            "detect",
            &[json!({"url": "https://example.test/ip", "priority": 1})],
            node,
        )
        .expect("replace");
        assert!(
            next.contains("# head\n[scheduler]\ncron = \"0 */5 * * * *\" # keep\n"),
            "{next}"
        );
        assert_eq!(next.matches("[[detect]]").count(), 1, "{next}");
        assert!(
            next.contains("url = \"https://example.test/ip\"\n"),
            "{next}"
        );
        assert!(next.contains("priority = 1\n"), "{next}");
    }

    #[test]
    fn replaces_an_array_whose_element_has_a_scalar_array() {
        let schema = parse_schema(
            &serde_json::to_vec(&json!({
                "schema": 2,
                "format": "toml",
                "fields": [{
                    "key": "provider", "type": "array", "minItems": 1,
                    "items": {"type": "object", "fields": [
                        {"key": "zone", "type": "string"},
                        {"key": "records", "type": "array", "items": {"type": "string"}}
                    ]}
                }]
            }))
            .expect("json"),
        )
        .expect("schema");
        let node = schema.array_node("provider").expect("array");
        let next = replace_array(
            TEMPLATE,
            "provider",
            &[json!({"zone": "example.com", "records": ["@", "home"]})],
            node,
        )
        .expect("replace");
        assert!(
            next.contains("[[provider]]\nzone = \"example.com\"\n"),
            "{next}"
        );
        assert!(next.contains("records = [\"@\", \"home\"]\n"), "{next}");
        assert!(next.contains("# head\n[scheduler]"), "{next}");
    }

    #[test]
    fn writes_scalars_and_keeps_comments_and_unknown_tables() {
        let fields = fields(json!({
            "format": "toml",
            "fields": [
                {"key": "scheduler.cron", "type": "string"},
                {"key": "detect.0.priority", "type": "integer"}
            ]
        }));
        let next = write(
            TEMPLATE,
            &fields,
            &BTreeMap::from([
                ("scheduler.cron".to_string(), Some(json!("0 */10 * * * *"))),
                ("detect.0.priority".to_string(), Some(json!(5))),
            ]),
        )
        .expect("write");
        assert!(next.contains("cron = \"0 */10 * * * *\" # keep\n"));
        assert!(next.contains("priority = 5\n"));
        assert_eq!(
            read(&next, &fields).expect("reread")["detect.0.priority"],
            json!(5)
        );
    }

    #[test]
    fn creating_a_provider_appends_an_array_table() {
        let fields = fields(json!({
            "format": "toml",
            "fields": [
                {"key": "provider.0.kind", "type": "string"},
                {"key": "provider.0.zone", "type": "string"},
                {"key": "provider.0.records", "type": "multi", "options": ["@", "home"]}
            ]
        }));
        let next = write(
            TEMPLATE,
            &fields,
            &BTreeMap::from([
                ("provider.0.kind".to_string(), Some(json!("cloudflare"))),
                ("provider.0.zone".to_string(), Some(json!("example.com"))),
                ("provider.0.records".to_string(), Some(json!(["@", "home"]))),
            ]),
        )
        .expect("write");
        assert!(next.contains("[[provider]]\nkind = \"cloudflare\"\n"));
        assert!(next.contains("zone = \"example.com\"\n"));
        assert!(next.contains("records = [\"@\", \"home\"]\n"));
        assert_eq!(
            read(&next, &fields).expect("reread")["provider.0.zone"],
            json!("example.com")
        );
    }

    #[test]
    fn unsupported_multiline_values_fall_back_to_raw() {
        let fields = fields(json!({
            "format": "toml",
            "fields": [{"key": "value", "type": "string"}]
        }));
        assert!(read("value = [\n  \"a\",\n]\n", &fields).is_err());
        assert!(read("value = \"\"\"x\"\"\"\n", &fields).is_err());
    }

    #[test]
    fn a_bad_quoted_key_is_a_fallback_not_a_guess() {
        let fields = fields(json!({
            "format": "toml",
            "fields": [{"key": "a", "type": "integer"}]
        }));
        assert!(read("[foo]\na = 1\n", &fields).is_ok());
        assert!(read("[\"foo\"]\na = 1\n", &fields).is_err());
    }
}
