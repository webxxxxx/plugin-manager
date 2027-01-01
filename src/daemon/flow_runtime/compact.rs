//! 操作员 compact（#800）：`flow.runs.compact` 与 `journal_limit` 上的
//! `flow.runs.continue`。
//!
//! 真正的 compact 在 run 线程上做（`RunLog` 只有一个写端）：这里只读**内存
//! 投影**做状态校验、投递 [`Command::Compact`] 并回 202，结果以 run 投影为准。
//! 「有没有可 compact 的 journal / 能不能压」不在这里判断：暂停的 run 一定带着
//! `run.paused` 事件，worker 用自己的 store 与视图完成压缩与推进，控制面不做
//! 同步 journal 读（#800 review）。

use crate::flow::run::{PauseReason, RunStatus};
use crate::platform::log::Level;

use super::worker::Command;
use super::{lock, ControlError, FlowRuntime};

impl FlowRuntime {
    /// `flow.runs.compact`：只服务 `paused(journal_limit)`；其它状态是 409。
    ///
    /// 暂停现场在子 run 里时，命令仍然投给父 run 的线程：worker 会递归 compact
    /// 到最深层再逐层驱动，父 run 随 `advance_child` 恢复。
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
            RunStatus::Queued | RunStatus::Running | RunStatus::Parked => {
                Err(ControlError::NotManualPaused(run.to_string()))
            }
            RunStatus::Succeeded | RunStatus::Failed | RunStatus::Cancelled => {
                Err(ControlError::Finished(run.to_string()))
            }
        }
    }

    /// 校验 + 投递：状态不对、没有推进线程都是 409。校验只读内存投影（与
    /// `pause` / `cancel` 同一口径），journal 的读取与压缩留给 worker。
    fn send_compact(&mut self, run: &str) -> Result<(), ControlError> {
        let Some(active) = self.runs.get(run) else {
            return Err(self.inactive(run));
        };
        {
            let view = lock(&active.view);
            if view.status.is_terminal() {
                return Err(ControlError::Finished(run.to_string()));
            }
            if view.status != RunStatus::Paused
                || view.pause_reason != Some(PauseReason::JournalLimit)
            {
                return Err(ControlError::NotJournalLimit(run.to_string()));
            }
        }
        active
            .commands
            .send(Command::Compact)
            .map_err(|_| ControlError::NotActive(run.to_string()))
    }
}
