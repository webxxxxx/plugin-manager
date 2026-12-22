//! schema v2：树模型（object/array/标量）、`definitions` + `ref` 复用，以及
//! 按配置格式的能力校验。
//!
//! v2 的 `key` 是单段名，嵌套由结构表达；v1 的扁平点路径仍由旧解析器处理。
//! `ref` 只做复用替换，不额外占一层嵌套；同一 definition 在不同深度引用时
//! 按该处实际深度校验。

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value};

use super::util::{
    optional_bool, optional_number, optional_string, optional_usize, required_string,
    validate_node_key,
};
use super::{
    normalize_value, ConfigField, ConfigFormat, ConfigSchema, FieldType, MAX_DEFINITIONS,
    MAX_DEPTH, MAX_FIELDS,
};

const TOP_KEYS: &[&str] = &["schema", "format", "title", "definitions", "fields"];
const NODE_KEYS: &[&str] = &[
    "key",
    "label",
    "type",
    "required",
    "editable",
    "default",
    "options",
    "description",
    "group",
    "secret",
    "placeholder",
    "min",
    "max",
    "minLength",
    "maxLength",
    "minItems",
    "maxItems",
    "separator",
    "titleKey",
    "itemLabel",
    "fields",
    "items",
    "ref",
];
const REF_FIELD_KEYS: &[&str] = &["key", "label", "description", "editable", "ref"];

pub(super) fn parse(
    object: &Map<String, Value>,
    format: ConfigFormat,
    title: Option<String>,
) -> Result<ConfigSchema, String> {
    reject_unknown(object, TOP_KEYS, "schema")?;
    let definitions = match object.get("definitions") {
        None => Map::new(),
        Some(Value::Object(map)) => map.clone(),
        Some(_) => return Err("config schema definitions must be an object".to_string()),
    };
    if definitions.len() > MAX_DEFINITIONS {
        return Err(format!(
            "config schema has more than {MAX_DEFINITIONS} definitions"
        ));
    }
    let fields_value = match object.get("fields") {
        None => Vec::new(),
        Some(Value::Array(items)) => items.clone(),
        Some(_) => return Err("config schema fields must be an array".to_string()),
    };
    let mut resolver = Resolver {
        defs: &definitions,
        cache: BTreeMap::new(),
        stack: Vec::new(),
        format,
    };
    let mut seen = BTreeSet::new();
    let mut fields = Vec::with_capacity(fields_value.len());
    for (index, item) in fields_value.iter().enumerate() {
        let context = format!("fields[{index}]");
        fields.push(resolver.field(item, &context, 0, &mut seen)?);
    }
    if count_nodes(&fields) > MAX_FIELDS {
        return Err(format!(
            "config schema expands to more than {MAX_FIELDS} nodes"
        ));
    }
    Ok(ConfigSchema {
        schema: 2,
        format,
        title,
        fields,
    })
}

struct Resolver<'a> {
    defs: &'a Map<String, Value>,
    /// 定义编译结果按 (名称, 实际引用深度) 缓存；INI 的格式限制与
    /// `MAX_DEPTH` 都依赖引用点深度，不能只按名称缓存。
    cache: BTreeMap<(String, usize), ConfigField>,
    stack: Vec<String>,
    format: ConfigFormat,
}

impl Resolver<'_> {
    fn field(
        &mut self,
        value: &Value,
        context: &str,
        depth: usize,
        seen: &mut BTreeSet<String>,
    ) -> Result<ConfigField, String> {
        let object = node_object(value, context)?;
        reject_unknown(object, NODE_KEYS, context)?;
        let key = required_string(object, "key", context, 64)?;
        validate_node_key(&key).map_err(|error| format!("{context}.key: {error}"))?;
        if !seen.insert(key.clone()) {
            return Err(format!("{context}.key is duplicated: {key}"));
        }
        let mut node = match object.get("ref") {
            Some(name) => {
                if let Some(extra) = object
                    .keys()
                    .find(|key| !REF_FIELD_KEYS.contains(&key.as_str()))
                {
                    return Err(format!(
                        "{context}.ref cannot be combined with other keys: {extra}"
                    ));
                }
                let mut node = self.resolve(name, context, depth)?;
                if let Some(label) = optional_string(object, "label", context, 128)? {
                    node.label = label;
                }
                if let Some(description) = optional_string(object, "description", context, 4096)? {
                    node.description = Some(description);
                }
                if let Some(editable) = optional_bool(object, "editable", context)? {
                    node.editable = editable;
                }
                node
            }
            None => self.build(object, context, depth)?,
        };
        node.key = key;
        Ok(node)
    }

    fn resolve(
        &mut self,
        value: &Value,
        context: &str,
        depth: usize,
    ) -> Result<ConfigField, String> {
        let name = value
            .as_str()
            .ok_or_else(|| format!("{context}.ref must be a string"))?;
        let name = name.strip_prefix("#/definitions/").unwrap_or(name);
        if !self.defs.contains_key(name) {
            return Err(format!("{context}.ref names an unknown definition: {name}"));
        }
        let cache_key = (name.to_string(), depth);
        if let Some(node) = self.cache.get(&cache_key) {
            return Ok(node.clone());
        }
        if self.stack.iter().any(|seen| seen == name) {
            return Err(format!("{context}.ref forms a cycle through {name}"));
        }
        self.stack.push(name.to_string());
        // 定义体取代引用节点本身，因此从引用点的同一深度开始算。
        let result = node_object(&self.defs[name], &format!("definitions.{name}"))
            .and_then(|object| self.build(object, &format!("definitions.{name}"), depth));
        self.stack.pop();
        let node = result?;
        self.cache.insert(cache_key, node.clone());
        Ok(node)
    }

    fn build(
        &mut self,
        object: &Map<String, Value>,
        context: &str,
        depth: usize,
    ) -> Result<ConfigField, String> {
        if depth > MAX_DEPTH {
            return Err(format!("{context}: nesting is deeper than {MAX_DEPTH}"));
        }
        let type_text = required_string(object, "type", context, 32)?;
        let kind = FieldType::parse(&type_text).ok_or_else(|| {
            format!(
                "{context}.type must be string, text, bool, enum, multi, integer, number, object or array, got {type_text:?}"
            )
        })?;
        let mut field = ConfigField {
            key: String::new(),
            label: String::new(),
            kind,
            required: false,
            editable: optional_bool(object, "editable", context)?.unwrap_or(true),
            default: None,
            options: Vec::new(),
            description: optional_string(object, "description", context, 4096)?,
            group: optional_string(object, "group", context, 128)?,
            secret: false,
            placeholder: optional_string(object, "placeholder", context, 1024)?,
            min: None,
            max: None,
            min_length: optional_usize(object, "minLength", context)?,
            max_length: optional_usize(object, "maxLength", context)?,
            min_items: None,
            max_items: None,
            separator: None,
            fields: Vec::new(),
            items: None,
            title_key: None,
            item_label: None,
        };
        if let Some(label) = optional_string(object, "label", context, 128)? {
            field.label = label;
        }
        self.constraints(object, context, &mut field)?;
        match kind {
            FieldType::Object => self.object_fields(object, context, depth, &mut field)?,
            FieldType::Array => self.array_items(object, context, depth, &mut field)?,
            _ => field.options = super::parse_options(object, context, kind)?,
        }
        check_format(&field, self.format, depth, context)?;
        if let Some(default) = object.get("default") {
            field.default = normalize_value(&field, Some(default))
                .map_err(|error| format!("{context}.default: {error}"))?;
        }
        Ok(field)
    }

    fn constraints(
        &self,
        object: &Map<String, Value>,
        context: &str,
        field: &mut ConfigField,
    ) -> Result<(), String> {
        let scalar = !matches!(field.kind, FieldType::Object | FieldType::Array);
        if object.contains_key("required") {
            if !scalar {
                return Err(format!(
                    "{context}.required is only valid for scalar fields; use minItems for arrays"
                ));
            }
            field.required = optional_bool(object, "required", context)?.unwrap_or(false);
        }
        field.secret = optional_bool(object, "secret", context)?.unwrap_or(false);
        if field.secret && !matches!(field.kind, FieldType::String | FieldType::Text) {
            return Err(format!(
                "{context}.secret is only valid for string and text fields"
            ));
        }
        if field.group.is_some() && !scalar {
            return Err(format!("{context}.group is only valid for scalar fields"));
        }
        field.min = optional_number(object, "min", context)?;
        field.max = optional_number(object, "max", context)?;
        if (field.min.is_some() || field.max.is_some()) && !field.kind.numeric() {
            return Err(format!(
                "{context}.min/max are only valid for integer and number fields"
            ));
        }
        if let (Some(min), Some(max)) = (field.min, field.max) {
            if min > max {
                return Err(format!("{context}.min must not exceed max"));
            }
        }
        let text = matches!(field.kind, FieldType::String | FieldType::Text);
        if (field.min_length.is_some() || field.max_length.is_some()) && !text {
            return Err(format!(
                "{context}.minLength/maxLength are only valid for string and text fields"
            ));
        }
        if let Some(max_length) = field.max_length {
            if max_length == 0 || max_length > 1024 * 1024 {
                return Err(format!("{context}.maxLength must be between 1 and 1048576"));
            }
        }
        if let (Some(min), Some(max)) = (field.min_length, field.max_length) {
            if min > max {
                return Err(format!("{context}.minLength must not exceed maxLength"));
            }
        }
        if field.kind != FieldType::Array
            && (object.contains_key("minItems") || object.contains_key("maxItems"))
        {
            return Err(format!(
                "{context}.minItems/maxItems are only valid for arrays"
            ));
        }
        if field.kind == FieldType::Array {
            field.min_items = optional_usize(object, "minItems", context)?;
            field.max_items = optional_usize(object, "maxItems", context)?;
            if let (Some(min), Some(max)) = (field.min_items, field.max_items) {
                if min > max {
                    return Err(format!("{context}.minItems must not exceed maxItems"));
                }
            }
            if field.max_items == Some(0) {
                return Err(format!("{context}.maxItems must be at least 1"));
            }
        }
        let separator = optional_string(object, "separator", context, 8)?;
        if let Some(separator) = &separator {
            if field.kind != FieldType::Multi {
                return Err(format!(
                    "{context}.separator is only valid for multi fields"
                ));
            }
            if separator.is_empty()
                || separator
                    .chars()
                    .any(|character| character == '\n' || character == '\r' || character == '\0')
            {
                return Err(format!(
                    "{context}.separator must be a single-line separator"
                ));
            }
        }
        field.separator =
            (field.kind == FieldType::Multi).then(|| separator.unwrap_or_else(|| ",".to_string()));
        Ok(())
    }

    fn object_fields(
        &mut self,
        object: &Map<String, Value>,
        context: &str,
        depth: usize,
        field: &mut ConfigField,
    ) -> Result<(), String> {
        let children = match object.get("fields") {
            Some(Value::Array(items)) if !items.is_empty() => items.clone(),
            Some(Value::Array(_)) => {
                return Err(format!("{context}.fields must not be empty"));
            }
            Some(_) => return Err(format!("{context}.fields must be an array")),
            None => return Err(format!("{context}.fields is required for object")),
        };
        let mut seen = BTreeSet::new();
        for (index, child) in children.iter().enumerate() {
            let child_context = format!("{context}.fields[{index}]");
            field
                .fields
                .push(self.field(child, &child_context, depth + 1, &mut seen)?);
        }
        for reserved in ["items", "titleKey", "itemLabel"] {
            if object.contains_key(reserved) {
                return Err(format!("{context}.{reserved} is only valid for arrays"));
            }
        }
        Ok(())
    }

    fn array_items(
        &mut self,
        object: &Map<String, Value>,
        context: &str,
        depth: usize,
        field: &mut ConfigField,
    ) -> Result<(), String> {
        let items = object
            .get("items")
            .ok_or_else(|| format!("{context}.items is required for array"))?;
        let item = self.node(items, &format!("{context}.items"), depth + 1)?;
        if object.contains_key("fields") {
            return Err(format!("{context}.fields is only valid for objects"));
        }
        if let Some(text) = optional_string(object, "itemLabel", context, 128)? {
            field.item_label = Some(text);
        }
        if let Some(title_key) = optional_string(object, "titleKey", context, 64)? {
            let named = item.fields.iter().find(|child| child.key == title_key);
            let scalar = named
                .is_some_and(|child| !matches!(child.kind, FieldType::Object | FieldType::Array));
            if item.kind != FieldType::Object || !scalar {
                return Err(format!(
                    "{context}.titleKey must name a scalar field of the item object"
                ));
            }
            field.title_key = Some(title_key);
        }
        field.items = Some(Box::new(item));
        Ok(())
    }

    fn node(&mut self, value: &Value, context: &str, depth: usize) -> Result<ConfigField, String> {
        let object = node_object(value, context)?;
        if let Some(name) = object.get("ref") {
            if object.len() != 1 {
                return Err(format!("{context}.ref cannot be combined with other keys"));
            }
            return self.resolve(name, context, depth);
        }
        self.build(object, context, depth)
    }
}

fn node_object<'a>(value: &'a Value, context: &str) -> Result<&'a Map<String, Value>, String> {
    value
        .as_object()
        .ok_or_else(|| format!("{context} must be an object"))
}

fn reject_unknown(
    object: &Map<String, Value>,
    allowed: &[&str],
    context: &str,
) -> Result<(), String> {
    for key in object.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(format!("{context}.{key} is not a supported schema key"));
        }
    }
    Ok(())
}

fn check_format(
    field: &ConfigField,
    format: ConfigFormat,
    depth: usize,
    context: &str,
) -> Result<(), String> {
    match format {
        ConfigFormat::Text => {
            if matches!(field.kind, FieldType::Object | FieldType::Array) {
                return Err(format!(
                    "{context}: text format only supports scalar fields"
                ));
            }
        }
        ConfigFormat::Ini => {
            if field.kind == FieldType::Array {
                return Err(format!("{context}: ini format cannot express arrays"));
            }
            if field.kind == FieldType::Object {
                if depth != 0 {
                    return Err(format!(
                        "{context}: ini format supports at most one [section] level"
                    ));
                }
                if field
                    .fields
                    .iter()
                    .any(|child| child.kind == FieldType::Object || child.kind == FieldType::Array)
                {
                    return Err(format!(
                        "{context}: ini sections may only contain scalar fields"
                    ));
                }
            }
        }
        ConfigFormat::Json | ConfigFormat::Yaml | ConfigFormat::Toml => {}
    }
    Ok(())
}

fn count_nodes(fields: &[ConfigField]) -> usize {
    fields
        .iter()
        .map(|field| {
            1 + count_nodes(&field.fields)
                + field
                    .items
                    .as_deref()
                    .map(|item| count_nodes(std::slice::from_ref(item)))
                    .unwrap_or(0)
        })
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn parse(value: Value) -> Result<ConfigSchema, String> {
        let object = value.as_object().expect("object");
        let format = ConfigFormat::parse(
            object
                .get("format")
                .and_then(Value::as_str)
                .unwrap_or("json"),
        )
        .expect("format");
        super::parse(object, format, None)
    }

    #[test]
    fn resolves_definitions_and_keeps_array_constraints() {
        let schema = parse(json!({
            "schema": 2,
            "format": "toml",
            "definitions": {
                "Provider": {
                    "type": "object",
                    "fields": [
                        {"key": "zone", "label": "根域名", "type": "string", "required": true},
                        {"key": "records", "label": "记录", "type": "array", "minItems": 1,
                         "items": {"type": "string", "minLength": 1}}
                    ]
                }
            },
            "fields": [
                {"key": "provider", "label": "服务商", "ref": "Provider", "editable": false}
            ]
        }))
        .expect("schema");
        assert_eq!(schema.schema, 2);
        assert_eq!(schema.fields[0].key, "provider");
        assert!(!schema.fields[0].editable);
        assert_eq!(schema.fields[0].kind, FieldType::Object);
        assert_eq!(schema.fields[0].fields[0].key, "zone");
        assert!(schema.fields[0].fields[0].required);
        let records = &schema.fields[0].fields[1];
        assert_eq!(records.kind, FieldType::Array);
        assert_eq!(records.min_items, Some(1));
        assert_eq!(
            records.items.as_deref().expect("items").kind,
            FieldType::String
        );
    }

    #[test]
    fn rejects_cycles_unknown_refs_and_ref_overrides() {
        let cycle = parse(json!({
            "schema": 2,
            "format": "json",
            "definitions": {
                "A": {"type": "object", "fields": [{"key": "b", "ref": "B"}]},
                "B": {"type": "object", "fields": [{"key": "a", "ref": "A"}]}
            },
            "fields": [{"key": "a", "ref": "A"}]
        }))
        .expect_err("cycle");
        assert!(cycle.contains("cycle"), "{cycle}");
        let unknown = parse(json!({
            "schema": 2,
            "format": "json",
            "fields": [{"key": "a", "ref": "Missing"}]
        }))
        .expect_err("unknown");
        assert!(unknown.contains("unknown definition"), "{unknown}");
        let combined = parse(json!({
            "schema": 2,
            "format": "json",
            "definitions": {"A": {"type": "string"}},
            "fields": [{"key": "a", "ref": "A", "type": "string"}]
        }))
        .expect_err("combined");
        assert!(combined.contains("cannot be combined"), "{combined}");
    }

    #[test]
    fn refs_do_not_consume_nesting_depth() {
        let schema = parse(json!({
            "schema": 2,
            "format": "json",
            "definitions": {
                "Leaf": {
                    "type": "object",
                    "fields": [{"key": "value", "type": "string"}]
                }
            },
            "fields": [{
                "key": "a", "type": "array",
                "items": {
                    "type": "array", "items": {
                        "type": "array", "items": {
                            "type": "array", "items": {
                                "type": "array", "items": {
                                    "type": "array", "items": {
                                        "type": "array", "items": {"ref": "Leaf"}
                                    }
                                }
                            }
                        }
                    }
                }
            }]
        }))
        .expect("ref 不额外占一层深度");
        assert_eq!(schema.fields[0].kind, FieldType::Array);
    }

    #[test]
    fn definition_depth_is_checked_at_each_reference_depth() {
        let mut nested = json!({"type": "string"});
        for _ in 0..6 {
            nested = json!({"type": "array", "items": nested});
        }
        let definitions = json!({
            "Deep": {
                "type": "object",
                "fields": [{
                    "key": "chain",
                    "type": "array",
                    "items": nested
                }]
            }
        });
        parse(json!({
            "schema": 2,
            "format": "json",
            "definitions": definitions,
            "fields": [{"key": "shallow", "ref": "Deep"}]
        }))
        .expect("定义在浅层引用时合法");

        let error = parse(json!({
            "schema": 2,
            "format": "json",
            "definitions": definitions,
            "fields": [
                {"key": "shallow", "ref": "Deep"},
                {"key": "outer", "type": "array", "items": {"ref": "Deep"}}
            ]
        }))
        .expect_err("同一 definition 在更深层引用时必须按该处深度校验");
        assert!(error.contains("nesting is deeper than 8"), "{error}");
    }

    #[test]
    fn definitions_keep_format_rules_at_reference_depth() {
        let error = parse(json!({
            "schema": 2,
            "format": "ini",
            "definitions": {
                "Section": {
                    "type": "object",
                    "fields": [{"key": "value", "type": "string"}]
                }
            },
            "fields": [
                {"key": "root", "ref": "Section"},
                {"key": "outer", "type": "object", "fields": [
                    {"key": "inner", "ref": "Section"}
                ]}
            ]
        }))
        .expect_err("嵌套 section 里的 ref 也必须按深度拒绝");
        assert!(error.contains("at most one [section]"), "{error}");
    }

    #[test]
    fn enforces_format_capabilities_and_key_shape() {
        for (format, fields, needle) in [
            (
                "text",
                json!([{"key": "a", "type": "object", "fields": [{"key": "b", "type": "string"}]}]),
                "only supports scalar",
            ),
            (
                "ini",
                json!([{"key": "a", "type": "array", "items": {"type": "string"}}]),
                "cannot express arrays",
            ),
            (
                "ini",
                json!([{"key": "a", "type": "object", "fields": [
                    {"key": "b", "type": "object", "fields": [{"key": "c", "type": "string"}]}
                ]}]),
                "at most one [section]",
            ),
            (
                "json",
                json!([{"key": "a.b", "type": "string"}]),
                "single segment",
            ),
            (
                "json",
                json!([{"key": "a", "type": "array", "required": true, "items": {"type": "string"}}]),
                "use minItems",
            ),
            (
                "json",
                json!([{"key": "a", "type": "string", "pattern": "x"}]),
                "not a supported schema key",
            ),
        ] {
            let error = parse(json!({"schema": 2, "format": format, "fields": fields}))
                .expect_err("bad schema");
            assert!(error.contains(needle), "{format}: {error}");
        }
    }

    #[test]
    fn item_label_does_not_require_an_index_placeholder() {
        let schema = parse(json!({
            "schema": 2,
            "format": "json",
            "fields": [{
                "key": "provider", "type": "array", "itemLabel": "服务商",
                "items": {"type": "object", "fields": [{"key": "zone", "type": "string"}]}
            }]
        }))
        .expect("schema");
        assert_eq!(schema.fields[0].item_label.as_deref(), Some("服务商"));
    }

    #[test]
    fn validates_title_key_and_defaults() {
        let schema = parse(json!({
            "schema": 2,
            "format": "json",
            "fields": [{
                "key": "provider", "type": "array", "titleKey": "alias",
                "items": {"type": "object", "fields": [
                    {"key": "alias", "type": "string"},
                    {"key": "mode", "type": "enum", "options": ["a", "b"], "default": "a"}
                ]}
            }]
        }))
        .expect("schema");
        assert_eq!(schema.fields[0].title_key.as_deref(), Some("alias"));
        let bad = parse(json!({
            "schema": 2,
            "format": "json",
            "fields": [{
                "key": "provider", "type": "array", "default": [{"alias": "x"}],
                "items": {"type": "object", "fields": [{"key": "alias", "type": "string"}]}
            }]
        }))
        .expect_err("object default");
        assert!(bad.contains("default"), "{bad}");
    }
}
