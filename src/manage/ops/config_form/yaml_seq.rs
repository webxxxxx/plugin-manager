//! YAML 序列（`- ` 缩进）的解析与渲染；映射的标量逻辑仍在 yaml.rs。

use std::collections::BTreeMap;

use serde_json::Value;

use super::newline_of;
use super::yaml::{format_yaml, indentation, split_key, value_is_empty, yaml_key, Doc};
use super::Line;
use crate::manage::model::config_schema::{ConfigField, FieldType};

impl Sequence {
    pub(super) fn len(&self) -> usize {
        if self.scalar_items {
            self.scalars.len()
        } else {
            self.objects.len()
        }
    }
}

#[derive(Debug, Clone)]
pub(super) struct Sequence {
    pub(super) key_line: usize,
    pub(super) key_indent: usize,
    pub(super) item_indent: usize,
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) scalar_items: bool,
    pub(super) scalars: Vec<String>,
    pub(super) objects: Vec<BTreeMap<String, String>>,
}

pub(super) fn parse_sequence(
    lines: &[Line],
    start: usize,
    key_indent: usize,
    item_indent: usize,
) -> Result<(Sequence, usize), String> {
    let mut index = start;
    let mut scalars = Vec::new();
    let mut objects = Vec::new();
    let mut scalar_items: Option<bool> = None;
    while index < lines.len() {
        let body = &lines[index].body;
        let trimmed = body.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            index += 1;
            continue;
        }
        let indent = indentation(body)?;
        if indent < item_indent {
            break;
        }
        if indent > item_indent {
            return Err(format!("第 {} 行的 YAML 序列缩进不合法", index + 1));
        }
        if trimmed != "-" && !trimmed.starts_with("- ") {
            break;
        }
        let after = &body[item_indent + 1..];
        let rest_start = item_indent + 1 + (after.len() - after.trim_start().len());
        let rest = &body[rest_start..];
        if rest.is_empty() || rest.starts_with('#') {
            set_item_kind(&mut scalar_items, false)?;
            let mut fields = BTreeMap::new();
            index += 1;
            parse_item_fields(lines, &mut index, item_indent, &mut fields)?;
            objects.push(fields);
        } else if let Some((key, value)) = item_key(rest) {
            set_item_kind(&mut scalar_items, false)?;
            if value_is_empty(value) && next_content_indent(lines, index + 1)? > item_indent {
                return Err("YAML 数组元素里的嵌套结构暂不支持".to_string());
            }
            let mut fields = BTreeMap::new();
            fields.insert(key, value.to_string());
            index += 1;
            parse_item_fields(lines, &mut index, item_indent, &mut fields)?;
            objects.push(fields);
        } else {
            set_item_kind(&mut scalar_items, true)?;
            scalars.push(rest.to_string());
            index += 1;
        }
    }
    if scalars.is_empty() && objects.is_empty() {
        return Err("YAML 序列没有元素".to_string());
    }
    Ok((
        Sequence {
            key_line: start,
            key_indent,
            item_indent,
            start,
            end: index,
            scalar_items: scalar_items == Some(true),
            scalars,
            objects,
        },
        index,
    ))
}

fn set_item_kind(kind: &mut Option<bool>, scalar: bool) -> Result<(), String> {
    match kind {
        None => {
            *kind = Some(scalar);
            Ok(())
        }
        Some(previous) if *previous == scalar => Ok(()),
        _ => Err("YAML 数组里同时出现标量元素和对象元素".to_string()),
    }
}

fn parse_item_fields(
    lines: &[Line],
    index: &mut usize,
    item_indent: usize,
    fields: &mut BTreeMap<String, String>,
) -> Result<(), String> {
    while *index < lines.len() {
        let body = &lines[*index].body;
        let trimmed = body.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            *index += 1;
            continue;
        }
        let indent = indentation(body)?;
        if indent <= item_indent {
            break;
        }
        if trimmed == "-" || trimmed.starts_with("- ") {
            return Err("YAML 数组元素里的嵌套数组暂不支持".to_string());
        }
        let (key, value) =
            split_key(body).ok_or_else(|| format!("第 {} 行不是 key: value", *index + 1))?;
        if value_is_empty(value) && next_content_indent(lines, *index + 1)? > indent {
            return Err("YAML 数组元素里的嵌套结构暂不支持".to_string());
        }
        if fields.insert(key, value.to_string()).is_some() {
            return Err(format!("YAML 数组元素里有重复键：第 {} 行", *index + 1));
        }
        *index += 1;
    }
    Ok(())
}

fn next_content_indent(lines: &[Line], mut index: usize) -> Result<usize, String> {
    while index < lines.len() {
        let trimmed = lines[index].body.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed == "..." || trimmed == "---" {
            index += 1;
            continue;
        }
        return indentation(&lines[index].body);
    }
    Ok(0)
}

fn item_key(text: &str) -> Option<(String, &str)> {
    if text.starts_with('"') || text.starts_with('\'') {
        return split_key(text);
    }
    let bytes = text.as_bytes();
    for (index, byte) in bytes.iter().enumerate() {
        if *byte == b':' && (index + 1 == bytes.len() || bytes[index + 1] == b' ') {
            let key = text[..index].trim();
            if key.is_empty() || key.contains(['{', '[', '&', '*', '!']) {
                return None;
            }
            return Some((key.to_string(), &text[index + 1..]));
        }
    }
    None
}

pub(super) fn render_sequence(
    item_indent: usize,
    elements: &[Value],
    items: &ConfigField,
    newline: &str,
) -> Result<Vec<Line>, String> {
    let mut lines = Vec::new();
    for (index, element) in elements.iter().enumerate() {
        if items.kind == FieldType::Object {
            let object = element
                .as_object()
                .ok_or_else(|| format!("数组元素 {index} 不是对象"))?;
            let mut first = true;
            for child in &items.fields {
                let Some(value) = object.get(&child.key) else {
                    continue;
                };
                if value.is_null() {
                    continue;
                }
                if child.kind == FieldType::Object {
                    return Err(format!(
                        "字段 {} 是嵌套对象，YAML 数组整组替换暂不支持",
                        child.key
                    ));
                }
                let rendered = format_yaml(child, value)?;
                let prefix = if first {
                    format!("{}- ", " ".repeat(item_indent))
                } else {
                    format!("{}  ", " ".repeat(item_indent))
                };
                lines.push(Line {
                    body: format!("{prefix}{}: {rendered}", yaml_key(&child.key)),
                    terminator: newline.to_string(),
                });
                first = false;
            }
            if first {
                return Err(format!("数组元素 {index} 为空，无法写回 YAML"));
            }
        } else {
            let rendered = format_yaml(items, element)?;
            lines.push(Line {
                body: format!("{}- {rendered}", " ".repeat(item_indent)),
                terminator: newline.to_string(),
            });
        }
    }
    Ok(lines)
}

pub(super) fn replace_array(
    text: &str,
    path: &str,
    elements: &[Value],
    field: &ConfigField,
) -> Result<String, String> {
    let items = field
        .items
        .as_deref()
        .ok_or_else(|| format!("字段 {path} 的数组缺少 items"))?;
    let mut doc = Doc::parse(text)?;
    let newline = newline_of(&doc.lines).to_string();
    let key = path.rsplit('.').next().unwrap_or(path);
    if let Some(sequence) = doc.sequences.get(path).cloned() {
        if elements.is_empty() {
            doc.lines[sequence.key_line].body =
                format!("{}{}: []", " ".repeat(sequence.key_indent), yaml_key(key));
            doc.lines.drain(sequence.start..sequence.end);
        } else {
            let rendered = render_sequence(sequence.item_indent, elements, items, &newline)?;
            doc.lines.splice(sequence.start..sequence.end, rendered);
        }
        return Ok(doc.render());
    }
    let (key_indent, insert_at) = insertion_point(&doc, path)?;
    let mut new_lines = Vec::new();
    if elements.is_empty() {
        new_lines.push(Line {
            body: format!("{}{}: []", " ".repeat(key_indent), yaml_key(key)),
            terminator: newline.clone(),
        });
    } else {
        new_lines.push(Line {
            body: format!("{}{}:", " ".repeat(key_indent), yaml_key(key)),
            terminator: newline.clone(),
        });
        new_lines.extend(render_sequence(key_indent + 2, elements, items, &newline)?);
    }
    if insert_at > 0 && doc.lines[insert_at - 1].terminator.is_empty() {
        doc.lines[insert_at - 1].terminator = newline;
    }
    doc.lines.splice(insert_at..insert_at, new_lines);
    Ok(doc.render())
}

fn insertion_point(doc: &Doc, path: &str) -> Result<(usize, usize), String> {
    if let Some(entry) = doc.entries.get(path) {
        return Ok((entry.indent, entry.index + 1));
    }
    let Some((parent, _)) = path.rsplit_once('.') else {
        let end = doc
            .lines
            .iter()
            .position(|line| line.body.trim() == "...")
            .unwrap_or(doc.lines.len());
        return Ok((0, end));
    };
    let Some(entry) = doc.entries.get(parent) else {
        return Err(format!("YAML 父级不存在：{parent}"));
    };
    let mut end = entry.index + 1;
    let mut index = entry.index + 1;
    while index < doc.lines.len() {
        let body = &doc.lines[index].body;
        let trimmed = body.trim();
        if trimmed.is_empty() {
            index += 1;
            end = index;
            continue;
        }
        if indentation(body)? <= entry.indent {
            break;
        }
        index += 1;
        end = index;
    }
    Ok((entry.indent + 2, end))
}

pub(super) fn remove_array(text: &str, path: &str) -> Result<String, String> {
    let mut doc = Doc::parse(text)?;
    if let Some(sequence) = doc.sequences.get(path).cloned() {
        doc.lines.drain(sequence.key_line..sequence.end);
    } else if let Some(entry) = doc.entries.get(path).cloned() {
        doc.lines.remove(entry.index);
    }
    Ok(doc.render())
}
