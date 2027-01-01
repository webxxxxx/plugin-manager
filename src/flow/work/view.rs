//! WorkView 的 journal 事件投影与状态机（ADR-0083）。
//!
//! 根 WorkUnit 由 run 本身表示；这里只存 activity 节点实例的持久工作。

use std::collections::BTreeSet;

use serde_json::Value;

use crate::flow::event::{Event, EventKind, SCHEMA};
use crate::flow::run::{ProjectionError, RunError};
use crate::flow::work::is_work_event;
use crate::flow::work::model::*;

fn fail(event: &'static str, detail: impl Into<String>) -> ProjectionError {
    ProjectionError::Work {
        event,
        detail: detail.into(),
    }
}

impl WorkView {
    /// 指定 WorkUnit 是否已有可结算的结果：没有打开的 RequestGroup，也没有
    /// queued/leased Attempt，并且处于 completed/failed/cancelled 或失败后的
    /// waiting。
    pub fn work_unit_ready(&self, work_unit_id: &str) -> bool {
        let Some(unit) = self.work_units.get(work_unit_id) else {
            return false;
        };
        if self.request_groups.values().any(|group| {
            group.work_unit_id == work_unit_id && group.state == RequestGroupState::Open
        }) {
            return false;
        }
        if self.attempts.values().any(|attempt| {
            attempt.work_unit_id == work_unit_id
                && matches!(attempt.state, AttemptState::Queued | AttemptState::Leased)
        }) {
            return false;
        }
        unit.state.is_terminal()
            || (unit.state == WorkUnitState::Waiting && unit.last_error.is_some())
    }

    /// `RunView::parked_work_unit_id` 指向的 WorkUnit 是否已经可结算。
    pub fn parked_ready(&self, parked_work_unit_id: Option<&str>) -> bool {
        parked_work_unit_id.is_some_and(|id| self.work_unit_ready(id))
    }

    /// 同一 WorkUnit 内最近一次 Attempt（按 ordinal）。
    pub fn latest_attempt(&self, work_unit_id: &str) -> Option<&Attempt> {
        self.attempts
            .values()
            .filter(|attempt| attempt.work_unit_id == work_unit_id)
            .max_by_key(|attempt| attempt.ordinal)
    }

    /// 同一 WorkUnit 内最近一次 completed Attempt。
    pub fn completed_attempt(&self, work_unit_id: &str) -> Option<&Attempt> {
        self.attempts
            .values()
            .filter(|attempt| {
                attempt.work_unit_id == work_unit_id && attempt.state == AttemptState::Completed
            })
            .max_by_key(|attempt| attempt.ordinal)
    }

    pub fn is_empty(&self) -> bool {
        self.work_units.is_empty()
            && self.attempts.is_empty()
            && self.request_groups.is_empty()
            && self.requests.is_empty()
            && self.creation_index.is_empty()
    }

    /// 追加一条事件到工作视图；非 work 事件不改变本视图。
    pub fn apply(&mut self, event: &Event) -> Result<(), ProjectionError> {
        if !is_work_event(&event.kind) {
            return Ok(());
        }
        if event.v != SCHEMA {
            return Err(ProjectionError::Schema { found: event.v });
        }
        if self.run_id.is_empty() {
            self.run_id = event.run_id.clone();
        } else if self.run_id != event.run_id {
            return Err(ProjectionError::RunMismatch {
                expected: self.run_id.clone(),
                found: event.run_id.clone(),
            });
        }
        match &event.kind {
            EventKind::WorkUnitOpened(opened) => self.open_work_unit(opened),
            EventKind::WorkUnitChanged(changed) => self.change_work_unit(changed),
            EventKind::AttemptQueued(queued) => self.queue_attempt(queued),
            EventKind::AttemptLeased(leased) => self.lease_attempt(leased),
            EventKind::AttemptCancelRequested(cancel) => self.request_cancel(cancel),
            EventKind::AttemptFinished(finished) => self.finish_attempt(finished),
            EventKind::AttemptLeaseLost(lost) => self.lose_attempt_lease(lost),
            EventKind::RequestGroupOpened(opened) => self.open_request_group(opened),
            EventKind::RequestGroupResolved(resolved) => self.resolve_request_group(resolved),
            EventKind::RequestGroupClosed(closed) => self.close_request_group(closed),
            _ => Ok(()),
        }
    }

    fn open_work_unit(
        &mut self,
        opened: &crate::flow::event::WorkUnitOpened,
    ) -> Result<(), ProjectionError> {
        if self.work_units.contains_key(&opened.work_unit_id) {
            return Err(fail("workunit.opened", "WorkUnit id 已存在"));
        }
        if self.creation_index.contains_key(&opened.creation_key) {
            return Err(fail("workunit.opened", "creation_key 已创建过 WorkUnit"));
        }
        if self.attempts.contains_key(&opened.attempt_id) {
            return Err(fail("workunit.opened", "Attempt id 已存在"));
        }
        let unit = WorkUnit {
            id: opened.work_unit_id.clone(),
            parent_id: opened.parent_id.clone(),
            creation_key: opened.creation_key.clone(),
            node: opened.node.clone(),
            uses: opened.uses.clone(),
            revision: opened.revision.clone(),
            binding: opened.binding.clone(),
            policy: opened.policy.clone(),
            input: opened.input.clone(),
            input_blob: opened.input_blob.clone(),
            input_preview: opened.input_preview.clone(),
            worker_context: opened.worker_context.clone(),
            state: WorkUnitState::Queued,
            active_attempt: None,
            last_error: None,
            output: None,
        };
        let attempt = Attempt {
            id: opened.attempt_id.clone(),
            work_unit_id: opened.work_unit_id.clone(),
            ordinal: 1,
            state: AttemptState::Queued,
            cause: AttemptCause::Initial,
            input: opened.input.clone(),
            input_blob: opened.input_blob.clone(),
            input_preview: opened.input_preview.clone(),
            worker_context: opened.worker_context.clone(),
            lease: None,
            cancel_requested: false,
            output: None,
            output_blob: None,
            output_preview: None,
            error: None,
            not_before_ms: None,
        };
        self.creation_index
            .insert(opened.creation_key.clone(), opened.work_unit_id.clone());
        self.work_units.insert(opened.work_unit_id.clone(), unit);
        self.attempts.insert(opened.attempt_id.clone(), attempt);
        Ok(())
    }

    fn change_work_unit(
        &mut self,
        changed: &crate::flow::event::WorkUnitChanged,
    ) -> Result<(), ProjectionError> {
        let unit = self
            .work_units
            .get(&changed.work_unit_id)
            .ok_or_else(|| fail("workunit.changed", "WorkUnit 不存在"))?;
        if unit.state.is_terminal() {
            return Err(fail("workunit.changed", "WorkUnit 已终态"));
        }
        if unit.active_attempt.is_some() {
            return Err(fail(
                "workunit.changed",
                "活跃 Attempt 未结束时不能直接改变 WorkUnit",
            ));
        }
        match changed.state {
            WorkUnitState::Completed => {
                if changed.output.is_none() {
                    return Err(fail(
                        "workunit.changed",
                        "completed 必须携带显式 output",
                    ));
                }
                if self.request_groups.values().any(|group| {
                    group.work_unit_id == changed.work_unit_id
                        && group.state == RequestGroupState::Open
                }) {
                    return Err(fail(
                        "workunit.changed",
                        "存在打开的 RequestGroup",
                    ));
                }
                let unit = self
                    .work_units
                    .get_mut(&changed.work_unit_id)
                    .ok_or_else(|| fail("workunit.changed", "WorkUnit 不存在"))?;
                unit.state = WorkUnitState::Completed;
                unit.active_attempt = None;
                unit.last_error = None;
                unit.output = changed.output.clone();
            }
            WorkUnitState::Failed | WorkUnitState::Cancelled => {
                if changed.output.is_some() {
                    return Err(fail(
                        "workunit.changed",
                        "只有 completed 可以携带 output",
                    ));
                }
                if changed.state == WorkUnitState::Cancelled {
                    self.close_open_groups(&changed.work_unit_id, "work unit cancelled")?;
                }
                let unit = self
                    .work_units
                    .get_mut(&changed.work_unit_id)
                    .ok_or_else(|| fail("workunit.changed", "WorkUnit 不存在"))?;
                unit.state = changed.state;
                unit.active_attempt = None;
                unit.last_error = changed.error.clone();
            }
            _ => {
                return Err(fail(
                    "workunit.changed",
                    "只允许把 WorkUnit 结束为 completed/failed/cancelled",
                ))
            }
        }
        Ok(())
    }

    fn queue_attempt(
        &mut self,
        queued: &crate::flow::event::AttemptQueued,
    ) -> Result<(), ProjectionError> {
        let unit = self
            .work_units
            .get(&queued.work_unit_id)
            .cloned()
            .ok_or_else(|| fail("attempt.queued", "WorkUnit 不存在"))?;
        if unit.state.is_terminal() {
            return Err(fail("attempt.queued", "WorkUnit 已终态"));
        }
        if unit.active_attempt.is_some() {
            return Err(fail("attempt.queued", "WorkUnit 已有活跃 Attempt"));
        }
        if self
            .request_groups
            .values()
            .any(|group| group.work_unit_id == unit.id && group.state == RequestGroupState::Open)
        {
            return Err(fail("attempt.queued", "存在打开的 RequestGroup"));
        }
        if queued.cause == AttemptCause::Initial {
            return Err(fail(
                "attempt.queued",
                "初始 Attempt 只能由 workunit.opened 创建",
            ));
        }
        if self.attempts.contains_key(&queued.attempt_id) {
            return Err(fail("attempt.queued", "Attempt id 已存在"));
        }
        let expected = self
            .attempts
            .values()
            .filter(|attempt| attempt.work_unit_id == unit.id)
            .map(|attempt| attempt.ordinal)
            .max()
            .unwrap_or(0)
            + 1;
        if queued.ordinal != expected {
            return Err(fail("attempt.queued", "Attempt ordinal 不连续"));
        }
        let attempt = Attempt {
            id: queued.attempt_id.clone(),
            work_unit_id: queued.work_unit_id.clone(),
            ordinal: queued.ordinal,
            state: AttemptState::Queued,
            cause: queued.cause,
            input: queued.input.clone(),
            input_blob: queued.input_blob.clone(),
            input_preview: queued.input_preview.clone(),
            worker_context: queued
                .worker_context
                .clone()
                .or_else(|| unit.worker_context.clone()),
            lease: None,
            cancel_requested: false,
            output: None,
            output_blob: None,
            output_preview: None,
            error: None,
            not_before_ms: queued.not_before_ms,
        };
        self.attempts.insert(queued.attempt_id.clone(), attempt);
        let unit = self
            .work_units
            .get_mut(&queued.work_unit_id)
            .ok_or_else(|| fail("attempt.queued", "WorkUnit 不存在"))?;
        unit.state = WorkUnitState::Queued;
        unit.active_attempt = None;
        Ok(())
    }

    fn lease_attempt(
        &mut self,
        leased: &crate::flow::event::AttemptLeased,
    ) -> Result<(), ProjectionError> {
        let attempt = self
            .attempts
            .get(&leased.attempt_id)
            .cloned()
            .ok_or_else(|| fail("attempt.leased", "Attempt 不存在"))?;
        if attempt.work_unit_id != leased.work_unit_id {
            return Err(fail("attempt.leased", "Attempt 不属于该 WorkUnit"));
        }
        if attempt.state != AttemptState::Queued {
            return Err(fail("attempt.leased", "只有 queued Attempt 可以 lease"));
        }
        let unit = self
            .work_units
            .get(&leased.work_unit_id)
            .cloned()
            .ok_or_else(|| fail("attempt.leased", "WorkUnit 不存在"))?;
        if unit.state != WorkUnitState::Queued || unit.active_attempt.is_some() {
            return Err(fail("attempt.leased", "WorkUnit 不在可 lease 状态"));
        }
        if leased.fence == 0 {
            return Err(fail("attempt.leased", "fence 必须大于 0"));
        }
        let attempt = self
            .attempts
            .get_mut(&leased.attempt_id)
            .ok_or_else(|| fail("attempt.leased", "Attempt 不存在"))?;
        attempt.state = AttemptState::Leased;
        attempt.lease = Some(AttemptLease {
            session_id: leased.session_id.clone(),
            lease_id: leased.lease_id.clone(),
            fence: leased.fence,
            lease_expires_at_ms: leased.lease_expires_at_ms,
        });
        let unit = self
            .work_units
            .get_mut(&leased.work_unit_id)
            .ok_or_else(|| fail("attempt.leased", "WorkUnit 不存在"))?;
        unit.state = WorkUnitState::Running;
        unit.active_attempt = Some(leased.attempt_id.clone());
        Ok(())
    }

    fn request_cancel(
        &mut self,
        cancel: &crate::flow::event::AttemptCancelRequested,
    ) -> Result<(), ProjectionError> {
        let attempt = self
            .attempts
            .get_mut(&cancel.attempt_id)
            .ok_or_else(|| fail("attempt.cancel_requested", "Attempt 不存在"))?;
        if attempt.work_unit_id != cancel.work_unit_id {
            return Err(fail(
                "attempt.cancel_requested",
                "Attempt 不属于该 WorkUnit",
            ));
        }
        if attempt.state.is_terminal() {
            return Err(fail("attempt.cancel_requested", "Attempt 已终态"));
        }
        attempt.cancel_requested = true;
        Ok(())
    }

    fn finish_attempt(
        &mut self,
        finished: &crate::flow::event::AttemptFinished,
    ) -> Result<(), ProjectionError> {
        let attempt = self
            .attempts
            .get(&finished.attempt_id)
            .cloned()
            .ok_or_else(|| fail("attempt.finished", "Attempt 不存在"))?;
        if attempt.work_unit_id != finished.work_unit_id {
            return Err(fail("attempt.finished", "Attempt 不属于该 WorkUnit"));
        }
        if attempt.state.is_terminal() {
            return Err(fail("attempt.finished", "Attempt 已终态"));
        }
        let unit = self
            .work_units
            .get(&finished.work_unit_id)
            .cloned()
            .ok_or_else(|| fail("attempt.finished", "WorkUnit 不存在"))?;
        if unit.state.is_terminal() {
            return Err(fail("attempt.finished", "WorkUnit 已终态"));
        }
        match finished.status {
            AttemptOutcome::Completed | AttemptOutcome::NeedsInput | AttemptOutcome::Failed => {
                if attempt.state != AttemptState::Leased {
                    return Err(fail("attempt.finished", "只有 leased Attempt 可以 finish"));
                }
                let fence_ok = attempt
                    .lease
                    .as_ref()
                    .is_some_and(|lease| lease.fence == finished.fence);
                if !fence_ok {
                    return Err(fail("attempt.finished", "fence 不匹配"));
                }
                if finished.status != AttemptOutcome::NeedsInput && finished.request_group.is_some() {
                    return Err(fail(
                        "attempt.finished",
                        "只有 needs_input 可以携带 RequestGroup",
                    ));
                }
            }
            AttemptOutcome::Cancelled => {
                if attempt.state != AttemptState::Queued && attempt.state != AttemptState::Leased {
                    return Err(fail("attempt.finished", "Attempt 不能取消"));
                }
                if attempt.state == AttemptState::Leased {
                    let fence_ok = attempt
                        .lease
                        .as_ref()
                        .is_some_and(|lease| lease.fence == finished.fence);
                    if !fence_ok {
                        return Err(fail("attempt.finished", "fence 不匹配"));
                    }
                }
                if finished.request_group.is_some() {
                    return Err(fail("attempt.finished", "取消不能携带 RequestGroup"));
                }
            }
        }
        if finished.status == AttemptOutcome::NeedsInput {
            let Some(group) = &finished.request_group else {
                return Err(fail(
                    "attempt.finished",
                    "needs_input 必须携带 RequestGroup",
                ));
            };
            if group.requests.is_empty() {
                return Err(fail("attempt.finished", "RequestGroup 不能为空"));
            }
            self.validate_group(group, "attempt.finished")?;
        }
        let failed_default = (finished.status == AttemptOutcome::Failed).then(|| {
            finished.error.clone().unwrap_or_else(|| RunError {
                class: "activity_failed".into(),
                detail: format!("Attempt {} 报告 failed 但没有 error", finished.attempt_id),
            })
        });
        let attempt = self
            .attempts
            .get_mut(&finished.attempt_id)
            .ok_or_else(|| fail("attempt.finished", "Attempt 不存在"))?;
        attempt.state = finished.status.state();
        attempt.output = finished.output.clone();
        attempt.output_blob = finished.output_blob.clone();
        attempt.output_preview = finished.output_preview.clone();
        if let Some(error) = &failed_default {
            attempt.error = Some(error.clone());
        } else if finished.error.is_some() {
            attempt.error = finished.error.clone();
        }
        if let Some(context) = &finished.worker_context {
            attempt.worker_context = Some(context.clone());
        }
        if let Some(context) = &finished.worker_context {
            if let Some(unit) = self.work_units.get_mut(&finished.work_unit_id) {
                unit.worker_context = Some(context.clone());
            }
        }
        match finished.status {
            AttemptOutcome::Completed => {
                let unit = self
                    .work_units
                    .get_mut(&finished.work_unit_id)
                    .ok_or_else(|| fail("attempt.finished", "WorkUnit 不存在"))?;
                unit.state = WorkUnitState::Completed;
                unit.active_attempt = None;
                unit.last_error = None;
                unit.output = Some(WorkOutput {
                    value: finished.output.clone().unwrap_or(Value::Null),
                    blob: finished.output_blob.clone(),
                    preview: finished.output_preview.clone(),
                });
            }
            AttemptOutcome::NeedsInput => {
                let group = finished
                    .request_group
                    .clone()
                    .ok_or_else(|| fail("attempt.finished", "needs_input 必须携带 RequestGroup"))?;
                {
                    let unit = self
                        .work_units
                        .get_mut(&finished.work_unit_id)
                        .ok_or_else(|| fail("attempt.finished", "WorkUnit 不存在"))?;
                    unit.state = WorkUnitState::Waiting;
                    unit.active_attempt = None;
                    unit.last_error = None;
                }
                self.insert_group(
                    &finished.work_unit_id,
                    Some(&finished.attempt_id),
                    &group,
                    "attempt.finished",
                )?;
            }
            AttemptOutcome::Failed => {
                let unit = self
                    .work_units
                    .get_mut(&finished.work_unit_id)
                    .ok_or_else(|| fail("attempt.finished", "WorkUnit 不存在"))?;
                unit.state = WorkUnitState::Waiting;
                unit.active_attempt = None;
                unit.last_error = failed_default;
            }
            AttemptOutcome::Cancelled => {
                self.close_open_groups(&finished.work_unit_id, "attempt cancelled")?;
                let unit = self
                    .work_units
                    .get_mut(&finished.work_unit_id)
                    .ok_or_else(|| fail("attempt.finished", "WorkUnit 不存在"))?;
                unit.state = WorkUnitState::Cancelled;
                unit.active_attempt = None;
                unit.last_error = finished.error.clone();
            }
        }
        Ok(())
    }

    fn lose_attempt_lease(
        &mut self,
        lost: &crate::flow::event::AttemptLeaseLost,
    ) -> Result<(), ProjectionError> {
        let attempt = self
            .attempts
            .get_mut(&lost.attempt_id)
            .ok_or_else(|| fail("attempt.lease_lost", "Attempt 不存在"))?;
        if attempt.work_unit_id != lost.work_unit_id {
            return Err(fail("attempt.lease_lost", "Attempt 不属于该 WorkUnit"));
        }
        if attempt.state != AttemptState::Leased {
            return Err(fail("attempt.lease_lost", "只有 leased Attempt 会丢失租约"));
        }
        attempt.state = AttemptState::Failed;
        attempt.error = Some(
            lost.error
                .clone()
                .unwrap_or_else(|| crate::flow::run::RunError {
                    class: "lease_lost".into(),
                    detail: "worker lease lost".into(),
                }),
        );
        let unit = self
            .work_units
            .get_mut(&lost.work_unit_id)
            .ok_or_else(|| fail("attempt.lease_lost", "WorkUnit 不存在"))?;
        unit.state = WorkUnitState::Waiting;
        unit.active_attempt = None;
        unit.last_error = attempt.error.clone();
        Ok(())
    }

    fn open_request_group(
        &mut self,
        opened: &crate::flow::event::RequestGroupOpened,
    ) -> Result<(), ProjectionError> {
        let unit = self
            .work_units
            .get(&opened.work_unit_id)
            .cloned()
            .ok_or_else(|| fail("request_group.opened", "WorkUnit 不存在"))?;
        if unit.state.is_terminal() {
            return Err(fail("request_group.opened", "WorkUnit 已终态"));
        }
        if unit.active_attempt.is_some() {
            return Err(fail(
                "request_group.opened",
                "活跃 Attempt 未结束时不能创建等待组",
            ));
        }
        self.validate_group(&opened.group, "request_group.opened")?;
        if opened.group.requests.is_empty() {
            return Err(fail("request_group.opened", "RequestGroup 不能为空"));
        }
        if let Some(attempt_id) = &opened.attempt_id {
            let Some(attempt) = self.attempts.get(attempt_id) else {
                return Err(fail("request_group.opened", "来源 Attempt 不存在"));
            };
            if attempt.work_unit_id != opened.work_unit_id {
                return Err(fail(
                    "request_group.opened",
                    "来源 Attempt 不属于该 WorkUnit",
                ));
            }
        }
        self.insert_group(
            &opened.work_unit_id,
            opened.attempt_id.as_deref(),
            &opened.group,
            "request_group.opened",
        )?;
        let unit = self
            .work_units
            .get_mut(&opened.work_unit_id)
            .ok_or_else(|| fail("request_group.opened", "WorkUnit 不存在"))?;
        unit.state = WorkUnitState::Waiting;
        unit.active_attempt = None;
        Ok(())
    }

    fn resolve_request_group(
        &mut self,
        resolved: &crate::flow::event::RequestGroupResolved,
    ) -> Result<(), ProjectionError> {
        let group = self
            .request_groups
            .get(&resolved.group_id)
            .cloned()
            .ok_or_else(|| fail("request_group.resolved", "RequestGroup 不存在"))?;
        if group.state != RequestGroupState::Open {
            return Err(fail("request_group.resolved", "RequestGroup 不是 open"));
        }
        let expected: BTreeSet<String> = group.requests.iter().cloned().collect();
        let got: BTreeSet<String> = resolved.answers.keys().cloned().collect();
        if expected != got {
            return Err(fail(
                "request_group.resolved",
                "答案必须恰好覆盖全部 Request",
            ));
        }
        for request_id in &group.requests {
            let Some(request) = self.requests.get_mut(request_id) else {
                return Err(fail("request_group.resolved", "Request 不存在"));
            };
            if request.group_id != group.id || request.state != RequestState::Pending {
                return Err(fail("request_group.resolved", "Request 不在 pending"));
            }
            request.state = RequestState::Resolved;
            request.answer = resolved.answers.get(request_id).cloned();
        }
        let group = self
            .request_groups
            .get_mut(&resolved.group_id)
            .ok_or_else(|| fail("request_group.resolved", "RequestGroup 不存在"))?;
        group.state = RequestGroupState::Resolved;
        group.submission_id = Some(resolved.submission_id.clone());
        Ok(())
    }

    fn close_request_group(
        &mut self,
        closed: &crate::flow::event::RequestGroupClosed,
    ) -> Result<(), ProjectionError> {
        let group = self
            .request_groups
            .get(&closed.group_id)
            .cloned()
            .ok_or_else(|| fail("request_group.closed", "RequestGroup 不存在"))?;
        if group.state != RequestGroupState::Open {
            return Err(fail("request_group.closed", "RequestGroup 不是 open"));
        }
        for request_id in &group.requests {
            if let Some(request) = self.requests.get_mut(request_id) {
                if request.state == RequestState::Pending {
                    request.state = RequestState::Cancelled;
                }
            }
        }
        let group = self
            .request_groups
            .get_mut(&closed.group_id)
            .ok_or_else(|| fail("request_group.closed", "RequestGroup 不存在"))?;
        group.state = RequestGroupState::Closed;
        group.closed_reason = Some(closed.reason.clone());
        Ok(())
    }

    fn validate_group(
        &self,
        group: &RequestGroupSpec,
        event: &'static str,
    ) -> Result<(), ProjectionError> {
        if self.request_groups.contains_key(&group.id) {
            return Err(fail(event, "RequestGroup id 已存在"));
        }
        let mut ids = BTreeSet::new();
        for request in &group.requests {
            if !ids.insert(request.id.clone()) {
                return Err(fail(event, "Request id 在组内重复"));
            }
            if self.requests.contains_key(&request.id) {
                return Err(fail(event, "Request id 已存在"));
            }
        }
        Ok(())
    }

    fn insert_group(
        &mut self,
        work_unit_id: &str,
        attempt_id: Option<&str>,
        spec: &RequestGroupSpec,
        event: &'static str,
    ) -> Result<(), ProjectionError> {
        if self.request_groups.values().any(|group| {
            group.work_unit_id == work_unit_id && group.state == RequestGroupState::Open
        }) {
            return Err(fail(event, "WorkUnit 已有打开的 RequestGroup"));
        }
        self.validate_group(spec, event)?;
        let mut request_ids = Vec::with_capacity(spec.requests.len());
        for request in &spec.requests {
            request_ids.push(request.id.clone());
            self.requests.insert(
                request.id.clone(),
                Request {
                    id: request.id.clone(),
                    group_id: spec.id.clone(),
                    work_unit_id: work_unit_id.to_string(),
                    attempt_id: attempt_id.map(str::to_string),
                    kind: request.kind,
                    title: request.title.clone(),
                    description: request.description.clone(),
                    schema: request.schema.clone(),
                    owner: request.owner.clone(),
                    role: request.role.clone(),
                    state: RequestState::Pending,
                    answer: None,
                },
            );
        }
        self.request_groups.insert(
            spec.id.clone(),
            RequestGroup {
                id: spec.id.clone(),
                work_unit_id: work_unit_id.to_string(),
                attempt_id: attempt_id.map(str::to_string),
                kind: spec.kind,
                state: RequestGroupState::Open,
                requests: request_ids,
                deadline_ms: spec.deadline_ms,
                submission_id: None,
                closed_reason: None,
            },
        );
        Ok(())
    }

    fn close_open_groups(
        &mut self,
        work_unit_id: &str,
        reason: &str,
    ) -> Result<(), ProjectionError> {
        let ids: Vec<String> = self
            .request_groups
            .values()
            .filter(|group| {
                group.work_unit_id == work_unit_id && group.state == RequestGroupState::Open
            })
            .map(|group| group.id.clone())
            .collect();
        for id in ids {
            let group = self
                .request_groups
                .get(&id)
                .cloned()
                .ok_or_else(|| fail("request_group.closed", "RequestGroup 不存在"))?;
            for request_id in &group.requests {
                if let Some(request) = self.requests.get_mut(request_id) {
                    if request.state == RequestState::Pending {
                        request.state = RequestState::Cancelled;
                    }
                }
            }
            let group = self
                .request_groups
                .get_mut(&id)
                .ok_or_else(|| fail("request_group.closed", "RequestGroup 不存在"))?;
            group.state = RequestGroupState::Closed;
            group.closed_reason = Some(reason.to_string());
        }
        Ok(())
    }
}
