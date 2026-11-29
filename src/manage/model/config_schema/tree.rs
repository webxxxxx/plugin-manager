//! v1 扁平路径归一化成 v2 的树，以及按实际数据把树展开成可寻址的字段。
//!
//! 归一化只做结构：`a.b` 变 object，`a.0.b` 变「对象数组」；元素形状不一致时
//! 直接报错，不做猜测。展开时数组元素个数来自配置文件本身，不来自 schema。

use std::collections::BTreeMap;

use serde_json::Value;

use super::{ConfigField, ConfigFormat, FieldType, MAX_ITEMS};

const MAX_EXPANDED: usize = 512;

#[derive(Clone)]
enum Trie {
    // A `ConfigField` is much larger than the container variants; the schema
    // tree is transient, but boxing the leaf keeps every node small.
    Leaf(Box<ConfigField>),
    Object {
        order: Vec<String>,
        children: BTreeMap<String, Trie>,
    },
    Array {
        order: Vec<usize>,
        children: BTreeMap<usize, Trie>,
    },
}

pub(super) fn normalize_v1(
    fields: Vec<ConfigField>,
    format: ConfigFormat,
) -> Result<Vec<ConfigField>, String> {
    let arrays = !matches!(format, ConfigFormat::Ini | ConfigFormat::Text);
    let mut root = Trie::Object {
        order: Vec::new(),
        children: BTreeMap::new(),
    };
    for field in fields {
        let key = field.key.clone();
        let segments: Vec<&str> = key.split('.').collect();
        insert(&mut root, &segments, field, arrays)?;
    }
    match root {
        Trie::Object { order, children } => {
            let mut out = Vec::with_capacity(order.len());
            for key in order {
                let trie = children.get(&key).expect("order matches children");
                out.push(convert(key, trie.clone())?);
            }
            Ok(out)
        }
        _ => unreachable!("root is an object"),
    }
}

fn insert(
    node: &mut Trie,
    segments: &[&str],
    mut field: ConfigField,
    arrays: bool,
) -> Result<(), String> {
    let Trie::Object { order, children } = node else {
        return Err("schema 里的数组元素路径不合法".to_string());
    };
    let Some((head, rest)) = segments.split_first() else {
        return Err("schema 里有空路径".to_string());
    };
    if rest.is_empty() {
        field.key = (*head).to_string();
        if children.contains_key(*head) {
            return Err(format!("schema 里的键重复：{head}"));
        }
        order.push((*head).to_string());
        children.insert((*head).to_string(), Trie::Leaf(Box::new(field)));
        return Ok(());
    }
    if arrays && rest[0].parse::<usize>().is_ok() {
        let index = rest[0]
            .parse::<usize>()
            .map_err(|_| format!("数组下标不是数字：{}", rest[0]))?;
        let child = children.entry((*head).to_string()).or_insert_with(|| {
            order.push((*head).to_string());
            Trie::Array {
                order: Vec::new(),
                children: BTreeMap::new(),
            }
        });
        let Trie::Array {
            order: indexes,
            children: elements,
        } = child
        else {
            return Err(format!("schema 里的路径既像标量又像数组：{head}"));
        };
        let element = elements.entry(index).or_insert_with(|| {
            indexes.push(index);
            Trie::Object {
                order: Vec::new(),
                children: BTreeMap::new(),
            }
        });
        if rest.len() == 1 {
            field.key.clear();
            if !matches!(element, Trie::Object { children, .. } if children.is_empty()) {
                return Err(format!("数组 {head} 的下标 {index} 路径重复"));
            }
            *element = Trie::Leaf(Box::new(field));
            return Ok(());
        }
        insert(element, &rest[1..], field, arrays)
    } else {
        let child = children.entry((*head).to_string()).or_insert_with(|| {
            order.push((*head).to_string());
            Trie::Object {
                order: Vec::new(),
                children: BTreeMap::new(),
            }
        });
        if matches!(child, Trie::Leaf(_)) {
            return Err(format!("schema 里的路径既像标量又是容器：{head}"));
        }
        insert(child, rest, field, arrays)
    }
}

fn convert(key: String, trie: Trie) -> Result<ConfigField, String> {
    match trie {
        Trie::Leaf(mut field) => {
            field.key = key;
            Ok(*field)
        }
        Trie::Object { order, children } => {
            let mut field = container(&key, FieldType::Object);
            for child_key in order {
                let child = children.get(&child_key).expect("order matches children");
                field.fields.push(convert(child_key, child.clone())?);
            }
            Ok(field)
        }
        Trie::Array { order, children } => {
            let mut indices = order.clone();
            indices.sort_unstable();
            for (position, index) in indices.iter().enumerate() {
                if *index != position {
                    return Err(format!(
                        "数组 {key} 的下标必须从 0 连续，当前是 {indices:?}"
                    ));
                }
            }
            let mut items: Option<ConfigField> = None;
            for index in &indices {
                let element = children.get(index).expect("order matches children");
                let element = match element.clone() {
                    Trie::Leaf(mut leaf) => {
                        leaf.key.clear();
                        *leaf
                    }
                    other => convert(String::new(), other)?,
                };
                match &items {
                    None => items = Some(element),
                    Some(first) => {
                        if shape(first) != shape(&element) {
                            return Err(format!("数组 {key} 的元素形状不一致，无法用一个模板表达"));
                        }
                    }
                }
            }
            let mut field = container(&key, FieldType::Array);
            field.items = Some(Box::new(
                items.ok_or_else(|| format!("数组 {key} 没有任何元素"))?,
            ));
            Ok(field)
        }
    }
}

fn container(key: &str, kind: FieldType) -> ConfigField {
    ConfigField {
        key: key.to_string(),
        label: key.to_string(),
        kind,
        required: false,
        editable: true,
        default: None,
        options: Vec::new(),
        description: None,
        group: None,
        secret: false,
        placeholder: None,
        min: None,
        max: None,
        min_length: None,
        max_length: None,
        min_items: None,
        max_items: None,
        separator: None,
        fields: Vec::new(),
        items: None,
        title_key: None,
        item_label: None,
    }
}

/// 结构签名：只比较键、类型和嵌套形状，忽略 label/group 这些每份拷贝都可能不同的元数据。
fn shape(field: &ConfigField) -> String {
    match field.kind {
        FieldType::Object => format!(
            "o({})",
            field.fields.iter().map(shape).collect::<Vec<_>>().join(",")
        ),
        FieldType::Array => format!(
            "a({})",
            field.items.as_deref().map(shape).unwrap_or_default()
        ),
        _ => format!("{}:{}", field.kind.code(), field.key),
    }
}

/// 按配置文件里的实际元素数展开成扁平字段路径：`provider.0.zone`。
pub(super) fn expand(
    fields: &[ConfigField],
    counts: &BTreeMap<String, usize>,
) -> Result<Vec<ConfigField>, String> {
    expand_with_paths(fields, counts).map(|(fields, _)| fields)
}

/// 展开字段，同时返回这次展开里遇到的对象数组路径（含元素内部的嵌套数组）。
pub(super) fn expand_with_paths(
    fields: &[ConfigField],
    counts: &BTreeMap<String, usize>,
) -> Result<(Vec<ConfigField>, Vec<String>), String> {
    let mut out = Vec::new();
    let mut arrays = Vec::new();
    walk(fields, "", counts, &mut out, &mut arrays)?;
    if out.len() > MAX_EXPANDED {
        return Err(format!(
            "配置展开后有 {} 个字段，超过 {MAX_EXPANDED} 个上限",
            out.len()
        ));
    }
    Ok((out, arrays))
}

fn walk(
    fields: &[ConfigField],
    prefix: &str,
    counts: &BTreeMap<String, usize>,
    out: &mut Vec<ConfigField>,
    arrays: &mut Vec<String>,
) -> Result<(), String> {
    for field in fields {
        let path = join(prefix, &field.key);
        match field.kind {
            FieldType::Object => walk(&field.fields, &path, counts, out, arrays)?,
            FieldType::Array => {
                let items = field
                    .items
                    .as_deref()
                    .ok_or_else(|| format!("数组 {path} 缺少 items"))?;
                if items.kind == FieldType::Object {
                    arrays.push(path.clone());
                    let count = counts.get(&path).copied().unwrap_or(0);
                    if count > MAX_ITEMS {
                        return Err(format!(
                            "数组 {path} 有 {count} 个元素，超过 {MAX_ITEMS} 个上限"
                        ));
                    }
                    for index in 0..count {
                        walk(
                            &items.fields,
                            &format!("{path}.{index}"),
                            counts,
                            out,
                            arrays,
                        )?;
                    }
                } else {
                    let mut leaf = field.clone();
                    leaf.key = path;
                    out.push(leaf);
                }
            }
            _ => {
                let mut leaf = field.clone();
                leaf.key = path;
                out.push(leaf);
            }
        }
    }
    Ok(())
}

/// 需要按文档实例计数的数组路径（只含对象数组；标量数组是普通叶子）。
pub(super) fn array_paths(fields: &[ConfigField]) -> Vec<String> {
    let mut out = Vec::new();
    collect_arrays(fields, "", &mut out);
    out
}

fn collect_arrays(fields: &[ConfigField], prefix: &str, out: &mut Vec<String>) {
    for field in fields {
        let path = join(prefix, &field.key);
        match field.kind {
            FieldType::Object => collect_arrays(&field.fields, &path, out),
            FieldType::Array
                if field
                    .items
                    .as_deref()
                    .is_some_and(|item| item.kind == FieldType::Object) =>
            {
                out.push(path);
            }
            _ => {}
        }
    }
}

/// 按扁平路径匹配树里的叶子模板；数组下标可以是配置里还不存在的元素。
pub(super) fn leaf_field(fields: &[ConfigField], key: &str) -> Option<ConfigField> {
    let segments: Vec<&str> = key.split('.').collect();
    match_field(fields, &segments, key)
}

/// 按路径找对象数组节点（路径里可以带下标，用于元素内部的数组）。
pub(super) fn array_node<'a>(fields: &'a [ConfigField], path: &str) -> Option<&'a ConfigField> {
    let segments: Vec<&str> = path.split('.').collect();
    lookup_array(fields, &segments)
}

fn lookup_array<'a>(fields: &'a [ConfigField], segments: &[&str]) -> Option<&'a ConfigField> {
    let head = *segments.first()?;
    for field in fields {
        if field.key != head {
            continue;
        }
        if segments.len() == 1 {
            return (field.kind == FieldType::Array).then_some(field);
        }
        match field.kind {
            FieldType::Object => return lookup_array(&field.fields, &segments[1..]),
            FieldType::Array => {
                let items = field.items.as_deref()?;
                if items.kind == FieldType::Object {
                    return lookup_array(&items.fields, &segments[2..]);
                }
                return None;
            }
            _ => return None,
        }
    }
    None
}

fn match_field(fields: &[ConfigField], segments: &[&str], full: &str) -> Option<ConfigField> {
    let head = *segments.first()?;
    for field in fields {
        if field.key != head {
            continue;
        }
        match field.kind {
            FieldType::Object => return match_field(&field.fields, &segments[1..], full),
            FieldType::Array => {
                let index: usize = segments.get(1)?.parse().ok()?;
                let _ = index;
                let items = field.items.as_deref()?;
                let rest = &segments[2..];
                if items.kind == FieldType::Object {
                    return match_field(&items.fields, rest, full);
                }
                if rest.is_empty() {
                    let mut leaf = items.clone();
                    leaf.key = full.to_string();
                    return Some(leaf);
                }
                return None;
            }
            _ => {
                if segments.len() == 1 {
                    let mut leaf = field.clone();
                    leaf.key = full.to_string();
                    return Some(leaf);
                }
                return None;
            }
        }
    }
    None
}

fn join(prefix: &str, key: &str) -> String {
    if prefix.is_empty() {
        key.to_string()
    } else if key.is_empty() {
        prefix.to_string()
    } else {
        format!("{prefix}.{key}")
    }
}

/// 把扁平字段值还原成嵌套对象，供 API 返回给控制台。
pub(super) fn unflatten(values: &BTreeMap<String, Value>) -> Value {
    let mut root = Value::Object(Default::default());
    for (key, value) in values {
        set_path(&mut root, key, value.clone());
    }
    root
}

fn set_path(root: &mut Value, path: &str, value: Value) {
    let segments: Vec<&str> = path.split('.').collect();
    let mut current = root;
    for (position, segment) in segments.iter().enumerate() {
        let last = position + 1 == segments.len();
        if let Ok(index) = segment.parse::<usize>() {
            if !current.is_array() {
                *current = Value::Array(Vec::new());
            }
            let array = current.as_array_mut().expect("array");
            while array.len() <= index {
                array.push(Value::Null);
            }
            if last {
                array[index] = value;
                return;
            }
            if array[index].is_null() {
                array[index] = Value::Object(Default::default());
            }
            current = &mut array[index];
        } else {
            if !current.is_object() {
                *current = Value::Object(Default::default());
            }
            let object = current.as_object_mut().expect("object");
            if last {
                object.insert(segment.to_string(), value);
                return;
            }
            current = object
                .entry(segment.to_string())
                .or_insert_with(|| Value::Object(Default::default()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manage::model::config_schema::parse_schema;
    use serde_json::json;

    fn schema(value: Value) -> crate::manage::model::config_schema::ConfigSchema {
        let bytes = serde_json::to_vec(&value).expect("json");
        parse_schema(&bytes).expect("schema")
    }

    #[test]
    fn normalizes_flat_paths_into_objects_and_arrays() {
        let schema = schema(json!({
            "schema": 1,
            "format": "toml",
            "fields": [
                {"key": "scheduler.cron", "type": "string"},
                {"key": "detect.0.url", "type": "string"},
                {"key": "detect.1.url", "type": "string"},
                {"key": "provider.0.zone", "type": "string"}
            ]
        }));
        assert_eq!(schema.fields.len(), 3);
        let scheduler = &schema.fields[0];
        assert_eq!(scheduler.kind, FieldType::Object);
        assert_eq!(scheduler.fields[0].key, "cron");
        let detect = &schema.fields[1];
        assert_eq!(detect.kind, FieldType::Array);
        assert_eq!(detect.key, "detect");
        assert_eq!(detect.items.as_deref().expect("items").fields[0].key, "url");
        assert_eq!(detect.min_items, None);
    }

    #[test]
    fn rejects_non_contiguous_indices_and_mismatched_shapes() {
        let error = parse_schema(
            &serde_json::to_vec(&json!({
                "format": "json",
                "fields": [
                    {"key": "a.0.x", "type": "string"},
                    {"key": "a.2.x", "type": "string"}
                ]
            }))
            .expect("json"),
        )
        .expect_err("gap");
        assert!(error.contains("连续"), "{error}");
        let error = parse_schema(
            &serde_json::to_vec(&json!({
                "format": "json",
                "fields": [
                    {"key": "a.0.x", "type": "string"},
                    {"key": "a.1.y", "type": "string"}
                ]
            }))
            .expect("json"),
        )
        .expect_err("shape");
        assert!(error.contains("形状不一致"), "{error}");
    }

    #[test]
    fn expands_arrays_from_the_document_count() {
        let schema = schema(json!({
            "schema": 1,
            "format": "toml",
            "fields": [
                {"key": "provider.0.zone", "type": "string"},
                {"key": "provider.0.ttl", "type": "integer"}
            ]
        }));
        let mut counts = BTreeMap::new();
        counts.insert("provider".to_string(), 2);
        let fields = expand(&schema.fields, &counts).expect("expand");
        let keys: Vec<&str> = fields.iter().map(|field| field.key.as_str()).collect();
        assert_eq!(
            keys,
            [
                "provider.0.zone",
                "provider.0.ttl",
                "provider.1.zone",
                "provider.1.ttl"
            ]
        );

        let values = BTreeMap::from([
            ("provider.0.zone".to_string(), json!("a.com")),
            ("provider.1.zone".to_string(), json!("b.com")),
        ]);
        assert_eq!(
            unflatten(&values),
            json!({"provider": [{"zone": "a.com"}, {"zone": "b.com"}]})
        );
    }

    #[test]
    fn caps_the_expanded_field_count() {
        let schema = schema(json!({
            "schema": 2,
            "format": "json",
            "fields": [{
                "key": "provider", "type": "array",
                "items": {"type": "object", "fields": [{"key": "zone", "type": "string"}]}
            }]
        }));
        let mut counts = BTreeMap::new();
        counts.insert("provider".to_string(), MAX_ITEMS + 1);
        let error = expand(&schema.fields, &counts).expect_err("too many");
        assert!(error.contains("上限"), "{error}");
    }
}
