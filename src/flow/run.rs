//! v4 run 的状态机与事件投影。
//!
//! journal 是唯一事实源：run 的每个状态变化都先写一条事件，`RunView` 只是
//! 事件序列的物化视图。重启后从 journal 重放 [`project`] 就能恢复同一视图；
//! 有 snapshot 时从 snapshot 的 seq 之后继续。
//!
//! P1-A 进行中：执行循环接入前非 test 构建允许暂时未用；接线完成后删除豁免。

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::binding::ResolvedBinding;
use super::event::{BlobRef, Event, EventKind, RecoveryAction, SCHEMA};
use super::journal::LimitHit;

mod projection;
mod prune;
use projection::kind_name;
pub use projection::ProjectionError;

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
    /// 操作员暂停：不再派发新节点，等 `flow.runs.continue`；已经派发的调用
    /// 照常收尾。
    Manual,
    /// journal 达到保留上限（#800）：停在安全边界，等操作员
    /// `flow.runs.compact`（`flow.runs.continue` 也会先 compact 再继续）。
    JournalLimit,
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
    /// 未超内联上限时的完整输出；blob 投影时是 `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<Value>,
    /// 输出超过内联上限时的 blob 引用；完整值按需从 run 的 blob 目录读回。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blob: Option<BlobRef>,
    /// blob 投影时的输出预览（完整序列化文本的前 8 KiB）；视图按总预算裁剪后
    /// 可能为空，完整值仍在 `blob` 指向的文件里。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
    /// 输出已按保留策略删除（#801）：`blob` 已清掉、`preview` 保留；旧 journal 为 false。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pruned: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<RunError>,
}

/// `RunView` 是控制面投影，原样序列化进本机管理帧（上限 `LOCAL_FRAME_MAX`，
/// 1 MiB）。单节点 preview 最多 8 KiB，128 个节点就能把帧撑破；视图构造时按
/// 这个总预算保留 preview，超出的节点只留 `blob`/`bytes`。preview 是 JSON
/// 文本，二次转义最坏翻倍，256 KiB 预算仍余量充足。
pub const VIEW_PREVIEW_BUDGET_BYTES: usize = 256 * 1024;

/// 单条 run 视图里内联输出的总预算：本机管理帧（1 MiB）的一半。
///
/// 内联输出和 preview 一起装进 `LOCAL_FRAME_MAX`（1 MiB，见
/// `crate::wire::message::ipc`）：preview 预算 256 KiB，信封、节点表与错误还要
/// 留余量，内联输出因此砍到 512 KiB。投影（`RunLog::append`）在写事件时就按
/// 这个预算决定内联还是转 blob，所以视图从构造上就有界，不靠读端裁剪。
pub const VIEW_INLINE_BUDGET_BYTES: usize = 512 * 1024;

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
    /// wait 节点从下游引用推导出的 payload 字段 schema（#828）；其它暂停为 None。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signal_schema: Option<Value>,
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
    /// journal 上限现场（#800）：`pause_reason = journal_limit` 时的
    /// events/bytes/cause，原样来自 store；其它暂停原因没有。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub journal_limit: Option<LimitHit>,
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
    /// 起跑时解析好的 `contract.params`；`/params` 作用域读它。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
    /// 调用方给的绑定清单（未解析）；`run.queued` 里的原样视图。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_bindings: Option<Value>,
    /// run 起点解析出的 provider 绑定；`run.bound` 写入，恢复时原样使用。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bindings: Option<BTreeMap<String, ResolvedBinding>>,
    pub nodes: BTreeMap<String, NodeView>,
    /// 未超内联上限时的完整 run 输出；blob 投影时是 `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<Value>,
    /// run 输出超过内联上限时的 blob 引用。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blob: Option<BlobRef>,
    /// blob 投影时的输出预览（完整序列化文本的前 8 KiB）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
    /// 至少一个节点输出被保留策略删掉（#801）；run 最终输出本身永不 prune。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pruned: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<RunError>,
    /// 有被 `on_error: continue` 容忍的失败（含区域/子流传播上来的）。
    #[serde(default)]
    pub partial: bool,
    /// 排队时间（`run.queued` 的事件时间，ISO-8601）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queued_at: Option<String>,
    /// 开始执行时间（`run.started`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    /// 终态时间（`run.succeeded|failed|cancelled`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<String>,
    /// 起跑时的触发来源（手动为空；定时触发是 `{id, kind}`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger: Option<Value>,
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
            signal_schema: None,
            deadline_ms: None,
            signal: None,
            child_run: None,
            child_wait_id: None,
            journal_limit: None,
            children: BTreeMap::new(),
            approved: BTreeSet::new(),
            closed_waits: BTreeSet::new(),
            input: queued.input.clone(),
            params: queued.params.clone(),
            requested_bindings: queued.bindings.clone(),
            bindings: None,
            nodes: BTreeMap::new(),
            output: None,
            blob: None,
            preview: None,
            pruned: false,
            error: None,
            partial: false,
            queued_at: Some(event.at.clone()),
            started_at: None,
            finished_at: None,
            trigger: queued.trigger.clone(),
            last_seq: event.seq,
        })
    }

    pub fn is_terminal(&self) -> bool {
        self.status.is_terminal()
    }

    /// 按总预算裁剪节点 preview：超出预算的节点只保留 `blob`/`bytes`。
    ///
    /// 单节点 8 KiB preview × 128 节点会超过 1 MiB 本机管理帧；[`VIEW_PREVIEW_BUDGET_BYTES`]
    /// 保证整份视图装得下。只影响控制面投影，不改 journal 与恢复用的完整值。
    pub fn trim_previews(&mut self, budget: usize) {
        let mut used = self.preview.as_ref().map_or(0, String::len);
        for node in self.nodes.values_mut() {
            let Some(preview) = node.preview.take() else {
                continue;
            };
            if used + preview.len() <= budget {
                used += preview.len();
                node.preview = Some(preview);
            }
        }
    }

    /// 列表投影：只留状态、暂停元数据、触发器与 blob 引用。
    ///
    /// `flow.runs.list` 是 roster，不是详情：一页 `limit` 可到 1000，节点表、
    /// input/params 与输出都会把 1 MiB 本机管理帧撑破。完整投影用
    /// `flow.runs.get`（或具体 blob 端点）。
    pub fn trim_for_list(&mut self) {
        self.nodes.clear();
        self.input = None;
        self.params = None;
        self.form = None;
        self.output = None;
        self.preview = None;
    }

    /// 视图里内联输出的序列化字节数；[`VIEW_INLINE_BUDGET_BYTES`] 是它的上限。
    pub fn inline_output_bytes(&self) -> usize {
        fn len(value: &Value) -> usize {
            serde_json::to_vec(value).map_or(0, |bytes| bytes.len())
        }
        self.nodes
            .values()
            .filter_map(|node| node.output.as_ref())
            .map(len)
            .sum::<usize>()
            + self.output.as_ref().map_or(0, len)
    }
}

/// 从第一条事件开始重放整条 run（测试入口）。
#[cfg(test)]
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
    if view.is_terminal()
        && !matches!(
            event.kind,
            EventKind::JournalTruncated(_) | EventKind::OutputPruned(_) | EventKind::RunRetried(_)
        )
    {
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
            view.signal_schema = paused.signal_schema.clone();
            view.deadline_ms = paused.deadline_ms;
            view.signal = paused.signal.clone();
            view.child_run = paused.child_run.clone();
            view.child_wait_id = paused.child_wait_id.clone();
            view.journal_limit = paused.journal_limit;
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
        EventKind::RunRetried(retried) => {
            transition(view, RunStatus::Failed, RunStatus::Running, "run.retried")?;
            view.error = None;
            view.finished_at = None;
            clear_pause(view);
            for id in &retried.nodes {
                if let Some(node) = view.nodes.get_mut(id) {
                    node.state = NodeState::Pending;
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
                RunStatus::Queued | RunStatus::Running | RunStatus::Paused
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
                    blob: None,
                    preview: None,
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
                    blob: None,
                    preview: None,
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
                }
            }
        }
        // 保留策略的逻辑删除（#801）：允许出现在运行中（迭代构造的边界）与
        // 终态之后（run 终态 prune；事件写在 run.succeeded 之后，与 v1 顺序
        // 一致）。
        EventKind::OutputPruned(pruned) => prune::apply(view, pruned)?,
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
    view.signal_schema = None;
    view.deadline_ms = None;
    view.signal = None;
    view.child_run = None;
    view.child_wait_id = None;
    view.journal_limit = None;
}

#[cfg(test)]
mod tests;
