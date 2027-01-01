//! Attempt 失败、租约丢失、超时与 Request 到期后的恢复决策（ADR-0083 §3、§5、§7）。
//!
//! 只读/幂等绑定在固定重试预算内自动排队新 Attempt；非幂等写不自动重跑，
//! 而是打开一个 `recovery` RequestGroup 交给操作员裁决。失败重试预算按
//! Failed Attempt 与已到期的 RequestGroup 计数；`needs_input` 与回答动作本身
//! 不消耗预算，回答后失败的 Attempt 仍按一次失败计入。

use serde_json::{json, Value};

use crate::flow::event::{AttemptQueued, EventKind, RequestGroupOpened, WorkUnitChanged};
use crate::flow::run::{RunError, RunStatus};
use crate::flow::work::{
    activity_attempt_id, Attempt, AttemptCause, AttemptState, RequestGroupSpec, RequestGroupState,
    RequestKind, RequestSpec, WorkUnit, WorkUnitState, WorkView,
};

fn failures_used(work: &WorkView, work_unit_id: &str) -> usize {
    let attempts = work
        .attempts
        .values()
        .filter(|attempt| {
            attempt.work_unit_id == work_unit_id && attempt.state == AttemptState::Failed
        })
        .count();
    let deadlines = work
        .request_groups
        .values()
        .filter(|group| {
            group.work_unit_id == work_unit_id
                && group.state == RequestGroupState::Closed
                && group.closed_reason.as_deref() == Some("deadline")
        })
        .count();
    attempts + deadlines
}

/// 为同一 WorkUnit 构造下一个 Attempt；自动重试、回答、恢复重试共用同一份
/// ordinal/attempt id/worker_context/退避字段规则。
pub fn queued_attempt(
    work: &WorkView,
    unit: &WorkUnit,
    cause: AttemptCause,
    source: Option<&Attempt>,
    input: Option<Value>,
    backoff_ms: u64,
    now_ms: u64,
) -> AttemptQueued {
    let ordinal = work
        .attempts
        .values()
        .filter(|attempt| attempt.work_unit_id == unit.id)
        .map(|attempt| attempt.ordinal)
        .max()
        .unwrap_or(0)
        + 1;
    let (input, input_blob, input_preview) = match input {
        Some(value) => (Some(value), None, None),
        None => match source {
            Some(attempt) => (
                attempt.input.clone().or_else(|| unit.input.clone()),
                attempt
                    .input_blob
                    .clone()
                    .or_else(|| unit.input_blob.clone()),
                attempt
                    .input_preview
                    .clone()
                    .or_else(|| unit.input_preview.clone()),
            ),
            None => (
                unit.input.clone(),
                unit.input_blob.clone(),
                unit.input_preview.clone(),
            ),
        },
    };
    let worker_context = source
        .and_then(|attempt| attempt.worker_context.clone())
        .or_else(|| unit.worker_context.clone());
    AttemptQueued {
        work_unit_id: unit.id.clone(),
        attempt_id: activity_attempt_id(&unit.id, ordinal),
        ordinal,
        cause,
        input,
        input_blob,
        input_preview,
        worker_context,
        not_before_ms: (backoff_ms > 0).then(|| now_ms.saturating_add(backoff_ms)),
    }
}

fn next_attempt_event(
    work: &WorkView,
    unit: &WorkUnit,
    cause: AttemptCause,
    source: Option<&Attempt>,
    backoff_ms: u64,
    now_ms: u64,
) -> EventKind {
    EventKind::AttemptQueued(queued_attempt(
        work, unit, cause, source, None, backoff_ms, now_ms,
    ))
}

pub fn recovery_schema() -> Value {
    json!({
        "type": "object",
        "required": ["command"],
        "additionalProperties": false,
        "properties": {
            "command": {
                "type": "string",
                "enum": ["retry", "fail", "mark_success", "cancel"]
            },
            "output": {
                "description": "mark_success 时必填，可以是任意 JSON（含 null）"
            }
        }
    })
}

fn recovery_event(
    unit: &WorkUnit,
    source_attempt: Option<&str>,
    group_id: String,
    description: String,
) -> EventKind {
    let spec = RequestGroupSpec {
        id: group_id.clone(),
        kind: RequestKind::Recovery,
        requests: vec![RequestSpec {
            id: group_id,
            kind: RequestKind::Recovery,
            title: format!("Recovery decision for activity {}", unit.node),
            description: Some(description),
            schema: recovery_schema(),
            owner: None,
            role: None,
        }],
        deadline_ms: None,
    };
    EventKind::RequestGroupOpened(RequestGroupOpened {
        work_unit_id: unit.id.clone(),
        attempt_id: source_attempt.map(str::to_string),
        group: spec,
    })
}

fn terminal_work_unit_event(run_status: RunStatus, unit: &WorkUnit) -> EventKind {
    let (class, detail) = if run_status == RunStatus::Cancelled {
        (
            "cancelled",
            "run cancelled while the activity Attempt was active",
        )
    } else {
        (
            "activity_failed",
            "run is terminal; late activity result discarded",
        )
    };
    EventKind::WorkUnitChanged(WorkUnitChanged {
        work_unit_id: unit.id.clone(),
        state: WorkUnitState::Cancelled,
        error: Some(RunError {
            class: class.into(),
            detail: detail.into(),
        }),
        output: None,
    })
}

/// `AttemptFinished(Failed)` / `AttemptLeaseLost` / 活动超时之后的跟进事件；
/// 失败事件本身由调用方放在同一批事件的前面。
pub fn attempt_failure_followups(
    run_status: RunStatus,
    work: &WorkView,
    unit: &WorkUnit,
    failed_attempt_id: &str,
    error: &RunError,
    now_ms: u64,
) -> Vec<EventKind> {
    if run_status.is_terminal() {
        return vec![terminal_work_unit_event(run_status, unit)];
    }
    let failures = failures_used(work, &unit.id) + 1;
    if unit.binding.retry_safe() && failures <= usize::from(unit.policy.retry_attempts) {
        return vec![next_attempt_event(
            work,
            unit,
            AttemptCause::Retry,
            work.attempts.get(failed_attempt_id),
            unit.policy.retry_backoff_ms,
            now_ms,
        )];
    }
    if !unit.binding.retry_safe() {
        let group_id = format!("recovery-attempt-{failed_attempt_id}");
        return vec![recovery_event(
            unit,
            Some(failed_attempt_id),
            group_id,
            format!(
                "attempt {failed_attempt_id} failed: {} — {}",
                error.class, error.detail
            ),
        )];
    }
    vec![EventKind::WorkUnitChanged(WorkUnitChanged {
        work_unit_id: unit.id.clone(),
        state: WorkUnitState::Failed,
        error: Some(error.clone()),
        output: None,
    })]
}

/// 已关闭的 RequestGroup 到期后的跟进事件；`RequestGroupClosed` 由调用方先写。
pub fn request_deadline_followups(
    run_status: RunStatus,
    work: &WorkView,
    unit: &WorkUnit,
    expired_group_id: &str,
    deadline_ms: u64,
    now_ms: u64,
) -> Vec<EventKind> {
    if run_status.is_terminal() {
        return vec![terminal_work_unit_event(run_status, unit)];
    }
    let failures = failures_used(work, &unit.id) + 1;
    let source = work.latest_attempt(&unit.id);
    if unit.binding.retry_safe() && failures <= usize::from(unit.policy.retry_attempts) {
        return vec![next_attempt_event(
            work,
            unit,
            AttemptCause::Retry,
            source,
            unit.policy.retry_backoff_ms,
            now_ms,
        )];
    }
    if !unit.binding.retry_safe() {
        let group_id = format!("recovery-deadline-{expired_group_id}");
        let detail =
            format!("RequestGroup {expired_group_id} 在 deadline {deadline_ms} 前未收到回答");
        return vec![recovery_event(
            unit,
            source.map(|attempt| attempt.id.as_str()),
            group_id,
            detail,
        )];
    }
    vec![EventKind::WorkUnitChanged(WorkUnitChanged {
        work_unit_id: unit.id.clone(),
        state: WorkUnitState::Failed,
        error: Some(RunError {
            class: "request_deadline".into(),
            detail: format!(
                "RequestGroup {expired_group_id} 在 deadline {deadline_ms} 前未收到回答"
            ),
        }),
        output: None,
    })]
}
