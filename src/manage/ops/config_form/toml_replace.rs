//! TOML 对象数组的整组替换：按 `[[array]]` 块区间删除后重写。

use serde_json::Value;

use super::toml::{format_field, toml_key, Doc};
use super::{join_lines, newline_of, split_lines, Line};
use crate::manage::model::config_schema::{ConfigField, FieldType};

pub(super) fn replace_array(
    text: &str,
    path: &str,
    elements: &[Value],
    array: &ConfigField,
) -> Result<String, String> {
    let items = array
        .items
        .as_deref()
        .ok_or_else(|| format!("数组 {path} 缺少 items 模板"))?;
    if items.fields.iter().any(|field| {
        field.kind == FieldType::Object
            || (field.kind == FieldType::Array
                && field
                    .items
                    .as_deref()
                    .is_some_and(|item| item.kind == FieldType::Object))
    }) {
        return Err(format!(
            "字段 {path} 的元素里有嵌套结构，TOML 整组替换暂不支持"
        ));
    }
    let doc = Doc::parse(text)?;
    let prefix = format!("{path}.");
    let mut headers: Vec<usize> = doc
        .sections
        .iter()
        .filter(|(key, section)| {
            section.array
                && key
                    .strip_prefix(&prefix)
                    .is_some_and(|rest| !rest.contains('.') && rest.parse::<usize>().is_ok())
        })
        .map(|(_, section)| section.index)
        .collect();
    headers.sort_unstable();
    let (bom, mut lines) = split_lines(text);
    let newline = newline_of(&lines).to_string();
    let blocks = render_blocks(path, elements, items, &newline)?;
    match (headers.first(), headers.last()) {
        (Some(start), Some(last)) => {
            let end = doc
                .sections
                .values()
                .map(|section| section.index)
                .filter(|index| index > last)
                .min()
                .unwrap_or(lines.len());
            lines.splice(*start..end, blocks);
        }
        _ => {
            if let Some(last) = lines.last_mut() {
                if last.terminator.is_empty() {
                    last.terminator = newline.clone();
                }
            }
            if !lines.is_empty() {
                lines.push(Line {
                    body: String::new(),
                    terminator: newline.clone(),
                });
            }
            lines.extend(blocks);
        }
    }
    Ok(join_lines(bom, &lines))
}

fn render_blocks(
    path: &str,
    elements: &[Value],
    items: &ConfigField,
    newline: &str,
) -> Result<Vec<Line>, String> {
    let mut lines = Vec::new();
    for (index, element) in elements.iter().enumerate() {
        let object = element
            .as_object()
            .ok_or_else(|| format!("{path}[{index}] 不是对象"))?;
        if index > 0 {
            lines.push(Line {
                body: String::new(),
                terminator: newline.to_string(),
            });
        }
        lines.push(Line {
            body: format!("[[{path}]]"),
            terminator: newline.to_string(),
        });
        for field in &items.fields {
            let Some(value) = object.get(&field.key) else {
                continue;
            };
            if value.is_null() {
                continue;
            }
            let rendered = format_field(field, value)?;
            lines.push(Line {
                body: format!("{} = {rendered}", toml_key(&field.key)),
                terminator: newline.to_string(),
            });
        }
    }
    Ok(lines)
}
