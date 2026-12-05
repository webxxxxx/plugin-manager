//! Runtime evaluation of the closed value grammar (488 §2).
//!
//! The parser in `check::expr` proved the shape; this evaluator only decides
//! values. Missing paths are hard errors except under `$exists`, an unselected
//! `$if` branch, a short-circuited `$and`/`$or`, or `$default` — the four
//! protections 488 names.

use std::cell::Cell;
use std::collections::BTreeMap;

use serde_json::{json, Map, Number, Value};

use super::json_bytes;
use crate::orchestrate::check::budget::{MAX_MAP_ITEMS, MAX_REDUCE_ACC_BYTES};
use crate::orchestrate::model::expr::{ArithmeticOp, CompareOp, Expr, LogicOp, MembershipOp};
use crate::orchestrate::model::run::StepState;

mod operators;
mod resolve;

use self::operators::{arithmetic, compare, kind, logic, membership, number};
use self::resolve::resolve;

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
///
/// `'a` 是本次求值的借用（循环里 item/acc 只活一轮）；`'v` 是步骤视图的
/// 来源（整个 run）。两个生命周期分开，闭包查找才能在一轮内借用局部值。
#[derive(Clone, Copy)]
pub struct Scope<'a, 'v: 'a> {
    pub input: &'a Value,
    pub consts: &'a BTreeMap<String, Value>,
    /// 按 id 查步骤视图。调用方用运行状态现构造闭包，求值不再为每次
    /// `$from` 重建 `BTreeMap`。
    pub steps: &'a (dyn Fn(&str) -> Option<StepView<'v>> + 'a),
    /// The `/run` object; `None` outside a completion notification.
    pub run: Option<&'a Value>,
    pub reply: Option<&'a Value>,
    pub item: Option<&'a Value>,
    pub index: Option<usize>,
    /// 上一轮累加值；`$reduce.each` 与 fold 的表达式能看到它。
    pub acc: Option<&'a Value>,
    /// The current chunk (raw event in `chunk`, mapped chunk in `acc`).
    pub chunk: Option<&'a Value>,
}

/// 空查找：stream.fold 的表达式与基准确认没有可读步骤。
pub fn empty_step_lookup<'v>(_: &str) -> Option<StepView<'v>> {
    None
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

/// 一次 run 的求值工作量（#604）：访问过的表达式节点，加上 `$reduce` 尺寸
/// 检查走过的序列化字节。求值同步跑在引擎线程上，所以预算按 **run** 计：
/// 一条流可以连续求值上百个节点，只给单次求值设上限挡不住整条 run。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct EvalWork {
    pub(crate) nodes: usize,
    pub(crate) walked_bytes: usize,
    pub(crate) scans: usize,
}

/// 一个 run 的表达式节点访问上限。正常映射是千级，这个数留了三个数量级的余量。
pub(crate) const MAX_EVAL_NODES: usize = 4_000_000;
/// 一个 run 的 `$reduce` 尺寸检查累计字节上限：把「轮数 × acc 大小」的隐藏
/// 遍历也计入同一笔 CPU 预算，避免 1000 轮 × 1 MiB 这种账外成本。
pub(crate) const MAX_EVAL_WALKED: usize = 64 * 1024 * 1024;
/// 一个 run 的数组元素扫描上限。单次求值的 `MAX_SCANS` 只挡一个表达式，
/// 挡不住一条流把同一笔扫描重复很多次。
pub(crate) const MAX_EVAL_SCANS: usize = 8_000_000;

struct Budget<'a> {
    scans: usize,
    /// run 级计数；`None` 时退回本次求值的本地计数（基准与纯函数调用）。
    work: Option<&'a Cell<EvalWork>>,
    local: EvalWork,
}

impl Budget<'_> {
    fn new(work: Option<&Cell<EvalWork>>) -> Budget<'_> {
        Budget {
            scans: 0,
            work,
            local: EvalWork::default(),
        }
    }

    fn scan(&mut self, items: usize) -> Result<(), EvalError> {
        self.scans = self.scans.saturating_add(items);
        if self.scans > MAX_SCANS {
            return Err(EvalError::evaluation(format!(
                "expression scanned more than {MAX_SCANS} array items"
            )));
        }
        // 单次求值的上限之外，扫描也要记到 run 的账上。
        self.charge(0, 0, items)
    }

    /// 记一笔工作量；任一计数超限即失败（错误类别由调用方映射成
    /// `implementation_error`，因为超限永远是定义的问题）。
    fn charge(&mut self, nodes: usize, walked: usize, scans: usize) -> Result<(), EvalError> {
        let work = match self.work {
            Some(cell) => {
                let mut work = cell.get();
                work.nodes = work.nodes.saturating_add(nodes);
                work.walked_bytes = work.walked_bytes.saturating_add(walked);
                work.scans = work.scans.saturating_add(scans);
                cell.set(work);
                work
            }
            None => {
                self.local.nodes = self.local.nodes.saturating_add(nodes);
                self.local.walked_bytes = self.local.walked_bytes.saturating_add(walked);
                self.local.scans = self.local.scans.saturating_add(scans);
                self.local
            }
        };
        if work.nodes > MAX_EVAL_NODES {
            return Err(EvalError::evaluation(format!(
                "run evaluation budget exceeded: more than {MAX_EVAL_NODES} expression nodes"
            )));
        }
        if work.walked_bytes > MAX_EVAL_WALKED {
            return Err(EvalError::evaluation(format!(
                "run evaluation budget exceeded: $reduce size checks walked more than \
                 {MAX_EVAL_WALKED} serialized bytes"
            )));
        }
        if work.scans > MAX_EVAL_SCANS {
            return Err(EvalError::evaluation(format!(
                "run evaluation budget exceeded: more than {MAX_EVAL_SCANS} array items scanned"
            )));
        }
        Ok(())
    }

    fn node(&mut self) -> Result<(), EvalError> {
        self.charge(1, 0, 0)
    }

    fn walked(&mut self, bytes: usize) -> Result<(), EvalError> {
        self.charge(0, bytes, 0)
    }
}

/// 不带 run 级预算的求值（基准与纯函数调用）。单次求值仍有 `MAX_SCANS` 与
/// 本地节点/遍历上限，但不会累计到任何 run 的账上；运行时路径一律走
/// [`evaluate_in`]。
pub fn evaluate(expr: &Expr, scope: &Scope) -> Result<Value, EvalError> {
    let mut budget = Budget::new(None);
    eval(expr, scope, &mut budget)
}

/// 带 run 级求值预算的求值（#604）。
pub(crate) fn evaluate_in(
    expr: &Expr,
    scope: &Scope,
    work: &Cell<EvalWork>,
) -> Result<Value, EvalError> {
    let mut budget = Budget::new(Some(work));
    eval(expr, scope, &mut budget)
}

/// [`evaluate_in`] 的布尔版本。
pub(crate) fn evaluate_bool_in(
    expr: &Expr,
    scope: &Scope,
    work: &Cell<EvalWork>,
) -> Result<bool, EvalError> {
    require_bool(evaluate_in(expr, scope, work)?)
}

fn require_bool(value: Value) -> Result<bool, EvalError> {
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
    budget.node()?;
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
        Expr::From { pointer, tokens } => Ok(resolve(pointer, tokens, scope)?.into_value()),
        Expr::Exists { pointer, tokens } => {
            Ok(Value::Bool(resolve(pointer, tokens, scope).is_ok()))
        }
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
            let init_bytes = json_bytes(&acc);
            if init_bytes > MAX_REDUCE_ACC_BYTES {
                return Err(EvalError::evaluation(format!(
                    "$reduce init is {init_bytes} bytes, above the {MAX_REDUCE_ACC_BYTES} limit"
                )));
            }
            budget.walked(init_bytes)?;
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
                let bytes = json_bytes(&acc);
                if bytes > MAX_REDUCE_ACC_BYTES {
                    return Err(EvalError::evaluation(format!(
                        "$reduce accumulator is {bytes} bytes, above the {MAX_REDUCE_ACC_BYTES} limit"
                    )));
                }
                budget.walked(bytes)?;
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

#[cfg(test)]
mod tests;
