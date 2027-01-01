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
use super::event::{BlobRef, Event, EventKind, MailboxEvent, SCHEMA};
use super::journal::LimitHit;

mod apply;
pub use apply::apply;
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
    /// 停在 durable activity 上，图线程已退出；不是终态，也不是旧的 paused。
    Parked,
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
    /// 本次尝试开始时间（`node.started` 的事件时间，ISO-8601）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    /// 本次尝试结束时间（节点终态或 run 取消的事件时间）；还在跑时为 None。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<String>,
    /// 这一轮派发实际收到的输入；blob 投影时是 `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<Value>,
    /// 输入超过内联预算时的 blob 引用。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_blob: Option<BlobRef>,
    /// blob 投影时的输入预览。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_preview: Option<String>,
    /// 派发时的求值上下文（`/frame`、`/item`、`/index`）；blob 投影时是 `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame: Option<Value>,
    /// 上下文超过内联预算时的 blob 引用。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_blob: Option<BlobRef>,
    /// blob 投影时的上下文预览。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_preview: Option<String>,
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
    /// 控制台视图里 `preview` 只是前 500 字符、完整输出要按需取（#840）。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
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
    /// Parked 所在的 activity 节点与子 WorkUnit；只有 `status = parked` 时出现。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parked_node: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parked_work_unit_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_id: Option<String>,
    /// human 表单 schema，或 wait 显式 `form.schema`，原样来自 `run.paused`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub form: Option<Value>,
    /// human 节点 `display` 映射在暂停时的求值结果（字段名 → 值）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display: Option<Value>,
    /// wait 节点未声明显式表单时从下游引用推导出的 payload 字段 schema（#828）；
    /// 其它暂停为 None。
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
    /// per-run 信号事件信箱（未消费的按 FIFO；重启从 journal 恢复）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mailbox: Vec<MailboxEvent>,
    /// 已接受过的信号 key（全 run 生命周期去重）。
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub signal_keys: BTreeSet<String>,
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
    /// 控制台视图里 `preview` 只是前 500 字符、完整输出要按需取（#840）。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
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
            parked_node: None,
            parked_work_unit_id: None,
            wait_id: None,
            form: None,
            display: None,
            signal_schema: None,
            deadline_ms: None,
            signal: None,
            child_run: None,
            child_wait_id: None,
            journal_limit: None,
            children: BTreeMap::new(),
            approved: BTreeSet::new(),
            mailbox: Vec::new(),
            signal_keys: BTreeSet::new(),
            closed_waits: BTreeSet::new(),
            input: queued.input.clone(),
            params: queued.params.clone(),
            requested_bindings: queued.bindings.clone(),
            bindings: None,
            nodes: BTreeMap::new(),
            output: None,
            blob: None,
            preview: None,
            truncated: false,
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

    /// 按总预算裁剪节点输入/输出的 preview：超出预算的节点只保留 `blob`/`bytes`。
    ///
    /// 单节点 8 KiB preview × 128 节点会超过 1 MiB 本机管理帧；[`VIEW_PREVIEW_BUDGET_BYTES`]
    /// 保证整份视图装得下。输入与输出共用这一份预算：blob 引用仍在，完整值
    /// 按需从 `/blobs/{digest}` 读回。只影响控制面投影，不改 journal 与恢复用的完整值。
    pub fn trim_previews(&mut self, budget: usize) {
        let mut used = self.preview.as_ref().map_or(0, String::len);
        // 三类 preview 共用一份预算：输出、输入、派发上下文（先到先得）。
        for node in self.nodes.values_mut() {
            Self::trim_one(&mut node.preview, budget, &mut used);
        }
        for node in self.nodes.values_mut() {
            Self::trim_one(&mut node.input_preview, budget, &mut used);
        }
        for node in self.nodes.values_mut() {
            Self::trim_one(&mut node.frame_preview, budget, &mut used);
        }
    }

    /// 预算够就留下这一条 preview，不够就丢掉（blob 引用仍在）。
    fn trim_one(preview: &mut Option<String>, budget: usize, used: &mut usize) {
        let Some(text) = preview.take() else {
            return;
        };
        if *used + text.len() <= budget {
            *used += text.len();
            *preview = Some(text);
        }
    }

    pub fn trim_for_list(&mut self) {
        self.nodes.clear();
        self.input = None;
        self.params = None;
        self.form = None;
        self.display = None;
        self.output = None;
        self.preview = None;
        self.settle_timer_wait();
    }

    /// 自唤醒的定时等待（`wait` 的 `for.duration_ms`）在接口上就是「运行中」。
    ///
    /// journal 里它仍是 `run.paused(wait)` —— 重启后要靠这个暂停状态重新武装
    /// 唤醒；但它没有人要等：到点 worker 自己接着跑，既没有表单可填，也没有
    /// 谁能「继续」它。把它原样投影成 `paused` 会让一秒一轮的循环在列表里
    /// 反复跳成「运行中 ↔ 暂停」（#861）。`signal` 为空的 `wait` 才是等信号，
    /// 那种仍按暂停上报；`deadline_ms` 保留给界面显示「计时到」。
    fn settle_timer_wait(&mut self) {
        if self.status != RunStatus::Paused
            || self.pause_reason != Some(PauseReason::Wait)
            || self.signal.is_some()
            || self.deadline_ms.is_none()
        {
            return;
        }
        self.status = RunStatus::Running;
        self.pause_reason = None;
        self.pause_node = None;
        self.wait_id = None;
    }

    /// 视图里内联输入/输出的序列化字节数；[`VIEW_INLINE_BUDGET_BYTES`] 是它的上限。
    pub fn inline_payload_bytes(&self) -> usize {
        fn len(value: &Value) -> usize {
            serde_json::to_vec(value).map_or(0, |bytes| bytes.len())
        }
        self.nodes
            .values()
            .map(|node| node.input.as_ref().map_or(0, len) + node.output.as_ref().map_or(0, len))
            .sum::<usize>()
            + self.output.as_ref().map_or(0, len)
    }

    /// 控制台视图（#840）：大输出只留前 500 字符预览 + `truncated` 标记，完整
    /// 内容按需走 `/api/v1/runs/{id}/content`。内存视图保持不变（引擎 seed 仍要
    /// 完整 output）。
    pub fn wire(&self) -> RunView {
        let mut view = self.clone();
        for node in view.nodes.values_mut() {
            wire_node(node);
        }
        clamp_preview(
            &mut view.output,
            &mut view.preview,
            view.blob.as_ref(),
            &mut view.truncated,
        );
        view.settle_timer_wait();
        view
    }
}

/// 控制台视图的预览长度（#840）。
pub const WIRE_PREVIEW_CHARS: usize = 500;

fn truncate_chars(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

fn wire_node(node: &mut NodeView) {
    clamp_preview(
        &mut node.output,
        &mut node.preview,
        node.blob.as_ref(),
        &mut node.truncated,
    );
    // 输入与派发上下文的预览同样是控制面文本：和输出一样只留前 500 字符，
    // 完整值仍在 blob 里（#840 / #913）。
    if let Some(preview) = node.input_preview.take() {
        node.input_preview = Some(truncate_chars(&preview, WIRE_PREVIEW_CHARS));
    }
    if let Some(preview) = node.frame_preview.take() {
        node.frame_preview = Some(truncate_chars(&preview, WIRE_PREVIEW_CHARS));
    }
}

/// 大输出只留前 [`WIRE_PREVIEW_CHARS`] 个字符并标 `truncated`：run 视图与
/// 节点视图共用（#840 / #863）。内存视图保持不变，引擎 seed 仍要完整 output。
fn clamp_preview(
    output: &mut Option<Value>,
    preview: &mut Option<String>,
    blob: Option<&BlobRef>,
    truncated: &mut bool,
) {
    if let Some(value) = output.take() {
        let text = serde_json::to_string(&value).unwrap_or_default();
        *truncated = text.chars().count() > WIRE_PREVIEW_CHARS;
        *preview = Some(truncate_chars(&text, WIRE_PREVIEW_CHARS));
    } else if let Some(text) = preview.take() {
        *truncated = text.chars().count() > WIRE_PREVIEW_CHARS;
        *preview = Some(truncate_chars(&text, WIRE_PREVIEW_CHARS));
    }
    if blob.is_some() {
        *truncated = true;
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

#[cfg(test)]
mod tests;
