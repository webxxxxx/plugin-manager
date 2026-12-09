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

use super::execute::execute;
use super::{
    child_document, drive, prepare, resolved_bindings, CapabilityRouter, Drive, Engine,
    EngineError, Executor, NodeError,
};
use crate::flow::compile::Plan;
use crate::flow::doc::FlowDoc;
use crate::flow::event::{EventKind, NodeFailed, NodeSucceeded, RunPaused};
use crate::flow::journal::{Boundary, Error as JournalError, LimitHit};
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
        let now = self.clock.now_ms();
        self.log.append(
            EventKind::NodeSucceeded(NodeSucceeded {
                node: id.to_string(),
                attempt,
                output: Some(output),
                blob: None,
                preview: None,
                cached,
            }),
            now,
        )?;
        match self.log.boundary(now)? {
            Boundary::Continue | Boundary::Compacted { .. } => Ok(()),
            Boundary::Paused(hit) => {
                pause_at_limit(self.log, now, hit)?;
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
        let now = self.clock.now_ms();
        self.log.append(
            EventKind::NodeFailed(NodeFailed {
                node: id.to_string(),
                attempt,
                error: error.clone(),
            }),
            now,
        )?;
        self.log.commit()?;
        match self.log.boundary(now)? {
            Boundary::Continue | Boundary::Compacted { .. } => {}
            Boundary::Paused(hit) => {
                pause_at_limit(self.log, now, hit)?;
                return Err(NodeError::Paused);
            }
            Boundary::Failed(hit) => return Err(NodeError::Halted(limit_error(hit))),
        }
        Err(NodeError::Run(error))
    }
}

/// 包装节点（region / recursion / subflow）的结算入口。
///
/// 它们不经过 [`Executor`] 的派发路径，但同样是 journal 里的一次节点结算：
/// 写 `node.succeeded` / `node.failed` 之后必须过同一个安全边界，否则「正好是
/// 这次结算越线」时 run 会带着超限的 journal 继续，甚至成功（#800 review）。
impl<R: CapabilityRouter> Engine<'_, R> {
    /// 只追加包装节点的 `node.succeeded` 并 commit，不判定安全边界。
    ///
    /// 迭代构造的边界要拆成「结算 → prune → 过边界」三步（#816 review）：先让
    /// 构造在 journal 里落定，再释放 item 输出，最后过 journal 上限边界。这样
    /// prune 永远发生在构造已结算之后，崩溃重放会直接 seed 已结算的包装节点，
    /// 不会把已释放的 item 读回 Null（ADR-0055「不静默 null」）；而暂停现场仍
    /// 包含 prune 事件，compact 恢复不会漏 prune。
    pub(super) fn record_success(
        &mut self,
        id: &str,
        attempt: u32,
        output: Value,
    ) -> Result<(), NodeError> {
        let event = self.event_id(id);
        self.log.append(
            EventKind::NodeSucceeded(NodeSucceeded {
                node: event,
                attempt,
                output: Some(output),
                blob: None,
                preview: None,
                cached: false,
            }),
            self.clock.now_ms(),
        )?;
        self.log.commit()?;
        Ok(())
    }

    /// 包装节点结算并过安全边界；不需要在两者之间做 prune 的路径用它。
    pub(super) fn succeed_node(
        &mut self,
        id: &str,
        attempt: u32,
        output: Value,
    ) -> Result<(), NodeError> {
        self.record_success(id, attempt, output)?;
        self.settle_boundary()
    }

    pub(super) fn fail_node(
        &mut self,
        id: &str,
        attempt: u32,
        error: RunError,
    ) -> Result<(), NodeError> {
        let event = self.event_id(id);
        self.log.append(
            EventKind::NodeFailed(NodeFailed {
                node: event,
                attempt,
                error,
            }),
            self.clock.now_ms(),
        )?;
        self.log.commit()?;
        self.settle_boundary()
    }

    /// 结算后的安全边界；与 `Executor::{succeed,fail}` 同一处理。
    pub(super) fn settle_boundary(&mut self) -> Result<(), NodeError> {
        match self.log.boundary(self.clock.now_ms())? {
            Boundary::Continue | Boundary::Compacted { .. } => Ok(()),
            Boundary::Paused(hit) => {
                pause_at_limit(self.log, self.clock.now_ms(), hit)?;
                Err(NodeError::Paused)
            }
            Boundary::Failed(hit) => Err(NodeError::Halted(limit_error(hit))),
        }
    }
}

/// 上限暂停：run 级事件，没有具体节点；计数原样来自 store。
fn pause_at_limit(log: &mut RunLog, epoch_ms: u64, hit: LimitHit) -> Result<(), NodeError> {
    log.append(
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
        epoch_ms,
    )?;
    log.commit()?;
    Ok(())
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
/// 只服务 `paused(journal_limit)`。暂停现场在子 run 里时先递归到最深层：孙
/// run 的 journal 才是超限的那一份，只压一层的话父 compact 完子 run 会立刻又
/// 停在同一个孙 run 上（#800 review）。压完最深层后逐层 compact 本层（转发
/// 暂停的 run 自己的 journal 也可能已到上限）、逐层 `drive`，父 run 随
/// `advance_child` 恢复。
pub fn compact_journal<R: CapabilityRouter>(
    log: &mut RunLog,
    doc: &FlowDoc,
    plan: &Plan,
    router: &mut R,
    env: &mut Drive<'_>,
) -> Result<RunView, EngineError> {
    require_journal_limit(log.view())?;
    let view = log.view().clone();
    let Some(child_run) = view.child_run.clone() else {
        let now = env.clock.now_ms();
        log.compact(now)?;
        log.append(EventKind::RunResumed, now)?;
        log.commit()?;
        // 不重走 `enter_running`：region/recursion 的包装节点还停在 started，
        // 那是暂停的落点不是崩溃现场；`running` 分流会补写
        // paused(interrupted)+resumed，小上限下立刻再触顶（#800 review）。
        return resume_after_compact(log, doc, plan, router, env);
    };
    let (child_doc, child_plan) = child_document(
        doc,
        view.pause_node.as_deref().unwrap_or_default(),
        env.catalog,
    )?;
    let store = log.store().clone();
    let mut child_log = RunLog::open(&store, &child_run)?;
    let mut child_env = env.child();
    compact_journal(
        &mut child_log,
        &child_doc,
        &child_plan,
        router,
        &mut child_env,
    )?;
    // 本层只是转发子 run 的暂停，自己的 journal 也可能已经到上限；一并压掉，
    // 再交给 `advance_child` 驱动子 run（暂停态由它自己补 `run.resumed`）。
    log.compact(env.clock.now_ms())?;
    drive(log, doc, plan, router, env)
}

/// compact 之后从暂停处继续：重算绑定/计划后直接推进，不做 `running` 的
/// 崩溃分流（调用处已写 `run.resumed`，见 [`compact_journal`]）。
fn resume_after_compact<R: CapabilityRouter>(
    log: &mut RunLog,
    doc: &FlowDoc,
    plan: &Plan,
    router: &mut R,
    env: &mut Drive<'_>,
) -> Result<RunView, EngineError> {
    let resolved = resolved_bindings(log, doc, router)?;
    let prepared = prepare(doc, &resolved, env.catalog)?;
    execute(log, doc, plan, router, env, resolved, prepared)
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

/// 父 run 暂停在子 run 上时的推进入口。
///
/// 子 run 的 journal 读不回来（`flow.runs.clear` 删掉了已经终态的子 run，父 run
/// 还没结算 subflow 节点，或运维误删）：不能再接上子 run，也不能把「读不到」
/// 当成「子 run 还在」。按 ADR-0055「读不回 child」落 `paused(interrupted)`，
/// 由操作员 `flow.runs.recover` 裁决；`retry` 会开新 attempt / 新 child，旧
/// child 的数据已经不在了。child journal 仍在时走普通的 [`advance_child`]。
///
/// 只把 `NotFound` 归到这里；其它 journal 读取错误仍然 fail closed（基础设施
/// 错误不能被伪装成可裁决的暂停）。
pub(super) fn advance_child<R: CapabilityRouter>(
    log: &mut RunLog,
    doc: &FlowDoc,
    router: &mut R,
    env: &mut Drive<'_>,
) -> Result<bool, EngineError> {
    let Some(child_run) = log.view().child_run.clone() else {
        return super::advance_child(log, doc, router, env);
    };
    if !matches!(log.store().read(&child_run), Err(JournalError::NotFound(_))) {
        return super::advance_child(log, doc, router, env);
    }
    let node = log
        .view()
        .pause_node
        .clone()
        .ok_or_else(|| EngineError::Invalid("父 run 暂停没有 node".into()))?;
    let now = env.clock.now_ms();
    log.append(EventKind::RunResumed, now)
        .map_err(EngineError::Log)?;
    log.commit().map_err(EngineError::Log)?;
    log.append(
        EventKind::RunPaused(RunPaused {
            reason: PauseReason::Interrupted,
            node: Some(node),
            wait_id: None,
            form: None,
            deadline_ms: None,
            signal: None,
            child_run: None,
            child_wait_id: None,
            journal_limit: None,
        }),
        now,
    )?;
    log.commit()?;
    Ok(false)
}
