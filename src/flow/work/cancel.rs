//! 取消根 run 时的 WorkView 收口事件（ADR-0083 §7）。
//!
//! 关闭所有打开的 RequestGroup；没有活跃 Attempt 的 WorkUnit 直接取消，排队的
//! Attempt 以 `cancelled` 结束，已授予租约的 Attempt 只写 `cancel_requested`，
//! 等 Worker 在下一次 heartbeat 看到后自行收尾。

use crate::flow::event::{
    AttemptCancelRequested, AttemptFinished, EventKind, RequestGroupClosed, WorkUnitChanged,
};
use crate::flow::run::RunError;
use crate::flow::work::{AttemptOutcome, AttemptState, RequestGroupState, WorkUnitState, WorkView};

pub fn cancel_events(work: &WorkView, reason: &str) -> Vec<EventKind> {
    let mut events: Vec<EventKind> = work
        .request_groups
        .values()
        .filter(|group| group.state == RequestGroupState::Open)
        .map(|group| {
            EventKind::RequestGroupClosed(RequestGroupClosed {
                group_id: group.id.clone(),
                reason: reason.to_string(),
            })
        })
        .collect();
    for unit in work.work_units.values() {
        if unit.state.is_terminal() {
            continue;
        }
        let leased: Vec<_> = work
            .attempts
            .values()
            .filter(|attempt| {
                attempt.work_unit_id == unit.id && attempt.state == AttemptState::Leased
            })
            .collect();
        if !leased.is_empty() {
            for attempt in leased {
                events.push(EventKind::AttemptCancelRequested(AttemptCancelRequested {
                    work_unit_id: unit.id.clone(),
                    attempt_id: attempt.id.clone(),
                }));
            }
            continue;
        }
        if let Some(attempt) = work.attempts.values().find(|attempt| {
            attempt.work_unit_id == unit.id && attempt.state == AttemptState::Queued
        }) {
            events.push(EventKind::AttemptFinished(AttemptFinished {
                work_unit_id: unit.id.clone(),
                attempt_id: attempt.id.clone(),
                fence: 0,
                status: AttemptOutcome::Cancelled,
                output: None,
                output_blob: None,
                output_preview: None,
                error: Some(RunError {
                    class: "cancelled".into(),
                    detail: reason.to_string(),
                }),
                request_group: None,
                worker_context: None,
            }));
            continue;
        }
        events.push(EventKind::WorkUnitChanged(WorkUnitChanged {
            work_unit_id: unit.id.clone(),
            state: WorkUnitState::Cancelled,
            error: Some(RunError {
                class: "cancelled".into(),
                detail: reason.to_string(),
            }),
            output: None,
        }));
    }
    events
}
