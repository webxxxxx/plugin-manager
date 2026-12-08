//! run 视图投影的错误（从 `flow/run.rs` 拆出，文件预算见 #239）。
//!
//! 状态机拒绝一条事件的原因。读 journal 时它等价于「坏数据」，调用方应
//! fail closed；`RunLog::open`/`replay` 把它包成 `LogError::Projection` 或
//! `LogError::Corrupt` 向上抛。

use std::fmt;

use crate::flow::event::SCHEMA;

use super::RunStatus;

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
        }
    }
}

impl std::error::Error for ProjectionError {}
