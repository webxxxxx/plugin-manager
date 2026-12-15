//! `human.form.schema` 的校验子集。
//!
//! IR 里 `form.schema` 是 JSON Schema；引擎不实现完整方言，只认下面这份
//! 编辑器子集。子集之外的**断言**关键字（`$ref` / `oneOf` / `anyOf` /
//! `allOf` / `not` / `pattern` …）在 run 起点拒绝：静默忽略没执行的断言，
//! 表单的必填与枚举就会失效。`title` / `description` / `default` 这类注解
//! 关键字允许出现并忽略。
//!
//! 支持的断言：
//!
//! - `type`：`string` / `number` / `integer` / `boolean` / `object` /
//!   `array` / `null`，或它们的数组（联合类型）；
//! - `enum` / `const`；
//! - 对象：`properties` / `required` / `additionalProperties`（布尔）；
//! - 数组：`items` / `minItems` / `maxItems`；
//! - 字符串：`minLength` / `maxLength`；
//! - 数字：`minimum` / `maximum`。

use serde_json::Value;

use super::run::RunError;

/// 注解关键字：允许出现，不参与校验。
const ANNOTATIONS: &[&str] = &[
    "title",
    "description",
    "default",
    "examples",
    "$comment",
    "deprecated",
    "readOnly",
    "writeOnly",
    "format",
];

/// 断言关键字。
const ASSERTIONS: &[&str] = &[
    "type",
    "enum",
    "const",
    "properties",
    "required",
    "additionalProperties",
    "items",
    "minLength",
    "maxLength",
    "minimum",
    "maximum",
    "minItems",
    "maxItems",
];

const TYPES: &[&str] = &[
    "string", "number", "integer", "boolean", "object", "array", "null",
];

/// schema 不在共享表单子集里时给出的定位：`path` 是相对 schema 根的 JSON
/// Pointer（根节点的形状错误为空串），`detail` 是给人看的原因。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SchemaError {
    pub path: String,
    pub detail: String,
}

impl SchemaError {
    fn at(path: impl Into<String>, detail: impl Into<String>) -> SchemaError {
        SchemaError {
            path: path.into(),
            detail: detail.into(),
        }
    }

    pub fn message(&self) -> String {
        if self.path.is_empty() {
            self.detail.clone()
        } else {
            format!("{}：{}", self.path, self.detail)
        }
    }
}

/// 检查整棵 schema 只使用共享表单子集；flow 校验与 run 起点共用这一份。
pub fn check_schema(schema: &Value) -> Result<(), SchemaError> {
    check_supported(schema, "")
}

/// 检查整棵 schema 只使用子集内的关键字；run 起点调用，失败就拒绝 run。
pub fn supported(schema: &Value) -> Result<(), String> {
    check_schema(schema).map_err(|error| error.message())
}

fn check_supported(schema: &Value, path: &str) -> Result<(), SchemaError> {
    let Some(map) = schema.as_object() else {
        return Err(SchemaError::at(path, "form.schema 必须是 JSON Schema 对象"));
    };
    for key in map.keys() {
        if !ASSERTIONS.contains(&key.as_str()) && !ANNOTATIONS.contains(&key.as_str()) {
            return Err(SchemaError::at(
                format!("{path}/{key}"),
                "不在共享表单 schema 子集里（支持 type/enum/const/required/properties/items 与长度/范围）",
            ));
        }
    }
    if let Some(kind) = map.get("type") {
        check_type(kind, path)?;
    }
    if let Some(required) = map.get("required") {
        let Some(names) = required.as_array() else {
            return Err(SchemaError::at(
                format!("{path}/required"),
                "required 必须是数组",
            ));
        };
        if names.iter().any(|name| !name.is_string()) {
            return Err(SchemaError::at(
                format!("{path}/required"),
                "required 只能包含字符串",
            ));
        }
    }
    if let Some(options) = map.get("enum") {
        if !options.is_array() {
            return Err(SchemaError::at(format!("{path}/enum"), "enum 必须是数组"));
        }
    }
    match map.get("additionalProperties") {
        None => {}
        Some(Value::Bool(_)) => {}
        Some(_) => {
            return Err(SchemaError::at(
                format!("{path}/additionalProperties"),
                "additionalProperties 只支持布尔；schema 形式不在子集里",
            ))
        }
    }
    if let Some(Value::Object(properties)) = map.get("properties") {
        for (name, inner) in properties {
            check_supported(inner, &format!("{path}/properties/{name}"))?;
        }
    } else if let Some(properties) = map.get("properties") {
        if !properties.is_object() {
            return Err(SchemaError::at(
                format!("{path}/properties"),
                "properties 必须是对象",
            ));
        }
    }
    if let Some(items) = map.get("items") {
        check_supported(items, &format!("{path}/items"))?;
    }
    for key in [
        "minLength",
        "maxLength",
        "minimum",
        "maximum",
        "minItems",
        "maxItems",
    ] {
        if let Some(limit) = map.get(key) {
            if !limit.is_number() {
                return Err(SchemaError::at(
                    format!("{path}/{key}"),
                    format!("{key} 必须是数字"),
                ));
            }
        }
    }
    Ok(())
}

fn check_type(kind: &Value, path: &str) -> Result<(), SchemaError> {
    let at = format!("{path}/type");
    match kind {
        Value::String(name) => {
            if TYPES.contains(&name.as_str()) {
                Ok(())
            } else {
                Err(SchemaError::at(at, format!("不支持类型 {name}")))
            }
        }
        Value::Array(names) => {
            for name in names {
                let Some(name) = name.as_str() else {
                    return Err(SchemaError::at(at, "type 数组只能包含字符串"));
                };
                if !TYPES.contains(&name) {
                    return Err(SchemaError::at(at, format!("不支持类型 {name}")));
                }
            }
            Ok(())
        }
        _ => Err(SchemaError::at(at, "type 必须是字符串或字符串数组")),
    }
}

/// 用子集校验一次提交；失败返回 `invalid_input` 与字段路径。
pub fn check(schema: &Value, value: &Value) -> Result<(), RunError> {
    check_at(schema, value, "").map_err(|detail| RunError {
        class: "invalid_input".into(),
        detail,
    })
}

fn check_at(schema: &Value, value: &Value, path: &str) -> Result<(), String> {
    let Some(map) = schema.as_object() else {
        return Err(format!("{path} 的表单 schema 不是对象"));
    };
    let at = if path.is_empty() {
        "/".to_string()
    } else {
        path.to_string()
    };

    if let Some(expected) = map.get("const") {
        if value != expected {
            return Err(format!("{at} 必须等于 {expected}"));
        }
    }
    if let Some(Value::Array(options)) = map.get("enum") {
        if !options.iter().any(|option| option == value) {
            return Err(format!("{at} 不在允许的取值里"));
        }
    }
    if let Some(kind) = map.get("type") {
        let matched = match kind {
            Value::String(name) => type_matches(name, value),
            Value::Array(names) => names
                .iter()
                .filter_map(Value::as_str)
                .any(|name| type_matches(name, value)),
            _ => false,
        };
        if !matched {
            return Err(format!("{at} 的类型必须是 {kind}"));
        }
    }

    if let Value::Object(entries) = value {
        let properties = map.get("properties").and_then(Value::as_object);
        if let Some(object) = properties {
            for (name, inner) in object {
                if let Some(field) = entries.get(name) {
                    check_at(inner, field, &format!("{path}/{name}"))?;
                }
            }
        }
        if map.get("additionalProperties") == Some(&Value::Bool(false)) {
            for name in entries.keys() {
                if !properties.is_some_and(|object| object.contains_key(name)) {
                    return Err(format!("{path}/{name} 不认识"));
                }
            }
        }
    }
    if let Some(required) = map.get("required") {
        let Some(entries) = value.as_object() else {
            return Err(format!("{at} 必须是对象"));
        };
        for name in required.as_array().into_iter().flatten() {
            let Some(name) = name.as_str() else {
                continue;
            };
            if !entries.contains_key(name) {
                return Err(format!("{path}/{name} 必填"));
            }
        }
    }
    if let (Some(items), Value::Array(values)) = (map.get("items"), value) {
        for (index, item) in values.iter().enumerate() {
            check_at(items, item, &format!("{path}/{index}"))?;
        }
    }
    if let Value::String(text) = value {
        let length = text.chars().count() as u64;
        if let Some(min) = count_limit(map.get("minLength"), &format!("{path}/minLength"))? {
            if length < min {
                return Err(format!("{at} 长度不能小于 {min}"));
            }
        }
        if let Some(max) = count_limit(map.get("maxLength"), &format!("{path}/maxLength"))? {
            if length > max {
                return Err(format!("{at} 长度不能大于 {max}"));
            }
        }
    }
    if value.is_number() {
        let Some(number_value) = value.as_f64() else {
            return Ok(());
        };
        if let Some(min) = value_limit(map.get("minimum"), &format!("{path}/minimum"))? {
            if number_value < min {
                return Err(format!("{at} 不能小于 {min}"));
            }
        }
        if let Some(max) = value_limit(map.get("maximum"), &format!("{path}/maximum"))? {
            if number_value > max {
                return Err(format!("{at} 不能大于 {max}"));
            }
        }
    }
    if let Value::Array(values) = value {
        let length = values.len() as u64;
        if let Some(min) = count_limit(map.get("minItems"), &format!("{path}/minItems"))? {
            if length < min {
                return Err(format!("{at} 至少需要 {min} 项"));
            }
        }
        if let Some(max) = count_limit(map.get("maxItems"), &format!("{path}/maxItems"))? {
            if length > max {
                return Err(format!("{at} 最多 {max} 项"));
            }
        }
    }
    // 没写 type 但有 properties/required 的对象形态也校验。
    if map.contains_key("properties") && !value.is_object() && !map.contains_key("type") {
        return Err(format!("{at} 必须是对象"));
    }
    Ok(())
}

fn type_matches(name: &str, value: &Value) -> bool {
    match name {
        "null" => value.is_null(),
        "boolean" => value.is_boolean(),
        "object" => value.is_object(),
        "array" => value.is_array(),
        "string" => value.is_string(),
        "number" => value.is_number(),
        "integer" => value
            .as_f64()
            .is_some_and(|number| number.fract() == 0.0 && number.is_finite()),
        _ => false,
    }
}

fn count_limit(limit: Option<&Value>, path: &str) -> Result<Option<u64>, String> {
    let Some(limit) = limit else {
        return Ok(None);
    };
    limit
        .as_u64()
        .map(Some)
        .ok_or_else(|| format!("{path} 必须是非负整数"))
}

/// 数值范围接受任意 JSON 数字。
fn value_limit(limit: Option<&Value>, path: &str) -> Result<Option<f64>, String> {
    let Some(limit) = limit else {
        return Ok(None);
    };
    limit
        .as_f64()
        .map(Some)
        .ok_or_else(|| format!("{path} 必须是数字"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn schema() -> Value {
        json!({
            "type": "object",
            "required": ["ok"],
            "additionalProperties": false,
            "properties": {
                "ok": {"type": "boolean"},
                "note": {"type": ["string", "null"], "maxLength": 5},
                "count": {"type": "integer", "minimum": 1},
                "tags": {"type": "array", "items": {"type": "string"}, "maxItems": 2}
            }
        })
    }

    #[test]
    fn a_valid_submission_passes() {
        supported(&schema()).expect("subset");
        check(
            &schema(),
            &json!({"ok": true, "note": "hi", "count": 3, "tags": ["a"]}),
        )
        .expect("valid");
    }

    #[test]
    fn required_and_extra_fields_are_enforced() {
        let error = check(&schema(), &json!({"note": "hi"})).expect_err("required");
        assert_eq!(error.class, "invalid_input");
        assert!(error.detail.contains("/ok"), "{}", error.detail);

        let error = check(&schema(), &json!({"ok": true, "surprise": 1})).expect_err("extra");
        assert!(error.detail.contains("/surprise"), "{}", error.detail);
    }

    #[test]
    fn types_limits_and_unions_are_enforced() {
        assert!(check(&schema(), &json!({"ok": true, "count": 1.5})).is_err());
        assert!(check(&schema(), &json!({"ok": true, "count": 0})).is_err());
        assert!(check(&schema(), &json!({"ok": true, "note": "toolong"})).is_err());
        assert!(check(&schema(), &json!({"ok": true, "tags": ["a", "b", "c"]})).is_err());
        check(&schema(), &json!({"ok": true, "note": null})).expect("nullable");
    }

    #[test]
    fn unsupported_assertions_are_rejected_at_the_schema_level() {
        let error = supported(&json!({"type": "object", "oneOf": [{"type": "string"}]}))
            .expect_err("oneOf");
        assert!(error.contains("oneOf"), "{error}");
        let error = supported(&json!({"type": "object", "pattern": "^x$"})).expect_err("pattern");
        assert!(error.contains("pattern"), "{error}");
        supported(&json!({
            "type": "object",
            "title": "审批",
            "description": "d",
            "properties": {"ok": {"type": "boolean", "default": true, "format": "checkbox"}}
        }))
        .expect("annotations");
    }

    #[test]
    fn check_schema_reports_the_unsupported_keyword_path() {
        let error = check_schema(&json!({
            "type": "object",
            "properties": {"ok": {"type": "boolean", "pattern": "^x$"}}
        }))
        .expect_err("nested pattern");
        assert_eq!(error.path, "/properties/ok/pattern");
        assert!(error.detail.contains("子集"), "{}", error.detail);

        let error = check_schema(&json!({"$ref": "#/defs/x"})).expect_err("$ref");
        assert_eq!(error.path, "/$ref");
        assert!(error.message().contains("$ref"), "{}", error.message());
    }

    #[test]
    fn malformed_assertions_fail_closed() {
        let error = check_schema(&json!({"type": "object", "enum": "oops"}))
            .expect_err("enum must be an array");
        assert_eq!(error.path, "/enum");
        let error = check(
            &json!({"type": "object", "additionalProperties": false}),
            &json!({"surprise": 1}),
        )
        .expect_err("additionalProperties false without properties");
        assert!(error.detail.contains("/surprise"), "{}", error.detail);
    }

    #[test]
    fn the_shared_form_fixture_is_accepted_and_enforced() {
        let schema: Value =
            serde_json::from_str(include_str!("../../tests/fixtures/editor/form-schema.json"))
                .expect("form fixture");
        check_schema(&schema).expect("shared form fixture stays in the subset");
        check(
            &schema,
            &json!({
                "approved": true,
                "reason": "ok",
                "count": 2,
                "ratio": 0.5,
                "nothing": null,
                "level": null,
                "kind": "approval",
                "tags": ["a"],
                "extra": {"note": "n", "anything": 1}
            }),
        )
        .expect("valid fixture instance");
        let error = check(&schema, &json!({"approved": true, "reason": "ok"})).expect_err("count");
        assert!(error.detail.contains("/count"), "{}", error.detail);
        let error = check(
            &schema,
            &json!({"approved": true, "reason": "ok", "count": 2, "surprise": 1}),
        )
        .expect_err("additionalProperties false");
        assert!(error.detail.contains("/surprise"), "{}", error.detail);
    }
}
