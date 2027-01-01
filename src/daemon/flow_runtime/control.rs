//! `svcd.*` 步骤调用与 daemon 控制面之间的桥（P4，#726）。
//!
//! v4 的每个 run 在自己的线程上推进；跑到 `svcd.*` 管理工具时把调用压进
//! [`ControlCall`] 队列，由事件循环交给唯一一条控制面路径
//! （`Daemon::dispatch_control`）。控制通道的 tier 检查、参数解析与异步安装/
//! 启动机全部复用 CLI/MCP 那一份实现，回复经 [`ControlWaiter`] 的 channel
//! 回到 worker。
//!
//! 这两个类型原本在 v1 的 `daemon/flow.rs`；v1 删除后只留这一处，供
//! `flow_runtime/host.rs` 与 `daemon/driver/dispatch.rs` 共用。

use serde_json::Value;

use crate::flow::run::{PauseReason, RunStatus, RunView};
use crate::kernel::contract::{CancelToken, ReplySink};
use crate::kernel::job::JobOwner;

use crate::daemon::permissions::Principal;

/// 一次等待控制队列的 `svcd.*` 步骤调用。
pub(in crate::daemon) struct ControlCall {
    pub(in crate::daemon) method: &'static str,
    pub(in crate::daemon) params: Value,
    pub(in crate::daemon) done: ReplySink,
    pub(in crate::daemon) cancel: CancelToken,
    /// `svcd.job_*` 步骤的 owner（flow run）；其它管理调用为 `None`。
    pub(in crate::daemon) owner: Option<JobOwner>,
    /// `svcd.job_wait` 的调用方等待预算（节点剩余 deadline，毫秒）。
    pub(in crate::daemon) wait_budget_ms: Option<u64>,
    /// 这次调用的权限主体：插件桥调用是 `Plugin(plugin)`，flow 步骤调用按
    /// flow owner 推导；控制面/用户自建 flow 是 `Operator`。
    pub(in crate::daemon) principal: Principal,
}

/// 已交给 `Daemon::handle`、等待 JSON-RPC 回复行的控制调用。事件循环轮询
/// 接收端，不占 worker 线程。
pub(in crate::daemon) struct ControlWaiter {
    pub(in crate::daemon) rx: std::sync::mpsc::Receiver<String>,
    pub(in crate::daemon) done: Option<ReplySink>,
    pub(in crate::daemon) cancel: CancelToken,
}

/// 控制动作被运行时拒绝的原因；HTTP/CLI 按它投影状态码。
#[derive(Debug, PartialEq, Eq)]
pub enum ControlError {
    /// 没有这条 run。
    UnknownRun(String),
    /// 有 journal，但当前没有线程在推进它。
    NotActive(String),
    /// run 已经结束；控制动作没有意义。
    Finished(String),
    /// run 不在暂停态（还在跑或还没开始）。
    NotPaused(String),
    /// 人工暂停动作（submit/approve/signal）的 run 不在对应暂停态。
    WaitNotPaused(String),
    /// run 不是 failed 状态，不能从失败节点重试。
    NotFailed(String),
    /// 指定节点不是 failed 的顶层节点。
    NodeNotRetryable(String),
    /// run 不在运行态（排队或已暂停），不能暂停。
    NotRunning(String),
    /// run 不是操作员暂停（manual），`flow.runs.continue` 没有对象。
    NotManualPaused(String),
    /// run 不是 `paused(journal_limit)`，没有可 compact 的 journal。
    NotJournalLimit(String),
    ChildBound(String),
    /// `wait_id` 不对：重复提交或过期令牌。
    StaleWait(String),
    /// 人工提交的值不满足表单 schema（字段路径 + 消息）。
    InvalidInput {
        path: String,
        message: String,
    },
    /// 运行中的 run 不能删除。
    Busy(String),
    /// per-run 事件信箱已满，不能继续入队。
    MailboxFull(String),
    /// 读写 journal 本身失败。
    Io(String),
}

/// 操作员暂停的前置校验（#870）：`running` 与「定时等待中的 paused」都可以停。
///
/// 定时等待（`wait` 的 `for.duration_ms`）在接口上投影成 `running`，journal 里
/// 是 `paused(wait)`；不放开这一条，界面允许点暂停、控制面却报「不在运行状态」。
pub(super) fn require_pausable(run: &str, view: &RunView) -> Result<(), ControlError> {
    match view.status {
        RunStatus::Running => Ok(()),
        RunStatus::Paused
            if view.pause_reason == Some(PauseReason::Wait) && view.signal.is_none() =>
        {
            Ok(())
        }
        RunStatus::Queued | RunStatus::Paused | RunStatus::Parked => {
            Err(ControlError::NotRunning(run.to_string()))
        }
        RunStatus::Succeeded | RunStatus::Failed | RunStatus::Cancelled => {
            Err(ControlError::Finished(run.to_string()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{require_pausable, ControlError};
    use crate::flow::run::{PauseReason, RunStatus, RunView};

    fn view(status: RunStatus, reason: Option<PauseReason>, signal: Option<&str>) -> RunView {
        let mut view: RunView = serde_json::from_value(serde_json::json!({
            "run_id": "r1",
            "flow": "demo",
            "version": "1.0.0",
            "status": status,
            "nodes": {},
            "last_seq": 0
        }))
        .expect("run view");
        view.pause_reason = reason;
        view.signal = signal.map(str::to_string);
        view
    }

    fn not_running() -> Result<(), ControlError> {
        Err(ControlError::NotRunning("r1".to_string()))
    }

    #[test]
    fn a_running_run_can_pause() {
        assert_eq!(
            require_pausable("r1", &view(RunStatus::Running, None, None)),
            Ok(())
        );
    }

    #[test]
    fn a_timer_wait_without_signal_can_pause() {
        let paused = view(RunStatus::Paused, Some(PauseReason::Wait), None);
        assert_eq!(require_pausable("r1", &paused), Ok(()));
    }

    #[test]
    fn a_signal_wait_cannot_pause() {
        let paused = view(RunStatus::Paused, Some(PauseReason::Wait), Some("go"));
        assert_eq!(require_pausable("r1", &paused), not_running());
    }

    #[test]
    fn a_non_wait_pause_cannot_pause() {
        for reason in [
            PauseReason::Gate,
            PauseReason::WaitInput,
            PauseReason::Interrupted,
            PauseReason::Manual,
            PauseReason::JournalLimit,
        ] {
            let paused = view(RunStatus::Paused, Some(reason), None);
            assert_eq!(require_pausable("r1", &paused), not_running());
        }
    }

    #[test]
    fn a_queued_run_cannot_pause() {
        assert_eq!(
            require_pausable("r1", &view(RunStatus::Queued, None, None)),
            not_running()
        );
    }

    #[test]
    fn a_finished_run_cannot_pause() {
        for status in [
            RunStatus::Succeeded,
            RunStatus::Failed,
            RunStatus::Cancelled,
        ] {
            assert_eq!(
                require_pausable("r1", &view(status, None, None)),
                Err(ControlError::Finished("r1".to_string()))
            );
        }
    }
}
