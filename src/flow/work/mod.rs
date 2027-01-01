//! durable activity 的持久工作台账（ADR-0083）。
//!
//! 本模块只描述 WorkUnit/Attempt/RequestGroup/Request 的持久状态与投影；
//! 引擎挂起、Worker 控制面和 Request API 在后续票接入。

pub mod cancel;
pub mod model;
pub mod recovery;
pub mod view;

pub use cancel::cancel_events;
pub use model::*;
pub use recovery::{attempt_failure_followups, queued_attempt, request_deadline_followups};

use crate::flow::event::EventKind;

/// activity 节点某一代际的稳定 creation key。
pub fn activity_creation_key(run_id: &str, node: &str, generation: u32) -> String {
    format!("{run_id}:{node}:{generation}")
}

/// activity 节点某一代际的 WorkUnit id；与 creation key 一样由根 run、节点和
/// 派发代次决定，重复恢复不再生成第二个。
pub fn activity_work_unit_id(run_id: &str, node: &str, generation: u32) -> String {
    format!("wu-{run_id}:{node}:{generation}")
}

/// 同一 WorkUnit 内 Attempt 的稳定 id。
pub fn activity_attempt_id(work_unit_id: &str, ordinal: u32) -> String {
    format!("att-{work_unit_id}:{ordinal}")
}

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
