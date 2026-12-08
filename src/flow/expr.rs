//! v4 的表达式求值（IR 规格 §7）：闭算子集 + RFC 6901 指针 + 严格类型。
//!
//! 算子集与 v1 对齐：`$from/$exists/$len/$if/$default`、比较/逻辑/算术，
//! 以及集合算子 `$map/$filter/$reduce/$flatten/$join/$concat`。缺失路径
//! 是硬错误，只有 `$exists`、未选中的 `$if` 分支、被短路的 `$and/$or` 与
//! `$default` 能接住它。
//!
//! P1-A 进行中：执行循环接入前非 test 构建允许暂时未用；接线完成后删除豁免。

use std::collections::BTreeMap;

use serde_json::{Map, Number, Value};

/// 一次求值的上限，防止恶意文档用巨大数组把加载/执行拖住。
const MAX_OPS: usize = 100_000;
/// 集合算子一次最多处理的项数（与 v1 对齐）。
const MAX_COLLECTION_ITEMS: usize = 1000;
/// `$reduce` 累加器的体积上限（与 v1 对齐）。
const MAX_REDUCE_ACC_BYTES: usize = 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompareOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

impl CompareOp {
    fn from_name(name: &str) -> Option<CompareOp> {
        Some(match name {
            "$eq" => CompareOp::Eq,
            "$ne" => CompareOp::Ne,
            "$lt" => CompareOp::Lt,
            "$le" => CompareOp::Le,
            "$gt" => CompareOp::Gt,
            "$ge" => CompareOp::Ge,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogicOp {
    And,
    Or,
    Not,
}

impl LogicOp {
    fn from_name(name: &str) -> Option<LogicOp> {
        Some(match name {
            "$and" => LogicOp::And,
            "$or" => LogicOp::Or,
            "$not" => LogicOp::Not,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArithmeticOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
}

impl ArithmeticOp {
    fn from_name(name: &str) -> Option<ArithmeticOp> {
        Some(match name {
            "$add" => ArithmeticOp::Add,
            "$sub" => ArithmeticOp::Sub,
            "$mul" => ArithmeticOp::Mul,
            "$div" => ArithmeticOp::Div,
            "$mod" => ArithmeticOp::Mod,
            _ => return None,
        })
    }
}

/// 表达式树。数组/对象字面量逐元素求值；单键且键以 `$` 开头的是算子。
#[derive(Clone, Debug, PartialEq)]
pub enum Expr {
    Scalar(Value),
    Array(Vec<Expr>),
    Object(Vec<(String, Expr)>),
    /// `{"$from": "<pointer>"}`；路径段在 parse 时切好。
    From(Vec<String>),
    /// `{"$exists": "<pointer>"}`。
    Exists(Vec<String>),
    Compare {
        op: CompareOp,
        left: Box<Expr>,
        right: Box<Expr>,
    },
    Logic {
        op: LogicOp,
        operands: Vec<Expr>,
    },
    Arithmetic {
        op: ArithmeticOp,
        left: Box<Expr>,
        right: Box<Expr>,
    },
    Len(Box<Expr>),
    If {
        condition: Box<Expr>,
        then: Box<Expr>,
        otherwise: Box<Expr>,
    },
    Default {
        value: Box<Expr>,
        fallback: Box<Expr>,
    },
    Map {
        over: Box<Expr>,
        each: Box<Expr>,
    },
    Filter {
        over: Box<Expr>,
        predicate: Box<Expr>,
    },
    Reduce {
        over: Box<Expr>,
        init: Box<Expr>,
        each: Box<Expr>,
    },
    Flatten(Box<Expr>),
    Concat(Vec<Expr>),
    Join {
        array: Box<Expr>,
        sep: Box<Expr>,
    },
}

/// 表达式不合法：加载期就该拒绝，运行期再遇到等价于文档被改坏。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExprError {
    pub detail: String,
}

impl ExprError {
    fn new(detail: impl Into<String>) -> ExprError {
        ExprError {
            detail: detail.into(),
        }
    }
}

impl std::fmt::Display for ExprError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.detail)
    }
}

impl std::error::Error for ExprError {}

impl Expr {
    pub fn parse(value: &Value) -> Result<Expr, ExprError> {
        match value {
            Value::Object(map) => Self::parse_object(map),
            Value::Array(items) => items
                .iter()
                .map(Self::parse)
                .collect::<Result<Vec<_>, _>>()
                .map(Expr::Array),
            scalar => Ok(Expr::Scalar(scalar.clone())),
        }
    }

    fn parse_object(map: &Map<String, Value>) -> Result<Expr, ExprError> {
        let operator = map.iter().find(|(key, _)| key.starts_with('$'));
        let Some((name, operand)) = operator else {
            let mut fields = Vec::with_capacity(map.len());
            for (key, value) in map {
                fields.push((key.clone(), Expr::parse(value)?));
            }
            return Ok(Expr::Object(fields));
        };
        if map.len() != 1 {
            return Err(ExprError::new(format!(
                "算子 {name} 必须是单键对象，收到 {} 个键",
                map.len()
            )));
        }
        match name.as_str() {
            "$from" => Ok(Expr::From(pointer(operand)?)),
            "$exists" => Ok(Expr::Exists(pointer(operand)?)),
            "$len" => Ok(Expr::Len(Box::new(Expr::parse(operand)?))),
            "$if" => {
                let [condition, then, otherwise] = operands(operand, name, 3)?;
                Ok(Expr::If {
                    condition: Box::new(condition),
                    then: Box::new(then),
                    otherwise: Box::new(otherwise),
                })
            }
            "$default" => {
                let [value, fallback] = operands(operand, name, 2)?;
                Ok(Expr::Default {
                    value: Box::new(value),
                    fallback: Box::new(fallback),
                })
            }
            "$map" => {
                let [over, each] = operands(operand, name, 2)?;
                Ok(Expr::Map {
                    over: Box::new(over),
                    each: Box::new(each),
                })
            }
            "$filter" => {
                let [over, predicate] = operands(operand, name, 2)?;
                Ok(Expr::Filter {
                    over: Box::new(over),
                    predicate: Box::new(predicate),
                })
            }
            "$reduce" => {
                let [over, init, each] = operands(operand, name, 3)?;
                Ok(Expr::Reduce {
                    over: Box::new(over),
                    init: Box::new(init),
                    each: Box::new(each),
                })
            }
            "$flatten" => Ok(Expr::Flatten(Box::new(Expr::parse(operand)?))),
            "$concat" => {
                let items = as_array(operand, name)?;
                let mut parsed = Vec::with_capacity(items.len());
                for item in items {
                    parsed.push(Expr::parse(item)?);
                }
                Ok(Expr::Concat(parsed))
            }
            "$join" => {
                let [array, sep] = operands(operand, name, 2)?;
                Ok(Expr::Join {
                    array: Box::new(array),
                    sep: Box::new(sep),
                })
            }
            other => {
                if let Some(op) = CompareOp::from_name(other) {
                    let [left, right] = operands(operand, other, 2)?;
                    return Ok(Expr::Compare {
                        op,
                        left: Box::new(left),
                        right: Box::new(right),
                    });
                }
                if let Some(op) = ArithmeticOp::from_name(other) {
                    let [left, right] = operands(operand, other, 2)?;
                    return Ok(Expr::Arithmetic {
                        op,
                        left: Box::new(left),
                        right: Box::new(right),
                    });
                }
                if let Some(op) = LogicOp::from_name(other) {
                    let items = as_array(operand, other)?;
                    let operands = items
                        .iter()
                        .map(Expr::parse)
                        .collect::<Result<Vec<_>, _>>()?;
                    if op == LogicOp::Not && operands.len() != 1 {
                        return Err(ExprError::new("$not 只接受一个操作数"));
                    }
                    if op != LogicOp::Not && operands.len() < 2 {
                        return Err(ExprError::new(format!("{other} 至少两个操作数")));
                    }
                    return Ok(Expr::Logic { op, operands });
                }
                Err(ExprError::new(format!("未知算子 {other}")))
            }
        }
    }
}

fn pointer(value: &Value) -> Result<Vec<String>, ExprError> {
    let Some(text) = value.as_str() else {
        return Err(ExprError::new("$from/$exists 需要一个 JSON Pointer 字符串"));
    };
    if !text.starts_with('/') {
        return Err(ExprError::new(format!("指针 {text:?} 必须以 / 开头")));
    }
    Ok(text[1..]
        .split('/')
        .map(|token| token.replace("~1", "/").replace("~0", "~"))
        .collect())
}

fn as_array<'a>(value: &'a Value, name: &str) -> Result<&'a Vec<Value>, ExprError> {
    value
        .as_array()
        .ok_or_else(|| ExprError::new(format!("{name} 的操作数必须是数组")))
}

fn operands<const N: usize>(
    value: &Value,
    name: &str,
    count: usize,
) -> Result<[Expr; N], ExprError> {
    let items = as_array(value, name)?;
    if items.len() != count {
        return Err(ExprError::new(format!(
            "{name} 需要 {count} 个操作数，收到 {}",
            items.len()
        )));
    }
    let mut parsed = Vec::with_capacity(count);
    for item in items {
        parsed.push(Expr::parse(item)?);
    }
    // 长度已在上面校验。
    Ok(parsed.try_into().expect("operand count was checked"))
}

/// 求值作用域。`/nodes/<id>/out` 读的是调用方给进 `nodes` 的节点输出。
pub struct Scope<'a> {
    pub input: &'a Value,
    pub params: &'a Value,
    pub consts: &'a BTreeMap<String, Value>,
    /// 节点 id → `{"out": ...}`（成功）或 `{"error": {...}}`（失败）。
    pub nodes: &'a BTreeMap<String, Value>,
    pub reply: Option<&'a Value>,
    /// map 区域内的当前元素与下标。
    pub item: Option<&'a Value>,
    pub index: Option<usize>,
    /// loop 区域内的上一轮状态。
    pub state: Option<&'a Value>,
    /// recursion 帧上下文：`/frame/input`、`/frame/output`、`/frame/depth`。
    pub frame: Option<&'a Value>,
    /// recursion 的最终结果：`/result`，只在 `out` 里可见。
    pub result: Option<&'a Value>,
    /// recurse 的子帧结果：`/child/out`，只在 `combine` 里可见。
    pub child: Option<&'a Value>,
    /// `stream.fold` 的累加值；只在 fold 表达式里可见，首个块之前是 `None`。
    pub acc: Option<&'a Value>,
    /// `stream.fold` 的当前块；只在 fold 表达式里可见。
    pub chunk: Option<&'a Value>,
}

/// 求值失败的类别；`MissingPath` 是唯一能被 `$default`/`$exists` 接住的。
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

impl std::fmt::Display for EvalError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.detail)
    }
}

impl std::error::Error for EvalError {}

/// 在 `scope` 上求值。
pub fn eval(expr: &Expr, scope: &Scope<'_>) -> Result<Value, EvalError> {
    let mut budget = Budget { steps: 0 };
    eval_with(expr, scope, &mut budget)
}

/// `stream.fold` 的求值作用域：只读 `/acc` 与 `/chunk`，其它根不可见。
pub fn eval_fold(
    expression: &Expr,
    acc: Option<&Value>,
    chunk: &Value,
) -> Result<Value, EvalError> {
    static NULL: Value = Value::Null;
    static NO_CONSTS: BTreeMap<String, Value> = BTreeMap::new();
    static NO_NODES: BTreeMap<String, Value> = BTreeMap::new();
    let scope = Scope {
        input: &NULL,
        params: &NULL,
        consts: &NO_CONSTS,
        nodes: &NO_NODES,
        reply: None,
        item: None,
        index: None,
        state: None,
        frame: None,
        result: None,
        child: None,
        acc,
        chunk: Some(chunk),
    };
    eval(expression, &scope)
}

struct Budget {
    steps: usize,
}

impl Budget {
    fn tick(&mut self) -> Result<(), EvalError> {
        self.steps += 1;
        if self.steps > MAX_OPS {
            return Err(EvalError::evaluation(format!("表达式超过 {MAX_OPS} 步")));
        }
        Ok(())
    }
}

fn eval_with(expr: &Expr, scope: &Scope<'_>, budget: &mut Budget) -> Result<Value, EvalError> {
    budget.tick()?;
    match expr {
        Expr::Scalar(value) => Ok(value.clone()),
        Expr::Array(items) => items
            .iter()
            .map(|item| eval_with(item, scope, budget))
            .collect::<Result<Vec<_>, _>>()
            .map(Value::Array),
        Expr::Object(fields) => {
            let mut map = Map::with_capacity(fields.len());
            for (key, value) in fields {
                map.insert(key.clone(), eval_with(value, scope, budget)?);
            }
            Ok(Value::Object(map))
        }
        Expr::From(tokens) => resolve(tokens, scope),
        Expr::Exists(tokens) => Ok(Value::Bool(resolve(tokens, scope).is_ok())),
        Expr::Compare { op, left, right } => {
            let left = eval_with(left, scope, budget)?;
            let right = eval_with(right, scope, budget)?;
            compare(*op, &left, &right)
        }
        Expr::Logic { op, operands } => match op {
            LogicOp::Not => {
                let value = eval_with(&operands[0], scope, budget)?;
                bool_value(&value, "$not").map(|value| Value::Bool(!value))
            }
            LogicOp::And => {
                for operand in operands {
                    if !bool_value(&eval_with(operand, scope, budget)?, "$and")? {
                        return Ok(Value::Bool(false));
                    }
                }
                Ok(Value::Bool(true))
            }
            LogicOp::Or => {
                for operand in operands {
                    if bool_value(&eval_with(operand, scope, budget)?, "$or")? {
                        return Ok(Value::Bool(true));
                    }
                }
                Ok(Value::Bool(false))
            }
        },
        Expr::Arithmetic { op, left, right } => {
            let left = number_value(&eval_with(left, scope, budget)?, op_name(*op))?;
            let right = number_value(&eval_with(right, scope, budget)?, op_name(*op))?;
            let value = match op {
                ArithmeticOp::Add => left + right,
                ArithmeticOp::Sub => left - right,
                ArithmeticOp::Mul => left * right,
                ArithmeticOp::Div => {
                    if right == 0.0 {
                        return Err(EvalError::evaluation("$div 除以 0"));
                    }
                    left / right
                }
                ArithmeticOp::Mod => {
                    if right == 0.0 {
                        return Err(EvalError::evaluation("$mod 除以 0"));
                    }
                    left % right
                }
            };
            number_from_f64(value)
        }
        Expr::Len(operand) => {
            let value = eval_with(operand, scope, budget)?;
            let length = match &value {
                Value::Array(items) => items.len(),
                Value::String(text) => text.chars().count(),
                other => {
                    return Err(EvalError::type_mismatch(format!(
                        "$len 需要数组或字符串，收到 {}",
                        kind(other)
                    )))
                }
            };
            Ok(Value::from(length))
        }
        Expr::If {
            condition,
            then,
            otherwise,
        } => {
            if bool_value(&eval_with(condition, scope, budget)?, "$if 条件")? {
                eval_with(then, scope, budget)
            } else {
                eval_with(otherwise, scope, budget)
            }
        }
        Expr::Default { value, fallback } => match eval_with(value, scope, budget) {
            Ok(value) => Ok(value),
            Err(error) if error.kind == EvalErrorKind::MissingPath => {
                eval_with(fallback, scope, budget)
            }
            Err(error) => Err(error),
        },
        Expr::Map { over, each } => {
            let over_value = eval_with(over, scope, budget)?;
            let items = collection("$map", &over_value)?;
            let mut out = Vec::with_capacity(items.len());
            for (index, item) in items.iter().enumerate() {
                let inner = Scope {
                    item: Some(item),
                    index: Some(index),
                    ..*scope
                };
                out.push(eval_with(each, &inner, budget)?);
            }
            Ok(Value::Array(out))
        }
        Expr::Filter { over, predicate } => {
            let over_value = eval_with(over, scope, budget)?;
            let items = collection("$filter", &over_value)?;
            let mut out = Vec::new();
            for (index, item) in items.iter().enumerate() {
                let inner = Scope {
                    item: Some(item),
                    index: Some(index),
                    ..*scope
                };
                let keep = eval_with(predicate, &inner, budget)?;
                let Some(keep) = keep.as_bool() else {
                    return Err(EvalError::type_mismatch(format!(
                        "$filter 需要布尔谓词，收到 {}",
                        kind(&keep)
                    )));
                };
                if keep {
                    out.push(item.clone());
                }
            }
            Ok(Value::Array(out))
        }
        Expr::Reduce { over, init, each } => {
            let over_value = eval_with(over, scope, budget)?;
            let items = collection("$reduce", &over_value)?;
            let mut acc = eval_with(init, scope, budget)?;
            if json_size(&acc) > MAX_REDUCE_ACC_BYTES {
                return Err(EvalError::evaluation(format!(
                    "$reduce 初始值超过 {MAX_REDUCE_ACC_BYTES} 字节"
                )));
            }
            for (index, item) in items.iter().enumerate() {
                let next = {
                    let inner = Scope {
                        item: Some(item),
                        index: Some(index),
                        acc: Some(&acc),
                        ..*scope
                    };
                    eval_with(each, &inner, budget).map_err(|error| {
                        EvalError::evaluation(format!(
                            "$reduce 第 {index} 项失败：{}",
                            error.detail
                        ))
                    })?
                };
                if json_size(&next) > MAX_REDUCE_ACC_BYTES {
                    return Err(EvalError::evaluation(format!(
                        "$reduce 累加值超过 {MAX_REDUCE_ACC_BYTES} 字节"
                    )));
                }
                acc = next;
            }
            Ok(acc)
        }
        Expr::Flatten(operand) => {
            let value = eval_with(operand, scope, budget)?;
            let items = collection("$flatten", &value)?;
            let mut out = Vec::new();
            for item in items {
                let Value::Array(inner) = item else {
                    return Err(EvalError::type_mismatch(format!(
                        "$flatten 需要数组的数组，收到 {}",
                        kind(item)
                    )));
                };
                out.extend(inner.iter().cloned());
            }
            if out.len() > MAX_COLLECTION_ITEMS {
                return Err(EvalError::evaluation(format!(
                    "$flatten 超过 {MAX_COLLECTION_ITEMS} 项"
                )));
            }
            Ok(Value::Array(out))
        }
        Expr::Concat(items) => {
            let mut out = String::new();
            for item in items {
                let value = eval_with(item, scope, budget)?;
                let Value::String(text) = value else {
                    return Err(EvalError::type_mismatch(format!(
                        "$concat 需要字符串，收到 {}",
                        kind(&value)
                    )));
                };
                out.push_str(&text);
            }
            Ok(Value::String(out))
        }
        Expr::Join { array, sep } => {
            let array = eval_with(array, scope, budget)?;
            let sep = eval_with(sep, scope, budget)?;
            let Value::String(sep) = sep else {
                return Err(EvalError::type_mismatch(format!(
                    "$join 的分隔符需要字符串，收到 {}",
                    kind(&sep)
                )));
            };
            let items = collection("$join", &array)?;
            let mut parts = Vec::with_capacity(items.len());
            for item in items {
                let Value::String(text) = item else {
                    return Err(EvalError::type_mismatch(format!(
                        "$join 需要字符串数组，收到 {}",
                        kind(item)
                    )));
                };
                parts.push(text.as_str());
            }
            Ok(Value::String(parts.join(&sep)))
        }
    }
}

fn resolve(tokens: &[String], scope: &Scope<'_>) -> Result<Value, EvalError> {
    let Some((root, rest)) = tokens.split_first() else {
        return Err(EvalError::missing("空指针"));
    };
    match root.as_str() {
        "input" => walk(scope.input, rest, "input"),
        "params" => walk(scope.params, rest, "params"),
        "const" => {
            let Some(name) = rest.first() else {
                return Err(EvalError::missing("/const 需要常量名"));
            };
            let value = scope
                .consts
                .get(name)
                .ok_or_else(|| EvalError::missing(format!("/const/{name} 不存在")))?;
            walk(value, &rest[1..], "const")
        }
        "nodes" => {
            let Some(id) = rest.first() else {
                return Err(EvalError::missing("/nodes 需要节点 id"));
            };
            let entry = scope
                .nodes
                .get(id)
                .ok_or_else(|| EvalError::missing(format!("/nodes/{id} 还没有结果")))?;
            let Some(field) = rest.get(1).map(String::as_str) else {
                return Err(EvalError::missing(format!(
                    "/nodes/{id} 需要 /out 或 /error"
                )));
            };
            match field {
                "out" | "error" => {
                    let value = entry
                        .get(field)
                        .ok_or_else(|| EvalError::missing(format!("/nodes/{id}/{field} 不存在")))?;
                    walk(value, &rest[2..], "nodes")
                }
                other => Err(EvalError::missing(format!(
                    "/nodes/{id}/{other} 不是可读字段（只有 out/error）"
                ))),
            }
        }
        "reply" => {
            let value = scope
                .reply
                .ok_or_else(|| EvalError::missing("/reply 不在此作用域"))?;
            walk(value, rest, "reply")
        }
        "item" => {
            let value = scope
                .item
                .ok_or_else(|| EvalError::missing("/item 不在此作用域"))?;
            walk(value, rest, "item")
        }
        "index" => {
            if !rest.is_empty() {
                return Err(EvalError::missing("/index 没有子路径"));
            }
            let index = scope
                .index
                .ok_or_else(|| EvalError::missing("/index 不在此作用域"))?;
            Ok(Value::from(index))
        }
        "state" => {
            let value = scope
                .state
                .ok_or_else(|| EvalError::missing("/state 不在此作用域"))?;
            walk(value, rest, "state")
        }
        "frame" => {
            let value = scope
                .frame
                .ok_or_else(|| EvalError::missing("/frame 不在此作用域"))?;
            walk(value, rest, "frame")
        }
        "result" => {
            let value = scope
                .result
                .ok_or_else(|| EvalError::missing("/result 不在此作用域"))?;
            walk(value, rest, "result")
        }
        "child" => {
            let value = scope
                .child
                .ok_or_else(|| EvalError::missing("/child 不在此作用域"))?;
            walk(value, rest, "child")
        }
        "acc" => {
            let value = scope
                .acc
                .ok_or_else(|| EvalError::missing("/acc 不在此作用域"))?;
            walk(value, rest, "acc")
        }
        "chunk" => {
            let value = scope
                .chunk
                .ok_or_else(|| EvalError::missing("/chunk 不在此作用域"))?;
            walk(value, rest, "chunk")
        }
        other => Err(EvalError::missing(format!("未知路径根 {other:?}"))),
    }
}

fn walk(value: &Value, tokens: &[String], root: &str) -> Result<Value, EvalError> {
    let mut current = value;
    for token in tokens {
        current = match current {
            Value::Object(map) => map
                .get(token)
                .ok_or_else(|| EvalError::missing(format!("{root} 路径缺少 {token:?}")))?,
            Value::Array(items) => {
                let index: usize = token.parse().map_err(|_| {
                    EvalError::type_mismatch(format!("{root} 的 {token:?} 不是数组下标"))
                })?;
                items
                    .get(index)
                    .ok_or_else(|| EvalError::missing(format!("{root} 数组下标 {index} 越界")))?
            }
            other => {
                return Err(EvalError::type_mismatch(format!(
                    "{root} 在 {token:?} 处无法再走：{}",
                    kind(other)
                )))
            }
        };
    }
    Ok(current.clone())
}

fn compare(op: CompareOp, left: &Value, right: &Value) -> Result<Value, EvalError> {
    match op {
        CompareOp::Eq => return Ok(Value::Bool(deep_eq(left, right))),
        CompareOp::Ne => return Ok(Value::Bool(!deep_eq(left, right))),
        _ => {}
    }
    let ordering = match (left, right) {
        (Value::Number(left), Value::Number(right)) => left
            .as_f64()
            .zip(right.as_f64())
            .and_then(|(left, right)| left.partial_cmp(&right)),
        (Value::String(left), Value::String(right)) => Some(left.cmp(right)),
        _ => {
            return Err(EvalError::type_mismatch(format!(
                "比较两侧必须同是数字或同是字符串，收到 {} 与 {}",
                kind(left),
                kind(right)
            )))
        }
    };
    let Some(ordering) = ordering else {
        return Err(EvalError::evaluation("比较无法定序"));
    };
    Ok(Value::Bool(match op {
        CompareOp::Lt => ordering.is_lt(),
        CompareOp::Le => ordering.is_le(),
        CompareOp::Gt => ordering.is_gt(),
        CompareOp::Ge => ordering.is_ge(),
        CompareOp::Eq | CompareOp::Ne => unreachable!("equality returns early"),
    }))
}

fn deep_eq(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Number(left), Value::Number(right)) => left
            .as_f64()
            .zip(right.as_f64())
            .is_some_and(|(left, right)| left == right),
        _ => left == right,
    }
}

fn bool_value(value: &Value, name: &str) -> Result<bool, EvalError> {
    value
        .as_bool()
        .ok_or_else(|| EvalError::type_mismatch(format!("{name} 需要布尔，收到 {}", kind(value))))
}

fn number_value(value: &Value, name: &str) -> Result<f64, EvalError> {
    value
        .as_f64()
        .ok_or_else(|| EvalError::type_mismatch(format!("{name} 需要数字，收到 {}", kind(value))))
}

fn op_name(op: ArithmeticOp) -> &'static str {
    match op {
        ArithmeticOp::Add => "$add",
        ArithmeticOp::Sub => "$sub",
        ArithmeticOp::Mul => "$mul",
        ArithmeticOp::Div => "$div",
        ArithmeticOp::Mod => "$mod",
    }
}

/// 整数值的结果写回整数，避免 `1 + 2` 变成 `3.0`。
fn number_from_f64(value: f64) -> Result<Value, EvalError> {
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

fn kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn collection<'a>(name: &str, value: &'a Value) -> Result<&'a Vec<Value>, EvalError> {
    let Some(items) = value.as_array() else {
        return Err(EvalError::type_mismatch(format!(
            "{name} 需要一个数组，收到 {}",
            kind(value)
        )));
    };
    if items.len() > MAX_COLLECTION_ITEMS {
        return Err(EvalError::evaluation(format!(
            "{name} 超过 {MAX_COLLECTION_ITEMS} 项"
        )));
    }
    Ok(items)
}

fn json_size(value: &Value) -> usize {
    serde_json::to_vec(value)
        .map(|bytes| bytes.len())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    static NO_PARAMS: Value = Value::Null;
    static NO_CONSTS: BTreeMap<String, Value> = BTreeMap::new();

    fn scope<'a>(
        input: &'a Value,
        nodes: &'a BTreeMap<String, Value>,
        reply: Option<&'a Value>,
    ) -> Scope<'a> {
        Scope {
            input,
            params: &NO_PARAMS,
            consts: &NO_CONSTS,
            nodes,
            reply,
            item: None,
            index: None,
            state: None,
            frame: None,
            result: None,
            child: None,
            acc: None,
            chunk: None,
        }
    }

    fn run(value: Value, input: &Value) -> Result<Value, EvalError> {
        let nodes = BTreeMap::new();
        let expr = Expr::parse(&value).expect("expr");
        eval(&expr, &scope(input, &nodes, None))
    }

    #[test]
    fn scalars_arrays_and_objects_evaluate_structurally() {
        assert_eq!(
            run(json!({"a": [1, {"b": true}]}), &json!({})),
            Ok(json!({"a": [1, {"b": true}]}))
        );
    }

    #[test]
    fn from_reads_input_and_nodes_out() {
        let nodes = BTreeMap::from([(
            "fetch".to_string(),
            serde_json::json!({"out": {"body": "ok"}}),
        )]);
        let input = json!({"url": "https://example"});
        let expr = Expr::parse(
            &json!({"u": {"$from": "/input/url"}, "b": {"$from": "/nodes/fetch/out/body"}}),
        )
        .expect("expr");
        let value = eval(&expr, &scope(&input, &nodes, None)).expect("value");
        assert_eq!(value, json!({"u": "https://example", "b": "ok"}));
    }

    #[test]
    fn reply_is_only_visible_when_in_scope() {
        let input = json!({});
        let nodes = BTreeMap::new();
        let expr = Expr::parse(&json!({"$from": "/reply/body"})).expect("expr");
        assert!(eval(&expr, &scope(&input, &nodes, None)).is_err());
        let reply = json!({"body": "ok"});
        let value = eval(&expr, &scope(&input, &nodes, Some(&reply))).expect("value");
        assert_eq!(value, json!("ok"));
    }

    #[test]
    fn exist_and_default_catch_missing_paths() {
        assert_eq!(
            run(json!({"$exists": "/input/missing"}), &json!({})),
            Ok(json!(false))
        );
        assert_eq!(
            run(
                json!({"$default": [{"$from": "/input/missing"}, "fb"]}),
                &json!({})
            ),
            Ok(json!("fb"))
        );
        assert_eq!(
            run(
                json!({"$default": [{"$from": "/input/x"}, "fb"]}),
                &json!({"x": 1})
            ),
            Ok(json!(1))
        );
    }

    #[test]
    fn comparison_and_logic_are_strict() {
        assert_eq!(run(json!({"$eq": [1, 1.0]}), &json!({})), Ok(json!(true)));
        assert_eq!(
            run(
                json!({"$and": [{"$eq": [1, 1]}, {"$gt": ["b", "a"]}]}),
                &json!({})
            ),
            Ok(json!(true))
        );
        assert!(run(json!({"$and": [true, 1]}), &json!({})).is_err());
        assert!(run(json!({"$gt": [1, "a"]}), &json!({})).is_err());
    }

    #[test]
    fn if_is_lazy_and_needs_a_boolean_condition() {
        assert_eq!(
            run(
                json!({"$if": [true, 1, {"$from": "/input/none"}]}),
                &json!({})
            ),
            Ok(json!(1))
        );
        assert!(run(json!({"$if": [1, 1, 2]}), &json!({})).is_err());
    }

    #[test]
    fn arithmetic_and_len_work_on_their_types() {
        assert_eq!(run(json!({"$add": [1, 2]}), &json!({})), Ok(json!(3)));
        assert!(run(json!({"$div": [1, 0]}), &json!({})).is_err());
        assert_eq!(run(json!({"$len": [1, 2, 3]}), &json!({})), Ok(json!(3)));
        assert_eq!(run(json!({"$len": "abc"}), &json!({})), Ok(json!(3)));
    }

    #[test]
    fn pointers_unescape_json_pointer_tokens() {
        let input = json!({"a/b": {"~x": 1}});
        assert_eq!(
            run(json!({"$from": "/input/a~1b/~0x"}), &input),
            Ok(json!(1))
        );
    }

    #[test]
    fn collection_operators_cover_the_v1_shapes() {
        let input = json!({"items": [{"n": 1}, {"n": 2}, {"n": 3}]});
        assert_eq!(
            run(
                json!({"$map": [{"$from": "/input/items"}, {"$from": "/item/n"}]}),
                &input
            ),
            Ok(json!([1, 2, 3]))
        );
        assert_eq!(
            run(
                json!({"$filter": [{"$from": "/input/items"}, {"$gt": [{"$from": "/item/n"}, 1]}]}),
                &input
            ),
            Ok(json!([{"n": 2}, {"n": 3}]))
        );
        assert_eq!(
            run(
                json!({"$reduce": [{"$from": "/input/items"}, 0,
                    {"$add": [{"$from": "/acc"}, {"$from": "/item/n"}]}]}),
                &input
            ),
            Ok(json!(6))
        );
        assert_eq!(
            run(json!({"$map": [[10, 20], {"$from": "/index"}]}), &json!({})),
            Ok(json!([0, 1]))
        );
        assert_eq!(
            run(json!({"$flatten": [[1, 2], [3]]}), &json!({})),
            Ok(json!([1, 2, 3]))
        );
        assert_eq!(
            run(json!({"$join": [["a", "b"], "-"]}), &json!({})),
            Ok(json!("a-b"))
        );
        assert_eq!(
            run(json!({"$concat": ["a", "b"]}), &json!({})),
            Ok(json!("ab"))
        );
        assert!(run(json!({"$filter": [[1], 1]}), &json!({})).is_err());
        assert!(run(json!({"$map": [1, {"$from": "/item"}]}), &json!({})).is_err());
    }

    #[test]
    fn unknown_operators_are_rejected_at_parse_time() {
        assert!(Expr::parse(&json!({"$nope": [1]}))
            .expect_err("unknown")
            .detail
            .contains("未知算子"));
        assert!(Expr::parse(&json!({"$from": "input/x"})).is_err());
    }
}
