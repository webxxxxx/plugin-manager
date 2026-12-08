//! 引擎的基础设施错误（从 `engine/mod.rs` 拆出，文件预算见 #239）。
//!
//! 这些错误都不写 `run.failed` 事件：调用方（daemon worker）决定是拒绝一个
//! 控制动作、还是按 [`EngineError::Corrupt`] 把 run 落成 `journal_corrupt`。

use std::fmt;

use crate::flow::journal::Error as JournalError;
use crate::flow::run::RunError;
use crate::flow::runlog::LogError;

/// 执行循环在「不能跑」和「跑出失败」之外的基础设施错误。
pub enum EngineError {
    Log(LogError),
    /// 文档形状超出当前阶段的范围（不是运行失败）。
    Unsupported(String),
    /// run 起点的绑定或策略拒绝；没有写任何事件，run 仍在 `queued`。
    Rejected(RunError),
    /// plan 与文档不一致等内部错误。
    Invalid(String),
    /// journal/blob 读回失败：投影引用的完整输出读不到，不能拿 preview 继续跑。
    Corrupt(String),
    /// 取消令牌命中：引擎已写 `run.cancelled`，调用方应返回当前视图。
    Cancelled,
}

impl fmt::Display for EngineError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EngineError::Log(error) => write!(formatter, "{error}"),
            EngineError::Unsupported(detail) => formatter.write_str(detail),
            EngineError::Rejected(error) => write!(formatter, "{}: {}", error.class, error.detail),
            EngineError::Invalid(detail) => formatter.write_str(detail),
            EngineError::Corrupt(detail) => write!(formatter, "journal 损坏: {detail}"),
            EngineError::Cancelled => formatter.write_str("run 已按取消令牌终止"),
        }
    }
}

impl fmt::Debug for EngineError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, formatter)
    }
}

impl std::error::Error for EngineError {}

impl From<LogError> for EngineError {
    fn from(error: LogError) -> EngineError {
        EngineError::Log(error)
    }
}

/// blob 读回失败（id 不合法、文件缺失/损坏）：投影的输出不能当完整值用，
/// 整个 run 按 journal 损坏收口，不能悄悄退回 preview。
impl From<JournalError> for EngineError {
    fn from(error: JournalError) -> EngineError {
        EngineError::Corrupt(error.to_string())
    }
}
