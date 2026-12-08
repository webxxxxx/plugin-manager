//! 操作员 compact（#800）：`flow.runs.compact` 与 `journal_limit` 上的
//! `flow.runs.continue`。
//!
//! 真正的 compact 在 run 线程上做（`RunLog` 只有一个写端）；这里只做同步的
//! 状态校验、投递 [`Command::Compact`] 并回 202，结果以 run 投影为准。
//!
//! `from > to`（journal 里已经没有可删的事件）在投递前用 store 的读取结果
//! 判掉：计数与阈值只认 store，不在这里复制一份。

use crate::flow::journal::JournalStore;
use crate::flow::run::{PauseReason, RunStatus};
use crate::platform::log::Level;

use super::worker::Command;
use super::{ControlError, FlowRuntime};

impl FlowRuntime {
    /// `flow.runs.compact`：只服务 `paused(journal_limit)`；其它状态是 409。
    ///
    /// 暂停现场在子 run 里时，命令仍然投给父 run 的线程：worker 会先 compact
    /// 子 run 的 journal 再驱动它，父 run 随 `advance_child` 恢复。
    pub fn compact(&mut self, run: &str) -> Result<(), ControlError> {
        self.send_compact(run)?;
        self.log
            .line(Level::Info, &format!("run {run}: journal compact 已接受"));
        Ok(())
    }

    /// 操作员继续。
    ///
    /// - `paused(manual)`：清令牌后投递 [`Command::Continue`]，worker 重走
    ///   `drive` 写 `run.resumed`；不重跑已完成节点。
    /// - `paused(journal_limit)`：先 compact 再继续（等价于 compact+continue）。
    pub fn continue_run(&mut self, run: &str) -> Result<(), ControlError> {
        let Some(view) = self.view(run) else {
            return Err(ControlError::UnknownRun(run.to_string()));
        };
        match view.status {
            RunStatus::Paused if view.pause_reason == Some(PauseReason::Manual) => {
                let Some(active) = self.runs.get(run) else {
                    return Err(self.inactive(run));
                };
                active.pause.resume();
                active
                    .commands
                    .send(Command::Continue)
                    .map_err(|_| ControlError::NotActive(run.to_string()))?;
                self.log
                    .line(Level::Info, &format!("run {run}: 操作员继续已接受"));
                Ok(())
            }
            RunStatus::Paused if view.pause_reason == Some(PauseReason::JournalLimit) => {
                self.send_compact(run)?;
                self.log.line(
                    Level::Info,
                    &format!("run {run}: journal compact + 继续已接受"),
                );
                Ok(())
            }
            RunStatus::Paused => Err(ControlError::NotManualPaused(run.to_string())),
            RunStatus::Queued | RunStatus::Running => {
                Err(ControlError::NotManualPaused(run.to_string()))
            }
            RunStatus::Succeeded | RunStatus::Failed | RunStatus::Cancelled => {
                Err(ControlError::Finished(run.to_string()))
            }
        }
    }

    /// 校验 + 投递：状态不对、没有推进线程、或者已经 compact 到底都是 409。
    fn send_compact(&mut self, run: &str) -> Result<(), ControlError> {
        let Some(view) = self.view(run) else {
            return Err(ControlError::UnknownRun(run.to_string()));
        };
        if view.status.is_terminal() {
            return Err(ControlError::Finished(run.to_string()));
        }
        if view.status != RunStatus::Paused || view.pause_reason != Some(PauseReason::JournalLimit)
        {
            return Err(ControlError::NotJournalLimit(run.to_string()));
        }
        // 父 run 转发子 run 的暂停时，上限现场在子 run 的 journal 上。
        let target = view.child_run.clone().unwrap_or_else(|| run.to_string());
        if !journal_can_compact(&self.journal, &target)? {
            return Err(ControlError::JournalLimitBottom(run.to_string()));
        }
        let Some(active) = self.runs.get(run) else {
            return Err(self.inactive(run));
        };
        active
            .commands
            .send(Command::Compact)
            .map_err(|_| ControlError::NotActive(run.to_string()))
    }
}

/// store 的 `from > to` 判定的只读等价物：保留区间里没有事件时 compact 删不
/// 掉任何东西。计数来自 store 的读取结果，不在这里复制阈值逻辑。
fn journal_can_compact(store: &JournalStore, run: &str) -> Result<bool, ControlError> {
    match store.read(run) {
        Ok(read) => Ok(!read.events.is_empty()),
        Err(error) => Err(ControlError::Io(error.to_string())),
    }
}
