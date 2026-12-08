//! journal 上限边界（#800）：节点结算后按 `flow_journal_on_exceed` 暂停/失败，
//! 以及操作员 compact 之后继续。
//!
//! store 是唯一判定方：`RunLog::boundary` / `RunLog::compact` 把 [`Boundary`]
//! 交回来，这里只负责把它落成 `run.paused(journal_limit)` /
//! `run.failed(class=limit)` 并让 `drive` 退出；计数与阈值判断不在引擎里复制。
//!
//! `NodeError::Paused` 表示「run 停进 paused，当前图不再写终态」；
//! `NodeError::Halted` 表示「journal 上限判死，等当前图展开后由 `execute`
//! 写 `run.failed`」。

use serde_json::Value;

use super::{child_document, drive, CapabilityRouter, Drive, EngineError, Executor, NodeError};
use crate::flow::compile::Plan;
use crate::flow::doc::FlowDoc;
use crate::flow::event::{EventKind, NodeFailed, NodeSucceeded, RunPaused};
use crate::flow::journal::{Boundary, LimitHit};
use crate::flow::run::{PauseReason, RunError, RunStatus, RunView};
use crate::flow::runlog::RunLog;

impl<R: CapabilityRouter> Executor<'_, R> {
    /// reply → 节点 `out` 映射 → `node.succeeded` → 安全边界。
    pub(super) fn succeed(
        &mut self,
        id: &str,
        attempt: u32,
        output: Value,
        cached: bool,
    ) -> Result<(), NodeError> {
        self.log.append(
            EventKind::NodeSucceeded(NodeSucceeded {
                node: id.to_string(),
                attempt,
                output: Some(output),
                blob: None,
                preview: None,
                cached,
            }),
            self.epoch_ms,
        )?;
        match self.log.boundary(self.epoch_ms)? {
            Boundary::Continue | Boundary::Compacted { .. } => Ok(()),
            Boundary::Paused(hit) => {
                self.pause_at_limit(hit)?;
                Err(NodeError::Paused)
            }
            // 终态要等当前图的祖先节点结算完才能写（region/subflow 的包装节点
            // 还在 in-flight，直接 append run.failed 会被投影拒绝）。
            Boundary::Failed(hit) => Err(NodeError::Halted(limit_error(hit))),
        }
    }

    /// 节点失败也要过安全边界：`on_error: continue` 容忍的失败不算 run 终态，
    /// 但 journal 上限与它无关，到了就按配置停。
    pub(super) fn fail(
        &mut self,
        id: &str,
        attempt: u32,
        error: RunError,
    ) -> Result<Value, NodeError> {
        self.log.append(
            EventKind::NodeFailed(NodeFailed {
                node: id.to_string(),
                attempt,
                error: error.clone(),
            }),
            self.epoch_ms,
        )?;
        self.log.commit()?;
        match self.log.boundary(self.epoch_ms)? {
            Boundary::Continue | Boundary::Compacted { .. } => {}
            Boundary::Paused(hit) => {
                self.pause_at_limit(hit)?;
                return Err(NodeError::Paused);
            }
            Boundary::Failed(hit) => return Err(NodeError::Halted(limit_error(hit))),
        }
        Err(NodeError::Run(error))
    }

    /// 上限暂停：run 级事件，没有具体节点；计数原样来自 store。
    fn pause_at_limit(&mut self, hit: LimitHit) -> Result<(), NodeError> {
        self.log.append(
            EventKind::RunPaused(RunPaused {
                reason: PauseReason::JournalLimit,
                node: None,
                wait_id: None,
                form: None,
                deadline_ms: None,
                signal: None,
                child_run: None,
                child_wait_id: None,
                journal_limit: Some(hit),
            }),
            self.epoch_ms,
        )?;
        self.log.commit()?;
        Ok(())
    }
}

/// `run.failed` 的 error：客户端只看 detail 也能知道是哪个阈值先到。
fn limit_error(hit: LimitHit) -> RunError {
    RunError {
        class: "limit".into(),
        detail: format!(
            "journal 达到上限：events={}，bytes={}，cause={}",
            hit.events,
            hit.bytes,
            hit.cause.as_str()
        ),
    }
}

/// 操作员 compact 并继续：`flow.runs.compact` 落到这里。
///
/// 只服务 `paused(journal_limit)`。compact 用的是当前投影；成功后先写
/// `run.resumed` 再 drive——`enter_running` 不会自动放行 `journal_limit`，
/// 所以重启或普通 drive 不会绕过操作员。
///
/// 暂停现场在子 run 里时（父 run 只是转发子暂停），先 compact 子 run 的
/// journal 再驱动它，父 run 随 `advance_child` 恢复。
pub fn compact_journal<R: CapabilityRouter>(
    log: &mut RunLog,
    doc: &FlowDoc,
    plan: &Plan,
    router: &mut R,
    env: &mut Drive<'_>,
) -> Result<RunView, EngineError> {
    require_journal_limit(log.view())?;
    let view = log.view().clone();
    if let Some(child_run) = view.child_run.clone() {
        compact_child(
            log,
            doc,
            router,
            env,
            &child_run,
            view.pause_node.as_deref().unwrap_or_default(),
        )?;
    } else {
        compact_self(log, env.epoch_ms)?;
        log.append(EventKind::RunResumed, env.epoch_ms)?;
        log.commit()?;
    }
    drive(log, doc, plan, router, env)
}

/// compact 一条 run 的 journal；`from > to` 说明没有可删的事件（已经到底）。
fn compact_self(log: &mut RunLog, epoch_ms: u64) -> Result<(), EngineError> {
    let (from, to) = log.compact(epoch_ms)?;
    if from > to {
        return Err(EngineError::Rejected(RunError {
            class: "journal_limit".into(),
            detail: "journal 已经 compact 到底，没有可删的事件".into(),
        }));
    }
    Ok(())
}

/// 父 run 暂停在子 run 的 journal 上限上：把子 run compact 完再继续。
fn compact_child<R: CapabilityRouter>(
    parent: &mut RunLog,
    doc: &FlowDoc,
    router: &mut R,
    env: &mut Drive<'_>,
    child_run: &str,
    parent_event: &str,
) -> Result<(), EngineError> {
    let (child_doc, child_plan) = child_document(doc, parent_event, env.catalog)?;
    let store = parent.store().clone();
    let mut child_log = RunLog::open(&store, child_run)?;
    require_journal_limit(child_log.view())?;
    compact_self(&mut child_log, env.epoch_ms)?;
    child_log.append(EventKind::RunResumed, env.epoch_ms)?;
    child_log.commit()?;
    let mut child_env = env.child();
    drive(
        &mut child_log,
        &child_doc,
        &child_plan,
        router,
        &mut child_env,
    )?;
    Ok(())
}

/// 只有 `paused(journal_limit)` 能 compact；其它状态是控制动作冲突。
fn require_journal_limit(view: &RunView) -> Result<(), EngineError> {
    if view.status == RunStatus::Paused && view.pause_reason == Some(PauseReason::JournalLimit) {
        return Ok(());
    }
    Err(EngineError::Rejected(RunError {
        class: "journal_limit".into(),
        detail: format!(
            "run {} 不在 paused(journal_limit)（status: {:?}），没有可 compact 的 journal",
            view.run_id, view.status
        ),
    }))
}
