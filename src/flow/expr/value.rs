//! 求值共用的值形状辅助：类型名、数字转换、集合上限。

use serde_json::{Number, Value};

use super::{ArithmeticOp, EvalError};

pub(super) fn bool_value(value: &Value, name: &str) -> Result<bool, EvalError> {
    value
        .as_bool()
        .ok_or_else(|| EvalError::type_mismatch(format!("{name} 需要布尔，收到 {}", kind(value))))
}

pub(super) fn number_value(value: &Value, name: &str) -> Result<f64, EvalError> {
    value
        .as_f64()
        .ok_or_else(|| EvalError::type_mismatch(format!("{name} 需要数字，收到 {}", kind(value))))
}

/// `$number`：JSON number 原样返回；数字字符串 trim 后先按 i64、再按 f64 解析。
pub(super) fn number_value_of(value: Value) -> Result<Value, EvalError> {
    match value {
        Value::Number(number) => Ok(Value::Number(number)),
        Value::String(text) => {
            let text = text.trim();
            if let Ok(integer) = text.parse::<i64>() {
                return Ok(Value::from(integer));
            }
            let number: f64 = text
                .parse()
                .map_err(|_| EvalError::evaluation(format!("$number 无法解析 {text:?}")))?;
            if !number.is_finite() {
                return Err(EvalError::evaluation(format!(
                    "$number 解析出的 {text:?} 不是有限数"
                )));
            }
            Number::from_f64(number)
                .map(Value::Number)
                .ok_or_else(|| EvalError::evaluation(format!("$number 无法解析 {text:?}")))
        }
        other => Err(EvalError::type_mismatch(format!(
            "$number 需要数字或数字字符串，收到 {}",
            kind(&other)
        ))),
    }
}

pub(super) fn op_name(op: ArithmeticOp) -> &'static str {
    match op {
        ArithmeticOp::Add => "$add",
        ArithmeticOp::Sub => "$sub",
        ArithmeticOp::Mul => "$mul",
        ArithmeticOp::Div => "$div",
        ArithmeticOp::Mod => "$mod",
    }
}

/// 整数值的结果写回整数，避免 `1 + 2` 变成 `3.0`。
pub(super) fn number_from_f64(value: f64) -> Result<Value, EvalError> {
    if !value.is_finite() {
        return Err(EvalError::evaluation("算术结果不是有限数"));
    }
    if value.fract() == 0.0 && value >= i64::MIN as f64 && value <= i64::MAX as f64 {
        return Ok(Value::from(value as i64));
    }
    Number::from_f64(value)
        .map(Value::Number)
        .ok_or_else(|| EvalError::evaluation("算术结果不是有限数"))
}

pub(super) fn kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

pub(super) fn collection<'a>(
    name: &str,
    value: &'a Value,
    max_items: usize,
) -> Result<&'a Vec<Value>, EvalError> {
    let Some(items) = value.as_array() else {
        return Err(EvalError::type_mismatch(format!(
            "{name} 需要一个数组，收到 {}",
            kind(value)
        )));
    };
    if items.len() > max_items {
        return Err(EvalError::evaluation(format!("{name} 超过 {max_items} 项")));
    }
    Ok(items)
}

pub(super) fn json_size(value: &Value) -> usize {
    serde_json::to_vec(value)
        .map(|bytes| bytes.len())
        .unwrap_or(0)
}
