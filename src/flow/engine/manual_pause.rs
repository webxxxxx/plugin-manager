//! 操作员暂停（`paused(manual)`）的写入（#882）。
//!
//! 抽成独立模块是因为 `engine/mod.rs` 有 700 行生产行预算；这里只放两件事：
//! 写一次 `run.paused`，以及决定这次暂停记哪个节点。

use crate::flow::compile::Plan;
use crate::flow::doc::FlowDoc;
use crate::flow::event::{EventKind, RunPaused};
use crate::flow::run::{PauseReason, RunStatus, RunView};
use crate::flow::runlog::{LogError, RunLog};

/// 操作员暂停的 `run.paused`：记下派发边界上的节点，界面才有「暂停在哪」。
///
/// 事件只写一次：`run.paused` 只能从 `running` 转移过来，所以不在运行态时
/// 直接返回；重复进入 `drive` 不会重复记暂停（写两次是状态机错误）。
pub(super) fn append(
    log: &mut RunLog,
    epoch_ms: u64,
    node: Option<String>,
) -> Result<(), LogError> {
    if log.view().status != RunStatus::Running {
        return Ok(());
    }
    log.append(
        EventKind::RunPaused(RunPaused {
            reason: PauseReason::Manual,
            node,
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

/// 还没派发任何节点就暂停时的暂停节点：入口（没声明 capability 的文档退回
/// 编译出的根节点）。已经派发过的边界由各自的调用点记，不在这里猜。
pub(super) fn entry_node(doc: &FlowDoc, plan: &Plan, view: &RunView) -> Option<String> {
    if !view.nodes.is_empty() {
        return None;
    }
    doc.interface
        .capability
        .as_ref()
        .map(|entry| entry.entry.clone())
        .or_else(|| plan.roots.first().cloned())
}
