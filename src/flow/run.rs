//! v4 run 的状态机与事件投影。
//!
//! journal 是唯一事实源：run 的每个状态变化都先写一条事件，`RunView` 只是
//! 事件序列的物化视图。重启后从 journal 重放 [`project`] 就能恢复同一视图；
//! 有 snapshot 时从 snapshot 的 seq 之后继续。
//!
//! P1-A 进行中：执行循环接入前非 test 构建允许暂时未用；接线完成后删除豁免。

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::binding::ResolvedBinding;
use super::event::{Event, EventKind, RecoveryAction, SCHEMA};

/// run 的对外状态。`paused` 的具体原因在 [`RunView::pause_reason`]。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Queued,
    Running,
    Paused,
    Succeeded,
    Failed,
    Cancelled,
}

impl RunStatus {
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            RunStatus::Succeeded | RunStatus::Failed | RunStatus::Cancelled
        )
    }
}

/// `run.paused` 的原因。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PauseReason {
    /// 人工审批；后续并入 `human`。
    Gate,
    /// `human` 节点等表单。
    WaitInput,
    /// `wait` 节点等时间或信号。
    Wait,
    /// 崩溃恢复时未决的派发。
    Interrupted,
}

/// run 或节点失败的类别与细节；`class` 是稳定的机器可读分类。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunError {
    pub class: String,
    pub detail: String,
}

/// 节点在视图里的状态。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeState {
    Started,
    Succeeded,
    Failed,
    Skipped,
    /// 操作员选了 `retry`：等下一次派发，attempts 保留。
    Pending,
    /// run 被取消时仍未结算的节点。
    Cancelled,
}

/// 子 run 的暂停/恢复引用：父节点 attempt 与 child run id。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChildRef {
    pub attempt: u32,
    pub run_id: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NodeView {
    pub state: NodeState,
    /// 已经开始的尝试次数。
    pub attempts: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<RunError>,
}

/// 由事件序列物化出来的 run 视图。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RunView {
    pub run_id: String,
    pub flow: String,
    pub version: String,
    pub status: RunStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pause_reason: Option<PauseReason>,
    /// 暂停所在的节点。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pause_node: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_id: Option<String>,
    /// human 表单 schema，原样来自 `run.paused`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub form: Option<Value>,
    /// 超时/wait 的绝对毫秒时间。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline_ms: Option<u64>,
    /// wait 的信号名。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signal: Option<String>,
    /// 暂停发生在子 run 里时，子 run 的 id。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child_run: Option<String>,
    /// 子 run 的暂停令牌。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child_wait_id: Option<String>,
    /// 父 subflow 节点 → 正在续跑的子 run；恢复父 run 时复用同一 child，
    /// 不再按新 attempt 重新开一条。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub children: BTreeMap<String, ChildRef>,
    /// gate 已批准的节点：同一节点后续派发不再暂停。
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub approved: BTreeSet<String>,
    /// 已经消费的暂停令牌；重复提交据此幂等。
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub closed_waits: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<Value>,
    /// 调用方给的绑定清单（未解析）；`run.queued` 里的原样视图。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_bindings: Option<Value>,
    /// run 起点解析出的 provider 绑定；`run.bound` 写入，恢复时原样使用。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bindings: Option<BTreeMap<String, ResolvedBinding>>,
    pub nodes: BTreeMap<String, NodeView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<RunError>,
    /// 有被 `on_error: continue` 容忍的失败（含区域/子流传播上来的）。
    #[serde(default)]
    pub partial: bool,
    /// 已经处理到的最后一个事件序号。
    pub last_seq: u64,
}

impl RunView {
    /// 从 `run.queued` 开始一个空视图；`project` 与增量追加都从这里起步。
    pub fn begin(event: &Event) -> Result<RunView, ProjectionError> {
        if event.v != SCHEMA {
            return Err(ProjectionError::Schema { found: event.v });
        }
        let EventKind::RunQueued(queued) = &event.kind else {
            return Err(ProjectionError::Unexpected {
                status: RunStatus::Queued,
                event: kind_name(&event.kind),
            });
        };
        Ok(RunView {
            run_id: event.run_id.clone(),
            flow: queued.flow.clone(),
            version: queued.version.clone(),
            status: RunStatus::Queued,
            pause_reason: None,
            pause_node: None,
            wait_id: None,
            form: None,
            deadline_ms: None,
            signal: None,
            child_run: None,
            child_wait_id: None,
            children: BTreeMap::new(),
            approved: BTreeSet::new(),
            closed_waits: BTreeSet::new(),
            input: queued.input.clone(),
            requested_bindings: queued.bindings.clone(),
            bindings: None,
            nodes: BTreeMap::new(),
            output: None,
            error: None,
            partial: false,
            last_seq: event.seq,
        })
    }

    pub fn is_terminal(&self) -> bool {
        self.status.is_terminal()
    }
}

/// 从第一条事件开始重放整条 run。
pub fn project(events: &[Event]) -> Result<RunView, ProjectionError> {
    let (first, rest) = events.split_first().ok_or(ProjectionError::Empty)?;
    let mut view = RunView::begin(first)?;
    for event in rest {
        apply(&mut view, event)?;
    }
    Ok(view)
}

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
    if view.is_terminal() && !matches!(event.kind, EventKind::JournalTruncated(_)) {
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
            transition(view, RunStatus::Queued, RunStatus::Running, "run.started")?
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
            view.deadline_ms = paused.deadline_ms;
            view.signal = paused.signal.clone();
            view.child_run = paused.child_run.clone();
            view.child_wait_id = paused.child_wait_id.clone();
        }
        EventKind::RunResumed => {
            transition(view, RunStatus::Paused, RunStatus::Running, "run.resumed")?;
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
        EventKind::RunSucceeded(succeeded) => {
            transition(
                view,
                RunStatus::Running,
                RunStatus::Succeeded,
                "run.succeeded",
            )?;
            ensure_no_in_flight(view)?;
            view.output = succeeded.output.clone();
            view.partial = succeeded.partial;
        }
        EventKind::RunFailed(failed) => {
            if !matches!(view.status, RunStatus::Running | RunStatus::Paused) {
                return Err(ProjectionError::Unexpected {
                    status: view.status,
                    event: "run.failed",
                });
            }
            ensure_no_in_flight(view)?;
            view.status = RunStatus::Failed;
            view.error = Some(failed.error.clone());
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
                    output: None,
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
                node.output = succeeded.output.clone();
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
                    output: None,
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
                    node.output = None;
                    node.error = None;
                }
                RecoveryAction::Fail => {
                    node.state = NodeState::Failed;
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
                    let Some(output) = recovered.output.clone() else {
                        return Err(ProjectionError::Node {
                            node: recovered.node.clone(),
                            event: "node.recovered",
                            detail: "success 必须带显式 output".into(),
                        });
                    };
                    node.state = NodeState::Succeeded;
                    node.output = Some(output);
                    node.error = None;
                }
            }
        }
        // compact 把旧段折叠成 snapshot 时写下的缺口标记；视图不消费它。
        EventKind::JournalTruncated(_) => {}
    }

    view.last_seq = event.seq;
    Ok(())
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
    view.wait_id = None;
    view.form = None;
    view.deadline_ms = None;
    view.signal = None;
    view.child_run = None;
    view.child_wait_id = None;
}

fn kind_name(kind: &EventKind) -> &'static str {
    match kind {
        EventKind::RunQueued(_) => "run.queued",
        EventKind::RunBound(_) => "run.bound",
        EventKind::RunStarted => "run.started",
        EventKind::RunPaused(_) => "run.paused",
        EventKind::RunResumed => "run.resumed",
        EventKind::RunSucceeded(_) => "run.succeeded",
        EventKind::RunFailed(_) => "run.failed",
        EventKind::RunCancelled(_) => "run.cancelled",
        EventKind::NodeStarted(_) => "node.started",
        EventKind::NodeAttemptFailed(_) => "node.attempt_failed",
        EventKind::NodeSucceeded(_) => "node.succeeded",
        EventKind::NodeFailed(_) => "node.failed",
        EventKind::NodeSkipped(_) => "node.skipped",
        EventKind::NodeRecovered(_) => "node.recovered",
        EventKind::JournalTruncated(_) => "journal.truncated",
    }
}

/// 状态机拒绝一条事件的原因。读 journal 时它等价于「坏数据」，调用方应 fail closed。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProjectionError {
    Empty,
    Schema {
        found: u32,
    },
    RunMismatch {
        expected: String,
        found: String,
    },
    SeqGap {
        expected: u64,
        found: u64,
    },
    Unexpected {
        status: RunStatus,
        event: &'static str,
    },
    Node {
        node: String,
        event: &'static str,
        detail: String,
    },
    InFlight {
        node: String,
    },
}

impl fmt::Display for ProjectionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ProjectionError::Empty => formatter.write_str("run 没有任何事件"),
            ProjectionError::Schema { found } => {
                write!(formatter, "事件 schema 是 {found}，只支持 {SCHEMA}")
            }
            ProjectionError::RunMismatch { expected, found } => {
                write!(formatter, "事件属于 run {found:?}，期望 {expected:?}")
            }
            ProjectionError::SeqGap { expected, found } => {
                write!(formatter, "事件 seq 应为 {expected}，收到 {found}")
            }
            ProjectionError::Unexpected { status, event } => {
                write!(formatter, "run 在 {status:?} 状态收到 {event}")
            }
            ProjectionError::Node {
                node,
                event,
                detail,
            } => write!(formatter, "节点 {node} 的 {event} 不合法：{detail}"),
            ProjectionError::InFlight { node } => {
                write!(formatter, "run 落终态时节点 {node} 还在执行")
            }
        }
    }
}

impl std::error::Error for ProjectionError {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flow::event::{
        NodeAttemptFailed, NodeFailed, NodeSkipped, NodeStarted, NodeSucceeded, RunBound,
        RunCancelled, RunFailed, RunPaused, RunQueued, RunSucceeded,
    };
    use serde_json::json;

    fn queued() -> Event {
        Event::new(
            1,
            "2026-12-08T00:00:00Z".into(),
            "r-1".into(),
            EventKind::RunQueued(RunQueued {
                flow: "demo".into(),
                version: "1.0.0".into(),
                input: Some(json!({"x": 1})),
                trigger: None,
                bindings: None,
            }),
        )
    }

    fn event(seq: u64, kind: EventKind) -> Event {
        Event::new(seq, format!("2026-12-08T00:00:0{seq}Z"), "r-1".into(), kind)
    }

    fn started(node: &str, attempt: u32) -> EventKind {
        EventKind::NodeStarted(NodeStarted {
            node: node.into(),
            attempt,
            admission: None,
        })
    }

    #[test]
    fn a_run_goes_queued_running_succeeded() {
        let events = vec![
            queued(),
            event(2, EventKind::RunStarted),
            event(3, started("fetch", 1)),
            event(
                4,
                EventKind::NodeSucceeded(NodeSucceeded {
                    node: "fetch".into(),
                    attempt: 1,
                    output: Some(json!({"ok": true})),
                    cached: false,
                }),
            ),
            event(
                5,
                EventKind::RunSucceeded(RunSucceeded {
                    output: Some(json!({"done": true})),
                    partial: false,
                }),
            ),
        ];
        let view = project(&events).expect("view");
        assert_eq!(view.status, RunStatus::Succeeded);
        assert_eq!(view.output, Some(json!({"done": true})));
        assert_eq!(view.nodes["fetch"].state, NodeState::Succeeded);
        assert_eq!(view.last_seq, 5);
    }

    #[test]
    fn pause_and_resume_keep_the_reason() {
        let events = vec![
            queued(),
            event(2, EventKind::RunStarted),
            event(
                3,
                EventKind::RunPaused(RunPaused {
                    reason: PauseReason::WaitInput,
                    node: Some("approve".into()),
                    wait_id: Some("w-1".into()),
                    form: Some(json!({"type": "object"})),
                    deadline_ms: Some(1),
                    signal: None,
                    child_run: None,
                    child_wait_id: None,
                }),
            ),
        ];
        let mut view = project(&events).expect("view");
        assert_eq!(view.status, RunStatus::Paused);
        assert_eq!(view.pause_reason, Some(PauseReason::WaitInput));
        assert_eq!(view.wait_id.as_deref(), Some("w-1"));
        apply(&mut view, &event(4, EventKind::RunResumed)).expect("resume");
        assert_eq!(view.status, RunStatus::Running);
        assert_eq!(view.pause_reason, None);
        assert!(view.closed_waits.contains("w-1"));
    }

    #[test]
    fn cancel_settles_started_nodes_and_closes_the_wait() {
        let events = vec![
            queued(),
            event(2, EventKind::RunStarted),
            event(3, started("approve", 1)),
            event(
                4,
                EventKind::RunPaused(RunPaused {
                    reason: PauseReason::WaitInput,
                    node: Some("approve".into()),
                    wait_id: Some("approve#1".into()),
                    form: Some(json!({"type": "object"})),
                    deadline_ms: None,
                    signal: None,
                    child_run: None,
                    child_wait_id: None,
                }),
            ),
            event(
                5,
                EventKind::RunCancelled(RunCancelled {
                    reason: Some("user".into()),
                }),
            ),
        ];
        let view = project(&events).expect("view");
        assert_eq!(view.status, RunStatus::Cancelled);
        assert_eq!(view.nodes["approve"].state, NodeState::Cancelled);
        assert!(view.closed_waits.contains("approve#1"));
        assert_eq!(view.pause_reason, None);
    }

    #[test]
    fn recovery_decisions_settle_an_interrupted_node() {
        fn interrupted() -> Vec<Event> {
            vec![
                queued(),
                event(2, EventKind::RunStarted),
                event(3, started("send", 1)),
                event(
                    4,
                    EventKind::RunPaused(RunPaused {
                        reason: PauseReason::Interrupted,
                        node: Some("send".into()),
                        wait_id: None,
                        form: None,
                        deadline_ms: None,
                        signal: None,
                        child_run: None,
                        child_wait_id: None,
                    }),
                ),
            ]
        }
        let retry = event(
            5,
            EventKind::NodeRecovered(crate::flow::event::NodeRecovered {
                node: "send".into(),
                attempt: 1,
                action: RecoveryAction::Retry,
                output: None,
                note: None,
            }),
        );
        let mut events = interrupted();
        events.push(retry);
        let view = project(&events).expect("retry");
        assert_eq!(view.nodes["send"].state, NodeState::Pending);
        assert_eq!(view.nodes["send"].attempts, 1);

        let mut events = interrupted();
        events.push(event(
            5,
            EventKind::NodeRecovered(crate::flow::event::NodeRecovered {
                node: "send".into(),
                attempt: 1,
                action: RecoveryAction::Fail,
                output: None,
                note: Some("manual".into()),
            }),
        ));
        let view = project(&events).expect("fail");
        assert_eq!(view.nodes["send"].state, NodeState::Failed);
        assert!(view.nodes["send"]
            .error
            .as_ref()
            .is_some_and(|error| error.detail.contains("manual")));

        let mut events = interrupted();
        events.push(event(
            5,
            EventKind::NodeRecovered(crate::flow::event::NodeRecovered {
                node: "send".into(),
                attempt: 1,
                action: RecoveryAction::Success,
                output: Some(json!({"ok": true})),
                note: None,
            }),
        ));
        let view = project(&events).expect("success");
        assert_eq!(view.nodes["send"].state, NodeState::Succeeded);
        assert_eq!(view.nodes["send"].output, Some(json!({"ok": true})));
    }

    #[test]
    fn a_failed_node_does_not_fail_the_run_by_itself() {
        let events = vec![
            queued(),
            event(2, EventKind::RunStarted),
            event(3, started("send", 1)),
            event(
                4,
                EventKind::NodeFailed(NodeFailed {
                    node: "send".into(),
                    attempt: 1,
                    error: RunError {
                        class: "timeout".into(),
                        detail: "no reply".into(),
                    },
                }),
            ),
            event(
                5,
                EventKind::RunFailed(RunFailed {
                    error: RunError {
                        class: "node_failed".into(),
                        detail: "send".into(),
                    },
                }),
            ),
        ];
        let view = project(&events).expect("view");
        assert_eq!(view.status, RunStatus::Failed);
        assert_eq!(view.nodes["send"].state, NodeState::Failed);
    }

    #[test]
    fn skipped_nodes_keep_their_reason() {
        let events = vec![
            queued(),
            event(2, EventKind::RunStarted),
            event(
                3,
                EventKind::NodeSkipped(NodeSkipped {
                    node: "send".into(),
                    reason: "edge not armed".into(),
                    admission: None,
                }),
            ),
            event(
                4,
                EventKind::RunSucceeded(RunSucceeded {
                    output: None,
                    partial: false,
                }),
            ),
        ];
        let view = project(&events).expect("view");
        assert_eq!(view.nodes["send"].state, NodeState::Skipped);
    }

    #[test]
    fn cancel_is_terminal_from_paused() {
        let events = vec![
            queued(),
            event(2, EventKind::RunStarted),
            event(
                3,
                EventKind::RunPaused(RunPaused {
                    reason: PauseReason::Interrupted,
                    node: None,
                    wait_id: None,
                    form: None,
                    deadline_ms: None,
                    signal: None,
                    child_run: None,
                    child_wait_id: None,
                }),
            ),
            event(
                4,
                EventKind::RunCancelled(RunCancelled {
                    reason: Some("user".into()),
                }),
            ),
        ];
        let view = project(&events).expect("view");
        assert_eq!(view.status, RunStatus::Cancelled);
        assert!(view.is_terminal());
    }

    #[test]
    fn events_after_the_terminal_state_are_rejected() {
        let events = vec![
            queued(),
            event(2, EventKind::RunStarted),
            event(
                3,
                EventKind::RunSucceeded(RunSucceeded {
                    output: None,
                    partial: false,
                }),
            ),
            event(4, EventKind::RunStarted),
        ];
        assert!(matches!(
            project(&events),
            Err(ProjectionError::Unexpected {
                status: RunStatus::Succeeded,
                ..
            })
        ));
    }

    #[test]
    fn a_terminal_state_with_an_in_flight_node_is_rejected() {
        let events = vec![
            queued(),
            event(2, EventKind::RunStarted),
            event(3, started("fetch", 1)),
            event(
                4,
                EventKind::RunSucceeded(RunSucceeded {
                    output: None,
                    partial: false,
                }),
            ),
        ];
        assert!(matches!(
            project(&events),
            Err(ProjectionError::InFlight { .. })
        ));
    }

    #[test]
    fn sequence_gaps_are_rejected() {
        let events = vec![queued(), event(3, EventKind::RunStarted)];
        assert!(matches!(
            project(&events),
            Err(ProjectionError::SeqGap {
                expected: 2,
                found: 3
            })
        ));
    }

    #[test]
    fn attempt_numbers_must_match_the_node_history() {
        let events = vec![
            queued(),
            event(2, EventKind::RunStarted),
            event(3, started("fetch", 2)),
        ];
        assert!(matches!(
            project(&events),
            Err(ProjectionError::Node { .. })
        ));
    }

    #[test]
    fn events_of_another_run_are_rejected() {
        let mut second = event(2, EventKind::RunStarted);
        second.run_id = "r-2".into();
        let events = vec![queued(), second];
        assert!(matches!(
            project(&events),
            Err(ProjectionError::RunMismatch { .. })
        ));
    }

    #[test]
    fn a_view_round_trips_through_json() {
        let events = vec![queued(), event(2, EventKind::RunStarted)];
        let view = project(&events).expect("view");
        let text = serde_json::to_value(&view).expect("json");
        let back: RunView = serde_json::from_value(text).expect("view");
        assert_eq!(back, view);
    }

    #[test]
    fn run_bound_records_the_resolved_bindings() {
        let mut bound = BTreeMap::new();
        bound.insert(
            "echo@1".to_string(),
            ResolvedBinding {
                provider: "test:echo".into(),
                version: "1.0.0".into(),
                effect: crate::flow::doc::Effect::Read,
                idempotent: true,
                stream: false,
            },
        );
        let mut first = queued();
        if let EventKind::RunQueued(queued) = &mut first.kind {
            queued.bindings = Some(json!({"echo@1": {"provider": "test:echo"}}));
        }
        let events = vec![
            first,
            event(
                2,
                EventKind::RunBound(RunBound {
                    bindings: bound.clone(),
                }),
            ),
            event(3, EventKind::RunStarted),
        ];
        let view = project(&events).expect("view");
        assert_eq!(view.bindings, Some(bound));
        assert_eq!(
            view.requested_bindings,
            Some(json!({"echo@1": {"provider": "test:echo"}}))
        );
    }

    #[test]
    fn run_bound_after_start_is_rejected() {
        let mut bound = BTreeMap::new();
        bound.insert(
            "echo@1".to_string(),
            ResolvedBinding {
                provider: "test:echo".into(),
                version: "1.0.0".into(),
                effect: crate::flow::doc::Effect::Read,
                idempotent: true,
                stream: false,
            },
        );
        let events = vec![
            queued(),
            event(2, EventKind::RunStarted),
            event(3, EventKind::RunBound(RunBound { bindings: bound })),
        ];
        assert!(matches!(
            project(&events),
            Err(ProjectionError::Unexpected { .. })
        ));
    }

    #[test]
    fn a_retry_keeps_the_node_started_until_the_final_attempt() {
        let events = vec![
            queued(),
            event(2, EventKind::RunStarted),
            event(3, started("fetch", 1)),
            event(
                4,
                EventKind::NodeAttemptFailed(NodeAttemptFailed {
                    node: "fetch".into(),
                    attempt: 1,
                    error: RunError {
                        class: "busy".into(),
                        detail: "try again".into(),
                    },
                    retry_in_ms: 250,
                }),
            ),
            event(5, started("fetch", 2)),
            event(
                6,
                EventKind::NodeSucceeded(NodeSucceeded {
                    node: "fetch".into(),
                    attempt: 2,
                    output: Some(json!({"ok": true})),
                    cached: false,
                }),
            ),
            event(
                7,
                EventKind::RunSucceeded(RunSucceeded {
                    output: Some(json!({"ok": true})),
                    partial: false,
                }),
            ),
        ];
        let view = project(&events).expect("view");
        assert_eq!(view.status, RunStatus::Succeeded);
        assert_eq!(view.nodes["fetch"].state, NodeState::Succeeded);
        assert_eq!(view.nodes["fetch"].attempts, 2);
    }

    #[test]
    fn starting_a_skipped_node_is_the_next_region_iteration() {
        let events = vec![
            queued(),
            event(2, EventKind::RunStarted),
            event(
                3,
                EventKind::NodeSkipped(NodeSkipped {
                    node: "fetch".into(),
                    reason: "condition".into(),
                    admission: None,
                }),
            ),
            event(4, started("fetch", 1)),
        ];
        let view = project(&events).expect("region iteration");
        assert_eq!(view.nodes["fetch"].state, NodeState::Started);
        assert_eq!(view.nodes["fetch"].attempts, 1);
    }

    #[test]
    fn redispatching_a_settled_node_is_the_next_region_iteration() {
        let events = vec![
            queued(),
            event(2, EventKind::RunStarted),
            event(3, started("fetch", 1)),
            event(
                4,
                EventKind::NodeSucceeded(NodeSucceeded {
                    node: "fetch".into(),
                    attempt: 1,
                    output: None,
                    cached: false,
                }),
            ),
            event(5, started("fetch", 2)),
        ];
        let view = project(&events).expect("region iteration");
        assert_eq!(view.nodes["fetch"].attempts, 2);
        assert_eq!(view.nodes["fetch"].state, NodeState::Started);
    }
}
