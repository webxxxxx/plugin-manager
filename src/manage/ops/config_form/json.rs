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
    let mut output = serde_json::to_string_pretty(&root)
        .map_err(|error| format!("序列化 JSON 失败：{error}"))?;
    if body.is_empty() || body.ends_with('\n') {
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
        let Value::Object(map) = current else {
            return Err(format!("字段 {key} 的父级不是对象"));
        };
        let Some(next) = map.get(part) else {
            return Ok(None);
        };
        current = next;
    }
    Ok(Some(current))
}

fn set_path(root: &mut Value, key: &str, value: Value) -> Result<(), String> {
    let parts: Vec<&str> = segments(key).collect();
    let mut current = root;
    for part in &parts[..parts.len().saturating_sub(1)] {
        if current.is_null() {
            *current = Value::Object(Map::new());
        }
        let Value::Object(map) = current else {
            return Err(format!("字段 {key} 的父级不是对象"));
        };
        current = map
            .entry((*part).to_string())
            .or_insert_with(|| Value::Object(Map::new()));
    }
    let last = parts.last().ok_or_else(|| format!("字段 {key} 为空"))?;
    let Value::Object(map) = current else {
        return Err(format!("字段 {key} 的父级不是对象"));
    };
    map.insert((*last).to_string(), value);
    Ok(())
}

fn remove_path(root: &mut Value, key: &str) -> Result<(), String> {
    let parts: Vec<&str> = segments(key).collect();
    let mut current = root;
    for part in &parts[..parts.len().saturating_sub(1)] {
        let Value::Object(map) = current else {
            return Err(format!("字段 {key} 的父级不是对象"));
        };
        let Some(next) = map.get_mut(*part) else {
            return Ok(());
        };
        current = next;
    }
    let last = parts.last().ok_or_else(|| format!("字段 {key} 为空"))?;
    let Value::Object(map) = current else {
        return Err(format!("字段 {key} 的父级不是对象"));
    };
    map.remove(*last);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manage::model::config_schema::parse_schema;
    use serde_json::json;

    fn fields(value: Value) -> Vec<ConfigField> {
        parse_schema(&serde_json::to_vec(&value).expect("json"))
            .expect("schema")
            .fields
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
