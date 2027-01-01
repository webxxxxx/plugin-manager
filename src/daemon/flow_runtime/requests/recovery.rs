//! recovery RequestGroup 的答案语义：retry / fail / mark_success / cancel。

use std::collections::BTreeMap;

use serde_json::{Map, Value};

use crate::flow::event::{EventKind, WorkUnitChanged};
use crate::flow::run::RunError;
use crate::flow::work::{
    queued_attempt, Attempt, AttemptCause, RequestGroup, WorkOutput, WorkUnit, WorkUnitState,
    WorkView,
};
use crate::kernel::failure::{Problem, ProblemError};

pub(super) struct RecoveryPlan {
    pub(super) followups: Vec<EventKind>,
    pub(super) attempt_id: Option<String>,
    pub(super) resume: bool,
}

fn invalid_at(request_id: &str, field: &str, detail: impl Into<String>) -> ProblemError {
    ProblemError::new(Problem::Invalid, detail)
        .with_code("invalid_input")
        .with_path(format!("/{request_id}{field}"))
}

fn only_keys(
    request_id: &str,
    object: &Map<String, Value>,
    allowed: &[&str],
) -> Result<(), ProblemError> {
    for key in object.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(invalid_at(
                request_id,
                &format!("/{key}"),
                format!("recovery {key} 不是支持的字段"),
            ));
        }
    }
    Ok(())
}

fn retry_plan(work: &WorkView, unit: &WorkUnit, source: Option<&Attempt>) -> RecoveryPlan {
    let queued = queued_attempt(work, unit, AttemptCause::Recovery, source, None, 0, 0);
    let attempt_id = queued.attempt_id.clone();
    RecoveryPlan {
        followups: vec![EventKind::AttemptQueued(queued)],
        attempt_id: Some(attempt_id),
        resume: false,
    }
}

pub(super) fn plan(
    work: &WorkView,
    group: &RequestGroup,
    unit: &WorkUnit,
    answers: &BTreeMap<String, Value>,
) -> Result<RecoveryPlan, ProblemError> {
    if group.requests.len() != 1 {
        return Err(ProblemError::new(
            Problem::Internal,
            format!("recovery RequestGroup {} 必须只有一个 Request", group.id),
        ));
    }
    let request_id = &group.requests[0];
    let value = answers
        .get(request_id)
        .ok_or_else(|| invalid_at(request_id, "", "recovery RequestGroup 缺少答案"))?;
    let object = value
        .as_object()
        .ok_or_else(|| invalid_at(request_id, "", "recovery 答案必须是对象"))?;
    let command = object
        .get("command")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid_at(request_id, "/command", "缺少 command"))?;
    match command {
        "retry" => {
            only_keys(request_id, object, &["command"])?;
            let source = group
                .attempt_id
                .as_deref()
                .and_then(|attempt_id| work.attempts.get(attempt_id));
            Ok(retry_plan(work, unit, source))
        }
        "fail" => {
            only_keys(request_id, object, &["command"])?;
            Ok(RecoveryPlan {
                followups: vec![EventKind::WorkUnitChanged(WorkUnitChanged {
                    work_unit_id: unit.id.clone(),
                    state: WorkUnitState::Failed,
                    error: Some(RunError {
                        class: "recovery_failed".into(),
                        detail: format!("operator chose fail for {}", group.id),
                    }),
                    output: None,
                })],
                attempt_id: None,
                resume: true,
            })
        }
        "mark_success" => {
            only_keys(request_id, object, &["command", "output"])?;
            let Some(output) = object.get("output") else {
                return Err(invalid_at(
                    request_id,
                    "/output",
                    "mark_success 必须携带显式 output（可以为 null）",
                ));
            };
            Ok(RecoveryPlan {
                followups: vec![EventKind::WorkUnitChanged(WorkUnitChanged {
                    work_unit_id: unit.id.clone(),
                    state: WorkUnitState::Completed,
                    error: None,
                    output: Some(WorkOutput {
                        value: output.clone(),
                        blob: None,
                        preview: None,
                    }),
                })],
                attempt_id: None,
                resume: true,
            })
        }
        "cancel" => {
            only_keys(request_id, object, &["command"])?;
            Ok(RecoveryPlan {
                followups: vec![EventKind::WorkUnitChanged(WorkUnitChanged {
                    work_unit_id: unit.id.clone(),
                    state: WorkUnitState::Cancelled,
                    error: Some(RunError {
                        class: "activity_cancelled".into(),
                        detail: format!(
                            "operator cancelled activity {} via {}",
                            unit.node, group.id
                        ),
                    }),
                    output: None,
                })],
                attempt_id: None,
                resume: true,
            })
        }
        other => Err(invalid_at(
            request_id,
            "/command",
            format!("不支持的 recovery 命令 {other:?}"),
        )),
    }
}
