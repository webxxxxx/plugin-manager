//! `contract.params` 的解析（P4，#726）：默认值 + 调用方给定值 → `/params`。
//!
//! 参数是 run 的属性：起跑时一次解析、写进 `run.queued`，之后不再改。
//! 子流没有恒等的外部调用方，只取文档里的默认值；没有默认值的参数会让子流
//! 在派发前失败，而不是带着一个空 `/params` 跑下去。
//!
//! 校验复用人工表单的 schema 子集（[`super::form`]）：参数是给人填的值，
//! 校验规则与 `human` 表单是同一套。

use serde_json::{Map, Value};

use super::doc::FlowDoc;
use super::form;
use super::run::RunError;

/// 声明的参数没有值，也没有默认值。
pub const CLASS_MISSING: &str = "params_missing";
/// 给定值不满足参数 schema，或 `params` 不是对象。
pub const CLASS_INVALID: &str = "params_invalid";
/// 给了文档没有声明的参数。
pub const CLASS_UNKNOWN: &str = "params_unknown";

/// 解析一条 run 的参数；返回的对象就是 `/params` 作用域。
pub fn resolve(doc: &FlowDoc, supplied: Option<&Value>) -> Result<Value, RunError> {
    let supplied = match supplied {
        None | Some(Value::Null) => None,
        Some(Value::Object(map)) => Some(map),
        Some(_) => {
            return Err(RunError {
                class: CLASS_INVALID.to_string(),
                detail: "params 必须是 JSON 对象".to_string(),
            })
        }
    };
    let mut out = Map::new();
    for (name, param) in &doc.contract.params {
        let value = supplied
            .and_then(|map| map.get(name))
            .or(param.default.as_ref());
        let Some(value) = value else {
            return Err(RunError {
                class: CLASS_MISSING.to_string(),
                detail: format!("参数 {name} 没有给定值，也没有默认值"),
            });
        };
        form::check(&param.schema, value).map_err(|error| RunError {
            class: CLASS_INVALID.to_string(),
            detail: format!("参数 {name}: {}", error.detail),
        })?;
        out.insert(name.clone(), value.clone());
    }
    if let Some(supplied) = supplied {
        for name in supplied.keys() {
            if !doc.contract.params.contains_key(name) {
                return Err(RunError {
                    class: CLASS_UNKNOWN.to_string(),
                    detail: format!("文档没有声明参数 {name}"),
                });
            }
        }
    }
    Ok(Value::Object(out))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flow::validate;
    use serde_json::json;

    fn doc() -> FlowDoc {
        validate::parse(json!({
            "ir": "flow/2.0",
            "id": "params",
            "version": "1.0.0",
            "contract": {
                "params": {
                    "city": {"schema": {"type": "string"}, "default": "Paris"},
                    "limit": {"schema": {"type": "integer"}}
                }
            },
            "interface": {},
            "graph": {
                "nodes": [{"id": "t", "kind": "task", "uses": "echo@1"}],
                "edges": []
            }
        }))
        .expect("doc")
    }

    #[test]
    fn a_supplied_value_overrides_the_default() {
        let params = resolve(&doc(), Some(&json!({"limit": 3}))).expect("params");
        assert_eq!(params, json!({"city": "Paris", "limit": 3}));
    }

    #[test]
    fn a_parameter_without_a_value_or_default_is_missing() {
        let error = resolve(&doc(), None).expect_err("missing limit");
        assert_eq!(error.class, CLASS_MISSING);
        assert!(error.detail.contains("limit"), "{}", error.detail);
    }

    #[test]
    fn a_value_that_breaks_the_schema_is_refused() {
        let error = resolve(&doc(), Some(&json!({"limit": "three"}))).expect_err("bad type");
        assert_eq!(error.class, CLASS_INVALID);
    }

    #[test]
    fn an_undeclared_parameter_is_refused() {
        let error = resolve(&doc(), Some(&json!({"limit": 3, "other": 1}))).expect_err("unknown");
        assert_eq!(error.class, CLASS_UNKNOWN);
    }
}
