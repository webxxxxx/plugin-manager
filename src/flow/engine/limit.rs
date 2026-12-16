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
    child_document, child_pause_event, child_pause_of, drive, prepare, resolved_bindings,
    write_child_pause, CapabilityRouter, Drive, Engine, EngineError, Executor, NodeError,
};
use crate::flow::compile::Plan;
use crate::flow::doc::FlowDoc;
use crate::flow::event::{EventKind, NodeFailed, NodeSucceeded, RunPaused};
use crate::flow::journal::{Boundary, Error as JournalError, LimitHit};
use crate::flow::run::{PauseReason, RunError, RunStatus, RunView};
use crate::flow::runlog::{LogError, RunLog};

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
            display: None,
            deadline_ms: None,
            signal: None,
            signal_schema: None,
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
    let store = log.store().clone();
    let (child_doc, child_plan) = child_document(
        &store,
        doc,
        view.pause_node.as_deref().unwrap_or_default(),
        &child_run,
        env.catalog,
    )?;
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

/// 子 run 的 journal 读不回：父 run 从「等在 child 上」转成
/// `paused(interrupted)`，child_run 清空、children 绑定保留。
///
/// 需要先 `run.resumed`（`run.paused` 只能从 running 进入），这一步同时把
/// 「父节点 attempt + child run」记进 `RunView.children`；`recover` 因此拒绝
/// `retry`，只允许 `fail` / `success` 裁决（ADR-0055 §6）。
fn limit_pause_missing_child(
    log: &mut RunLog,
    parent_event: &str,
    epoch_ms: u64,
) -> Result<(), EngineError> {
    log.append(EventKind::RunResumed, epoch_ms)
        .map_err(EngineError::Log)?;
    log.commit().map_err(EngineError::Log)?;
    log.append(
        EventKind::RunPaused(RunPaused {
            reason: PauseReason::Interrupted,
            node: Some(parent_event.to_string()),
            wait_id: None,
            form: None,
            display: None,
            deadline_ms: None,
            signal: None,
            signal_schema: None,
            child_run: None,
            child_wait_id: None,
            journal_limit: None,
        }),
        epoch_ms,
    )?;
    log.commit()?;
    Ok(())
}
/// 打开子 run，驱动到终态或下一次暂停；终态时父 run 补 `run.resumed`。
pub(super) fn advance_child_or_interrupt<R: CapabilityRouter>(
    log: &mut RunLog,
    doc: &FlowDoc,
    router: &mut R,
    env: &mut Drive<'_>,
) -> Result<bool, EngineError> {
    let view = log.view().clone();
    let child_run = view
        .child_run
        .clone()
        .ok_or_else(|| EngineError::Invalid("父 run 没有 child_run".into()))?;
    let parent_event = view
        .pause_node
        .clone()
        .ok_or_else(|| EngineError::Invalid("父子暂停没有 node".into()))?;
    let store = log.store().clone();
    let (child_doc, child_plan) =
        child_document(&store, doc, &parent_event, &child_run, env.catalog)?;
    // 只打开一次：journal 读不回（clear/误删）时按 ADR-0055 落
    // `paused(interrupted)`，并保留 children 绑定；已绑定 child 的 step
    // 不允许再 retry（见 `recover`）。
    let mut child_log = match RunLog::open(&store, &child_run) {
        Ok(log) => log,
        Err(LogError::Journal(JournalError::NotFound(_))) => {
            limit_pause_missing_child(log, &parent_event, env.clock.now_ms())?;
            return Ok(false);
        }
        Err(error) => return Err(EngineError::Log(error)),
    };
    let child_view = {
        let mut child_env = env.child();
        drive(
            &mut child_log,
            &child_doc,
            &child_plan,
            router,
            &mut child_env,
        )?
    };
    if child_view.is_terminal() {
        log.append(EventKind::RunResumed, env.clock.now_ms())?;
        log.commit()?;
        return Ok(true);
    }
    let info = child_pause_of(&child_run, &child_view)?;
    let paused = child_pause_event(&parent_event, &info);
    let unchanged = view.pause_reason == Some(paused.reason)
        && view.child_wait_id == paused.child_wait_id
        && view.form == paused.form
        && view.deadline_ms == paused.deadline_ms
        && view.signal == paused.signal
        && view.wait_id == paused.wait_id
        // 子 run 再次超限时计数会变：漏比 journal_limit 会让父视图一直显示
        // 旧的 events/bytes（#800 review）。
        && view.journal_limit == paused.journal_limit;
    if unchanged {
        return Ok(false);
    }
    // 子暂停信息变了（例如提交后进入下一次等待）：先 resume 清旧令牌，再
    // 以新令牌 pause；中间没有派发。
    let now = env.clock.now_ms();
    log.append(EventKind::RunResumed, now)?;
    write_child_pause(log, paused, now)?;
    Ok(false)
}
