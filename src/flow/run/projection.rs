//! run 视图投影的错误（从 `flow/run.rs` 拆出，文件预算见 #239）。
//!
//! 状态机拒绝一条事件的原因。读 journal 时它等价于「坏数据」，调用方应
//! fail closed；`RunLog::open`/`replay` 把它包成 `LogError::Projection` 或
//! `LogError::Corrupt` 向上抛。

use std::fmt;

use crate::flow::event::{EventKind, SCHEMA};

use super::RunStatus;

/// 事件在错误信息里的稳定名字；投影拒绝一条事件时用它解释。
pub(super) fn kind_name(kind: &EventKind) -> &'static str {
    match kind {
        EventKind::RunQueued(_) => "run.queued",
        EventKind::RunBound(_) => "run.bound",
        EventKind::RunStarted => "run.started",
        EventKind::RunPaused(_) => "run.paused",
        EventKind::RunParked(_) => "run.parked",
        EventKind::RunResumed => "run.resumed",
        EventKind::RunRetried(_) => "run.retried",
        EventKind::RunSucceeded(_) => "run.succeeded",
        EventKind::RunFailed(_) => "run.failed",
        EventKind::RunCancelled(_) => "run.cancelled",
        EventKind::NodeStarted(_) => "node.started",
        EventKind::NodeAttemptFailed(_) => "node.attempt_failed",
        EventKind::NodeSucceeded(_) => "node.succeeded",
        EventKind::NodeFailed(_) => "node.failed",
        EventKind::NodeSkipped(_) => "node.skipped",
        EventKind::NodeRecovered(_) => "node.recovered",
        EventKind::OutputPruned(_) => "output.pruned",
        EventKind::JournalTruncated(_) => "journal.truncated",
        EventKind::SignalQueued(_) => "signal.queued",
        EventKind::SignalConsumed(_) => "signal.consumed",
        EventKind::WorkUnitOpened(_) => "workunit.opened",
        EventKind::WorkUnitChanged(_) => "workunit.changed",
        EventKind::AttemptQueued(_) => "attempt.queued",
        EventKind::AttemptLeased(_) => "attempt.leased",
        EventKind::AttemptCancelRequested(_) => "attempt.cancel_requested",
        EventKind::AttemptFinished(_) => "attempt.finished",
        EventKind::AttemptLeaseLost(_) => "attempt.lease_lost",
        EventKind::RequestGroupOpened(_) => "request_group.opened",
        EventKind::RequestGroupResolved(_) => "request_group.resolved",
        EventKind::RequestGroupClosed(_) => "request_group.closed",
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProjectionError {
    /// 事件序列是空的（只有测试的重放入口会构造）。
    #[cfg_attr(not(test), allow(dead_code))]
    Empty,
    Schema {
        found: u32,
    },
    RunMismatch {
        expected: String,
        found: String,
    },
    SeqGap {
        expected: u64,
        found: u64,
    },
    Unexpected {
        status: RunStatus,
        event: &'static str,
    },
    Node {
        node: String,
        event: &'static str,
        detail: String,
    },
    InFlight {
        node: String,
    },
    Work {
        event: &'static str,
        detail: String,
    },
}

impl fmt::Display for ProjectionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ProjectionError::Empty => formatter.write_str("run 没有任何事件"),
            ProjectionError::Schema { found } => {
                write!(formatter, "事件 schema 是 {found}，只支持 {SCHEMA}")
            }
            ProjectionError::RunMismatch { expected, found } => {
                write!(formatter, "事件属于 run {found:?}，期望 {expected:?}")
            }
            ProjectionError::SeqGap { expected, found } => {
                write!(formatter, "事件 seq 应为 {expected}，收到 {found}")
            }
            ProjectionError::Unexpected { status, event } => {
                write!(formatter, "run 在 {status:?} 状态收到 {event}")
            }
            ProjectionError::Node {
                node,
                event,
                detail,
            } => write!(formatter, "节点 {node} 的 {event} 不合法：{detail}"),
            ProjectionError::InFlight { node } => {
                write!(formatter, "run 落终态时节点 {node} 还在执行")
            }
            ProjectionError::Work { event, detail } => {
                write!(formatter, "工作事件 {event} 不合法：{detail}")
            }
        }
    }
}

impl std::error::Error for ProjectionError {}
