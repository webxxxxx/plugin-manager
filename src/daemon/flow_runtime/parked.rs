//! durable activity 的图恢复：finish 或请求回答之后，为可结算的 parked run
//! 起一次短促的图线程（ADR-0083 §4）。

use crate::flow::run::RunStatus;
use crate::flow::runlog::RunLog;
use crate::platform::log::{record, Level};

use super::{compile, FlowRuntime, Pause};

impl FlowRuntime {
    /// 处理已经由 worker.finish 持久化完成的 run。线程仍活着的留到下一次 tick。
    pub(super) fn resume_pending_parked(&mut self) {
        let pending = std::mem::take(&mut self.pending_resumes);
        for run_id in pending {
            if self.runs.contains_key(&run_id) {
                self.pending_resumes.insert(run_id);
                continue;
            }
            if !self.resume_parked(&run_id) {
                self.pending_resumes.insert(run_id);
            }
        }
    }

    /// 为一条仍在 `parked` 且 WorkUnit 已可结算的根 run 起恢复线程。
    /// 返回 `false` 表示 `flow_max_runs` 已满，留到下一次 tick 再试。
    fn resume_parked(&mut self, run_id: &str) -> bool {
        let log = match RunLog::open(&self.journal, run_id) {
            Ok(log) => log,
            Err(error) => {
                record(
                    Level::Warn,
                    &format!("flow run {run_id}: parked 恢复打不开 journal：{error}"),
                );
                return true;
            }
        };
        let view = log.view();
        if view.status != RunStatus::Parked {
            return true;
        }
        if !log.work().parked_ready(view.parked_work_unit_id.as_deref()) {
            return true;
        }
        if self.active_runs() >= self.max_runs {
            return false;
        }
        let doc = match self.journal.get_doc(run_id) {
            Ok(Some(doc)) => doc,
            Ok(None) => {
                record(
                    Level::Warn,
                    &format!("flow run {run_id}: parked 恢复缺少文档快照"),
                );
                return true;
            }
            Err(error) => {
                record(
                    Level::Warn,
                    &format!("flow run {run_id}: parked 恢复读文档失败：{error}"),
                );
                return true;
            }
        };
        let plan = match compile::compile(&doc) {
            Ok(plan) => plan,
            Err(issues) => {
                record(
                    Level::Warn,
                    &format!("flow run {run_id}: parked 恢复文档校验失败：{issues:?}"),
                );
                return true;
            }
        };
        let catalog = self.flows.catalog();
        self.log.line(
            Level::Info,
            &format!(
                "flow {}@{} 恢复 parked run {run_id}（node: {}）",
                doc.id,
                doc.version,
                view.parked_node.as_deref().unwrap_or_default()
            ),
        );
        self.spawn(run_id.to_string(), doc, plan, catalog, log, Pause::new());
        true
    }

    /// 还没到终态、且仍有图线程在推进的 run 数；`flow_max_runs` 与触发跳过都读这一份。
    pub(super) fn active_runs(&self) -> usize {
        self.runs
            .values()
            .filter(|active| {
                let view = super::lock(&active.view);
                !view.status.is_terminal() && view.status != RunStatus::Parked
            })
            .count()
    }
}
