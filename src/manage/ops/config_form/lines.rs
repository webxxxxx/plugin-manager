//! INI / 纯文本适配器：按行保存原文，只替换字段的值，注释和未知行原样保留。

use std::collections::BTreeMap;

use serde_json::Value;

use super::{
    comment_start, join_lines, newline_of, parse_scalar, quote_if_needed, split_lines, Line,
};
pub(super) fn counts(_text: &str, paths: &[String]) -> Result<BTreeMap<String, usize>, String> {
    if paths.is_empty() {
        Ok(BTreeMap::new())
    } else {
        Err("INI/text 格式的数组字段暂不支持表单编辑，请用原文编辑器".to_string())
    }
}

use crate::manage::model::config_schema::{parse_bool, ConfigField, ConfigFormat, FieldType};

struct Doc {
    bom: bool,
    lines: Vec<Line>,
    entries: BTreeMap<(String, String), usize>,
    sections: bool,
}

impl Doc {
    fn parse(format: ConfigFormat, text: &str) -> Result<Doc, String> {
        let sections = format == ConfigFormat::Ini;
        let (bom, lines) = split_lines(text);
        let mut entries = BTreeMap::new();
        let mut current = String::new();
        for (index, line) in lines.iter().enumerate() {
            let trimmed = line.body.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
                continue;
            }
            if sections && trimmed.starts_with('[') {
                current = parse_section(trimmed)
                    .ok_or_else(|| format!("第 {} 行无法解析为 [section]", index + 1))?;
                continue;
            }
            let Some((key, _)) = split_assignment(&line.body) else {
                continue;
            };
            if key.is_empty() || key.chars().any(char::is_control) {
                return Err(format!("第 {} 行的键为空或含控制字符", index + 1));
            }
            let slot = (current.clone(), key.to_string());
            if entries.insert(slot.clone(), index).is_some() {
                return Err(format!(
                    "重复的键：{}{}",
                    if slot.0.is_empty() {
                        String::new()
                    } else {
                        format!("[{}] ", slot.0)
                    },
                    slot.1
                ));
            }
        }
        Ok(Doc {
            bom,
            lines,
            entries,
            sections,
        })
    }

    fn value(&self, section: &str, key: &str) -> Result<Option<String>, String> {
        let Some(index) = self
            .entries
            .get(&(section.to_string(), key.to_string()))
            .copied()
        else {
            return Ok(None);
        };
        let body = &self.lines[index].body;
        let (_, raw) = split_assignment(body).ok_or_else(|| "字段行缺少 =".to_string())?;
        parse_scalar(raw, false).map(Some)
    }

    fn reindex(&mut self) {
        self.entries.clear();
        let mut current = String::new();
        for (index, line) in self.lines.iter().enumerate() {
            let trimmed = line.body.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
                continue;
            }
            if self.sections && trimmed.starts_with('[') {
                if let Some(section) = parse_section(trimmed) {
                    current = section;
                }
                continue;
            }
            if let Some((key, _)) = split_assignment(&line.body) {
                self.entries
                    .insert((current.clone(), key.to_string()), index);
            }
        }
    }

    fn insert(&mut self, section: &str, key: &str, value: &str) -> Result<(), String> {
        let newline = newline_of(&self.lines);
        let text = if self.sections {
            format!("{} = {}", key, value)
        } else {
            format!("{}={}", key, value)
        };
        if !self.sections || section.is_empty() {
            let index = if self.sections {
                self.lines
                    .iter()
                    .position(|line| line.body.trim_start().starts_with('['))
                    .unwrap_or(self.lines.len())
            } else {
                self.lines.len()
            };
            insert_line(&mut self.lines, index, text, newline);
            self.reindex();
            return Ok(());
        }
        let header = self
            .lines
            .iter()
            .position(|line| parse_section(line.body.trim()).is_some_and(|name| name == section))
            .ok_or_else(|| format!("找不到 section [{section}]"))?;
        let end = self.lines[header + 1..]
            .iter()
            .position(|line| line.body.trim_start().starts_with('['))
            .map(|offset| header + 1 + offset)
            .unwrap_or(self.lines.len());
        insert_line(&mut self.lines, end, text, newline);
        self.reindex();
        Ok(())
    }

    fn append_section(&mut self, section: &str, key: &str, value: &str) {
        let newline = newline_of(&self.lines);
        prepare_append(&mut self.lines, newline);
        self.lines.push(Line {
            body: format!("[{}]", section),
            terminator: newline.to_string(),
        });
        self.lines.push(Line {
            body: format!("{} = {}", key, value),
            terminator: newline.to_string(),
        });
        self.reindex();
    }

    fn remove(&mut self, section: &str, key: &str) -> Result<(), String> {
        let Some(index) = self
            .entries
            .get(&(section.to_string(), key.to_string()))
            .copied()
        else {
            return Ok(());
        };
        self.lines.remove(index);
        self.reindex();
        Ok(())
    }

    fn canonicalize_text(&mut self, fields: &[ConfigField]) {
        for line in &mut self.lines {
            let body = line.body.clone();
            let trimmed = body.trim_start();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let Some((key, _)) = split_assignment(&body) else {
                continue;
            };
            if !fields.iter().any(|field| field.key == key) {
                continue;
            }
            let Some(equal) = body.find('=') else {
                continue;
            };
            let indent = body.len() - trimmed.len();
            let raw = body[equal + 1..].trim_start();
            line.body = format!("{}{}={}", &body[..indent], key, raw);
        }
        self.reindex();
    }

    fn render(self) -> String {
        join_lines(self.bom, &self.lines)
    }
}

pub(super) fn read(
    format: ConfigFormat,
    text: &str,
    fields: &[ConfigField],
) -> Result<BTreeMap<String, Value>, String> {
    let doc = Doc::parse(format, text)?;
    let mut values = BTreeMap::new();
    for field in fields {
        let (section, key) = location(format, field);
        let Some(raw) = doc.value(section, key)? else {
            continue;
        };
        values.insert(field.key.clone(), parse_field(field, &raw)?);
    }
    Ok(values)
}

pub(super) fn write(
    format: ConfigFormat,
    text: &str,
    fields: &[ConfigField],
    changes: &BTreeMap<String, Option<Value>>,
) -> Result<String, String> {
    let mut doc = Doc::parse(format, text)?;
    if format == ConfigFormat::Text {
        doc.canonicalize_text(fields);
    }
    for (key, value) in changes {
        let field = fields
            .iter()
            .find(|field| field.key == *key)
            .ok_or_else(|| format!("schema 里没有字段 {key}"))?;
        let (section, option) = location(format, field);
        match value {
            Some(value) => {
                let encoded = format_field(field, value)?;
                match doc
                    .entries
                    .get(&(section.to_string(), option.to_string()))
                    .copied()
                {
                    Some(index) => {
                        let body = &doc.lines[index].body;
                        let (_, raw) = split_assignment(body)
                            .ok_or_else(|| format!("字段 {key} 的行缺少 ="))?;
                        let comment = comment_start(raw, true, true);
                        let next = super::replace_after_separator(
                            body,
                            '=',
                            &encoded,
                            comment,
                            format == ConfigFormat::Ini,
                            format == ConfigFormat::Ini,
                        )
                        .ok_or_else(|| format!("字段 {key} 的行缺少 ="))?;
                        doc.lines[index].body = next;
                    }
                    None => {
                        if format == ConfigFormat::Ini && !section.is_empty() {
                            if doc.lines.iter().any(|line| {
                                parse_section(line.body.trim()).is_some_and(|name| name == section)
                            }) {
                                doc.insert(section, option, &encoded)?;
                            } else {
                                doc.append_section(section, option, &encoded);
                            }
                        } else {
                            doc.insert(section, option, &encoded)?;
                        }
                    }
                }
            }
            None => doc.remove(section, option)?,
        }
    }
    Ok(doc.render())
}

fn location(format: ConfigFormat, field: &ConfigField) -> (&str, &str) {
    if format == ConfigFormat::Ini {
        field
            .key
            .split_once('.')
            .unwrap_or(("", field.key.as_str()))
    } else {
        ("", field.key.as_str())
    }
}

fn parse_field(field: &ConfigField, raw: &str) -> Result<Value, String> {
    let raw = raw.trim();
    match field.kind {
        FieldType::String | FieldType::Enum => Ok(Value::String(raw.to_string())),
        FieldType::Text => Err(format!("字段 {} 是多行文本，不能放在一行配置里", field.key)),
        FieldType::Object | FieldType::Array => {
            Err(format!("字段 {} 的类型需要 schema v2 表单", field.key))
        }
        FieldType::Bool => parse_bool(raw)
            .map(Value::Bool)
            .ok_or_else(|| format!("字段 {} 不是布尔值：{:?}", field.key, raw)),
        FieldType::Integer => raw
            .parse::<i64>()
            .map(|value| Value::Number(value.into()))
            .map_err(|_| format!("字段 {} 不是整数：{:?}", field.key, raw)),
        FieldType::Number => {
            let value = raw
                .parse::<f64>()
                .map_err(|_| format!("字段 {} 不是数字：{:?}", field.key, raw))?;
            if !value.is_finite() {
                return Err(format!("字段 {} 不是有限数字：{:?}", field.key, raw));
            }
            let number = serde_json::Number::from_f64(value)
                .ok_or_else(|| format!("字段 {} 不是有限数字：{:?}", field.key, raw))?;
            Ok(Value::Number(number))
        }
        FieldType::Multi => {
            let separator = field.separator.as_deref().unwrap_or(",");
            let items = if raw.is_empty() {
                Vec::new()
            } else {
                raw.split(separator)
                    .map(str::trim)
                    .filter(|item| !item.is_empty())
                    .map(|item| Value::String(item.to_string()))
                    .collect()
            };
            Ok(Value::Array(items))
        }
    }
}

fn format_field(field: &ConfigField, value: &Value) -> Result<String, String> {
    match field.kind {
        FieldType::String | FieldType::Enum => {
            let text = value
                .as_str()
                .ok_or_else(|| format!("字段 {} 必须是字符串", field.key))?;
            if text.contains(['\n', '\r', '\0']) {
                return Err(format!("字段 {} 只能是单行", field.key));
            }
            Ok(quote_if_needed(text))
        }
        FieldType::Text => Err(format!("字段 {} 是多行文本，不能放在一行配置里", field.key)),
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
                if value.fract() == 0.0 {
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
            let separator = field.separator.as_deref().unwrap_or(",");
            let mut parts = Vec::with_capacity(items.len());
            for item in items {
                let text = item
                    .as_str()
                    .ok_or_else(|| format!("字段 {} 的选项必须是字符串", field.key))?;
                if text.contains(['\n', '\r', '\0']) || text.contains(separator) {
                    return Err(format!(
                        "字段 {} 的值不能包含换行或分隔符 {:?}",
                        field.key, separator
                    ));
                }
                parts.push(text.to_string());
            }
            Ok(parts.join(separator))
        }
    }
}

fn split_assignment(body: &str) -> Option<(&str, &str)> {
    let (key, value) = body.split_once('=')?;
    Some((key.trim(), value))
}

fn parse_section(trimmed: &str) -> Option<String> {
    let rest = trimmed.strip_prefix('[')?;
    let end = rest.find(']')?;
    let section = rest[..end].trim();
    if section.is_empty() {
        return None;
    }
    let after = rest[end + 1..].trim();
    if !after.is_empty() && !after.starts_with('#') && !after.starts_with(';') {
        return None;
    }
    Some(section.to_string())
}

fn insert_line(lines: &mut Vec<Line>, index: usize, body: String, newline: &str) {
    if index > 0 && lines[index - 1].terminator.is_empty() {
        lines[index - 1].terminator = newline.to_string();
    }
    lines.insert(
        index,
        Line {
            body,
            terminator: newline.to_string(),
        },
    );
}

fn prepare_append(lines: &mut [Line], newline: &str) {
    if lines.last().is_some_and(|line| line.terminator.is_empty()) {
        if let Some(last) = lines.last_mut() {
            last.terminator = newline.to_string();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn schema(format: &str, fields: Value) -> Vec<ConfigField> {
        super::super::expanded_fields(json!({"format": format, "fields": fields}))
    }

    #[test]
    fn ini_reads_sections_and_preserves_unknown_lines_on_write() {
        let fields = schema(
            "ini",
            json!([
                {"key": "server.bind", "type": "string"},
                {"key": "server.port", "type": "integer"},
                {"key": "debug", "type": "bool"}
            ]),
        );
        let text = "# head\r\n[server]\r\nbind = 127.0.0.1 # loopback\r\nport = 8080\r\n\r\n[other]\r\nkeep = yes\r\n";
        let values = read(ConfigFormat::Ini, text, &fields).expect("read");
        assert_eq!(values["server.bind"], json!("127.0.0.1"));
        assert_eq!(values["server.port"], json!(8080));
        assert!(!values.contains_key("debug"));

        let mut changes = BTreeMap::new();
        changes.insert("server.bind".to_string(), Some(json!("0.0.0.0")));
        changes.insert("server.port".to_string(), None);
        changes.insert("debug".to_string(), Some(json!(true)));
        let next = write(ConfigFormat::Ini, text, &fields, &changes).expect("write");
        assert!(next.contains("# head\r\n"));
        assert!(next.contains("bind = 0.0.0.0 # loopback\r\n"));
        assert!(!next.contains("port = 8080"));
        assert!(next.contains("[other]\r\nkeep = yes\r\n"));
        assert!(next.contains("[debug]") || next.contains("debug = true"));
        let values = read(ConfigFormat::Ini, &next, &fields).expect("reread");
        assert_eq!(values["server.bind"], json!("0.0.0.0"));
        assert_eq!(values["debug"], json!(true));
    }

    #[test]
    fn a_new_section_is_appended_without_touching_the_old_text() {
        let fields = schema("ini", json!([{"key": "panel.theme", "type": "string"}]));
        let next = write(
            ConfigFormat::Ini,
            "[server]\nbind = x\n",
            &fields,
            &BTreeMap::from([("panel.theme".to_string(), Some(json!("dark")))]),
        )
        .expect("write");
        assert!(next.contains("[server]\nbind = x\n"));
        assert!(next.contains("[panel]\ntheme = dark\n"));
    }

    #[test]
    fn text_uses_key_value_lines_and_rejects_duplicates() {
        let fields = schema(
            "text",
            json!([
                {"key": "NAME", "type": "string"},
                {"key": "COUNT", "type": "integer"}
            ]),
        );
        let values = read(ConfigFormat::Text, "NAME = demo\nCOUNT = 3\n", &fields).expect("read");
        assert_eq!(values["NAME"], json!("demo"));
        assert_eq!(values["COUNT"], json!(3));
        assert!(read(ConfigFormat::Text, "NAME = a\nNAME = b\n", &fields).is_err());
        let next = write(
            ConfigFormat::Text,
            "NAME = demo\n",
            &fields,
            &BTreeMap::from([("COUNT".to_string(), Some(json!(4)))]),
        )
        .expect("write");
        assert_eq!(next, "NAME=demo\nCOUNT=4\n");
    }

    #[test]
    fn text_repairs_spaced_assignments_on_write() {
        let fields = schema(
            "text",
            json!([
                {"key": "NAME", "type": "string"},
                {"key": "COUNT", "type": "integer"}
            ]),
        );
        let next = write(
            ConfigFormat::Text,
            " NAME = demo\nCOUNT = 3\n",
            &fields,
            &BTreeMap::from([("COUNT".to_string(), Some(json!(4)))]),
        )
        .expect("write");
        assert_eq!(next, " NAME=demo\nCOUNT=4\n");
    }

    #[test]
    fn quotes_and_comments_round_trip() {
        let fields = schema("ini", json!([{"key": "name", "type": "string"}]));
        let values = read(ConfigFormat::Ini, "name = \"a ; b # c\"\n", &fields).expect("read");
        assert_eq!(values["name"], json!("a ; b # c"));
        let next = write(
            ConfigFormat::Ini,
            "name = old # keep\n",
            &fields,
            &BTreeMap::from([("name".to_string(), Some(json!("a ; b # c")))]),
        )
        .expect("write");
        assert!(next.contains("# keep"));
        assert!(!next.contains("name = old"));
    }
}
