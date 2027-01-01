//! 重启/恢复时的中断分流（#820）：哪些 in-flight 节点能自动重派发、哪些要等
//! 操作员，以及 `Started` 的 subflow 节点在 child run 还活着时的 reattach。
//!
//! ADR-0055 §5：subflow 节点已派发、child 还活着 → reattach（父 run 记住同一
//! child，child 终态后按 reply 结算）；child 读不回才落 `paused(interrupted)`
//! 等操作员。判定放在这里，执行（复用 child）在 `exec_subflow`。

use std::collections::{BTreeMap, BTreeSet};

use crate::flow::binding::ResolvedBinding;
use crate::flow::doc::{FlowDoc, Node};
use crate::flow::event::{EventKind, RunBound, RunParked, RunPaused};
use crate::flow::journal::JournalStore;
use crate::flow::run::{NodeState, PauseReason, RunStatus, RunView};
use crate::flow::runlog::RunLog;
use crate::flow::work::activity_creation_key;

use super::subflow::reattached_child;
use super::{
    find_node, human_timeout, logical_node_id, manual_pause, wait_wake, Drive, EngineError,
    NodePlan, Pause, Prepared,
};

/// 把 `queued` / `paused` / `running` 收口到 `running`；返回 `false` 表示
/// 本次没有可执行进展（仍在暂停或已取消）。
pub(super) fn enter_running(
    log: &mut RunLog,
    doc: &FlowDoc,
    prepared: &Prepared,
    resolved: &BTreeMap<String, ResolvedBinding>,
    env: &mut Drive<'_>,
) -> Result<bool, EngineError> {
    match log.view().status {
        RunStatus::Queued => {
            if log.view().bindings.is_none() {
                log.append(
                    EventKind::RunBound(RunBound {
                        bindings: resolved.clone(),
                    }),
                    env.clock.now_ms(),
                )?;
            }
            log.append(EventKind::RunStarted, env.clock.now_ms())?;
            log.commit()?;
            Ok(true)
        }
        RunStatus::Running => {
            if let Some(activity) = in_flight_activity(log.view(), prepared) {
                let node = activity.clone();
                let generation = log
                    .view()
                    .nodes
                    .get(&node)
                    .map(|node| node.attempts)
                    .unwrap_or(0);
                let key =
                    activity_creation_key(&log.view().run_id, logical_node_id(&node), generation);
                if let Some(work_unit_id) = log.work().creation_index.get(&key).cloned() {
                    if !log.work().work_unit_ready(&work_unit_id) {
                        log.append(
                            EventKind::RunParked(RunParked { node, work_unit_id }),
                            env.clock.now_ms(),
                        )?;
                        log.commit()?;
                        return Ok(false);
                    }
                }
                // WorkUnit 还没创建（崩溃在 node.started 与 workunit.opened 之间）
                // 或已有可结算结果：让 execute 到 activity 节点上补建/结算，不能
                // 走旧 paused(interrupted) 的 in-flight 裁决。
                return Ok(true);
            }
            if in_flight(log.view()).is_empty() {
                // 进程可能死在两次派发之间：没有未知副作用，直接继续。
                return Ok(true);
            }
            let store = log.store().clone();
            let run_id = log.view().run_id.clone();
            let unsafe_node = first_unsafe_in_flight(log.view(), doc, prepared, &store, &run_id);
            log.append(
                EventKind::RunPaused(RunPaused {
                    reason: PauseReason::Interrupted,
                    node: unsafe_node.clone(),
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
                env.clock.now_ms(),
            )?;
            if unsafe_node.is_some() {
                log.commit()?;
                return Ok(false);
            }
            // in-flight 全是只读/幂等写/human/wait，或 subflow 的 child run 还在
            // （reattach）：记一次中断后自动重派发/接上同一 child。
            log.append(EventKind::RunResumed, env.clock.now_ms())?;
            log.commit()?;
            Ok(true)
        }
        RunStatus::Parked => {
            if !log
                .work()
                .parked_ready(log.view().parked_work_unit_id.as_deref())
            {
                return Ok(false);
            }
            log.append(EventKind::RunResumed, env.clock.now_ms())?;
            log.commit()?;
            Ok(true)
        }
        RunStatus::Paused => {
            if paused_node_is_settled(log.view()) {
                log.append(EventKind::RunResumed, env.clock.now_ms())?;
                log.commit()?;
                return Ok(true);
            }
            match log.view().pause_reason {
                Some(PauseReason::Interrupted) => {
                    let store = log.store().clone();
                    let run_id = log.view().run_id.clone();
                    if unsafe_in_flight(log.view(), doc, prepared, &store, &run_id) {
                        return Ok(false);
                    }
                    log.append(EventKind::RunResumed, env.clock.now_ms())?;
                    log.commit()?;
                    Ok(true)
                }
                Some(PauseReason::Gate) => Ok(false),
                // 操作员暂停：令牌还在就保持暂停；`flow.runs.continue` 清掉
                // 令牌后写 `run.resumed`，从暂停处继续派发，不重跑已完成节点。
                Some(PauseReason::Manual) => {
                    if env.pause.as_ref().is_some_and(Pause::is_paused) {
                        return Ok(false);
                    }
                    log.append(EventKind::RunResumed, env.clock.now_ms())?;
                    log.commit()?;
                    Ok(true)
                }
                Some(PauseReason::WaitInput) => {
                    let progressed = human_timeout(log, doc, env, env.clock.now_ms())?;
                    if progressed && log.view().status == RunStatus::Paused {
                        log.append(EventKind::RunResumed, env.clock.now_ms())?;
                        log.commit()?;
                    }
                    Ok(progressed)
                }
                Some(PauseReason::Wait) => {
                    // 操作员在定时等待期间点了暂停（#870）：先收掉等待，再落
                    // paused(manual)，之后只有 continue 能放行。
                    if env.pause.as_ref().is_some_and(Pause::is_paused) {
                        // 定时等待期间被手动暂停：暂停节点就是等着的那个节点（#882）。
                        // 必须先在 append 之前取出来：`run.resumed` 会立刻投影并
                        // `clear_pause`，之后 `pause_node` 恒为 `None`（#886）。
                        let waiting = log.view().pause_node.clone();
                        log.append(EventKind::RunResumed, env.clock.now_ms())?;
                        manual_pause::append(log, env.clock.now_ms(), waiting)?;
                        return Ok(false);
                    }
                    let progressed = wait_wake(log, doc, env, env.clock.now_ms())?;
                    if progressed && log.view().status == RunStatus::Paused {
                        log.append(EventKind::RunResumed, env.clock.now_ms())?;
                        log.commit()?;
                    }
                    Ok(progressed)
                }
                // journal 上限暂停只由 `flow.runs.compact`（或 continue 的
                // compact+continue）恢复：compact 成功后先写 `run.resumed` 再
                // drive。这里绝不自动放行，否则重启/普通 drive 会绕过操作员，
                // 变成「跑一个节点再暂停」的空转。
                Some(PauseReason::JournalLimit) => Ok(false),
                None => Err(EngineError::Invalid(
                    "run 在 paused 状态却没有 pause_reason".into(),
                )),
            }
        }
        RunStatus::Succeeded | RunStatus::Failed | RunStatus::Cancelled => Ok(false),
    }
}

fn paused_node_is_settled(view: &RunView) -> bool {
    // 只有 human / wait 的暂停会因为节点结算而继续；interrupted 的 pause_node
    // 只是给 UI 的落点，不能拿它判断「可以恢复」。
    if !matches!(
        view.pause_reason,
        Some(PauseReason::WaitInput | PauseReason::Wait)
    ) {
        return false;
    }
    view.pause_node.as_ref().is_some_and(|node| {
        view.nodes
            .get(node)
            .is_some_and(|node| node.state != NodeState::Started)
    })
}

fn in_flight(view: &RunView) -> Vec<&String> {
    view.nodes
        .iter()
        .filter(|(_, node)| node.state == NodeState::Started)
        .map(|(id, _)| id)
        .collect()
}

fn in_flight_activity<'a>(view: &'a RunView, prepared: &Prepared) -> Option<&'a String> {
    in_flight(view).into_iter().find(|id| {
        matches!(
            prepared.get(logical_node_id(id)),
            Some(NodePlan::Activity { .. })
        )
    })
}

/// in-flight 里有没有不能自动重派发的节点。
fn unsafe_in_flight(
    view: &RunView,
    doc: &FlowDoc,
    prepared: &Prepared,
    store: &JournalStore,
    parent_run: &str,
) -> bool {
    first_unsafe_in_flight(view, doc, prepared, store, parent_run).is_some()
}

/// 第一个不能自动重派发的 in-flight 节点；暂停事件用它给 UI 一个落点。
fn first_unsafe_in_flight(
    view: &RunView,
    doc: &FlowDoc,
    prepared: &Prepared,
    store: &JournalStore,
    parent_run: &str,
) -> Option<String> {
    in_flight(view)
        .into_iter()
        .find(|id| {
            // recursion body 的节点事件带帧前缀（`<prefix>/<id>`）；判断必须按
            // 去掉前缀后的逻辑 id 找 prepare/文档，否则非幂等写会漏检。
            let logical = logical_node_id(id);
            match prepared.get(logical) {
                Some(NodePlan::Task { binding, .. }) => !binding.retry_safe(),
                Some(NodePlan::Value | NodePlan::Human | NodePlan::Wait) => false,
                // activity 由 drive 的 work 状态分支处理，不走旧 interrupted。
                Some(NodePlan::Activity { .. }) => false,
                None => match find_node(doc, logical) {
                    // 子流的 child run 还在就 reattach：parent 不必等操作员，
                    // `exec_subflow` 会按同一 id 复用；读不回才算不安全。
                    Some(Node::Subflow(subflow)) => {
                        let attempt = view.nodes.get(*id).map(|node| node.attempts).unwrap_or(0);
                        reattached_child(store, parent_run, id, attempt, &subflow.flow).is_none()
                    }
                    // 区域/递归本身幂等，body 里不安全的 started 节点会各自出现
                    // 在 in-flight 里。
                    Some(Node::Region(_) | Node::Recursion(_)) => false,
                    _ => true,
                },
            }
        })
        .cloned()
}

/// 顶层图里从 `node` 沿出边可达的节点（含自身，自环忽略）。
pub(crate) fn downstream_nodes(doc: &FlowDoc, node: &str) -> Vec<String> {
    let mut adjacency: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for edge in &doc.graph.edges {
        if edge.from == edge.to {
            continue;
        }
        adjacency
            .entry(edge.from.as_str())
            .or_default()
            .push(edge.to.as_str());
    }
    let mut seen = BTreeSet::new();
    let mut pending = vec![node.to_string()];
    while let Some(current) = pending.pop() {
        if !seen.insert(current.clone()) {
            continue;
        }
        if let Some(next) = adjacency.get(current.as_str()) {
            for id in next {
                if !seen.contains(*id) {
                    pending.push((*id).to_string());
                }
            }
        }
    }
    seen.into_iter().collect()
}
