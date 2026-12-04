//! Runtime evaluation of the closed value grammar (488 §2).
//!
//! The parser in `check::expr` proved the shape; this evaluator only decides
//! values. Missing paths are hard errors except under `$exists`, an unselected
//! `$if` branch, a short-circuited `$and`/`$or`, or `$default` — the four
//! protections 488 names.

use std::collections::BTreeMap;

use serde_json::{json, Map, Number, Value};

use crate::orchestrate::check::budget::{MAX_MAP_ITEMS, MAX_REDUCE_ACC_BYTES};
use crate::orchestrate::check::mapping;
use crate::orchestrate::model::expr::{ArithmeticOp, CompareOp, Expr, LogicOp, MembershipOp};
use crate::orchestrate::model::run::StepState;

/// One step as `/steps/<id>` may read it, borrowing the run's output instead of
/// cloning it: a run can hold up to 8 MiB of outputs and every step evaluation
/// reads the same map.
#[derive(Clone, Copy)]
pub struct StepView<'a> {
    pub state: StepState,
    pub class: Option<&'a str>,
    pub output: Option<&'a Value>,
}

/// One evaluation scope. `/reply`, `/item` and `/index` are `None` outside
/// the contexts that may see them.
#[derive(Clone, Copy)]
pub struct Scope<'a> {
    pub input: &'a Value,
    pub consts: &'a BTreeMap<String, Value>,
    pub steps: &'a BTreeMap<String, StepView<'a>>,
    /// The `/run` object; `None` outside a completion notification.
    pub run: Option<&'a Value>,
    pub reply: Option<&'a Value>,
    pub item: Option<&'a Value>,
    pub index: Option<usize>,
    /// The previous accumulator; only a fold's `acc`/`chunk` expressions see it.
    pub acc: Option<&'a Value>,
    /// The current chunk (raw event in `chunk`, mapped chunk in `acc`).
    pub chunk: Option<&'a Value>,
}

/// A value reachable from the scope: borrowed when it already lives there,
/// owned for the synthetic `/steps/<id>` object.
enum Resolved<'a> {
    Borrowed(&'a Value),
    Owned(Value),
}

impl Resolved<'_> {
    fn into_value(self) -> Value {
        match self {
            Resolved::Borrowed(value) => value.clone(),
            Resolved::Owned(value) => value,
        }
    }
}

/// Why an expression did not produce a value. All three become
/// `ImplementationError` at the run boundary; the kind only decides whether a
/// protection catches it (`$default` and `$exists` catch `MissingPath`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EvalErrorKind {
    MissingPath,
    TypeMismatch,
    Evaluation,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EvalError {
    pub kind: EvalErrorKind,
    pub detail: String,
}

impl EvalError {
    fn missing(detail: impl Into<String>) -> EvalError {
        EvalError {
            kind: EvalErrorKind::MissingPath,
            detail: detail.into(),
        }
    }

    fn type_mismatch(detail: impl Into<String>) -> EvalError {
        EvalError {
            kind: EvalErrorKind::TypeMismatch,
            detail: detail.into(),
        }
    }

    fn evaluation(detail: impl Into<String>) -> EvalError {
        EvalError {
            kind: EvalErrorKind::Evaluation,
            detail: detail.into(),
        }
    }
}

/// Runtime scan budget: the static node cap does not bound how many array
/// elements one `$in`/`$contains` walks.
const MAX_SCANS: usize = 1_000_000;

struct Budget {
    scans: usize,
}

impl Budget {
    fn scan(&mut self, items: usize) -> Result<(), EvalError> {
        self.scans = self.scans.saturating_add(items);
        if self.scans > MAX_SCANS {
            return Err(EvalError::evaluation(format!(
                "expression scanned more than {MAX_SCANS} array items"
            )));
        }
        Ok(())
    }
}

/// Evaluate one expression.
pub fn evaluate(expr: &Expr, scope: &Scope) -> Result<Value, EvalError> {
    let mut budget = Budget { scans: 0 };
    eval(expr, scope, &mut budget)
}

/// Evaluate and require a boolean (`when`, `loop.filter`, `$if` conditions).
pub fn evaluate_bool(expr: &Expr, scope: &Scope) -> Result<bool, EvalError> {
    let value = evaluate(expr, scope)?;
    value.as_bool().ok_or_else(|| {
        EvalError::type_mismatch(format!("expected a boolean, got {}", kind(&value)))
    })
}

/// The array operand of $map/$filter, bound by the same item ceiling a loop
/// uses; the scan budget stops nested collections from multiplying.
fn collection<'a>(
    name: &str,
    value: &'a Value,
    budget: &mut Budget,
) -> Result<&'a [Value], EvalError> {
    let Value::Array(items) = value else {
        return Err(EvalError::type_mismatch(format!(
            "{name} needs an array, got {}",
            kind(value)
        )));
    };
    budget.scan(items.len())?;
    if items.len() > MAX_MAP_ITEMS {
        return Err(EvalError::evaluation(format!(
            "{name} produced {} items, above the {MAX_MAP_ITEMS} limit",
            items.len()
        )));
    }
    Ok(items)
}

fn eval(expr: &Expr, scope: &Scope, budget: &mut Budget) -> Result<Value, EvalError> {
    match expr {
        Expr::Scalar(value) => Ok(value.clone()),
        Expr::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(eval(item, scope, budget)?);
            }
            Ok(Value::Array(out))
        }
        Expr::Object(fields) => {
            let mut out = Map::new();
            for (key, value) in fields {
                out.insert(key.clone(), eval(value, scope, budget)?);
            }
            Ok(Value::Object(out))
        }
        Expr::From { pointer } => Ok(resolve(pointer, scope)?.into_value()),
        Expr::Exists { pointer } => Ok(Value::Bool(resolve(pointer, scope).is_ok())),
        Expr::Compare { op, left, right } => {
            let left = eval(left, scope, budget)?;
            let right = eval(right, scope, budget)?;
            compare(*op, &left, &right)
        }
        Expr::Logic { op, operands } => logic(*op, operands, scope, budget),
        Expr::Membership { op, left, right } => {
            let left = eval(left, scope, budget)?;
            let right = eval(right, scope, budget)?;
            membership(*op, &left, &right, budget)
        }
        Expr::Len(operand) => {
            let value = eval(operand, scope, budget)?;
            let length = match &value {
                Value::Array(items) => items.len(),
                Value::String(text) => text.chars().count(),
                other => {
                    return Err(EvalError::type_mismatch(format!(
                        "$len takes an array or a string, got {}",
                        kind(other)
                    )))
                }
            };
            Ok(json!(length))
        }
        Expr::Flatten(operand) => {
            let value = eval(operand, scope, budget)?;
            let items = collection("$flatten", &value, budget)?;
            let mut out = Vec::new();
            for item in items {
                let Value::Array(inner) = item else {
                    return Err(EvalError::type_mismatch(format!(
                        "$flatten takes an array of arrays, got an element of {}",
                        kind(item)
                    )));
                };
                budget.scan(inner.len())?;
                if out.len().saturating_add(inner.len()) > MAX_MAP_ITEMS {
                    return Err(EvalError::evaluation(format!(
                        "$flatten produced more than {MAX_MAP_ITEMS} items"
                    )));
                }
                out.extend(inner.iter().cloned());
            }
            Ok(Value::Array(out))
        }
        Expr::Concat(operands) => {
            let mut out = String::new();
            for operand in operands {
                let value = eval(operand, scope, budget)?;
                match value {
                    Value::String(text) => out.push_str(&text),
                    other => {
                        return Err(EvalError::type_mismatch(format!(
                            "$concat takes strings, got {}",
                            kind(&other)
                        )))
                    }
                }
            }
            Ok(Value::String(out))
        }
        Expr::Join { array, sep } => {
            let array = eval(array, scope, budget)?;
            let sep = eval(sep, scope, budget)?;
            let Value::String(sep) = sep else {
                return Err(EvalError::type_mismatch(format!(
                    "$join takes a string separator, got {}",
                    kind(&sep)
                )));
            };
            let items = collection("$join", &array, budget)?;
            let mut parts: Vec<&str> = Vec::with_capacity(items.len());
            for item in items {
                match item {
                    Value::String(text) => parts.push(text),
                    other => {
                        return Err(EvalError::type_mismatch(format!(
                            "$join takes an array of strings, got an element of {}",
                            kind(other)
                        )))
                    }
                }
            }
            Ok(Value::String(parts.join(&sep)))
        }
        Expr::Reduce { over, init, each } => {
            let over = eval(over, scope, budget)?;
            let items = collection("$reduce", &over, budget)?;
            let mut acc = eval(init, scope, budget)?;
            let init_bytes = serde_json::to_vec(&acc)
                .map(|bytes| bytes.len())
                .unwrap_or(usize::MAX);
            if init_bytes > MAX_REDUCE_ACC_BYTES {
                return Err(EvalError::evaluation(format!(
                    "$reduce init is {init_bytes} bytes, above the {MAX_REDUCE_ACC_BYTES} limit"
                )));
            }
            for (index, item) in items.iter().enumerate() {
                let inner = Scope {
                    item: Some(item),
                    index: Some(index),
                    acc: Some(&acc),
                    ..*scope
                };
                acc = match eval(each, &inner, budget) {
                    Ok(value) => value,
                    Err(error) => {
                        return Err(EvalError::evaluation(format!(
                            "$reduce failed at item {index}: {}",
                            error.detail
                        )))
                    }
                };
                let bytes = serde_json::to_vec(&acc)
                    .map(|bytes| bytes.len())
                    .unwrap_or(usize::MAX);
                if bytes > MAX_REDUCE_ACC_BYTES {
                    return Err(EvalError::evaluation(format!(
                        "$reduce accumulator is {bytes} bytes, above the {MAX_REDUCE_ACC_BYTES} limit"
                    )));
                }
            }
            Ok(acc)
        }
        Expr::Arithmetic { op, left, right } => {
            let left = number(eval(left, scope, budget)?, op.name())?;
            let right = number(eval(right, scope, budget)?, op.name())?;
            arithmetic(*op, left, right)
        }
        Expr::If {
            condition,
            then,
            otherwise,
        } => {
            let condition = eval(condition, scope, budget)?;
            let Some(condition) = condition.as_bool() else {
                return Err(EvalError::type_mismatch(format!(
                    "$if condition must be a boolean, got {}",
                    kind(&condition)
                )));
            };
            if condition {
                eval(then, scope, budget)
            } else {
                eval(otherwise, scope, budget)
            }
        }
        Expr::Default { value, fallback } => match eval(value, scope, budget) {
            Ok(value) => Ok(value),
            Err(error) if error.kind == EvalErrorKind::MissingPath => eval(fallback, scope, budget),
            Err(error) => Err(error),
        },
        Expr::Map { over, each } => {
            let over = eval(over, scope, budget)?;
            let items = collection("$map", &over, budget)?;
            let mut out = Vec::with_capacity(items.len());
            for (index, item) in items.iter().enumerate() {
                let inner = Scope {
                    item: Some(item),
                    index: Some(index),
                    ..*scope
                };
                out.push(eval(each, &inner, budget)?);
            }
            Ok(Value::Array(out))
        }
        Expr::Filter { over, predicate } => {
            let over = eval(over, scope, budget)?;
            let items = collection("$filter", &over, budget)?;
            let mut out = Vec::new();
            for (index, item) in items.iter().enumerate() {
                let inner = Scope {
                    item: Some(item),
                    index: Some(index),
                    ..*scope
                };
                let keep = eval(predicate, &inner, budget)?;
                let Some(keep) = keep.as_bool() else {
                    return Err(EvalError::type_mismatch(format!(
                        "$filter needs a boolean predicate, got {}",
                        kind(&keep)
                    )));
                };
                if keep {
                    out.push(item.clone());
                }
            }
            Ok(Value::Array(out))
        }
    }
}

fn logic(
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

fn compare(op: CompareOp, left: &Value, right: &Value) -> Result<Value, EvalError> {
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

fn membership(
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

fn arithmetic(op: ArithmeticOp, left: f64, right: f64) -> Result<Value, EvalError> {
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

fn number(value: Value, operator: &str) -> Result<f64, EvalError> {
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

fn kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "an array",
        Value::Object(_) => "an object",
    }
}

fn resolve<'a>(pointer: &str, scope: &Scope<'a>) -> Result<Resolved<'a>, EvalError> {
    let tokens = mapping::tokens(pointer)
        .map_err(|error| EvalError::missing(format!("\"{pointer}\": {}", error.detail)))?;
    let Some((root, rest)) = tokens.split_first() else {
        return Err(EvalError::missing(format!("\"{pointer}\": empty pointer")));
    };
    match root.as_str() {
        "input" => walk(scope.input, rest).map(Resolved::Borrowed),
        "const" => {
            let Some(name) = rest.first() else {
                return Err(EvalError::missing(format!(
                    "\"{pointer}\": /const needs a name"
                )));
            };
            let value = scope.consts.get(name).ok_or_else(|| {
                EvalError::missing(format!("\"{pointer}\": unknown constant \"{name}\""))
            })?;
            walk(value, &rest[1..]).map(Resolved::Borrowed)
        }
        "steps" => {
            let Some(id) = rest.first() else {
                return Err(EvalError::missing(format!(
                    "\"{pointer}\": /steps needs a step id"
                )));
            };
            let view = scope.steps.get(id).ok_or_else(|| {
                EvalError::missing(format!("\"{pointer}\": unknown step \"{id}\""))
            })?;
            steps_member(pointer, view, &rest[1..])
        }
        "run" => {
            let value = scope.run.ok_or_else(|| {
                EvalError::missing(format!("\"{pointer}\": /run is not in scope"))
            })?;
            walk(value, rest).map(Resolved::Borrowed)
        }
        "reply" => {
            let value = scope.reply.ok_or_else(|| {
                EvalError::missing(format!("\"{pointer}\": /reply is not in scope"))
            })?;
            walk(value, rest).map(Resolved::Borrowed)
        }
        "acc" => {
            let value = scope.acc.ok_or_else(|| {
                EvalError::missing(format!("\"{pointer}\": /acc is not in scope"))
            })?;
            walk(value, rest).map(Resolved::Borrowed)
        }
        "chunk" => {
            let value = scope.chunk.ok_or_else(|| {
                EvalError::missing(format!("\"{pointer}\": /chunk is not in scope"))
            })?;
            walk(value, rest).map(Resolved::Borrowed)
        }
        "item" => {
            let value = scope.item.ok_or_else(|| {
                EvalError::missing(format!("\"{pointer}\": /item is not in scope"))
            })?;
            walk(value, rest).map(Resolved::Borrowed)
        }
        "index" => {
            if !rest.is_empty() {
                return Err(EvalError::missing(format!(
                    "\"{pointer}\": /index has no children"
                )));
            }
            let index = scope.index.ok_or_else(|| {
                EvalError::missing(format!("\"{pointer}\": /index is not in scope"))
            })?;
            Ok(Resolved::Owned(json!(index)))
        }
        other => Err(EvalError::missing(format!(
            "\"{pointer}\": unknown pointer root \"{other}\""
        ))),
    }
}

fn steps_member<'a>(
    pointer: &str,
    view: &StepView<'a>,
    rest: &[String],
) -> Result<Resolved<'a>, EvalError> {
    let Some(member) = rest.first() else {
        let mut object = Map::new();
        object.insert("status".into(), json!(view.state.as_str()));
        if view.state == StepState::Failed {
            if let Some(class) = view.class {
                object.insert("class".into(), json!(class));
            }
        }
        if let Some(output) = view.output {
            object.insert("output".into(), output.clone());
        }
        return Ok(Resolved::Owned(Value::Object(object)));
    };
    match member.as_str() {
        "status" => {
            if rest.len() > 1 {
                return Err(EvalError::missing(format!(
                    "\"{pointer}\": status has no children"
                )));
            }
            Ok(Resolved::Owned(json!(view.state.as_str())))
        }
        "class" => match (view.class, rest.len()) {
            (Some(class), 1) => Ok(Resolved::Owned(json!(class))),
            _ => Err(EvalError::missing(format!(
                "\"{pointer}\": the step has no class"
            ))),
        },
        "output" => {
            let output = view.output.ok_or_else(|| {
                EvalError::missing(format!("\"{pointer}\": the step has no output"))
            })?;
            walk(output, &rest[1..]).map(Resolved::Borrowed)
        }
        other => Err(EvalError::missing(format!(
            "\"{pointer}\": step member \"{other}\" is not status/class/output"
        ))),
    }
}

fn walk<'a>(mut value: &'a Value, tokens: &[String]) -> Result<&'a Value, EvalError> {
    for token in tokens {
        match value {
            Value::Object(object) => {
                value = object.get(token).ok_or_else(|| {
                    EvalError::missing(format!("path segment \"{token}\" is missing"))
                })?;
            }
            Value::Array(items) => {
                let index = array_index(token).ok_or_else(|| {
                    EvalError::missing(format!("\"{token}\" is not an array index"))
                })?;
                value = items.get(index).ok_or_else(|| {
                    EvalError::missing(format!("array index {index} is out of bounds"))
                })?;
            }
            other => {
                return Err(EvalError::missing(format!(
                    "cannot descend into {} at \"{token}\"",
                    kind(other)
                )))
            }
        }
    }
    Ok(value)
}

/// RFC 6901 array indexes: `0` or digits without a leading zero.
fn array_index(token: &str) -> Option<usize> {
    if token == "0" {
        return Some(0);
    }
    if token.is_empty() || token.starts_with('0') || !token.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    token.parse().ok()
}

#[cfg(test)]
mod tests;
