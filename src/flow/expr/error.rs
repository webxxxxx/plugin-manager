//! 表达式求值的错误类别与形状。

/// 求值失败的类别；`MissingPath` 是唯一能被 `$default`/`$exists` 接住的。
///
/// `Limit` 是求值预算（步数、集合项数、`$reduce` 字节）撞上限；引擎把它映射
/// 成不可重试的 `limit` 失败类，与文档/类型错误区分开。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EvalErrorKind {
    MissingPath,
    TypeMismatch,
    Evaluation,
    Limit,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EvalError {
    pub kind: EvalErrorKind,
    pub detail: String,
}

impl EvalError {
    pub(super) fn missing(detail: impl Into<String>) -> EvalError {
        EvalError {
            kind: EvalErrorKind::MissingPath,
            detail: detail.into(),
        }
    }

    pub(super) fn type_mismatch(detail: impl Into<String>) -> EvalError {
        EvalError {
            kind: EvalErrorKind::TypeMismatch,
            detail: detail.into(),
        }
    }

    pub(super) fn evaluation(detail: impl Into<String>) -> EvalError {
        EvalError {
            kind: EvalErrorKind::Evaluation,
            detail: detail.into(),
        }
    }

    pub(super) fn limit(detail: impl Into<String>) -> EvalError {
        EvalError {
            kind: EvalErrorKind::Limit,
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
