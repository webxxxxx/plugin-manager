//! YAML 适配器：处理块映射里的标量叶子与内联标量数组。
//!
//! 字段路径用 `.` 分隔（`dns.listen`）。数组、块标量、锚点、标签、多文档
//! 一律报错，让调用方回退原文；只认识路径上的映射键，其余内容原样保留。

use std::collections::BTreeMap;

use serde_json::Value;

use super::yaml_seq::{parse_sequence, Sequence};
pub(super) use super::yaml_seq::{remove_array, replace_array};
use super::{
    comment_start, join_lines, newline_of, parse_scalar, quote_if_needed, split_lines, Line,
};
pub(super) fn counts(text: &str, paths: &[String]) -> Result<BTreeMap<String, usize>, String> {
    let doc = Doc::parse(text)?;
    let mut counts = BTreeMap::new();
    for path in paths {
        if let Some(sequence) = doc.sequences.get(path) {
            counts.insert(path.clone(), sequence.len());
        } else if path
            .split('.')
            .any(|segment| segment.parse::<usize>().is_ok())
        {
            return Err("YAML 嵌套数组暂不支持表单编辑".to_string());
        }
    }
    Ok(counts)
}

use crate::manage::model::config_schema::{parse_bool, ConfigField, FieldType};

#[derive(Debug, Clone)]
pub(super) struct Entry {
    pub(super) index: usize,
    pub(super) path: Vec<String>,
    pub(super) indent: usize,
    nested: bool,
    block: bool,
    sequence: bool,
}

pub(super) struct Doc {
    pub(super) bom: bool,
    pub(super) lines: Vec<Line>,
    pub(super) entries: BTreeMap<String, Entry>,
    pub(super) sequences: BTreeMap<String, Sequence>,
}

impl Doc {
    pub(super) fn parse(text: &str) -> Result<Doc, String> {
        let (bom, lines) = split_lines(text);
        let mut entries: BTreeMap<String, Entry> = BTreeMap::new();
        let mut sequences: BTreeMap<String, Sequence> = BTreeMap::new();
        let mut stack: Vec<(usize, Vec<String>)> = Vec::new();
        let mut last_key: Option<(usize, Vec<String>)> = None;
        let mut block_indent: Option<usize> = None;
        let mut started = false;
        let mut ended = false;
        let mut index = 0;
        while index < lines.len() {
            let line = &lines[index];
            let trimmed = line.body.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                index += 1;
                continue;
            }
            if let Some(limit) = block_indent {
                if indentation(&line.body)? > limit {
                    index += 1;
                    continue;
                }
                block_indent = None;
            }
            if trimmed == "---" {
                if started {
                    return Err("YAML 多文档不在表单支持范围内".to_string());
                }
                started = true;
                index += 1;
                continue;
            }
            if trimmed == "..." {
                ended = true;
                index += 1;
                continue;
            }
            if ended {
                return Err("YAML 文档结束标记之后还有内容".to_string());
            }
            let indent = indentation(&line.body)?;
            if trimmed == "-" || trimmed.starts_with("- ") {
                let Some((key_indent, path)) = last_key.clone() else {
                    return Err("YAML 根节点是数组，表单只支持映射".to_string());
                };
                if indent < key_indent {
                    return Err("YAML 根节点是数组，表单只支持映射".to_string());
                }
                let (mut sequence, next) = parse_sequence(&lines, index, key_indent, indent)?;
                let key = path.join(".");
                sequence.key_line = entries.get(&key).map(|entry| entry.index).unwrap_or(index);
                sequences.insert(key.clone(), sequence);
                if let Some(entry) = entries.get_mut(&key) {
                    entry.sequence = true;
                }
                last_key = None;
                index = next;
                continue;
            }
            while stack
                .last()
                .is_some_and(|(parent_indent, _)| *parent_indent >= indent)
            {
                stack.pop();
            }
            if trimmed.starts_with(['{', '[']) && indent == 0 {
                return Err("YAML 根节点是流式集合，表单只支持块映射".to_string());
            }
            let (key, rest) = split_key(&line.body)
                .ok_or_else(|| format!("第 {} 行不是 key: value", index + 1))?;
            if key.is_empty() || key.chars().any(char::is_control) {
                return Err(format!("第 {} 行的键为空或含控制字符", index + 1));
            }
            let mut path = stack
                .last()
                .map(|(_, path)| path.clone())
                .unwrap_or_default();
            path.push(key);
            let full = path.join(".");
            if path.iter().any(String::is_empty) {
                return Err(format!("第 {} 行的键为空", index + 1));
            }
            let block_scalar = starts_block(rest);
            let nested = value_is_empty(rest) || block_scalar;
            if entries
                .insert(
                    full.clone(),
                    Entry {
                        index,
                        path: path.clone(),
                        indent,
                        nested,
                        block: block_scalar,
                        sequence: false,
                    },
                )
                .is_some()
            {
                return Err(format!("重复的 YAML 键：{full}"));
            }
            if block_scalar {
                block_indent = Some(indent);
                last_key = None;
            } else if nested {
                stack.push((indent, path.clone()));
                last_key = Some((indent, path));
            } else {
                last_key = None;
            }
            index += 1;
        }
        Ok(Doc {
            bom,
            lines,
            entries,
            sequences,
        })
    }

    fn entry(&self, key: &str) -> Option<(&Entry, &str)> {
        let entry = self.entries.get(key)?;
        let body = &self.lines[entry.index].body;
        let (_, rest) = split_key(body)?;
        Some((entry, rest))
    }

    fn resolve_sequence<'a>(
        &'a self,
        key: &'a str,
    ) -> Option<(&'a Sequence, Option<usize>, Option<&'a str>)> {
        let segments: Vec<&str> = key.split('.').collect();
        for split in (1..=segments.len()).rev() {
            let path = segments[..split].join(".");
            let Some(sequence) = self.sequences.get(&path) else {
                continue;
            };
            if split == segments.len() {
                return sequence.scalar_items.then_some((sequence, None, None));
            }
            if split + 2 == segments.len() {
                let index = segments[split].parse::<usize>().ok()?;
                return Some((sequence, Some(index), Some(segments[split + 1])));
            }
            return None;
        }
        None
    }

    fn refresh(&mut self) -> Result<(), String> {
        *self = Doc::parse(&join_lines(self.bom, &self.lines))?;
        Ok(())
    }

    fn append(&mut self, key: &str, value: &str) -> Result<(), String> {
        let newline = newline_of(&self.lines);
        let end = self
            .lines
            .iter()
            .position(|line| line.body.trim() == "...")
            .unwrap_or(self.lines.len());
        if end > 0 && self.lines[end - 1].terminator.is_empty() {
            self.lines[end - 1].terminator = newline.to_string();
        }
        self.lines.insert(
            end,
            Line {
                body: format!("{}: {}", yaml_key(key), value),
                terminator: newline.to_string(),
            },
        );
        self.refresh()
    }

    fn append_nested(&mut self, parent: &str, key: &str, value: &str) -> Result<(), String> {
        let Some(entry) = self.entries.get(parent).cloned() else {
            return Err(format!("YAML 父级不存在：{parent}"));
        };
        if entry.sequence {
            return Err(format!("YAML 父级 {parent} 是数组，表单不能往里加键"));
        }
        if entry.block || !entry.nested {
            return Err(format!("YAML 父级 {parent} 不是映射，表单不能往里加键"));
        }
        let newline = newline_of(&self.lines);
        let parent_len = entry.path.len();
        let mut end = entry.index + 1;
        let child_indent = self.entries.values().find_map(|candidate| {
            (candidate.path.len() == parent_len + 1
                && candidate.path[..candidate.path.len() - 1].join(".") == parent)
                .then_some(candidate.indent)
        });
        let mut index = entry.index + 1;
        while index < self.lines.len() {
            let body = &self.lines[index].body;
            let trimmed = body.trim();
            if trimmed.is_empty() {
                index += 1;
                end = index;
                continue;
            }
            let line_indent = indentation(body)?;
            if trimmed.starts_with('#') && line_indent <= entry.indent {
                break;
            }
            if line_indent <= entry.indent {
                break;
            }
            index += 1;
            end = index;
        }
        let child_indent = child_indent.unwrap_or(entry.indent + 2);
        if end > 0 && self.lines[end - 1].terminator.is_empty() {
            self.lines[end - 1].terminator = newline.to_string();
        }
        self.lines.insert(
            end,
            Line {
                body: format!("{}{}: {}", " ".repeat(child_indent), yaml_key(key), value),
                terminator: newline.to_string(),
            },
        );
        self.refresh()
    }

    fn remove(&mut self, key: &str) -> Result<(), String> {
        if let Some(entry) = self.entries.get(key) {
            self.lines.remove(entry.index);
            self.refresh()?;
        }
        Ok(())
    }

    pub(super) fn render(self) -> String {
        join_lines(self.bom, &self.lines)
    }
}

pub(super) fn read(text: &str, fields: &[ConfigField]) -> Result<BTreeMap<String, Value>, String> {
    let doc = Doc::parse(text)?;
    let mut values = BTreeMap::new();
    for field in fields {
        if let Some((sequence, index, local)) = doc.resolve_sequence(&field.key) {
            match (index, local) {
                (None, None) => {
                    let items = field
                        .items
                        .as_deref()
                        .ok_or_else(|| format!("字段 {} 的数组缺少 items", field.key))?;
                    if items.kind == FieldType::Object {
                        return Err(format!("字段 {} 的数组元素是对象", field.key));
                    }
                    let mut out = Vec::new();
                    for (position, raw) in sequence.scalars.iter().enumerate() {
                        let mut item_field = items.clone();
                        item_field.key = format!("{}.{}", field.key, position);
                        if let Some(value) = parse_yaml(&item_field, raw)? {
                            out.push(value);
                        }
                    }
                    values.insert(field.key.clone(), Value::Array(out));
                }
                (Some(index), Some(local_key)) => {
                    let Some(object) = sequence.objects.get(index) else {
                        continue;
                    };
                    let Some(raw) = object.get(local_key) else {
                        continue;
                    };
                    if let Some(value) = parse_yaml(field, raw)? {
                        values.insert(field.key.clone(), value);
                    }
                }
                _ => {
                    return Err(format!("字段 {} 的 YAML 数组路径不完整", field.key));
                }
            }
            continue;
        }
        if field
            .key
            .split('.')
            .any(|segment| segment.parse::<usize>().is_ok())
        {
            return Err(format!("字段 {} 是 YAML 嵌套数组，表单暂不支持", field.key));
        }
        let Some((entry, raw)) = doc.entry(&field.key) else {
            continue;
        };
        if entry.sequence {
            return Err(format!("字段 {} 是 YAML 数组，表单暂不支持", field.key));
        }
        if entry.block || entry.nested || starts_block(raw) {
            return Err(format!(
                "字段 {} 是 YAML 嵌套结构或块标量，表单暂不支持",
                field.key
            ));
        }
        let Some(value) = parse_yaml(field, raw)? else {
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
    let mut text = text.to_string();
    let mut scalars: BTreeMap<String, Option<Value>> = BTreeMap::new();
    for (key, value) in changes {
        let field = fields
            .iter()
            .find(|field| field.key == *key)
            .ok_or_else(|| format!("schema 里没有字段 {key}"))?;
        if field.kind == FieldType::Array {
            match value {
                Some(Value::Array(items)) => {
                    text = replace_array(&text, key, items, field)?;
                }
                Some(_) => return Err(format!("字段 {key} 必须是数组")),
                None => text = remove_array(&text, key)?,
            }
        } else {
            scalars.insert(key.clone(), value.clone());
        }
    }
    let mut doc = Doc::parse(&text)?;
    for (key, value) in scalars {
        let field = fields
            .iter()
            .find(|field| field.key == key)
            .ok_or_else(|| format!("schema 里没有字段 {key}"))?;
        match value {
            Some(value) => {
                let encoded = format_yaml(field, &value)?;
                if let Some((index, raw)) = doc
                    .entry(&key)
                    .map(|(entry, raw)| (entry.index, raw.to_string()))
                {
                    let body = &doc.lines[index].body;
                    let comment = comment_start(&raw, true, false);
                    let next =
                        super::replace_after_separator(body, ':', &encoded, comment, false, true)
                            .ok_or_else(|| format!("字段 {key} 的行缺少 :"))?;
                    doc.lines[index].body = next;
                } else if let Some((parent, leaf)) = key.rsplit_once('.') {
                    doc.append_nested(parent, leaf, &encoded)?;
                } else {
                    doc.append(&key, &encoded)?;
                }
            }
            None => doc.remove(&key)?,
        }
    }
    Ok(doc.render())
}

pub(super) fn indentation(body: &str) -> Result<usize, String> {
    let mut count = 0;
    for character in body.chars() {
        match character {
            ' ' => count += 1,
            '\t' => return Err("YAML 缩进不能使用制表符".to_string()),
            _ => break,
        }
    }
    Ok(count)
}

fn parse_yaml(field: &ConfigField, raw: &str) -> Result<Option<Value>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') || trimmed == "null" || trimmed == "~" {
        return Ok(None);
    }
    if trimmed.starts_with('[') {
        if field.kind != FieldType::Multi {
            return Err(format!("字段 {} 是数组，但类型不是 multi", field.key));
        }
        let items = parse_inline_array(trimmed)?;
        return Ok(Some(Value::Array(
            items.into_iter().map(Value::String).collect(),
        )));
    }
    if trimmed.starts_with(['{', '&', '*', '!', '|', '>']) {
        return Err(format!("字段 {} 使用了表单不支持的 YAML 构造", field.key));
    }
    let text = parse_scalar(trimmed, true)?;
    match field.kind {
        FieldType::String | FieldType::Text | FieldType::Enum => Ok(Some(Value::String(text))),
        FieldType::Array => {
            let items = field
                .items
                .as_deref()
                .ok_or_else(|| format!("字段 {} 的数组缺少 items", field.key))?;
            if items.kind == FieldType::Object {
                return Err(format!("字段 {} 的对象数组必须用块序列", field.key));
            }
            if !trimmed.starts_with('[') {
                return Err(format!("字段 {} 的 YAML 数组不是内联序列", field.key));
            }
            let mut out = Vec::new();
            for (position, raw) in parse_inline_array(trimmed)?.iter().enumerate() {
                let mut item_field = items.clone();
                item_field.key = format!("{}.{}", field.key, position);
                if let Some(value) = parse_yaml(&item_field, raw)? {
                    out.push(value);
                }
            }
            Ok(Some(Value::Array(out)))
        }
        FieldType::Object => Err(format!("字段 {} 是对象，不能当作 YAML 标量", field.key)),
        FieldType::Bool => parse_bool(&text)
            .map(|value| Some(Value::Bool(value)))
            .ok_or_else(|| format!("字段 {} 不是布尔值：{:?}", field.key, text)),
        FieldType::Integer => text
            .parse::<i64>()
            .map(|value| Some(Value::Number(value.into())))
            .map_err(|_| format!("字段 {} 不是整数：{:?}", field.key, text)),
        FieldType::Number => {
            let value = text
                .parse::<f64>()
                .map_err(|_| format!("字段 {} 不是数字：{:?}", field.key, text))?;
            if !value.is_finite() {
                return Err(format!("字段 {} 不是有限数字：{:?}", field.key, text));
            }
            let number = serde_json::Number::from_f64(value)
                .ok_or_else(|| format!("字段 {} 不是有限数字：{:?}", field.key, text))?;
            Ok(Some(Value::Number(number)))
        }
        FieldType::Multi => Err(format!("字段 {} 必须是内联数组，例如 [a, b]", field.key)),
    }
}

pub(super) fn format_yaml(field: &ConfigField, value: &Value) -> Result<String, String> {
    match field.kind {
        FieldType::String | FieldType::Text | FieldType::Enum => value
            .as_str()
            .map(quote_if_needed)
            .ok_or_else(|| format!("字段 {} 必须是字符串", field.key)),
        FieldType::Object | FieldType::Array => {
            Err(format!("字段 {} 的类型需要 schema v2 表单", field.key))
        }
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
            let parts: Vec<String> = items
                .iter()
                .map(|item| {
                    item.as_str()
                        .map(quote_if_needed)
                        .ok_or_else(|| format!("字段 {} 的选项必须是字符串", field.key))
                })
                .collect::<Result<_, _>>()?;
            Ok(format!("[{}]", parts.join(", ")))
        }
    }
}

fn parse_inline_array(raw: &str) -> Result<Vec<String>, String> {
    let comments = comment_start(raw, true, false);
    let end = comments.unwrap_or(raw.len());
    let raw = raw[..end].trim();
    let inner = raw
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .ok_or_else(|| "YAML 内联数组缺少右方括号".to_string())?;
    if inner.trim().is_empty() {
        return Ok(Vec::new());
    }
    let mut items = Vec::new();
    let mut start = 0;
    let mut quote = None;
    let mut escaped = false;
    let mut skip_doubled = false;
    for (index, character) in inner.char_indices() {
        if let Some(active) = quote {
            if skip_doubled {
                skip_doubled = false;
                continue;
            }
            if active == '"' && escaped {
                escaped = false;
            } else if active == '"' && character == '\\' {
                escaped = true;
            } else if character == active {
                if active == '\'' && inner[index + 1..].starts_with('\'') {
                    skip_doubled = true;
                    continue;
                }
                quote = None;
            }
            continue;
        }
        match character {
            '"' | '\'' => quote = Some(character),
            '[' | '{' => return Err("YAML 嵌套数组/映射不在表单支持范围内".to_string()),
            ',' => {
                let item = parse_scalar(inner[start..index].trim(), true)?;
                items.push(item);
                start = index + 1;
            }
            _ => {}
        }
    }
    if quote.is_some() {
        return Err("YAML 内联数组里引号没有闭合".to_string());
    }
    let item = parse_scalar(inner[start..].trim(), true)?;
    items.push(item);
    if items.iter().any(String::is_empty) {
        return Err("YAML 内联数组里不能有空项".to_string());
    }
    Ok(items)
}

pub(super) fn split_key(body: &str) -> Option<(String, &str)> {
    let trimmed_start = body.len() - body.trim_start().len();
    let body = &body[trimmed_start..];
    if let Some(rest) = body.strip_prefix('"') {
        let mut escaped = false;
        for (index, character) in rest.char_indices() {
            if escaped {
                escaped = false;
            } else if character == '\\' {
                escaped = true;
            } else if character == '"' {
                let after = rest[index + 1..].trim_start();
                let after = after.strip_prefix(':')?;
                let key = super::parse_scalar(&format!("\"{}\"", &rest[..index]), true).ok()?;
                return Some((key, after));
            }
        }
        return None;
    }
    if let Some(rest) = body.strip_prefix('\'') {
        let end = rest.find('\'')?;
        let after = rest[end + 1..].trim_start();
        let after = after.strip_prefix(':')?;
        let key = rest[..end].replace("''", "'");
        return Some((key, after));
    }
    let index = body.find(':')?;
    Some((body[..index].trim().to_string(), &body[index + 1..]))
}

pub(super) fn value_is_empty(raw: &str) -> bool {
    let trimmed = raw.trim();
    trimmed.is_empty() || trimmed.starts_with('#')
}

fn starts_block(raw: &str) -> bool {
    let trimmed = raw.trim();
    trimmed.starts_with('|') || trimmed.starts_with('>')
}

pub(super) fn yaml_key(key: &str) -> String {
    if key.is_empty()
        || key != key.trim()
        || key.chars().any(char::is_control)
        || key.contains([':', '#'])
        || key.starts_with([
            '-', '?', '[', ']', '{', '}', '&', '*', '!', '|', '>', '\'', '"', '%', '@', '`',
        ])
    {
        return quote_if_needed(key);
    }
    key.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fields(value: Value) -> Vec<ConfigField> {
        super::super::expanded_fields(value)
    }

    #[test]
    fn reads_flat_scalars_inline_arrays_and_comments() {
        let fields = fields(json!({
            "format": "yaml",
            "fields": [
                {"key": "bind", "type": "string"},
                {"key": "on", "type": "bool"},
                {"key": "count", "type": "integer"},
                {"key": "items", "type": "multi", "options": ["a", "b"]},
                {"key": "body", "type": "text"}
            ]
        }));
        let text = "# head\nbind: \"a # b\" # trailing\non: yes\ncount: 3\nitems: [a, \"b\"]\nbody: \"line1\\nline2\"\n";
        let values = read(text, &fields).expect("read");
        assert_eq!(values["bind"], json!("a # b"));
        assert_eq!(values["on"], json!(true));
        assert_eq!(values["count"], json!(3));
        assert_eq!(values["items"], json!(["a", "b"]));
        assert_eq!(values["body"], json!("line1\nline2"));
    }

    #[test]
    fn write_preserves_comments_and_unknown_keys() {
        let fields = fields(json!({
            "format": "yaml",
            "fields": [
                {"key": "bind", "type": "string"},
                {"key": "count", "type": "integer"}
            ]
        }));
        let text = "# head\nbind: old # keep\nunknown:\n  count: 99\n";
        let mut changes = BTreeMap::new();
        changes.insert("bind".to_string(), Some(json!("127.0.0.1")));
        changes.insert("count".to_string(), Some(json!(2)));
        let next = write(text, &fields, &changes).expect("write");
        assert!(next.contains("# head\n"));
        assert!(next.contains("bind: 127.0.0.1 # keep\n"));
        assert!(next.contains("unknown:\n  count: 99\n"));
        assert!(next.contains("count: 2\n"));
        let values = read(&next, &fields).expect("reread");
        assert_eq!(values["bind"], json!("127.0.0.1"));
        assert_eq!(values["count"], json!(2));
    }

    #[test]
    fn nested_and_block_values_fall_back_to_raw() {
        let fields = fields(json!({
            "format": "yaml",
            "fields": [{"key": "server", "type": "string"}]
        }));
        assert!(read("server:\n  bind: x\n", &fields).is_err());
        assert!(read("server: |\n  a\n", &fields).is_err());
        assert!(read("server: {bind: x}\n", &fields).is_err());
        assert!(read("- a\n- b\n", &fields).is_err());
    }

    #[test]
    fn an_unknown_block_scalar_survives_editing_another_field() {
        let fields = fields(json!({
            "format": "yaml",
            "fields": [{"key": "bind", "type": "string"}]
        }));
        let text = "bind: old\nscript: |\n  echo hi\n  echo bye\n";
        let next = write(
            text,
            &fields,
            &BTreeMap::from([("bind".to_string(), Some(json!("new")))]),
        )
        .expect("write");
        assert!(next.contains("bind: new\n"));
        assert!(next.contains("script: |\n  echo hi\n  echo bye\n"));
        assert_eq!(read(&next, &fields).expect("read")["bind"], json!("new"));
    }

    #[test]
    fn multi_line_text_round_trips_as_a_double_quoted_scalar() {
        let fields = fields(json!({
            "format": "yaml",
            "fields": [{"key": "body", "type": "text"}]
        }));
        let next = write(
            "body: old\n",
            &fields,
            &BTreeMap::from([("body".to_string(), Some(json!("a\nb")))]),
        )
        .expect("write");
        assert!(next.contains("\"a\\nb\""));
        assert_eq!(read(&next, &fields).expect("read")["body"], json!("a\nb"));
    }

    #[test]
    fn nested_paths_read_and_write_without_touching_siblings() {
        let fields = fields(json!({
            "format": "yaml",
            "fields": [
                {"key": "dns.enable", "type": "bool"},
                {"key": "dns.listen", "type": "string"}
            ]
        }));
        let text = "dns:\n  enable: true\n  listen: 0.0.0.0:1053 # keep\nother: 1\n";
        let values = read(text, &fields).expect("read");
        assert_eq!(values["dns.enable"], json!(true));
        assert_eq!(values["dns.listen"], json!("0.0.0.0:1053"));
        let next = write(
            text,
            &fields,
            &BTreeMap::from([("dns.listen".to_string(), Some(json!("127.0.0.1:53")))]),
        )
        .expect("write");
        assert!(next.contains("  listen: 127.0.0.1:53 # keep\n"));
        assert!(next.contains("  enable: true\n"));
        assert!(next.contains("other: 1\n"));
        assert_eq!(
            read(&next, &fields).expect("reread")["dns.listen"],
            json!("127.0.0.1:53")
        );
    }

    #[test]
    fn a_missing_nested_field_is_inserted_inside_its_parent_block() {
        let fields = fields(json!({
            "format": "yaml",
            "fields": [{"key": "dns.enable", "type": "bool"}]
        }));
        let text = "dns:\n  listen: 0.0.0.0:1053\nother: 1\n";
        let next = write(
            text,
            &fields,
            &BTreeMap::from([("dns.enable".to_string(), Some(json!(true)))]),
        )
        .expect("write");
        assert!(next.contains("dns:\n  listen: 0.0.0.0:1053\n  enable: true\nother: 1\n"));
        assert_eq!(
            read(&next, &fields).expect("reread")["dns.enable"],
            json!(true)
        );
    }

    #[test]
    fn repeated_sequence_items_do_not_end_the_sequence() {
        let fields = fields(json!({
            "format": "yaml",
            "fields": [
                {"key": "dns.enable", "type": "bool"},
                {"key": "mode", "type": "string"}
            ]
        }));
        let text = "dns:\n  enable: true\n  nameserver:\n  - 223.5.5.5\n  - 119.29.29.29\n  filter:\n    - a\n    - b\nmode: rule\n";
        let values = read(text, &fields).expect("read");
        assert_eq!(values["dns.enable"], json!(true));
        assert_eq!(values["mode"], json!("rule"));
        let next = write(
            text,
            &fields,
            &BTreeMap::from([("mode".to_string(), Some(json!("global")))]),
        )
        .expect("write");
        assert!(next.contains("  - 119.29.29.29\n"));
        assert!(next.contains("mode: global\n"));
    }

    #[test]
    fn indentless_sequences_are_skipped_without_swallowing_siblings() {
        let fields = fields(json!({
            "format": "yaml",
            "fields": [{"key": "mode", "type": "string"}]
        }));
        let text = "listeners:\n- name: tproxy-tcp\n  port: 7895\nmode: rule\n";
        let values = read(text, &fields).expect("read");
        assert_eq!(values["mode"], json!("rule"));
        let next = write(
            text,
            &fields,
            &BTreeMap::from([("mode".to_string(), Some(json!("global")))]),
        )
        .expect("write");
        assert!(next.contains("mode: global\n"));
        assert!(next.contains("- name: tproxy-tcp\n  port: 7895\n"));
    }
}

#[cfg(test)]
mod sequence_tests {
    use super::*;
    use crate::manage::model::config_schema::{parse_schema, ConfigSchema};
    use serde_json::json;

    fn schema(value: Value) -> ConfigSchema {
        parse_schema(&serde_json::to_vec(&value).expect("json")).expect("schema")
    }

    #[test]
    fn reads_and_replaces_a_scalar_sequence() {
        let schema = schema(json!({
            "schema": 2, "format": "yaml",
            "fields": [{"key": "dns", "type": "object", "fields": [
                {"key": "enable", "type": "bool"},
                {"key": "fake-ip-filter", "type": "array", "items": {"type": "string"}}
            ]}]
        }));
        let text = "dns:\n  enable: true\n  fake-ip-filter:\n    - \"*.lan\"\n    - \"*.local\"\n";
        let fields = schema.expand(&BTreeMap::new()).expect("expand");
        let values = read(text, &fields).expect("read");
        assert_eq!(values["dns.fake-ip-filter"], json!(["*.lan", "*.local"]));
        let field = fields
            .iter()
            .find(|field| field.key == "dns.fake-ip-filter")
            .expect("field");
        let next =
            replace_array(text, "dns.fake-ip-filter", &[json!("*.test")], field).expect("replace");
        assert!(
            next.contains("  fake-ip-filter:\n    - \"*.test\"\n"),
            "{next}"
        );
        assert!(next.contains("enable: true"), "{next}");
    }

    #[test]
    fn reads_and_replaces_an_object_sequence() {
        let schema = schema(json!({
            "schema": 2, "format": "yaml",
            "fields": [{"key": "provider", "type": "array", "minItems": 1,
                "items": {"type": "object", "fields": [
                    {"key": "zone", "type": "string", "required": true},
                    {"key": "ttl", "type": "integer"}
                ]}}]
        }));
        let text = "note: keep\nprovider:\n  - zone: a.example\n    ttl: 60\n  - zone: b.example\n";
        let mut counts = BTreeMap::new();
        counts.insert("provider".to_string(), 2);
        let fields = schema.expand(&counts).expect("expand");
        let values = read(text, &fields).expect("read");
        assert_eq!(values["provider.0.zone"], json!("a.example"));
        assert_eq!(values["provider.1.zone"], json!("b.example"));
        let node = schema.array_node("provider").expect("array");
        let next = replace_array(
            text,
            "provider",
            &[json!({"zone": "c.example", "ttl": 30})],
            node,
        )
        .expect("replace");
        assert!(next.contains("note: keep"), "{next}");
        assert!(
            next.contains("  - zone: c.example\n    ttl: 30\n"),
            "{next}"
        );
        assert!(!next.contains("a.example"), "{next}");
    }

    #[test]
    fn counts_sequence_items() {
        let text = "provider:\n  - zone: a\n  - zone: b\n";
        let counts = counts(text, &["provider".to_string()]).expect("counts");
        assert_eq!(counts["provider"], 2);
    }
}
