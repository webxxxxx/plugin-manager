use crate::flow::event::{EventKind, RequestGroupClosed, WorkUnitChanged};
use crate::flow::run::{RunError, RunStatus};
use crate::flow::runlog::RunLog;
use crate::flow::work::{RequestGroupState, WorkUnitState};
use crate::platform::log::{record, Level};

use super::FlowRuntime;

impl FlowRuntime {
    /// 从 journal 重建 parked run 的最早 Request deadline 缓存。
    pub(in crate::daemon::flow_runtime) fn rebuild_request_deadlines(&mut self) {
        self.request_deadlines.clear();
        for work_run in self.load_work_runs() {
            if work_run.view.status != RunStatus::Parked {
                continue;
            }
            if let Some(deadline) = work_run
                .work
                .request_groups
                .values()
                .filter(|group| group.state == RequestGroupState::Open)
                .filter_map(|group| group.deadline_ms)
                .min()
            {
                self.request_deadlines.insert(work_run.run_id, deadline);
            }
        }
    }

    /// 某条 run 的 WorkView 变了（finish/answer）后只刷新它的 deadline。
    pub(in crate::daemon::flow_runtime) fn refresh_request_deadline(&mut self, run_id: &str) {
        let deadline = self
            .journal
            .read(run_id)
            .ok()
            .and_then(|read| crate::flow::runlog::rebuild_parts(&read).ok())
            .and_then(|(view, work)| {
                (view.status == RunStatus::Parked).then(|| {
                    work.request_groups
                        .values()
                        .filter(|group| group.state == RequestGroupState::Open)
                        .filter_map(|group| group.deadline_ms)
                        .min()
                })?
            });
        match deadline {
            Some(deadline) => {
                self.request_deadlines.insert(run_id.to_string(), deadline);
            }
            None => {
                self.request_deadlines.remove(run_id);
            }
        }
    }

    pub(in crate::daemon::flow_runtime) fn first_request_deadline(&self) -> Option<u64> {
        self.request_deadlines.values().copied().min()
    }

    pub(in crate::daemon::flow_runtime) fn cap_wait_with_request_deadline(&self, next: u64) -> u64 {
        self.first_request_deadline()
            .map_or(next, |deadline| next.min(deadline))
    }

    /// 关闭已到期的 RequestGroup，并让对应 WorkUnit 以 `request_deadline` 失败。
    ///
    /// 不自动创建新 Attempt；自动重试/recovery Request 的策略属于后续恢复票。
    pub(in crate::daemon::flow_runtime) fn expire_requests(&mut self, now_ms: u64) {
        let due: Vec<String> = self
            .request_deadlines
            .iter()
            .filter(|(_, deadline)| **deadline <= now_ms)
            .map(|(run_id, _)| run_id.clone())
            .collect();
        for run_id in due {
            if let Err(error) = self.settle_parked_handoff(&run_id) {
                record(
                    Level::Warn,
                    &format!(
                        "flow requests: run {run_id} 的 Request 到期但图线程未交接：{}",
                        error.detail
                    ),
                );
                continue;
            }
            let mut log = match RunLog::open(&self.journal, &run_id) {
                Ok(log) => log,
                Err(error) => {
                    self.request_deadlines.remove(&run_id);
                    record(
                        Level::Warn,
                        &format!("flow requests: run {run_id} 到期处理打不开 journal：{error}"),
                    );
                    continue;
                }
            };
            if log.view().status != RunStatus::Parked {
                self.request_deadlines.remove(&run_id);
                continue;
            }
            let expired: Vec<(String, u64)> = log
                .work()
                .request_groups
                .values()
                .filter(|group| {
                    group.state == RequestGroupState::Open
                        && group.deadline_ms.is_some_and(|deadline| deadline <= now_ms)
                })
                .filter_map(|group| {
                    group
                        .deadline_ms
                        .map(|deadline| (group.id.clone(), deadline))
                })
                .collect();
            let mut events = Vec::new();
            for (group_id, deadline) in expired {
                let Some(group) = log.work().request_groups.get(&group_id).cloned() else {
                    continue;
                };
                let Some(unit) = log.work().work_units.get(&group.work_unit_id).cloned() else {
                    continue;
                };
                if unit.state != WorkUnitState::Waiting {
                    continue;
                }
                events.push(EventKind::RequestGroupClosed(RequestGroupClosed {
                    group_id: group_id.clone(),
                    reason: "deadline".into(),
                }));
                events.push(EventKind::WorkUnitChanged(WorkUnitChanged {
                    work_unit_id: unit.id,
                    state: WorkUnitState::Failed,
                    error: Some(RunError {
                        class: "request_deadline".into(),
                        detail: format!(
                            "RequestGroup {group_id} 在 deadline {deadline} 前未收到回答"
                        ),
                    }),
                }));
            }
            if events.is_empty() {
                self.refresh_request_deadline(&run_id);
                continue;
            }
            if let Err(error) = log.append_many(events, now_ms) {
                record(
                    Level::Warn,
                    &format!("flow requests: run {run_id} 写入到期关闭失败：{error}"),
                );
                continue;
            }
            if let Err(error) = log.commit() {
                record(
                    Level::Warn,
                    &format!("flow requests: run {run_id} 提交到期关闭失败：{error}"),
                );
                continue;
            }
            let next = log
                .work()
                .request_groups
                .values()
                .filter(|group| group.state == RequestGroupState::Open)
                .filter_map(|group| group.deadline_ms)
                .min();
            match next {
                Some(deadline) => {
                    self.request_deadlines.insert(run_id.clone(), deadline);
                }
                None => {
                    self.request_deadlines.remove(&run_id);
                }
            }
            self.pending_resumes.insert(run_id);
        }
    }
}
