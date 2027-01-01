//! durable activity 的持久工作台账（ADR-0083）。
//!
//! 本模块只描述 WorkUnit/Attempt/RequestGroup/Request 的持久状态与投影；
//! 引擎挂起、Worker 控制面和 Request API 在后续票接入。

pub mod model;
pub mod view;

pub use model::*;

use crate::flow::event::EventKind;

/// 是否为 work 事件；RunLog 只在这些事件上更新/克隆 WorkView。
pub fn is_work_event(kind: &EventKind) -> bool {
    matches!(
        kind,
        EventKind::WorkUnitOpened(_)
            | EventKind::WorkUnitChanged(_)
            | EventKind::AttemptQueued(_)
            | EventKind::AttemptLeased(_)
            | EventKind::AttemptCancelRequested(_)
            | EventKind::AttemptFinished(_)
            | EventKind::AttemptLeaseLost(_)
            | EventKind::RequestGroupOpened(_)
            | EventKind::RequestGroupResolved(_)
            | EventKind::RequestGroupClosed(_)
    )
}

#[cfg(test)]
mod tests;
