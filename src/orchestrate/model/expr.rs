//! The closed expression tree shared by mappings, conditions and loops.
//!
//! Values keep 491's grammar: literal JSON constructs itself, an array is built
//! element by element, an object is built key by key, and a single-key object
//! whose key starts with `$` is an operator. 488 fixed the operator set; this
//! enum is that set and nothing else. The parser in `check::expr` is the only
//! constructor, so the executor can match exhaustively.

use serde_json::Value;

/// Comparison operators (`$eq` ... `$ge`).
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
    pub fn from_name(name: &str) -> Option<CompareOp> {
        match name {
            "$eq" => Some(CompareOp::Eq),
            "$ne" => Some(CompareOp::Ne),
            "$lt" => Some(CompareOp::Lt),
            "$le" => Some(CompareOp::Le),
            "$gt" => Some(CompareOp::Gt),
            "$ge" => Some(CompareOp::Ge),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            CompareOp::Eq => "$eq",
            CompareOp::Ne => "$ne",
            CompareOp::Lt => "$lt",
            CompareOp::Le => "$le",
            CompareOp::Gt => "$gt",
            CompareOp::Ge => "$ge",
        }
    }
}

/// Boolean logic operators. `$and`/`$or` are short-circuit and take two or
/// more operands; `$not` takes exactly one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogicOp {
    And,
    Or,
    Not,
}

impl LogicOp {
    pub fn from_name(name: &str) -> Option<LogicOp> {
        match name {
            "$and" => Some(LogicOp::And),
            "$or" => Some(LogicOp::Or),
            "$not" => Some(LogicOp::Not),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            LogicOp::And => "$and",
            LogicOp::Or => "$or",
            LogicOp::Not => "$not",
        }
    }
}

/// String/collection operators. The operand order is fixed per operator so a
/// mapping cannot silently swap a needle for a haystack.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MembershipOp {
    In,
    Contains,
    StartsWith,
    EndsWith,
}

impl MembershipOp {
    pub fn from_name(name: &str) -> Option<MembershipOp> {
        match name {
            "$in" => Some(MembershipOp::In),
            "$contains" => Some(MembershipOp::Contains),
            "$starts_with" => Some(MembershipOp::StartsWith),
            "$ends_with" => Some(MembershipOp::EndsWith),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            MembershipOp::In => "$in",
            MembershipOp::Contains => "$contains",
            MembershipOp::StartsWith => "$starts_with",
            MembershipOp::EndsWith => "$ends_with",
        }
    }
}

/// Strict number arithmetic; no string concatenation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArithmeticOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
}

impl ArithmeticOp {
    pub fn from_name(name: &str) -> Option<ArithmeticOp> {
        match name {
            "$add" => Some(ArithmeticOp::Add),
            "$sub" => Some(ArithmeticOp::Sub),
            "$mul" => Some(ArithmeticOp::Mul),
            "$div" => Some(ArithmeticOp::Div),
            "$mod" => Some(ArithmeticOp::Mod),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            ArithmeticOp::Add => "$add",
            ArithmeticOp::Sub => "$sub",
            ArithmeticOp::Mul => "$mul",
            ArithmeticOp::Div => "$div",
            ArithmeticOp::Mod => "$mod",
        }
    }
}

/// One node of the value grammar.
///
/// The executor (#498) reads these fields; #497 only builds and validates them,
/// so the skeleton carries the allow until the evaluator lands.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq)]
pub enum Expr {
    /// A JSON scalar (null, bool, number or string).
    Scalar(Value),
    /// A literal array: every element is itself an expression.
    Array(Vec<Expr>),
    /// A literal object. Keys are data; none starts with `$`.
    Object(Vec<(String, Expr)>),
    /// `{"$from": "<RFC 6901 pointer>"}`.
    ///
    /// `tokens` 是载入期切好的指针段（`check::mapping::tokens`）；运行期只
    /// 遍历，不再重新 split/unescape。
    From {
        pointer: String,
        tokens: Vec<String>,
    },
    /// `{"$exists": "<RFC 6901 pointer>"}`。
    Exists {
        pointer: String,
        tokens: Vec<String>,
    },
    Compare {
        op: CompareOp,
        left: Box<Expr>,
        right: Box<Expr>,
    },
    Logic {
        op: LogicOp,
        operands: Vec<Expr>,
    },
    Membership {
        op: MembershipOp,
        left: Box<Expr>,
        right: Box<Expr>,
    },
    /// `{"$len": <expr>}`; the operand must evaluate to an array or a string.
    Len(Box<Expr>),
    /// `{"$flatten": <expr>}`：拍平一层。操作数必须是「数组的数组」，
    /// 每个元素都必须是数组。
    Flatten(Box<Expr>),
    /// `{"$concat": [a, b, ...]}`：≥2 个字符串按序拼接（#588）。
    Concat(Vec<Expr>),
    /// `{"$join": [array, sep]}`：全字符串数组按 `sep` 连接（#588）。
    Join {
        array: Box<Expr>,
        sep: Box<Expr>,
    },
    /// `{"$reduce": [over, init, each]}`：对数组折叠（#588）；`each` 可见
    /// `/acc`、`/item`、`/index`，返回值作为新 `/acc`。
    Reduce {
        over: Box<Expr>,
        init: Box<Expr>,
        each: Box<Expr>,
    },
    Arithmetic {
        op: ArithmeticOp,
        left: Box<Expr>,
        right: Box<Expr>,
    },
    /// `{"$if": [condition, then, else]}`, lazily evaluated.
    If {
        condition: Box<Expr>,
        then: Box<Expr>,
        otherwise: Box<Expr>,
    },
    /// `{"$default": [value, fallback]}`, lazy in the fallback.
    Default {
        value: Box<Expr>,
        fallback: Box<Expr>,
    },
    /// {"$map": [over, each]}: one output element per input element, with
    /// /item and /index bound to that element inside each.
    Map {
        over: Box<Expr>,
        each: Box<Expr>,
    },
    /// {"$filter": [over, predicate]}: the input elements whose predicate is
    /// true, in order.
    Filter {
        over: Box<Expr>,
        predicate: Box<Expr>,
    },
}
