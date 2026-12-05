//! 算子实现：比较、逻辑、集合与算术，从 `eval.rs` 拆出。

use super::*;
pub(super) fn logic(
    op: LogicOp,
    operands: &[Expr],
    scope: &Scope,
    budget: &mut Budget,
) -> Result<Value, EvalError> {
    match op {
        LogicOp::Not => {
            let value = eval(&operands[0], scope, budget)?;
            let Some(value) = value.as_bool() else {
                return Err(EvalError::type_mismatch(format!(
                    "$not needs a boolean, got {}",
                    kind(&value)
                )));
            };
            Ok(Value::Bool(!value))
        }
        LogicOp::And => {
            for operand in operands {
                let value = eval(operand, scope, budget)?;
                match value.as_bool() {
                    Some(false) => return Ok(Value::Bool(false)),
                    Some(true) => {}
                    None => {
                        return Err(EvalError::type_mismatch(format!(
                            "$and needs boolean operands, got {}",
                            kind(&value)
                        )))
                    }
                }
            }
            Ok(Value::Bool(true))
        }
        LogicOp::Or => {
            for operand in operands {
                let value = eval(operand, scope, budget)?;
                match value.as_bool() {
                    Some(true) => return Ok(Value::Bool(true)),
                    Some(false) => {}
                    None => {
                        return Err(EvalError::type_mismatch(format!(
                            "$or needs boolean operands, got {}",
                            kind(&value)
                        )))
                    }
                }
            }
            Ok(Value::Bool(false))
        }
    }
}

pub(super) fn compare(op: CompareOp, left: &Value, right: &Value) -> Result<Value, EvalError> {
    match op {
        CompareOp::Eq => return Ok(Value::Bool(deep_eq(left, right))),
        CompareOp::Ne => return Ok(Value::Bool(!deep_eq(left, right))),
        _ => {}
    }
    let ordering = match (left, right) {
        (Value::Number(left), Value::Number(right)) => {
            let left = left.as_f64().ok_or_else(|| {
                EvalError::type_mismatch("$lt family on an unrepresentable number")
            })?;
            let right = right.as_f64().ok_or_else(|| {
                EvalError::type_mismatch("$lt family on an unrepresentable number")
            })?;
            left.partial_cmp(&right)
        }
        (Value::String(left), Value::String(right)) => Some(left.cmp(right)),
        _ => {
            return Err(EvalError::type_mismatch(format!(
                "{} compares {} with {}; both sides must be numbers or both strings",
                op.name(),
                kind(left),
                kind(right)
            )))
        }
    };
    let Some(ordering) = ordering else {
        return Err(EvalError::evaluation("numbers are not comparable"));
    };
    let result = match op {
        CompareOp::Lt => ordering.is_lt(),
        CompareOp::Le => ordering.is_le(),
        CompareOp::Gt => ordering.is_gt(),
        CompareOp::Ge => ordering.is_ge(),
        CompareOp::Eq | CompareOp::Ne => unreachable!("handled above"),
    };
    Ok(Value::Bool(result))
}

pub(super) fn membership(
    op: MembershipOp,
    left: &Value,
    right: &Value,
    budget: &mut Budget,
) -> Result<Value, EvalError> {
    match op {
        MembershipOp::In => match right {
            Value::Array(items) => {
                budget.scan(items.len())?;
                Ok(Value::Bool(items.iter().any(|item| deep_eq(left, item))))
            }
            Value::String(haystack) => {
                let Some(needle) = left.as_str() else {
                    return Err(EvalError::type_mismatch(
                        "$in on a string needs a string needle",
                    ));
                };
                Ok(Value::Bool(haystack.contains(needle)))
            }
            other => Err(EvalError::type_mismatch(format!(
                "$in searches an array or a string, got {}",
                kind(other)
            ))),
        },
        MembershipOp::Contains => match left {
            Value::Array(items) => {
                budget.scan(items.len())?;
                Ok(Value::Bool(items.iter().any(|item| deep_eq(right, item))))
            }
            Value::String(haystack) => {
                let Some(needle) = right.as_str() else {
                    return Err(EvalError::type_mismatch(
                        "$contains on a string needs a string needle",
                    ));
                };
                Ok(Value::Bool(haystack.contains(needle)))
            }
            other => Err(EvalError::type_mismatch(format!(
                "$contains inspects an array or a string, got {}",
                kind(other)
            ))),
        },
        MembershipOp::StartsWith | MembershipOp::EndsWith => {
            let (Some(left), Some(right)) = (left.as_str(), right.as_str()) else {
                return Err(EvalError::type_mismatch(format!(
                    "{} needs two strings",
                    op.name()
                )));
            };
            Ok(Value::Bool(if op == MembershipOp::StartsWith {
                left.starts_with(right)
            } else {
                left.ends_with(right)
            }))
        }
    }
}

pub(super) fn arithmetic(op: ArithmeticOp, left: f64, right: f64) -> Result<Value, EvalError> {
    let result = match op {
        ArithmeticOp::Add => left + right,
        ArithmeticOp::Sub => left - right,
        ArithmeticOp::Mul => left * right,
        ArithmeticOp::Div => {
            if right == 0.0 {
                return Err(EvalError::evaluation("$div by zero"));
            }
            left / right
        }
        ArithmeticOp::Mod => {
            if right == 0.0 {
                return Err(EvalError::evaluation("$mod by zero"));
            }
            left % right
        }
    };
    number_value(result)
}

pub(super) fn number(value: Value, operator: &str) -> Result<f64, EvalError> {
    match value {
        Value::Number(number) => number
            .as_f64()
            .ok_or_else(|| EvalError::type_mismatch(format!("{operator} needs numbers"))),
        other => Err(EvalError::type_mismatch(format!(
            "{operator} needs numbers, got {}",
            kind(&other)
        ))),
    }
}

fn number_value(value: f64) -> Result<Value, EvalError> {
    if !value.is_finite() {
        return Err(EvalError::evaluation(
            "arithmetic produced a non-finite number",
        ));
    }
    if value.fract() == 0.0 && value >= i64::MIN as f64 && value <= i64::MAX as f64 {
        return Ok(json!(value as i64));
    }
    Number::from_f64(value)
        .map(Value::Number)
        .ok_or_else(|| EvalError::evaluation("arithmetic produced an invalid number"))
}

/// JSON deep equality with numeric normalization: `1` equals `1.0` (#488).
fn deep_eq(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Number(left), Value::Number(right)) => number_eq(left, right),
        (Value::Array(left), Value::Array(right)) => {
            left.len() == right.len()
                && left
                    .iter()
                    .zip(right)
                    .all(|(left, right)| deep_eq(left, right))
        }
        (Value::Object(left), Value::Object(right)) => {
            left.len() == right.len()
                && left
                    .iter()
                    .all(|(key, left)| right.get(key).is_some_and(|right| deep_eq(left, right)))
        }
        _ => left == right,
    }
}

fn number_eq(left: &Number, right: &Number) -> bool {
    if let (Some(left), Some(right)) = (left.as_i64(), right.as_i64()) {
        return left == right;
    }
    if let (Some(left), Some(right)) = (left.as_u64(), right.as_u64()) {
        return left == right;
    }
    match (left.as_f64(), right.as_f64()) {
        (Some(left), Some(right)) => left == right,
        _ => false,
    }
}

pub(super) fn kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "an array",
        Value::Object(_) => "an object",
    }
}
