//! 根 run 取消：活跃线程走取消命令，parked run 直接写 journal；取消幂等。

use crate::flow::engine;
use crate::flow::policy::{Clock, SystemClock};
use crate::flow::run::RunStatus;
use crate::flow::runlog::RunLog;
use crate::platform::log::Level;

use super::worker::Command;
use super::{lock, ControlError, FlowRuntime};

impl FlowRuntime {
    pub fn cancel(&mut self, run: &str, reason: Option<String>) -> Result<(), ControlError> {
        self.reap();
        let Some(view) = self.view(run) else {
            return Err(ControlError::UnknownRun(run.to_string()));
        };
        match view.status {
            RunStatus::Cancelled => Ok(()),
            status if status.is_terminal() => Err(ControlError::Finished(run.to_string())),
            RunStatus::Parked => {
                if self.runs.contains_key(run) {
                    self.settle_parked_handoff(run)
                        .map_err(|_| ControlError::NotActive(run.to_string()))?;
                }
                self.cancel_parked(run, reason)
            }
            _ => {
                if !self.runs.contains_key(run) {
                    return Err(ControlError::NotActive(run.to_string()));
                }
                self.request_cancel(run, reason.clone())?;
                self.log.line(
                    Level::Info,
                    &format!(
                        "run {run}: 取消已接受（reason: {:?}）",
                        reason.unwrap_or_default()
                    ),
                );
                Ok(())
            }
        }
    }

    fn cancel_parked(&mut self, run: &str, reason: Option<String>) -> Result<(), ControlError> {
        let view = self
            .view(run)
            .ok_or_else(|| ControlError::UnknownRun(run.to_string()))?;
        if view.status == RunStatus::Cancelled {
            return Ok(());
        }
        if view.status.is_terminal() {
            return Err(ControlError::Finished(run.to_string()));
        }
        if view.status != RunStatus::Parked {
            return Err(ControlError::NotActive(run.to_string()));
        }
        let old_last_seq = view.last_seq;
        let flow = view.flow.clone();
        let now = SystemClock.now_ms();
        let mut log = RunLog::open(&self.journal, run)
            .map_err(|error| ControlError::Io(error.to_string()))?;
        if log.view().status == RunStatus::Cancelled {
            return Ok(());
        }
        if log.view().status.is_terminal() {
            return Err(ControlError::Finished(run.to_string()));
        }
        if log.view().status != RunStatus::Parked {
            return Err(ControlError::NotActive(run.to_string()));
        }
        engine::cancel(&mut log, reason.clone(), now)
            .map_err(|error| ControlError::Io(error.to_string()))?;
        let _ = log.snapshot(now);
        let _ = log.commit();
        self.pending_resumes.remove(run);
        self.request_deadlines.remove(run);
        self.publish_direct_cancel(run, &flow, old_last_seq);
        self.log.line(
            Level::Info,
            &format!(
                "run {run}: parked 取消已接受（reason: {:?}）",
                reason.unwrap_or_default()
            ),
        );
        Ok(())
    }

    fn publish_direct_cancel(&mut self, run: &str, flow: &str, after_seq: u64) {
        if let Ok(read) = self.journal.read(run) {
            for event in read.events.iter().filter(|event| event.seq > after_seq) {
                self.hub.publish(run, event);
                super::worker::publish_run_changed(&self.events, run, flow, event);
            }
        }
        self.hub.close(run);
    }

    /// 置取消令牌并把取消命令投给 worker；调用方负责记日志/等待收口。
    pub(super) fn request_cancel(
        &self,
        run: &str,
        reason: Option<String>,
    ) -> Result<(), ControlError> {
        let Some(active) = self.runs.get(run) else {
            return Err(self.inactive(run));
        };
        if lock(&active.view).status.is_terminal() {
            return Err(ControlError::Finished(run.to_string()));
        }
        // 取消优先于暂停：清掉暂停令牌，免得 worker 在取消之前又停成 manual。
        active.pause.resume();
        active.cancel.cancel();
        active
            .commands
            .send(Command::Cancel { reason })
            .map_err(|_| ControlError::NotActive(run.to_string()))
    }
}
