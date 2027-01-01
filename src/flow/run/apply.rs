//! run 视图的事件投影与状态机（从 `flow/run.rs` 拆出，文件预算见 #239）。

use crate::flow::event::{
    Event, EventKind, MailboxEvent, RecoveryAction, MAILBOX_CAPACITY, SCHEMA,
};
use crate::flow::work::{AttemptOutcome, WorkUnitState};

use super::projection::kind_name;
use super::{
    ChildRef, NodeState, NodeView, PauseReason, ProjectionError, RunError, RunStatus, RunView,
};
/// 追加一条事件到已有视图；状态机不接受的转移返回 [`ProjectionError`]。
pub fn apply(view: &mut RunView, event: &Event) -> Result<(), ProjectionError> {
    if event.v != SCHEMA {
        return Err(ProjectionError::Schema { found: event.v });
    }
    if event.run_id != view.run_id {
        return Err(ProjectionError::RunMismatch {
            expected: view.run_id.clone(),
            found: event.run_id.clone(),
        });
    }
    let expected = view.last_seq + 1;
    if event.seq != expected {
        return Err(ProjectionError::SeqGap {
            expected,
            found: event.seq,
        });
    }
    if view.is_terminal() && !allowed_after_terminal(&event.kind) {
        return Err(ProjectionError::Unexpected {
            status: view.status,
            event: kind_name(&event.kind),
        });
    }

    match &event.kind {
        EventKind::RunQueued(_) => {
            return Err(ProjectionError::Unexpected {
                status: view.status,
                event: "run.queued",
            })
        }
        EventKind::RunStarted => {
            transition(view, RunStatus::Queued, RunStatus::Running, "run.started")?;
            view.started_at = Some(event.at.clone());
        }
        EventKind::RunBound(bound) => {
            if view.status != RunStatus::Queued {
                return Err(ProjectionError::Unexpected {
                    status: view.status,
                    event: "run.bound",
                });
            }
            if view.bindings.is_some() {
                return Err(ProjectionError::Unexpected {
                    status: view.status,
                    event: "run.bound",
                });
            }
            view.bindings = Some(bound.bindings.clone());
        }
        EventKind::RunPaused(paused) => {
            transition(view, RunStatus::Running, RunStatus::Paused, "run.paused")?;
            view.pause_reason = Some(paused.reason);
            view.pause_node = paused.node.clone();
            view.wait_id = paused.wait_id.clone();
            view.form = paused.form.clone();
            view.display = paused.display.clone();
            view.signal_schema = paused.signal_schema.clone();
            view.deadline_ms = paused.deadline_ms;
            view.signal = paused.signal.clone();
            view.child_run = paused.child_run.clone();
            view.child_wait_id = paused.child_wait_id.clone();
            view.journal_limit = paused.journal_limit;
        }
        EventKind::RunParked(parked) => {
            transition(view, RunStatus::Running, RunStatus::Parked, "run.parked")?;
            view.parked_node = Some(parked.node.clone());
            view.parked_work_unit_id = Some(parked.work_unit_id.clone());
        }
        EventKind::RunResumed => {
            if !matches!(view.status, RunStatus::Paused | RunStatus::Parked) {
                return Err(ProjectionError::Unexpected {
                    status: view.status,
                    event: "run.resumed",
                });
            }
            view.status = RunStatus::Running;
            // gate 的批准靠暂停状态推导：一次批准只放行该节点的首次派发。
            if view.pause_reason == Some(PauseReason::Gate) {
                if let Some(node) = view.pause_node.clone() {
                    view.approved.insert(node);
                }
            }
            if let Some(wait_id) = view.wait_id.clone() {
                view.closed_waits.insert(wait_id);
            }
            // 父 run 从子 run 暂停里续跑：记下父节点 attempt 与 child run，
            // 重跑父图时复用同一条 child，不按新 attempt 另开一条。
            if let (Some(child), Some(node)) = (view.child_run.clone(), view.pause_node.clone()) {
                if let Some(entry) = view.nodes.get(&node) {
                    if entry.state == NodeState::Started {
                        view.children.insert(
                            node,
                            ChildRef {
                                attempt: entry.attempts,
                                run_id: child,
                            },
                        );
                    }
                }
            }
            clear_pause(view);
        }
        EventKind::RunRetried(retried) => {
            transition(view, RunStatus::Failed, RunStatus::Running, "run.retried")?;
            view.error = None;
            view.finished_at = None;
            clear_pause(view);
            for id in &retried.nodes {
                if let Some(node) = view.nodes.get_mut(id) {
                    node.state = NodeState::Pending;
                    node.started_at = None;
                    node.finished_at = None;
                    node.output = None;
                    node.blob = None;
                    node.preview = None;
                    node.pruned = false;
                    node.error = None;
                }
            }
        }
        EventKind::RunSucceeded(succeeded) => {
            transition(
                view,
                RunStatus::Running,
                RunStatus::Succeeded,
                "run.succeeded",
            )?;
            ensure_no_in_flight(view)?;
            view.output = succeeded.output.clone();
            view.blob = succeeded.blob.clone();
            view.preview = succeeded.preview.clone();
            view.partial = succeeded.partial;
            view.finished_at = Some(event.at.clone());
        }
        EventKind::RunFailed(failed) => {
            // `Queued` 也合法：run 起点解析绑定失败时，run 还没 started 就已经
            // 判死（控制面不写出错的事件，而是落一条明确的终态）。
            if !matches!(
                view.status,
                RunStatus::Queued | RunStatus::Running | RunStatus::Paused | RunStatus::Parked
            ) {
                return Err(ProjectionError::Unexpected {
                    status: view.status,
                    event: "run.failed",
                });
            }
            ensure_no_in_flight(view)?;
            view.status = RunStatus::Failed;
            view.error = Some(failed.error.clone());
            view.finished_at = Some(event.at.clone());
            close_wait(view);
            clear_pause(view);
        }
        EventKind::RunCancelled(cancelled) => {
            if view.is_terminal() {
                return Err(ProjectionError::Unexpected {
                    status: view.status,
                    event: "run.cancelled",
                });
            }
            // 取消是即时终态：还没结算的 started 节点在投影里统一记 cancelled，
            // 不再要求调用方先逐个写 node.* 事件（P3 的取消语义）。
            for node in view.nodes.values_mut() {
                if node.state == NodeState::Started {
                    node.state = NodeState::Cancelled;
                    node.finished_at = Some(event.at.clone());
                }
            }
            close_wait(view);
            clear_pause(view);
            view.status = RunStatus::Cancelled;
            if let Some(reason) = &cancelled.reason {
                view.error = Some(RunError {
                    class: "cancelled".into(),
                    detail: reason.clone(),
                });
            }
        }
        EventKind::NodeStarted(started) => {
            require_running(view, "node.started")?;
            let previous = view.nodes.get(&started.node);
            let attempts = previous.map(|node| node.attempts).unwrap_or(0);
            // 节点可以在落终态之后再次开始：region 的 map/loop 每轮都会重跑
            // body 节点，attempt 继续递增；重试仍然要求 attempt == 已派发次数+1。
            if started.attempt != attempts + 1 {
                return Err(ProjectionError::Node {
                    node: started.node.clone(),
                    event: "node.started",
                    detail: format!("attempt 应为 {}，收到 {}", attempts + 1, started.attempt),
                });
            }
            view.nodes.insert(
                started.node.clone(),
                NodeView {
                    state: NodeState::Started,
                    attempts: started.attempt,
                    started_at: Some(event.at.clone()),
                    finished_at: None,
                    input: started.input.clone(),
                    input_blob: started.input_blob.clone(),
                    input_preview: started.input_preview.clone(),
                    frame: started.frame.clone(),
                    frame_blob: started.frame_blob.clone(),
                    frame_preview: started.frame_preview.clone(),
                    output: None,
                    blob: None,
                    preview: None,
                    truncated: false,
                    pruned: false,
                    error: None,
                },
            );
            view.children.remove(&started.node);
        }
        EventKind::NodeAttemptFailed(failed) => {
            require_running(view, "node.attempt_failed")?;
            let node = running_node(view, &failed.node, "node.attempt_failed")?;
            if node.attempts != failed.attempt {
                return Err(ProjectionError::Node {
                    node: failed.node.clone(),
                    event: "node.attempt_failed",
                    detail: format!("attempt 应为 {}，收到 {}", node.attempts, failed.attempt),
                });
            }
            node.error = Some(failed.error.clone());
        }
        EventKind::NodeSucceeded(succeeded) => {
            require_settling(view, &succeeded.node, "node.succeeded")?;
            {
                let node = running_node(view, &succeeded.node, "node.succeeded")?;
                if node.attempts != succeeded.attempt {
                    return Err(ProjectionError::Node {
                        node: succeeded.node.clone(),
                        event: "node.succeeded",
                        detail: format!(
                            "attempt 应为 {}，收到 {}",
                            node.attempts, succeeded.attempt
                        ),
                    });
                }
                node.state = NodeState::Succeeded;
                node.finished_at = Some(event.at.clone());
                node.output = succeeded.output.clone();
                node.blob = succeeded.blob.clone();
                node.preview = succeeded.preview.clone();
            }
            view.children.remove(&succeeded.node);
        }
        EventKind::NodeFailed(failed) => {
            require_settling(view, &failed.node, "node.failed")?;
            {
                let node = running_node(view, &failed.node, "node.failed")?;
                if node.attempts != failed.attempt {
                    return Err(ProjectionError::Node {
                        node: failed.node.clone(),
                        event: "node.failed",
                        detail: format!("attempt 应为 {}，收到 {}", node.attempts, failed.attempt),
                    });
                }
                node.state = NodeState::Failed;
                node.finished_at = Some(event.at.clone());
                node.error = Some(failed.error.clone());
            }
            view.children.remove(&failed.node);
        }
        EventKind::NodeSkipped(skipped) => {
            require_running(view, "node.skipped")?;
            if view.nodes.contains_key(&skipped.node) {
                return Err(ProjectionError::Node {
                    node: skipped.node.clone(),
                    event: "node.skipped",
                    detail: "节点已经出现过，不能再标记跳过".into(),
                });
            }
            view.nodes.insert(
                skipped.node.clone(),
                NodeView {
                    state: NodeState::Skipped,
                    attempts: 0,
                    started_at: None,
                    finished_at: None,
                    input: None,
                    input_blob: None,
                    input_preview: None,
                    frame: None,
                    frame_blob: None,
                    frame_preview: None,
                    output: None,
                    blob: None,
                    preview: None,
                    truncated: false,
                    pruned: false,
                    error: None,
                },
            );
        }
        EventKind::NodeRecovered(recovered) => {
            if view.status != RunStatus::Paused
                || view.pause_reason != Some(PauseReason::Interrupted)
            {
                return Err(ProjectionError::Unexpected {
                    status: view.status,
                    event: "node.recovered",
                });
            }
            let Some(node) = view.nodes.get_mut(&recovered.node) else {
                return Err(ProjectionError::Node {
                    node: recovered.node.clone(),
                    event: "node.recovered",
                    detail: "节点没有 started 记录".into(),
                });
            };
            if node.state != NodeState::Started || node.attempts != recovered.attempt {
                return Err(ProjectionError::Node {
                    node: recovered.node.clone(),
                    event: "node.recovered",
                    detail: format!(
                        "只能裁决 started 的当前 attempt（状态 {:?} / attempt {}）",
                        node.state, node.attempts
                    ),
                });
            }
            let note = recovered.note.clone().unwrap_or_default();
            match recovered.action {
                RecoveryAction::Retry => {
                    // 保留 attempts：下一次派发接着递增，重试预算不重置。
                    node.state = NodeState::Pending;
                    node.started_at = None;
                    node.finished_at = None;
                    node.output = None;
                    node.error = None;
                }
                RecoveryAction::Fail => {
                    node.state = NodeState::Failed;
                    node.finished_at = Some(event.at.clone());
                    node.error = Some(RunError {
                        class: "interrupted".into(),
                        detail: if note.is_empty() {
                            "interrupted, recovered by operator".into()
                        } else {
                            format!("interrupted, recovered by operator: {note}")
                        },
                    });
                }
                RecoveryAction::Success => {
                    if let Some(blob) = recovered.blob.clone() {
                        node.state = NodeState::Succeeded;
                        node.output = None;
                        node.blob = Some(blob);
                        node.preview = recovered.preview.clone();
                        node.error = None;
                    } else {
                        let Some(output) = recovered.output.clone() else {
                            return Err(ProjectionError::Node {
                                node: recovered.node.clone(),
                                event: "node.recovered",
                                detail: "success 必须带显式 output".into(),
                            });
                        };
                        node.state = NodeState::Succeeded;
                        node.output = Some(output);
                        node.blob = None;
                        node.preview = None;
                        node.error = None;
                    }
                    node.finished_at = Some(event.at.clone());
                }
            }
        }
        // 保留策略的逻辑删除（#801）：允许出现在运行中（迭代构造的边界）与
        // 终态之后（run 终态 prune；事件写在 run.succeeded 之后，与 v1 顺序
        // 一致）。
        EventKind::OutputPruned(pruned) => super::prune::apply(view, pruned)?,
        // compact 把旧段折叠成 snapshot 时写下的缺口标记；视图不消费它。
        EventKind::JournalTruncated(_) => {}
        EventKind::SignalQueued(queued) => {
            if view.mailbox.len() >= MAILBOX_CAPACITY {
                return Err(ProjectionError::Unexpected {
                    status: view.status,
                    event: "signal.queued",
                });
            }
            if let Some(key) = &queued.key {
                if !view.signal_keys.insert(key.clone()) {
                    return Err(ProjectionError::Unexpected {
                        status: view.status,
                        event: "signal.queued",
                    });
                }
            }
            view.mailbox.push(MailboxEvent {
                seq: event.seq,
                name: queued.name.clone(),
                key: queued.key.clone(),
                payload: queued.payload.clone(),
            });
        }
        EventKind::SignalConsumed(consumed) => {
            let before = view.mailbox.len();
            view.mailbox.retain(|entry| entry.seq != consumed.seq);
            if view.mailbox.len() == before {
                return Err(ProjectionError::Unexpected {
                    status: view.status,
                    event: "signal.consumed",
                });
            }
        }
        // durable activity 的状态由独立 WorkView 投影；RunView 只推进 seq。
        // 含 activity 的 run 的 Parked 状态由 activity 节点票加入。
        EventKind::WorkUnitOpened(_)
        | EventKind::WorkUnitChanged(_)
        | EventKind::AttemptQueued(_)
        | EventKind::AttemptLeased(_)
        | EventKind::AttemptCancelRequested(_)
        | EventKind::AttemptFinished(_)
        | EventKind::AttemptLeaseLost(_)
        | EventKind::RequestGroupOpened(_)
        | EventKind::RequestGroupResolved(_)
        | EventKind::RequestGroupClosed(_) => {}
    }

    view.last_seq = event.seq;
    Ok(())
}

/// 终态 run 仍可能收到 Worker 对已取消活跃 Attempt 的迟到收尾/租约丢失
/// （ADR-0083 §7）：只允许不会复活 run/WorkUnit 的工作事件，其余一律拒绝。
fn allowed_after_terminal(kind: &EventKind) -> bool {
    match kind {
        EventKind::JournalTruncated(_) | EventKind::OutputPruned(_) | EventKind::RunRetried(_) => {
            true
        }
        EventKind::AttemptCancelRequested(_)
        | EventKind::AttemptLeaseLost(_)
        | EventKind::RequestGroupClosed(_) => true,
        EventKind::AttemptFinished(finished) => matches!(
            finished.status,
            AttemptOutcome::Cancelled | AttemptOutcome::Failed
        ),
        EventKind::WorkUnitChanged(changed) => matches!(
            changed.state,
            WorkUnitState::Failed | WorkUnitState::Cancelled
        ),
        _ => false,
    }
}

fn transition(
    view: &mut RunView,
    from: RunStatus,
    to: RunStatus,
    event: &'static str,
) -> Result<(), ProjectionError> {
    if view.status != from {
        return Err(ProjectionError::Unexpected {
            status: view.status,
            event,
        });
    }
    view.status = to;
    Ok(())
}

fn require_running(view: &RunView, event: &'static str) -> Result<(), ProjectionError> {
    if view.status != RunStatus::Running {
        return Err(ProjectionError::Unexpected {
            status: view.status,
            event,
        });
    }
    Ok(())
}

/// 暂停中的 human/wait 节点可以被提交、信号或超时结算：这是暂停的正常出口。
fn require_settling(
    view: &RunView,
    node: &str,
    event: &'static str,
) -> Result<(), ProjectionError> {
    if view.status == RunStatus::Running {
        return Ok(());
    }
    if view.status == RunStatus::Paused
        && matches!(
            view.pause_reason,
            Some(PauseReason::WaitInput | PauseReason::Wait)
        )
        && view.pause_node.as_deref() == Some(node)
    {
        return Ok(());
    }
    Err(ProjectionError::Unexpected {
        status: view.status,
        event,
    })
}

fn running_node<'a>(
    view: &'a mut RunView,
    id: &str,
    event: &'static str,
) -> Result<&'a mut NodeView, ProjectionError> {
    let node = view
        .nodes
        .get_mut(id)
        .ok_or_else(|| ProjectionError::Node {
            node: id.to_string(),
            event,
            detail: "节点还没开始".into(),
        })?;
    if node.state != NodeState::Started {
        return Err(ProjectionError::Node {
            node: id.to_string(),
            event,
            detail: "节点不在 started 状态".into(),
        });
    }
    Ok(node)
}

fn ensure_no_in_flight(view: &RunView) -> Result<(), ProjectionError> {
    if let Some(node) = view
        .nodes
        .iter()
        .find(|(_, node)| node.state == NodeState::Started)
    {
        return Err(ProjectionError::InFlight {
            node: node.0.clone(),
        });
    }
    Ok(())
}

/// 把当前暂停令牌记入已消费集合；幂等提交靠它区分「重复投递」与「过期令牌」。
fn close_wait(view: &mut RunView) {
    if let Some(wait_id) = view.wait_id.clone() {
        view.closed_waits.insert(wait_id);
    }
}

fn clear_pause(view: &mut RunView) {
    view.pause_reason = None;
    view.pause_node = None;
    view.parked_node = None;
    view.parked_work_unit_id = None;
    view.wait_id = None;
    view.form = None;
    view.display = None;
    view.signal_schema = None;
    view.deadline_ms = None;
    view.signal = None;
    view.child_run = None;
    view.child_wait_id = None;
    view.journal_limit = None;
}
