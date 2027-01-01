//! durable activity 的全局 Request 查询与回答（ADR-0083 §6）。
//!
//! 没有第二套索引：每次查询都从 work-bearing run journal 的 WorkView 重建。
//! 回答以 `submission_id` 为幂等键，一次 commit 同时写 RequestGroupResolved 与
//! 下一个 Attempt；worker principal 只能看到/回答自己 provider 的 WorkUnit。

mod expiry;
mod query;
mod recovery;

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{json, Map, Value};

use crate::flow::event::{EventKind, RequestGroupResolved};
use crate::flow::form;
use crate::flow::run::{RunStatus, RunView};
use crate::flow::runlog::RunLog;
use crate::flow::work::{
    queued_attempt, AttemptCause, Request, RequestGroup, RequestGroupState, RequestKind,
    RequestState, WorkUnitState, WorkView,
};
use crate::kernel::failure::{Problem, ProblemError};
use crate::platform::log::{record, Level};

use super::{lock, FlowRuntime};
use crate::daemon::permissions::Principal;

pub(super) struct WorkRun {
    run_id: String,
    view: RunView,
    work: WorkView,
}

pub(super) struct RequestRow {
    run_id: String,
    flow: String,
    flow_version: String,
    run_status: RunStatus,
    provider: String,
    node: String,
    group_id: String,
    group_kind: RequestKind,
    group_state: RequestGroupState,
    submission_id: Option<String>,
    deadline_ms: Option<u64>,
    request: Request,
}

fn invalid(detail: impl Into<String>) -> ProblemError {
    ProblemError::new(Problem::Invalid, detail)
}

fn conflict(code: &str, detail: impl Into<String>) -> ProblemError {
    ProblemError::new(Problem::Conflict, detail).with_code(code)
}

fn not_found(detail: impl Into<String>) -> ProblemError {
    ProblemError::new(Problem::UnknownService, detail)
}

#[cfg(test)]
mod tests;

fn object<'a>(arguments: &'a Value, method: &str) -> Result<&'a Map<String, Value>, ProblemError> {
    arguments
        .as_object()
        .ok_or_else(|| invalid(format!("{method} arguments must be an object")))
}

fn string_arg(
    args: &Map<String, Value>,
    key: &str,
    method: &str,
) -> Result<Option<String>, ProblemError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.clone())),
        Some(_) => Err(invalid(format!("{method} {key} must be a string"))),
    }
}

fn alias_string(
    args: &Map<String, Value>,
    keys: &[&str],
    method: &str,
) -> Result<Option<String>, ProblemError> {
    let mut found: Option<String> = None;
    for key in keys {
        if let Some(value) = string_arg(args, key, method)? {
            if let Some(previous) = &found {
                if previous != &value {
                    return Err(invalid(format!(
                        "{method} 的 {} 与 {} 不一致",
                        keys[0], key
                    )));
                }
            }
            found = Some(value);
        }
    }
    Ok(found)
}

fn required_alias(
    args: &Map<String, Value>,
    keys: &[&str],
    method: &str,
) -> Result<String, ProblemError> {
    alias_string(args, keys, method)?
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| invalid(format!("{method} requires {}", keys[0])))
}

fn provider_allowed(principal: &Principal, provider: &str) -> bool {
    match principal {
        Principal::Operator => true,
        Principal::Plugin(plugin) => plugin == provider,
    }
}

fn provider_forbidden(provider: &str) -> ProblemError {
    conflict(
        "request_forbidden",
        format!("当前 principal 不能访问 provider {provider} 的 Request"),
    )
}

fn request_kind(value: RequestKind) -> &'static str {
    match value {
        RequestKind::Question => "question",
        RequestKind::Approval => "approval",
        RequestKind::Gate => "gate",
        RequestKind::Recovery => "recovery",
    }
}

fn request_state(value: RequestState) -> &'static str {
    match value {
        RequestState::Pending => "pending",
        RequestState::Resolved => "resolved",
        RequestState::Cancelled => "cancelled",
    }
}

fn group_state(value: RequestGroupState) -> &'static str {
    match value {
        RequestGroupState::Open => "open",
        RequestGroupState::Resolved => "resolved",
        RequestGroupState::Closed => "closed",
    }
}

fn run_status(value: RunStatus) -> &'static str {
    match value {
        RunStatus::Queued => "queued",
        RunStatus::Running => "running",
        RunStatus::Paused => "paused",
        RunStatus::Parked => "parked",
        RunStatus::Succeeded => "succeeded",
        RunStatus::Failed => "failed",
        RunStatus::Cancelled => "cancelled",
    }
}

impl FlowRuntime {
    /// Worker 经保留服务 `flow` 调用的完整控制面：`worker.*` 是租约控制，
    /// `requests.*` 是受 provider scoping 约束的 Request 查询/回答。
    pub(in crate::daemon) fn flow_service_command(
        &mut self,
        principal: &Principal,
        capability: &str,
        arguments: &Value,
        now_ms: u64,
    ) -> Result<Value, ProblemError> {
        if capability.starts_with("requests.") {
            self.request_command(principal, capability, arguments, now_ms)
        } else {
            self.worker_command(principal, capability, arguments, now_ms)
        }
    }

    /// Worker 保留服务 `flow` 或 operator 控制面的 Request API。
    pub(in crate::daemon) fn request_command(
        &mut self,
        principal: &Principal,
        capability: &str,
        arguments: &Value,
        now_ms: u64,
    ) -> Result<Value, ProblemError> {
        match capability {
            "requests.list" => self.list_requests(principal, arguments),
            "requests.get" => self.get_request(principal, arguments),
            "requests.answer" => self.answer_request(principal, arguments, now_ms),
            _ => Err(Problem::UnknownService
                .error(format!("unknown flow request capability {capability:?}"))),
        }
    }

    pub(super) fn load_work_runs(&self) -> Vec<WorkRun> {
        let mut runs = self.journal.list_runs();
        runs.sort();
        let mut output = Vec::new();
        for run_id in runs {
            let read = match self.journal.read(&run_id) {
                Ok(read) => read,
                Err(error) => {
                    record(
                        Level::Warn,
                        &format!("flow requests: 读取 run {run_id} 失败，跳过：{error}"),
                    );
                    continue;
                }
            };
            let (view, work) = match crate::flow::runlog::rebuild_parts(&read) {
                Ok(parts) => parts,
                Err(error) => {
                    record(
                        Level::Warn,
                        &format!("flow requests: 重放 run {run_id} 失败，跳过：{error}"),
                    );
                    continue;
                }
            };
            if work.is_empty() {
                continue;
            }
            output.push(WorkRun { run_id, view, work });
        }
        output
    }

    fn row_for(work_run: &WorkRun, request: &Request) -> Option<RequestRow> {
        let group = work_run.work.request_groups.get(&request.group_id)?;
        let unit = work_run.work.work_units.get(&request.work_unit_id)?;
        Some(RequestRow {
            run_id: work_run.run_id.clone(),
            flow: work_run.view.flow.clone(),
            flow_version: work_run.view.version.clone(),
            run_status: work_run.view.status,
            provider: unit.binding.provider.clone(),
            node: unit.node.clone(),
            group_id: group.id.clone(),
            group_kind: group.kind,
            group_state: group.state,
            submission_id: group.submission_id.clone(),
            deadline_ms: group.deadline_ms,
            request: request.clone(),
        })
    }

    pub(super) fn rows(&self, runs: &[WorkRun]) -> Vec<RequestRow> {
        let mut rows = Vec::new();
        for work_run in runs {
            for request in work_run.work.requests.values() {
                if let Some(row) = Self::row_for(work_run, request) {
                    rows.push(row);
                }
            }
        }
        rows
    }

    fn answer_request(
        &mut self,
        principal: &Principal,
        arguments: &Value,
        now_ms: u64,
    ) -> Result<Value, ProblemError> {
        let method = "flow.requests.answer";
        let args = object(arguments, method)?;
        let run_filter = alias_string(args, &["run", "run_id"], method)?;
        let group_id = alias_string(args, &["group_id", "group"], method)?;
        let request_id = alias_string(args, &["request_id", "id"], method)?;
        if group_id.is_some() && request_id.is_some() {
            return Err(invalid(format!(
                "{method} 只能给 group_id/group 或 request_id/id 其中一个"
            )));
        }
        if group_id.is_none() && request_id.is_none() {
            return Err(invalid(format!(
                "{method} requires group_id/group or request_id/id"
            )));
        }
        let submission_id = string_arg(args, "submission_id", method)?
            .filter(|value| !value.trim().is_empty())
            .ok_or_else(|| invalid(format!("{method} requires non-empty submission_id")))?;
        let answers = match args.get("answers") {
            Some(Value::Object(answers)) => answers
                .iter()
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect::<BTreeMap<String, Value>>(),
            _ => {
                return Err(invalid(format!(
                    "{method} answers must be an object keyed by request id"
                )))
            }
        };

        let runs = self.load_work_runs();
        let mut candidates: Vec<(usize, String)> = Vec::new();
        for (index, work_run) in runs.iter().enumerate() {
            if run_filter
                .as_ref()
                .is_some_and(|run| run != &work_run.run_id)
            {
                continue;
            }
            if let Some(group_id) = &group_id {
                if work_run.work.request_groups.contains_key(group_id) {
                    candidates.push((index, group_id.clone()));
                }
            } else if let Some(request_id) = &request_id {
                if let Some(request) = work_run.work.requests.get(request_id) {
                    if work_run.work.request_groups.contains_key(&request.group_id) {
                        candidates.push((index, request.group_id.clone()));
                    }
                }
            }
        }
        if candidates.is_empty() {
            return Err(not_found(format!(
                "没有匹配的 RequestGroup（run={:?}, group={:?}, request={:?}）",
                run_filter, group_id, request_id
            )));
        }
        let mut visible: Vec<(usize, String)> = candidates
            .iter()
            .filter(|(index, group_id)| {
                let work_run = &runs[*index];
                work_run
                    .work
                    .request_groups
                    .get(group_id)
                    .and_then(|group| work_run.work.work_units.get(&group.work_unit_id))
                    .is_some_and(|unit| provider_allowed(principal, &unit.binding.provider))
            })
            .cloned()
            .collect();
        if visible.is_empty() {
            let provider = candidates
                .first()
                .and_then(|(index, group_id)| {
                    let work_run = &runs[*index];
                    let group = work_run.work.request_groups.get(group_id)?;
                    let unit = work_run.work.work_units.get(&group.work_unit_id)?;
                    Some(unit.binding.provider.as_str())
                })
                .unwrap_or("");
            return Err(provider_forbidden(provider));
        }
        if visible.len() > 1 {
            return Err(conflict(
                "ambiguous_request",
                "RequestGroup 出现在多个 run；请带 run 过滤",
            ));
        }
        let (index, group_id) = visible.remove(0);
        let run_id = runs[index].run_id.clone();
        let group = runs[index].work.request_groups[&group_id].clone();
        if group.kind == RequestKind::Recovery && !matches!(principal, Principal::Operator) {
            return Err(conflict(
                "request_forbidden",
                format!("recovery RequestGroup {group_id} 只能由操作员裁决，worker 不能自答"),
            ));
        }
        if let Some(reply) =
            settled_group_reply(&run_id, &runs[index].work, &group, &submission_id, &answers)?
        {
            return Ok(reply);
        }

        self.settle_parked_handoff(&run_id)?;
        let mut log = RunLog::open(&self.journal, &run_id).map_err(|error| {
            ProblemError::new(
                Problem::Internal,
                format!("打开 run {run_id} 失败：{error}"),
            )
        })?;
        if log.view().status != RunStatus::Parked {
            return Err(conflict(
                "run_not_parked",
                format!("run {run_id} 不在 parked，不能回答 Request"),
            ));
        }
        let Some(current) = log.work().request_groups.get(&group_id).cloned() else {
            return Err(not_found(format!("没有 RequestGroup {group_id}")));
        };
        if let Some(reply) =
            settled_group_reply(&run_id, log.work(), &current, &submission_id, &answers)?
        {
            return Ok(reply);
        }
        validate_answers(log.work(), &current, &answers)?;
        let Some(unit) = log.work().work_units.get(&current.work_unit_id).cloned() else {
            return Err(ProblemError::new(
                Problem::Internal,
                format!("RequestGroup {group_id} 的 WorkUnit 不存在"),
            ));
        };
        if unit.state != WorkUnitState::Waiting || unit.active_attempt.is_some() {
            return Err(conflict(
                "work_unit_busy",
                format!("WorkUnit {} 不在等待 Request 的状态", unit.id),
            ));
        }
        let (followups, reply_attempt, resume) = if current.kind == RequestKind::Recovery {
            let plan = recovery::plan(log.work(), &current, &unit, &answers)?;
            (plan.followups, plan.attempt_id, plan.resume)
        } else {
            let input = json!({ "answers": answers });
            let queued = queued_attempt(
                log.work(),
                &unit,
                AttemptCause::Answer,
                None,
                Some(input),
                0,
                0,
            );
            let attempt_id = queued.attempt_id.clone();
            (
                vec![EventKind::AttemptQueued(queued)],
                Some(attempt_id),
                false,
            )
        };
        let mut events = Vec::with_capacity(followups.len() + 1);
        events.push(EventKind::RequestGroupResolved(RequestGroupResolved {
            group_id: group_id.clone(),
            submission_id: submission_id.clone(),
            answers: answers.clone(),
        }));
        events.extend(followups);
        log.append_many(events, now_ms).map_err(|error| {
            ProblemError::new(
                Problem::Internal,
                format!("写入 RequestGroup 回答失败：{error}"),
            )
        })?;
        log.commit().map_err(|error| {
            ProblemError::new(
                Problem::Internal,
                format!("提交 RequestGroup 回答失败：{error}"),
            )
        })?;
        if resume {
            self.pending_resumes.insert(run_id.clone());
        }
        self.refresh_request_deadline(&run_id);
        if resume {
            self.reap();
            self.resume_pending_parked();
        }
        Ok(answer_reply(
            &run_id,
            &current,
            &submission_id,
            reply_attempt,
        ))
    }

    /// parked 图线程在写完 `run.parked` 后立即退出；回答前完成这次交接。
    pub(super) fn settle_parked_handoff(&mut self, run_id: &str) -> Result<(), ProblemError> {
        self.reap();
        let Some(active) = self.runs.get(run_id) else {
            return Ok(());
        };
        if lock(&active.view).status != RunStatus::Parked {
            return Err(conflict(
                "run_busy",
                format!("run {run_id} 仍有图线程在推进"),
            ));
        }
        if let Some(active) = self.runs.remove(run_id) {
            let _ = active.handle.join();
        }
        Ok(())
    }
}

fn validate_answers(
    work: &WorkView,
    group: &RequestGroup,
    answers: &BTreeMap<String, Value>,
) -> Result<(), ProblemError> {
    let expected: BTreeSet<String> = group.requests.iter().cloned().collect();
    let got: BTreeSet<String> = answers.keys().cloned().collect();
    if expected != got {
        return Err(
            ProblemError::new(Problem::Invalid, "answers 必须恰好覆盖组内全部 Request")
                .with_code("invalid_input")
                .with_path("/answers"),
        );
    }
    for request_id in &group.requests {
        let Some(request) = work.requests.get(request_id) else {
            return Err(ProblemError::new(
                Problem::Internal,
                format!("Request {request_id} 不在 WorkView"),
            ));
        };
        if request.state != RequestState::Pending {
            return Err(conflict(
                "request_not_pending",
                format!("Request {request_id} 不在 pending"),
            ));
        }
        if request.schema.is_null() {
            continue;
        }
        if let Err(error) = form::check_input(&request.schema, &answers[request_id]) {
            return Err(ProblemError::new(Problem::Invalid, error.detail())
                .with_code("invalid_input")
                .with_path(format!("/{request_id}{}", error.path)));
        }
    }
    Ok(())
}

fn verify_resolved(
    work: &WorkView,
    group: &RequestGroup,
    submission_id: &str,
    answers: &BTreeMap<String, Value>,
) -> Result<(), ProblemError> {
    if group.submission_id.as_deref() != Some(submission_id) {
        return Err(conflict(
            "stale_request",
            "RequestGroup 已由另一个 submission_id 解决",
        ));
    }
    let mut stored = BTreeMap::new();
    for request_id in &group.requests {
        let Some(request) = work.requests.get(request_id) else {
            return Err(ProblemError::new(
                Problem::Internal,
                format!("Request {request_id} 不在 WorkView"),
            ));
        };
        let Some(answer) = &request.answer else {
            return Err(ProblemError::new(
                Problem::Internal,
                format!("已解决的 Request {request_id} 没有答案"),
            ));
        };
        stored.insert(request_id.clone(), answer.clone());
    }
    if &stored != answers {
        return Err(conflict(
            "submission_conflict",
            "submission_id 已用于不同的答案",
        ));
    }
    Ok(())
}

fn settled_group_reply(
    run_id: &str,
    work: &WorkView,
    group: &RequestGroup,
    submission_id: &str,
    answers: &BTreeMap<String, Value>,
) -> Result<Option<Value>, ProblemError> {
    match group.state {
        RequestGroupState::Open => Ok(None),
        RequestGroupState::Resolved => {
            verify_resolved(work, group, submission_id, answers)?;
            Ok(Some(answer_reply(
                run_id,
                group,
                submission_id,
                answer_attempt_id(work, group),
            )))
        }
        RequestGroupState::Closed => Err(conflict(
            "request_closed",
            format!("RequestGroup {} 已关闭，迟到答案被拒绝", group.id),
        )),
    }
}

fn answer_attempt_id(work: &WorkView, group: &RequestGroup) -> Option<String> {
    let source_ordinal = group
        .attempt_id
        .as_deref()
        .and_then(|id| work.attempts.get(id))
        .map(|attempt| attempt.ordinal)
        .unwrap_or(0);
    work.attempts
        .values()
        .filter(|attempt| {
            attempt.work_unit_id == group.work_unit_id
                && attempt.ordinal > source_ordinal
                && attempt.cause
                    == if group.kind == RequestKind::Recovery {
                        AttemptCause::Recovery
                    } else {
                        AttemptCause::Answer
                    }
        })
        .min_by_key(|attempt| attempt.ordinal)
        .map(|attempt| attempt.id.clone())
}

fn answer_reply(
    run_id: &str,
    group: &RequestGroup,
    submission_id: &str,
    attempt_id: Option<String>,
) -> Value {
    json!({
        "accepted": true,
        "run_id": run_id,
        "group_id": group.id,
        "submission_id": submission_id,
        "work_unit_id": group.work_unit_id,
        "attempt_id": attempt_id,
    })
}
