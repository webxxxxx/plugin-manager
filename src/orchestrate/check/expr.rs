//! Parser and static checks for the closed value grammar (491 §3, 488 §2).
//!
//! The parser is also the only constructor of `model::Expr`, so "validated"
//! and "parseable" cannot drift.

use serde_json::{Map, Value};

use crate::orchestrate::model::expr::{ArithmeticOp, CompareOp, Expr, LogicOp, MembershipOp};

use super::budget::{Budget, MAX_MAP_ITEMS};
use super::error::Error;
use super::mapping::{check_pointer, Lookup};
use super::require_bool;
use super::scope::Scope;

/// Parse one value tree. `budget` is created by the caller so a mapping and a
/// condition get separate node/depth budgets.
pub(crate) fn parse(value: &Value, scope: &Scope, budget: &mut Budget) -> Result<Expr, Error> {
    budget.enter()?;
    let parsed = parse_inner(value, scope, budget);
    budget.leave();
    parsed
}

fn parse_inner(value: &Value, scope: &Scope, budget: &mut Budget) -> Result<Expr, Error> {
    match value {
        Value::Object(object) => parse_object(object, scope, budget),
        Value::Array(items) => {
            let mut parsed = Vec::with_capacity(items.len());
            for item in items {
                parsed.push(parse(item, scope, budget)?);
            }
            Ok(Expr::Array(parsed))
        }
        scalar => Ok(Expr::Scalar(scalar.clone())),
    }
}

fn parse_object(
    object: &Map<String, Value>,
    scope: &Scope,
    budget: &mut Budget,
) -> Result<Expr, Error> {
    if let Some(name) = object.keys().find(|key| key.starts_with('$')) {
        if object.len() != 1 {
            return Err(Error::map(format!(
                "a literal key may not start with '$' (found \"{}\" next to other keys); an operator object has exactly one key",
                name
            )));
        }
        return operator(name, &object[name], scope, budget);
    }
    let mut fields = Vec::with_capacity(object.len());
    for (key, value) in object {
        fields.push((key.clone(), parse(value, scope, budget)?));
    }
    Ok(Expr::Object(fields))
}

fn operator(name: &str, value: &Value, scope: &Scope, budget: &mut Budget) -> Result<Expr, Error> {
    if let Some(op) = CompareOp::from_name(name) {
        let [left, right] = pair(name, value)?;
        let left = parse(left, scope, budget)?;
        let right = parse(right, scope, budget)?;
        if let (Some(left_kind), Some(right_kind)) = (literal_kind(&left), literal_kind(&right)) {
            let comparable = (left_kind == "number" && right_kind == "number")
                || (left_kind == "string" && right_kind == "string");
            if op != CompareOp::Eq && op != CompareOp::Ne && !comparable {
                return Err(Error::expr(format!(
                    "{} compares {} with {}; both sides must be numbers or both strings",
                    op.name(),
                    left_kind,
                    right_kind
                )));
            }
        }
        return Ok(Expr::Compare {
            op,
            left: Box::new(left),
            right: Box::new(right),
        });
    }
    if let Some(op) = LogicOp::from_name(name) {
        let operands = match op {
            LogicOp::Not => vec![parse(value, scope, budget)?],
            LogicOp::And | LogicOp::Or => {
                let items = array(name, value, 2)?;
                let mut operands = Vec::with_capacity(items.len());
                for item in items {
                    operands.push(parse(item, scope, budget)?);
                }
                operands
            }
        };
        for operand in &operands {
            reject_non_bool_literal(operand, op.name())?;
        }
        return Ok(Expr::Logic { op, operands });
    }
    if let Some(op) = MembershipOp::from_name(name) {
        let [left, right] = pair(name, value)?;
        let left = parse(left, scope, budget)?;
        let right = parse(right, scope, budget)?;
        check_membership_literals(op, &left, &right)?;
        return Ok(Expr::Membership {
            op,
            left: Box::new(left),
            right: Box::new(right),
        });
    }
    if let Some(op) = ArithmeticOp::from_name(name) {
        let [left, right] = pair(name, value)?;
        let left = parse(left, scope, budget)?;
        let right = parse(right, scope, budget)?;
        for operand in [&left, &right] {
            reject_non_number_literal(operand, op.name())?;
        }
        return Ok(Expr::Arithmetic {
            op,
            left: Box::new(left),
            right: Box::new(right),
        });
    }
    match name {
        "$from" => {
            let (pointer, tokens) = pointer(name, value, scope, Lookup::Value)?;
            Ok(Expr::From { pointer, tokens })
        }
        "$exists" => {
            let (pointer, tokens) = pointer(name, value, scope, Lookup::Exists)?;
            Ok(Expr::Exists { pointer, tokens })
        }
        "$len" => {
            let operand = parse(value, scope, budget)?;
            if let Some(kind) = literal_kind(&operand) {
                if kind != "array" && kind != "string" {
                    return Err(Error::expr(format!(
                        "$len takes an array or a string, not a {}",
                        kind
                    )));
                }
            }
            Ok(Expr::Len(Box::new(operand)))
        }
        "$flatten" => {
            let operand = parse(value, scope, budget)?;
            if let Some(kind) = literal_kind(&operand) {
                if kind != "array" {
                    return Err(Error::expr(format!(
                        "$flatten takes an array of arrays, not a {} literal",
                        kind
                    )));
                }
            }
            // 字面量操作数现在就能查：每个字面量元素必须本身是数组，拍平后的
            // 条目数不能超过 collection 上限。计算出来的元素留到运行期判。
            if let Expr::Array(items) = &operand {
                let mut total = 0usize;
                for item in items {
                    match item {
                        Expr::Array(inner) => total = total.saturating_add(inner.len()),
                        other => {
                            if let Some(kind) = literal_kind(other) {
                                return Err(Error::expr(format!(
                                    "$flatten takes an array of arrays; the element is a {} literal",
                                    kind
                                )));
                            }
                        }
                    }
                }
                if total > MAX_MAP_ITEMS {
                    return Err(Error::expr(format!(
                        "$flatten would produce {total} items, above the {MAX_MAP_ITEMS} limit"
                    )));
                }
            }
            Ok(Expr::Flatten(Box::new(operand)))
        }
        "$concat" => {
            let Some(items) = value.as_array() else {
                return Err(Error::expr(format!(
                    "$concat takes an array of at least two strings, got {}",
                    literal_kind(&Expr::Scalar(value.clone())).unwrap_or("a non-array")
                )));
            };
            if items.len() < 2 {
                return Err(Error::expr(format!(
                    "$concat takes at least two operands, got {}",
                    items.len()
                )));
            }
            let mut operands = Vec::with_capacity(items.len());
            for item in items {
                let parsed = parse(item, scope, budget)?;
                if let Some(kind) = literal_kind(&parsed) {
                    if kind != "string" {
                        return Err(Error::expr(format!(
                            "$concat takes strings, but an operand is a {kind} literal"
                        )));
                    }
                }
                operands.push(parsed);
            }
            Ok(Expr::Concat(operands))
        }
        "$join" => {
            let [array, sep] = pair(name, value)?;
            let array = parse(array, scope, budget)?;
            let sep = parse(sep, scope, budget)?;
            if let Some(kind) = literal_kind(&sep) {
                if kind != "string" {
                    return Err(Error::expr(format!(
                        "$join takes a string separator, but the separator is a {kind} literal"
                    )));
                }
            }
            if let Expr::Array(items) = &array {
                if items.len() > MAX_MAP_ITEMS {
                    return Err(Error::expr(format!(
                        "$join has {} items; the limit is {MAX_MAP_ITEMS}",
                        items.len()
                    )));
                }
                for item in items {
                    if let Some(kind) = literal_kind(item) {
                        if kind != "string" {
                            return Err(Error::expr(format!(
                                "$join takes an array of strings, but an element is a {kind} literal"
                            )));
                        }
                    }
                }
            } else if let Some(kind) = literal_kind(&array) {
                if kind != "array" {
                    return Err(Error::expr(format!(
                        "$join takes an array as its first operand, but it is a {kind} literal"
                    )));
                }
            }
            Ok(Expr::Join {
                array: Box::new(array),
                sep: Box::new(sep),
            })
        }
        "$reduce" => {
            let Some(items) = value.as_array() else {
                return Err(Error::expr(
                    "$reduce takes [over, init, each]".to_string(),
                ));
            };
            if items.len() != 3 {
                return Err(Error::expr(format!(
                    "$reduce takes exactly three operands [over, init, each], got {}",
                    items.len()
                )));
            }
            let over = parse(&items[0], scope, budget)?;
            if let Expr::Array(literal) = &over {
                if literal.len() > MAX_MAP_ITEMS {
                    return Err(Error::limit(format!(
                        "$reduce.over has {} items; the limit is {MAX_MAP_ITEMS}",
                        literal.len()
                    )));
                }
            }
            array_operand("$reduce.over", &over)?;
            let init = parse(&items[1], scope, budget)?;
            let inner = Scope {
                item: true,
                acc: true,
                ..*scope
            };
            let each = parse(&items[2], &inner, budget)?;
            Ok(Expr::Reduce {
                over: Box::new(over),
                init: Box::new(init),
                each: Box::new(each),
            })
        }
        "$if" => {
            let items = array(name, value, 3)?;
            let condition = parse(&items[0], scope, budget)?;
            reject_non_bool_literal(&condition, "$if")?;
            let then = parse(&items[1], scope, budget)?;
            let otherwise = parse(&items[2], scope, budget)?;
            Ok(Expr::If {
                condition: Box::new(condition),
                then: Box::new(then),
                otherwise: Box::new(otherwise),
            })
        }
        "$default" => {
            let items = array(name, value, 2)?;
            let value = parse(&items[0], scope, budget)?;
            let fallback = parse(&items[1], scope, budget)?;
            Ok(Expr::Default {
                value: Box::new(value),
                fallback: Box::new(fallback),
            })
        }
        "$map" => {
            let [over, each] = pair(name, value)?;
            let over = parse(over, scope, budget)?;
            array_operand(name, &over)?;
            let inner = Scope { item: true, ..*scope };
            let each = parse(each, &inner, budget)?;
            Ok(Expr::Map {
                over: Box::new(over),
                each: Box::new(each),
            })
        }
        "$filter" => {
            let [over, predicate] = pair(name, value)?;
            let over = parse(over, scope, budget)?;
            array_operand(name, &over)?;
            let inner = Scope { item: true, ..*scope };
            let predicate = parse(predicate, &inner, budget)?;
            require_bool(&predicate, "$filter")?;
            Ok(Expr::Filter {
                over: Box::new(over),
                predicate: Box::new(predicate),
            })
        }
        other => Err(Error::expr(format!(
            "unknown operator \"{}\"; v1 operators are $from, $exists, $eq/$ne/$lt/$le/$gt/$ge, $in, $contains, $starts_with, $ends_with, $len, $flatten, $concat, $join, $reduce, $and/$or/$not, $add/$sub/$mul/$div/$mod, $if, $default, $map and $filter",
            other
        ))),
    }
}

fn pointer(
    name: &str,
    value: &Value,
    scope: &Scope,
    lookup: Lookup,
) -> Result<(String, Vec<String>), Error> {
    let Some(pointer) = value.as_str() else {
        return Err(Error::expr(format!(
            "{} takes a JSON Pointer string, not {}",
            name,
            describe(value)
        )));
    };
    let tokens = check_pointer(pointer, scope, lookup)?;
    Ok((pointer.to_string(), tokens))
}

/// A literal operand must be an array (a computed one is checked at run time),
/// and a literal above the collection cap is a load error, the same way a
/// literal loop.over is measured before any call.
fn array_operand(name: &str, parsed: &Expr) -> Result<(), Error> {
    match parsed {
        Expr::Array(items) => {
            if items.len() > MAX_MAP_ITEMS {
                return Err(Error::expr(format!(
                    "{name} has {} items; the limit is {MAX_MAP_ITEMS}",
                    items.len()
                )));
            }
            Ok(())
        }
        Expr::Scalar(_) | Expr::Object(_) => Err(Error::expr(format!(
            "{name} needs an array operand, but the literal is {}",
            literal_kind(parsed).unwrap_or("a literal")
        ))),
        _ => Ok(()),
    }
}

fn pair<'a>(name: &str, value: &'a Value) -> Result<[&'a Value; 2], Error> {
    let items = array(name, value, 2)?;
    if items.len() != 2 {
        return Err(Error::expr(format!(
            "{} takes exactly 2 operands, got {}",
            name,
            items.len()
        )));
    }
    Ok([&items[0], &items[1]])
}

/// `min` is the minimum arity; `$and`/`$or` accept more.
fn array<'a>(name: &str, value: &'a Value, min: usize) -> Result<&'a Vec<Value>, Error> {
    let Some(items) = value.as_array() else {
        return Err(Error::expr(format!(
            "{} takes an array of operands, not {}",
            name,
            describe(value)
        )));
    };
    if items.len() < min {
        return Err(Error::expr(format!(
            "{} takes at least {} operand(s), got {}",
            name,
            min,
            items.len()
        )));
    }
    Ok(items)
}

fn literal_kind(expr: &Expr) -> Option<&'static str> {
    match expr {
        Expr::Scalar(Value::Null) => Some("null"),
        Expr::Scalar(Value::Bool(_)) => Some("bool"),
        Expr::Scalar(Value::Number(_)) => Some("number"),
        Expr::Scalar(Value::String(_)) => Some("string"),
        Expr::Array(_) => Some("array"),
        Expr::Object(_) => Some("object"),
        _ => None,
    }
}

fn reject_non_bool_literal(expr: &Expr, operator: &str) -> Result<(), Error> {
    if let Some(kind) = literal_kind(expr) {
        if kind != "bool" {
            return Err(Error::expr(format!(
                "{} needs a boolean operand, got a {} literal",
                operator, kind
            )));
        }
    }
    Ok(())
}

fn reject_non_number_literal(expr: &Expr, operator: &str) -> Result<(), Error> {
    if let Some(kind) = literal_kind(expr) {
        if kind != "number" {
            return Err(Error::expr(format!(
                "{} needs number operands, got a {} literal",
                operator, kind
            )));
        }
    }
    Ok(())
}

fn check_membership_literals(op: MembershipOp, left: &Expr, right: &Expr) -> Result<(), Error> {
    let left = literal_kind(left);
    let right = literal_kind(right);
    match op {
        MembershipOp::In => {
            if let Some(kind) = right {
                if kind != "array" && kind != "string" {
                    return Err(Error::expr(format!(
                        "$in searches an array or a string, not a {}",
                        kind
                    )));
                }
            }
        }
        MembershipOp::Contains => {
            if let Some(kind) = left {
                if kind != "array" && kind != "string" {
                    return Err(Error::expr(format!(
                        "$contains inspects an array or a string, not a {}",
                        kind
                    )));
                }
                if kind == "string" && right.is_some() && right != Some("string") {
                    return Err(Error::expr(
                        "$contains on a string needs a string needle".to_string(),
                    ));
                }
            }
        }
        MembershipOp::StartsWith | MembershipOp::EndsWith => {
            if let Some(kind) = left {
                if kind != "string" {
                    return Err(Error::expr(format!(
                        "{} needs string operands, got a {} literal",
                        op.name(),
                        kind
                    )));
                }
            }
            if let Some(kind) = right {
                if kind != "string" {
                    return Err(Error::expr(format!(
                        "{} needs string operands, got a {} literal",
                        op.name(),
                        kind
                    )));
                }
            }
        }
    }
    Ok(())
}

fn describe(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "an array",
        Value::Object(_) => "an object",
    }
}
