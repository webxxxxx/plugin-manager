//! Worker 租约、心跳、finish、过期结算与重启 lease_lost。

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::flow::event::{AttemptFinished, AttemptLeaseLost, EventKind};
use crate::flow::run::{RunError, RunStatus};
use crate::flow::runlog::{replay_work, RunLog};
use crate::flow::work::{
    attempt_failure_followups, AttemptOutcome, AttemptState, RequestGroupSpec,
};
use crate::kernel::failure::ProblemError;

use super::{conflict, internal, invalid, request_group, WorkerRuntime};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct HeartbeatLease {
    attempt_id: String,
    lease_id: String,
    fence: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct HeartbeatArgs {
    session_id: String,
    leases: Vec<HeartbeatLease>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FinishArgs {
    session_id: String,
    attempt_id: String,
    lease_id: String,
    fence: u64,
    status: AttemptOutcome,
    #[serde(default)]
    output: Option<Value>,
    #[serde(default)]
    error: Option<RunError>,
    #[serde(default)]
    request_group: Option<RequestGroupSpec>,
    #[serde(default)]
    worker_context: Option<Value>,
}

#[derive(Clone)]
pub(super) struct FinishMemo {
    args: FinishArgs,
    response: Value,
}

#[derive(Clone)]
pub(super) struct LeaseRecord {
    pub(super) run_id: String,
    pub(super) work_unit_id: String,
    pub(super) attempt_id: String,
    pub(super) session_id: String,
    pub(super) lease_id: String,
    pub(super) fence: u64,
    pub(super) expires_at_ms: u64,
    pub(super) granted_at_ms: u64,
    pub(super) timeout_ms: Option<u64>,
    pub(super) provider: String,
}

enum Expiry {
    LeaseLost,
    Timeout,
}

impl WorkerRuntime {
    pub(super) fn heartbeat(
        &mut self,
        plugin: &str,
        arguments: &Value,
        now_ms: u64,
    ) -> Result<Value, ProblemError> {
        let args: HeartbeatArgs = serde_json::from_value(arguments.clone())
            .map_err(|error| invalid(error.to_string()))?;
        self.expire_leases(now_ms)?;
        let session = self
            .sessions
            .get(&args.session_id)
            .cloned()
            .ok_or_else(|| conflict("unknown_session", "worker session 不存在或已因重启失效"))?;
        if session.plugin != plugin {
            return Err(conflict(
                "session_forbidden",
                "worker session 不属于当前插件",
            ));
        }
        let mut controls = Vec::with_capacity(args.leases.len());
        for requested in &args.leases {
            let lease = self
                .leases
                .get(&requested.attempt_id)
                .ok_or_else(|| conflict("stale_lease", "lease 不存在或已结束"))?;
            if lease.session_id != session.id
                || lease.lease_id != requested.lease_id
                || lease.fence != requested.fence
            {
                return Err(conflict("stale_lease", "lease/session/fence 不匹配"));
            }
            if lease.expires_at_ms <= now_ms {
                return Err(conflict("lease_expired", "lease 已过期"));
            }
            let cancel_requested =
                self.attempt_cancel_requested(&lease.run_id, &requested.attempt_id)?;
            controls.push((
                requested.attempt_id.clone(),
                requested.lease_id.clone(),
                requested.fence,
                cancel_requested,
            ));
        }
        let expires_at_ms = now_ms.saturating_add(session.lease_ms);
        for (attempt_id, _, _, _) in &controls {
            if let Some(lease) = self.leases.get_mut(attempt_id) {
                lease.expires_at_ms = expires_at_ms;
            }
        }
        let leases: Vec<Value> = controls
            .into_iter()
            .map(|(attempt_id, lease_id, fence, cancel_requested)| {
                json!({
                    "attempt_id": attempt_id,
                    "lease_id": lease_id,
                    "fence": fence,
                    "lease_expires_at_ms": expires_at_ms,
                    "cancel_requested": cancel_requested,
                })
            })
            .collect();
        Ok(json!({ "leases": leases }))
    }

    pub(super) fn finish(
        &mut self,
        plugin: &str,
        arguments: &Value,
        now_ms: u64,
    ) -> Result<Value, ProblemError> {
        let args: FinishArgs = serde_json::from_value(arguments.clone())
            .map_err(|error| invalid(error.to_string()))?;
        request_group::validate_finish_group(args.status, args.request_group.as_ref())?;
        self.expire_leases(now_ms)?;
        let session = self
            .sessions
            .get(&args.session_id)
            .cloned()
            .ok_or_else(|| conflict("unknown_session", "worker session 不存在或已因重启失效"))?;
        if session.plugin != plugin {
            return Err(conflict(
                "session_forbidden",
                "worker session 不属于当前插件",
            ));
        }
        if let Some(memo) = session.finishes.get(&args.attempt_id) {
            if memo.args == args {
                return Ok(memo.response.clone());
            }
            return Err(conflict(
                "conflicting_finish",
                "同一 Attempt 的 finish 内容不一致",
            ));
        }
        let lease = self
            .leases
            .get(&args.attempt_id)
            .cloned()
            .ok_or_else(|| conflict("stale_lease", "lease 不存在或已结束"))?;
        if lease.session_id != args.session_id
            || lease.lease_id != args.lease_id
            || lease.fence != args.fence
        {
            return Err(conflict("stale_lease", "lease/session/fence 不匹配"));
        }
        if lease.expires_at_ms <= now_ms {
            return Err(conflict("lease_expired", "lease 已过期"));
        }
        let mut log = RunLog::open(&self.journal, &lease.run_id)
            .map_err(|error| internal(format!("worker 打开 run {} 失败：{error}", lease.run_id)))?;
        if log.view().status.is_terminal() {
            if log.view().status == RunStatus::Cancelled && args.status == AttemptOutcome::Cancelled
            {
                self.append_cancelled_finish(&mut log, &lease, &args, now_ms)?;
                return self.accept_finish(lease, args);
            }
            return Err(conflict(
                "run_finished",
                format!("run {} 已结束，迟到的 finish 被拒绝", lease.run_id),
            ));
        }
        let Some(unit) = log.work().work_units.get(&lease.work_unit_id).cloned() else {
            return Err(internal(format!(
                "WorkUnit {} 不在 run {} 中",
                lease.work_unit_id, lease.run_id
            )));
        };
        if unit.state.is_terminal() {
            return Err(conflict("stale_lease", "WorkUnit 已终态"));
        }
        let event = EventKind::AttemptFinished(AttemptFinished {
            work_unit_id: lease.work_unit_id.clone(),
            attempt_id: args.attempt_id.clone(),
            fence: args.fence,
            status: args.status,
            output: args.output.clone(),
            output_blob: None,
            output_preview: None,
            error: args.error.clone(),
            request_group: args.request_group.clone(),
            worker_context: args.worker_context.clone(),
        });
        let mut events = vec![event];
        if args.status == AttemptOutcome::Failed {
            let error = args.error.clone().unwrap_or_else(|| RunError {
                class: "activity_failed".into(),
                detail: format!("Attempt {} 报告 failed 但没有 error", args.attempt_id),
            });
            events.extend(attempt_failure_followups(
                log.view().status,
                log.work(),
                &unit,
                &args.attempt_id,
                &error,
                now_ms,
            ));
        }
        log.append_many(events, now_ms).map_err(|error| {
            conflict(
                "work_event_rejected",
                format!(
                    "worker 事件被 run {} 的 journal 拒绝：{error}",
                    lease.run_id
                ),
            )
        })?;
        log.commit().map_err(|error| {
            internal(format!("worker commit run {} 失败：{error}", lease.run_id))
        })?;
        self.accept_finish(lease, args)
    }

    fn append_cancelled_finish(
        &self,
        log: &mut RunLog,
        lease: &LeaseRecord,
        args: &FinishArgs,
        now_ms: u64,
    ) -> Result<(), ProblemError> {
        log.append(
            EventKind::AttemptFinished(AttemptFinished {
                work_unit_id: lease.work_unit_id.clone(),
                attempt_id: args.attempt_id.clone(),
                fence: args.fence,
                status: AttemptOutcome::Cancelled,
                output: None,
                output_blob: None,
                output_preview: None,
                error: args.error.clone(),
                request_group: None,
                worker_context: None,
            }),
            now_ms,
        )
        .map_err(|error| {
            conflict(
                "work_event_rejected",
                format!("worker 取消事件被 journal 拒绝：{error}"),
            )
        })?;
        log.commit()
            .map_err(|error| internal(format!("worker commit 取消事件失败：{error}")))
    }

    fn accept_finish(
        &mut self,
        lease: LeaseRecord,
        args: FinishArgs,
    ) -> Result<Value, ProblemError> {
        self.leases.remove(&args.attempt_id);
        let response = json!({
            "accepted": true,
            "run_id": lease.run_id,
            "work_unit_id": lease.work_unit_id,
            "attempt_id": args.attempt_id,
            "status": args.status,
        });
        if let Some(current) = self.sessions.get_mut(&args.session_id) {
            current.finishes.insert(
                args.attempt_id.clone(),
                FinishMemo {
                    args,
                    response: response.clone(),
                },
            );
        }
        Ok(response)
    }

    /// daemon 启动时调用：上一个启动代次的 lease/session 全部失效。
    pub(crate) fn recover_leases(&mut self, epoch_ms: u64) -> Result<usize, ProblemError> {
        let snapshots = self.work_snapshots()?;
        let mut recovered = 0;
        let mut first_error = None;
        for (run_id, view) in snapshots {
            for attempt in view.attempts.values() {
                if attempt.state != AttemptState::Leased {
                    continue;
                }
                let error = RunError {
                    class: "lease_lost".into(),
                    detail: "daemon restarted with an active lease".into(),
                };
                let event = EventKind::AttemptLeaseLost(AttemptLeaseLost {
                    work_unit_id: attempt.work_unit_id.clone(),
                    attempt_id: attempt.id.clone(),
                    error: Some(error.clone()),
                });
                match self.record_attempt_failure(&run_id, event, &attempt.id, epoch_ms) {
                    Ok(true) => recovered += 1,
                    Ok(false) => {}
                    Err(error) => {
                        if first_error.is_none() {
                            first_error = Some(error);
                        }
                    }
                }
            }
        }
        match first_error {
            Some(error) => Err(error),
            None => Ok(recovered),
        }
    }

    pub(crate) fn expire_leases(&mut self, now_ms: u64) -> Result<(), ProblemError> {
        let mut due = Vec::new();
        for lease in self.leases.values() {
            let timeout_at = lease
                .timeout_ms
                .map(|timeout| lease.granted_at_ms.saturating_add(timeout));
            let lease_expired = lease.expires_at_ms <= now_ms;
            let timeout_expired = timeout_at.is_some_and(|at| at <= now_ms);
            if !lease_expired && !timeout_expired {
                continue;
            }
            let reason =
                if timeout_expired && (!lease_expired || timeout_at <= Some(lease.expires_at_ms)) {
                    Expiry::Timeout
                } else {
                    Expiry::LeaseLost
                };
            due.push((lease.clone(), reason));
        }
        let mut first_error = None;
        for (lease, reason) in due {
            let event = match reason {
                Expiry::Timeout => {
                    let error = RunError {
                        class: "timeout".into(),
                        detail: format!(
                            "activity attempt exceeded timeout ({} ms)",
                            lease.timeout_ms.unwrap_or_default()
                        ),
                    };
                    EventKind::AttemptFinished(AttemptFinished {
                        work_unit_id: lease.work_unit_id.clone(),
                        attempt_id: lease.attempt_id.clone(),
                        fence: lease.fence,
                        status: AttemptOutcome::Failed,
                        output: None,
                        output_blob: None,
                        output_preview: None,
                        error: Some(error),
                        request_group: None,
                        worker_context: None,
                    })
                }
                Expiry::LeaseLost => {
                    let error = RunError {
                        class: "lease_lost".into(),
                        detail: "worker lease expired".into(),
                    };
                    EventKind::AttemptLeaseLost(AttemptLeaseLost {
                        work_unit_id: lease.work_unit_id.clone(),
                        attempt_id: lease.attempt_id.clone(),
                        error: Some(error),
                    })
                }
            };
            match self.record_attempt_failure(&lease.run_id, event, &lease.attempt_id, now_ms) {
                Ok(_) => {
                    self.leases.remove(&lease.attempt_id);
                }
                Err(error) => {
                    if first_error.is_none() {
                        first_error = Some(error);
                    }
                }
            }
        }
        match first_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    fn record_attempt_failure(
        &mut self,
        run_id: &str,
        failure: EventKind,
        attempt_id: &str,
        now_ms: u64,
    ) -> Result<bool, ProblemError> {
        let error = match &failure {
            EventKind::AttemptFinished(finished) => {
                finished.error.clone().unwrap_or_else(|| RunError {
                    class: "activity_failed".into(),
                    detail: format!("Attempt {attempt_id} 报告 failed 但没有 error"),
                })
            }
            EventKind::AttemptLeaseLost(lost) => lost.error.clone().unwrap_or_else(|| RunError {
                class: "lease_lost".into(),
                detail: "worker lease lost".into(),
            }),
            _ => {
                return Err(internal(
                    "record_attempt_failure 只接受 attempt.finished / attempt.lease_lost",
                ))
            }
        };
        let mut log = RunLog::open(&self.journal, run_id)
            .map_err(|error| internal(format!("worker 打开 run {run_id} 失败：{error}")))?;
        let Some(attempt) = log.work().attempts.get(attempt_id).cloned() else {
            return Ok(false);
        };
        if attempt.state != AttemptState::Leased {
            return Ok(false);
        }
        let Some(unit) = log.work().work_units.get(&attempt.work_unit_id).cloned() else {
            return Ok(false);
        };
        if unit.state.is_terminal() {
            return Ok(false);
        }
        let mut events = vec![failure];
        events.extend(attempt_failure_followups(
            log.view().status,
            log.work(),
            &unit,
            attempt_id,
            &error,
            now_ms,
        ));
        log.append_many(events, now_ms).map_err(|error| {
            conflict(
                "work_event_rejected",
                format!("worker 事件被 run {run_id} 的 journal 拒绝：{error}"),
            )
        })?;
        log.commit()
            .map_err(|error| internal(format!("worker commit run {run_id} 失败：{error}")))?;
        self.dirty_runs.insert(run_id.to_string());
        Ok(true)
    }

    fn attempt_cancel_requested(
        &self,
        run_id: &str,
        attempt_id: &str,
    ) -> Result<bool, ProblemError> {
        let view = replay_work(&self.journal, run_id)
            .map_err(|error| internal(format!("重放 run {run_id} 的 WorkView 失败：{error}")))?;
        let attempt = view
            .attempts
            .get(attempt_id)
            .ok_or_else(|| internal(format!("Attempt {attempt_id} 不在 run {run_id} 中")))?;
        Ok(attempt.cancel_requested)
    }

    pub(crate) fn take_dirty_runs(&mut self) -> Vec<String> {
        std::mem::take(&mut self.dirty_runs).into_iter().collect()
    }

    pub(crate) fn forget_run(&mut self, run_id: &str) {
        self.leases.retain(|_, lease| lease.run_id != run_id);
        self.dirty_runs.remove(run_id);
    }
}
