//! JSON 适配器：完整解析对象、保留未知键，按点路径定位字段。

use std::collections::BTreeMap;

use serde_json::{Map, Value};

use crate::manage::model::config_schema::{ConfigField, FieldType};

pub(super) fn read(text: &str, fields: &[ConfigField]) -> Result<BTreeMap<String, Value>, String> {
    let root = parse_root(text)?;
    let object = root
        .as_object()
        .ok_or_else(|| "JSON 配置的根必须是对象".to_string())?;
    let mut values = BTreeMap::new();
    for field in fields {
        let Some(value) = get_path(object, &field.key)? else {
            continue;
        };
        if value.is_null() {
            continue;
        }
        check_read_type(field, value)?;
        values.insert(field.key.clone(), value.clone());
    }
    Ok(values)
}

pub(super) fn counts(text: &str, paths: &[String]) -> Result<BTreeMap<String, usize>, String> {
    let root = parse_root(text)?;
    let object = root
        .as_object()
        .ok_or_else(|| "JSON 配置的根必须是对象".to_string())?;
    let mut counts = BTreeMap::new();
    for path in paths {
        if let Some(value) = get_path(object, path)? {
            if let Some(items) = value.as_array() {
                counts.insert(path.clone(), items.len());
            }
        }
    }
    Ok(counts)
}

pub(super) fn write(
    text: &str,
    fields: &[ConfigField],
    changes: &BTreeMap<String, Option<Value>>,
) -> Result<String, String> {
    let (bom, body) = match text.strip_prefix('\u{feff}') {
        Some(rest) => (true, rest),
        None => (false, text),
    };
    let mut root = if body.trim().is_empty() {
        Value::Object(Map::new())
    } else {
        serde_json::from_str::<Value>(body)
            .map_err(|error| format!("现有配置不是合法 JSON：{error}"))?
    };
    if !root.is_object() {
        return Err("JSON 配置的根必须是对象".to_string());
    }
    for (key, value) in changes {
        let field = fields
            .iter()
            .find(|field| field.key == *key)
            .ok_or_else(|| format!("schema 里没有字段 {key}"))?;
        match value {
            Some(value) => set_path(&mut root, &field.key, value.clone())?,
            None => remove_path(&mut root, &field.key)?,
        }
    }
    render(bom, body, &root)
}

pub(super) fn replace_array(text: &str, path: &str, elements: &[Value]) -> Result<String, String> {
    let (bom, body) = match text.strip_prefix('\u{feff}') {
        Some(rest) => (true, rest),
        None => (false, text),
    };
    let mut root = parse_root(text)?;
    if !root.is_object() {
        return Err("JSON 配置的根必须是对象".to_string());
    }
    set_path(&mut root, path, Value::Array(elements.to_vec()))?;
    render(bom, body, &root)
}

fn render(bom: bool, original: &str, root: &Value) -> Result<String, String> {
    let mut output =
        serde_json::to_string_pretty(root).map_err(|error| format!("序列化 JSON 失败：{error}"))?;
    if original.is_empty() || original.ends_with('\n') {
        output.push('\n');
    }
    if bom {
        output.insert(0, '\u{feff}');
    }
    Ok(output)
}

fn parse_root(text: &str) -> Result<Value, String> {
    let body = text.strip_prefix('\u{feff}').unwrap_or(text);
    if body.trim().is_empty() {
        return Ok(Value::Object(Map::new()));
    }
    serde_json::from_str(body).map_err(|error| format!("现有配置不是合法 JSON：{error}"))
}

fn check_read_type(field: &ConfigField, value: &Value) -> Result<(), String> {
    let ok = match field.kind {
        FieldType::String | FieldType::Text | FieldType::Enum => value.is_string(),
        FieldType::Bool => value.is_boolean(),
        FieldType::Integer => value.is_i64() || value.is_u64(),
        FieldType::Number => value.is_number(),
        FieldType::Multi => value
            .as_array()
            .is_some_and(|items| items.iter().all(Value::is_string)),
        FieldType::Object => value.is_object(),
        FieldType::Array => value.is_array(),
    };
    if ok {
        Ok(())
    } else {
        Err(format!(
            "字段 {} 的值不是 {} 类型",
            field.key,
            field.kind.code()
        ))
    }
}

fn segments(key: &str) -> impl Iterator<Item = &str> {
    key.split('.')
}

fn get_path<'a>(object: &'a Map<String, Value>, key: &str) -> Result<Option<&'a Value>, String> {
    let mut parts = segments(key);
    let first = parts.next().ok_or_else(|| format!("字段 {key} 为空"))?;
    let Some(mut current) = object.get(first) else {
        return Ok(None);
    };
    for part in parts {
        if current.is_null() {
            return Ok(None);
        }
        current = match current {
            Value::Object(map) => match map.get(part) {
                Some(next) => next,
                None => return Ok(None),
            },
            Value::Array(items) => match array_index(key, part)? {
                Some(index) => match items.get(index) {
                    Some(next) => next,
                    None => return Ok(None),
                },
                None => return Err(format!("字段 {key} 的父级是数组，段 {part} 不是下标")),
            },
            _ => return Err(format!("字段 {key} 的父级不是对象或数组")),
        };
    }
    Ok(Some(current))
}

fn array_index(key: &str, part: &str) -> Result<Option<usize>, String> {
    if part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()) {
        return Ok(None);
    }
    part.parse::<usize>()
        .map(Some)
        .map_err(|_| format!("字段 {key} 的数组下标超出范围: {part}"))
}

fn set_path(root: &mut Value, key: &str, value: Value) -> Result<(), String> {
    let parts: Vec<&str> = segments(key).collect();
    let mut current = root;
    for (position, part) in parts.iter().enumerate() {
        let last = position + 1 == parts.len();
        if last {
            match current {
                Value::Object(map) => {
                    map.insert((*part).to_string(), value);
                    return Ok(());
                }
                Value::Array(items) => {
                    let index = array_index(key, part)?
                        .ok_or_else(|| format!("字段 {key} 的父级是数组，段 {part} 不是下标"))?;
                    if index >= items.len() {
                        items.resize(index + 1, Value::Null);
                    }
                    items[index] = value;
                    return Ok(());
                }
                _ => return Err(format!("字段 {key} 的父级不是对象或数组")),
            }
        }
        let next_is_index = parts[position + 1]
            .bytes()
            .all(|byte| byte.is_ascii_digit());
        if current.is_null() {
            *current = if next_is_index {
                Value::Array(Vec::new())
            } else {
                Value::Object(Map::new())
            };
        }
        current = match current {
            Value::Object(map) => map.entry((*part).to_string()).or_insert_with(|| {
                if next_is_index {
                    Value::Array(Vec::new())
                } else {
                    Value::Object(Map::new())
                }
            }),
            Value::Array(items) => {
                let index = array_index(key, part)?
                    .ok_or_else(|| format!("字段 {key} 的父级是数组，段 {part} 不是下标"))?;
                if index >= items.len() {
                    items.resize(index + 1, Value::Null);
                }
                &mut items[index]
            }
            _ => return Err(format!("字段 {key} 的父级不是对象或数组")),
        };
        if current.is_null() {
            *current = if next_is_index {
                Value::Array(Vec::new())
            } else {
                Value::Object(Map::new())
            };
        }
    }
    Err(format!("字段 {key} 为空"))
}

fn remove_path(root: &mut Value, key: &str) -> Result<(), String> {
    let parts: Vec<&str> = segments(key).collect();
    let mut current = root;
    for part in &parts[..parts.len().saturating_sub(1)] {
        current = match current {
            Value::Object(map) => {
                let Some(next) = map.get_mut(*part) else {
                    return Ok(());
                };
                next
            }
            Value::Array(items) => {
                let index = array_index(key, part)?
                    .ok_or_else(|| format!("字段 {key} 的父级是数组，段 {part} 不是下标"))?;
                let Some(next) = items.get_mut(index) else {
                    return Ok(());
                };
                next
            }
            _ => return Err(format!("字段 {key} 的父级不是对象或数组")),
        };
    }
    let last = parts.last().ok_or_else(|| format!("字段 {key} 为空"))?;
    match current {
        Value::Object(map) => {
            map.remove(*last);
        }
        Value::Array(items) => {
            let Some(index) = array_index(key, last)? else {
                return Err(format!("字段 {key} 的父级是数组，段 {last} 不是下标"));
            };
            if let Some(slot) = items.get_mut(index) {
                // Removing an array element would shift every later index, so
                // "clear this field" means null: the adapter already reads null
                // as absent, and the rest of the array stays addressable.
                *slot = Value::Null;
            }
        }
        _ => return Err(format!("字段 {key} 的父级不是对象或数组")),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manage::model::config_schema::parse_schema;
    use serde_json::json;

    fn fields(value: Value) -> Vec<ConfigField> {
        let schema = parse_schema(&serde_json::to_vec(&value).expect("json")).expect("schema");
        let counts: BTreeMap<String, usize> = schema
            .array_paths()
            .into_iter()
            .map(|path| (path, 4))
            .collect();
        schema.expand(&counts).expect("expand")
    }

    #[test]
    fn reads_nested_paths_and_keeps_missing_fields_absent() {
        let fields = fields(json!({
            "format": "json",
            "fields": [
                {"key": "server.bind", "type": "string"},
                {"key": "missing", "type": "string"}
            ]
        }));
        let values = read(r#"{"server":{"bind":"127.0.0.1:0"},"extra":1}"#, &fields).expect("read");
        assert_eq!(values.len(), 1);
        assert_eq!(values["server.bind"], json!("127.0.0.1:0"));
    }

    #[test]
    fn write_preserves_unknown_keys_and_removes_unset_fields() {
        let fields = fields(json!({
            "format": "json",
            "fields": [
                {"key": "server.bind", "type": "string"},
                {"key": "flag", "type": "bool"}
            ]
        }));
        let mut changes = BTreeMap::new();
        changes.insert("server.bind".to_string(), Some(json!("0.0.0.0:80")));
        changes.insert("flag".to_string(), None);
        let text = write(
            "{\n  \"server\": {\"bind\": \"old\", \"keep\": true},\n  \"flag\": true,\n  \"extra\": 2\n}\n",
            &fields,
            &changes,
        )
        .expect("write");
        let value: Value = serde_json::from_str(&text).expect("json");
        assert_eq!(value["server"]["bind"], json!("0.0.0.0:80"));
        assert_eq!(value["server"]["keep"], json!(true));
        assert_eq!(value["extra"], json!(2));
        assert!(value.get("flag").is_none());
        assert!(text.ends_with('\n'));
    }

    #[test]
    fn a_json_array_root_or_a_type_mismatch_is_a_fallback_not_a_guess() {
        let fields = fields(json!({
            "format": "json",
            "fields": [{"key": "count", "type": "integer"}]
        }));
        assert!(read("[]", &fields).is_err());
        assert!(read(r#"{"count":"nope"}"#, &fields).is_err());
    }

    #[test]
    fn replaces_an_array_as_a_whole() {
        let schema = parse_schema(
            &serde_json::to_vec(&json!({
                "format": "json",
                "fields": [
                    {"key": "inbounds.0.listen_port", "type": "integer"}
                ]
            }))
            .expect("json"),
        )
        .expect("schema");
        let node = schema.array_node("inbounds").expect("array");
        let next = replace_array(
            r#"{"log":{"level":"info"},"inbounds":[{"listen_port":1},{"listen_port":2}]}"#,
            "inbounds",
            &[json!({"listen_port": 3})],
        )
        .expect("replace");
        let value: Value = serde_json::from_str(&next).expect("json");
        assert_eq!(value["inbounds"].as_array().expect("array").len(), 1);
        assert_eq!(value["inbounds"][0]["listen_port"], json!(3));
        assert_eq!(value["log"]["level"], json!("info"));
        let _ = node;
    }

    #[test]
    fn array_paths_read_and_write_without_reordering_the_array() {
        let fields = fields(json!({
            "format": "json",
            "fields": [
                {"key": "inbounds.0.listen_port", "type": "integer"},
                {"key": "inbounds.0.tls.certificate_path", "type": "string"},
                {"key": "log.level", "type": "string"}
            ]
        }));
        let text = r#"{"log":{"level":"info","keep":true},"inbounds":[{"type":"hysteria2","listen_port":8443,"tls":{"certificate_path":"old"}}]}"#;
        let values = read(text, &fields).expect("read");
        assert_eq!(values["inbounds.0.listen_port"], json!(8443));
        assert_eq!(values["inbounds.0.tls.certificate_path"], json!("old"));
        assert_eq!(values["log.level"], json!("info"));
        let next = write(
            text,
            &fields,
            &BTreeMap::from([
                ("inbounds.0.listen_port".to_string(), Some(json!(9443))),
                (
                    "inbounds.0.tls.certificate_path".to_string(),
                    Some(json!("new")),
                ),
            ]),
        )
        .expect("write");
        let value: Value = serde_json::from_str(&next).expect("json");
        assert_eq!(value["inbounds"][0]["listen_port"], json!(9443));
        assert_eq!(
            value["inbounds"][0]["tls"]["certificate_path"],
            json!("new")
        );
        assert_eq!(value["inbounds"][0]["type"], json!("hysteria2"));
        assert_eq!(value["log"]["keep"], json!(true));
    }

    #[test]
    fn clearing_an_array_element_writes_null_and_keeps_later_indexes() {
        let fields = fields(json!({
            "format": "json",
            "fields": [{"key": "items.0.name", "type": "string"}]
        }));
        let text = r#"{"items":[{"name":"a"},{"name":"b"}]}"#;
        let next = write(
            text,
            &fields,
            &BTreeMap::from([("items.0.name".to_string(), None)]),
        )
        .expect("write");
        let value: Value = serde_json::from_str(&next).expect("json");
        assert_eq!(value["items"][0]["name"], Value::Null);
        assert_eq!(value["items"][1]["name"], json!("b"));
    }

    #[test]
    fn a_missing_array_index_is_created() {
        let fields = fields(json!({
            "format": "json",
            "fields": [{"key": "items.0.name", "type": "string"}]
        }));
        let next = write(
            r#"{"items":[]}"#,
            &fields,
            &BTreeMap::from([("items.0.name".to_string(), Some(json!("b")))]),
        )
        .expect("write");
        let value: Value = serde_json::from_str(&next).expect("json");
        assert_eq!(value["items"][0]["name"], json!("b"));
    }

    #[test]
    fn empty_json_is_an_empty_object() {
        let fields = fields(json!({
            "format": "json",
            "fields": [{"key": "count", "type": "integer"}]
        }));
        assert!(read("", &fields).expect("read").is_empty());
        let text = write("", &fields, &BTreeMap::new()).expect("write");
        assert_eq!(text, "{}\n");
    }
}
