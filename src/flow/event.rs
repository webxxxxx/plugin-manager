//! `flow/2.0` run 的事件 schema。
//!
//! 每条事件带 `v`、`seq`、`at`、`run_id`，事件体是 `type` + `payload`。
//! `seq`/`at` 由 journal 盖章，这里只定义形状；事件是 run 的唯一事实源，
//! run 视图由 [`crate::flow::run::project`] 从事件重建。
//!
//! 事件是 run 的唯一事实源；P1-C 增加了 `run.bound` 与
//! `node.attempt_failed`，P3（#725）增加了 `node.recovered` 以及
//! `run.paused` 的 `node` / `deadline_ms` / `signal` 字段。
//! 非 test 构建仍只由测试驱动，P4 接线后删除 `mod.rs` 的 dead-code 豁免（#726）。

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::binding::ResolvedBinding;
use super::journal::LimitHit;
use super::run::{PauseReason, RunError};
use super::work::{
    AttemptCause, AttemptOutcome, RequestGroupSpec, WorkOutput, WorkPolicy, WorkUnitState,
};

/// 事件 schema 版本。读到别的版本按损坏处理（fail closed）。
pub const SCHEMA: u32 = 1;

/// 单条事件的默认上限。journal 用 `flow_journal_max_event_bytes` 按 run 覆盖
/// （run 创建时写进 `journal.meta`）；写端超过上限会拒绝而不是写半条审计。
/// 大输出在写事件前先落到 run 的 blob 目录，事件里只有引用与 preview，所以
/// 这个上限管的是事件信封，不是节点输出的大小。
///
/// `flow_output_inline_bytes` 与它没有大小关系：投影时拿真实序列化后的事件做
/// 判断，内联放不下就改走 blob，blob 事件的 preview 也按同一上限收缩（#798）。
pub const MAX_EVENT_BYTES: usize = 64 * 1024;

/// per-run 事件信箱容量。满了再投递返回明确错误（不丢旧事件）。
pub const MAILBOX_CAPACITY: usize = 64;

/// 事件信箱里尚未消费的一条信号。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MailboxEvent {
    /// 入队时的 journal 事件序号（消费按它精确移除）。
    pub seq: u64,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(default)]
    pub payload: Value,
}

/// preview 的默认字节数：blob 投影时事件/视图里只保留完整序列化文本的前 8 KiB。
/// 它是上限不是承诺：单条事件上限更小时，投影会把 preview 再缩短（#798）。
pub const PREVIEW_BYTES: usize = 8 * 1024;

/// 大对象的内容寻址引用（输出 blob 投影，ADR-0065 §12）。
///
/// 完整值在 `<journal-root>/<run>/blobs/<hex>`，事件与 run 视图只带这个引用；
/// `bytes` 是完整序列化字节数，读回时用它校验文件没有被截断。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlobRef {
    /// `sha256:<64 hex>`。
    pub id: String,
    /// 完整序列化字节数。
    pub bytes: usize,
}

/// blob 引用的 hex 部分：接受 `sha256:<64 hex>` 与裸 64 位 hex；形状不对
/// 返回 `None`（读端据此 fail closed）。
pub fn blob_hex(id: &str) -> Option<&str> {
    let hex = id.strip_prefix("sha256:").unwrap_or(id);
    (hex.len() == 64 && hex.bytes().all(|byte| byte.is_ascii_hexdigit())).then_some(hex)
}

/// 序列化文本的前 `max` 字节，按 UTF-8 字符边界截断。
///
/// preview 会再被 JSON 转义一次（引号、反斜杠变成两字节），所以调用方必须把
/// 装进事件后的真实序列化长度算进去，不能只按这里的字节数预留。
pub fn preview_text_within(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let mut end = max;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_string()
}

/// 一条 journal 事件。`type` + `payload` 由 [`EventKind`] 平铺在同一层。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Event {
    pub v: u32,
    pub seq: u64,
    pub at: String,
    pub run_id: String,
    #[serde(flatten)]
    pub kind: EventKind,
}

impl Event {
    pub fn new(seq: u64, at: String, run_id: String, kind: EventKind) -> Event {
        Event {
            v: SCHEMA,
            seq,
            at,
            run_id,
            kind,
        }
    }

    /// 必须在继续执行前落盘的事件；journal 在 `tick` 模式下据此决定是否 fsync。
    pub fn is_barrier(&self) -> bool {
        matches!(
            self.kind,
            EventKind::RunQueued(_)
                | EventKind::RunBound(_)
                | EventKind::RunStarted
                | EventKind::RunPaused(_)
                | EventKind::RunParked(_)
                | EventKind::RunResumed
                | EventKind::RunSucceeded(_)
                | EventKind::RunFailed(_)
                | EventKind::RunCancelled(_)
                | EventKind::NodeStarted(_)
                | EventKind::NodeSucceeded(_)
                | EventKind::NodeFailed(_)
                | EventKind::NodeRecovered(_)
                | EventKind::SignalQueued(_)
                | EventKind::SignalConsumed(_)
                | EventKind::WorkUnitOpened(_)
                | EventKind::WorkUnitChanged(_)
                | EventKind::AttemptQueued(_)
                | EventKind::AttemptLeased(_)
                | EventKind::AttemptCancelRequested(_)
                | EventKind::AttemptFinished(_)
                | EventKind::AttemptLeaseLost(_)
                | EventKind::RequestGroupOpened(_)
                | EventKind::RequestGroupResolved(_)
                | EventKind::RequestGroupClosed(_)
        )
    }
}

/// 事件类型与各自的 payload。`type` 是平铺标签，payload 是它的内容。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "payload")]
pub enum EventKind {
    #[serde(rename = "run.queued")]
    RunQueued(RunQueued),
    /// run 起点解析出的 provider 绑定；写在 `run.started` 之前。
    #[serde(rename = "run.bound")]
    RunBound(RunBound),
    #[serde(rename = "run.started")]
    RunStarted,
    #[serde(rename = "run.paused")]
    RunPaused(RunPaused),
    /// 根 run 停在 durable activity 上：图线程退出，等待 Worker 完成。
    #[serde(rename = "run.parked")]
    RunParked(RunParked),
    #[serde(rename = "run.resumed")]
    RunResumed,
    /// 操作员从失败节点重试一条 `failed` run（#829）。
    #[serde(rename = "run.retried")]
    RunRetried(RunRetried),
    #[serde(rename = "run.succeeded")]
    RunSucceeded(RunSucceeded),
    #[serde(rename = "run.failed")]
    RunFailed(RunFailed),
    #[serde(rename = "run.cancelled")]
    RunCancelled(RunCancelled),
    #[serde(rename = "node.started")]
    NodeStarted(NodeStarted),
    /// attempt 失败但还有下一次；节点保持 started，不落终态。
    #[serde(rename = "node.attempt_failed")]
    NodeAttemptFailed(NodeAttemptFailed),
    #[serde(rename = "node.succeeded")]
    NodeSucceeded(NodeSucceeded),
    #[serde(rename = "node.failed")]
    NodeFailed(NodeFailed),
    #[serde(rename = "node.skipped")]
    NodeSkipped(NodeSkipped),
    /// 操作员对 in-flight 节点的恢复裁决（`flow.recover`）。
    #[serde(rename = "node.recovered")]
    NodeRecovered(NodeRecovered),
    /// 输出保留策略的审计事件（#801）：只做逻辑删除，blob 由 GC 回收。
    #[serde(rename = "output.pruned")]
    OutputPruned(OutputPruned),
    /// journal 内部事件：compact 后旧段被折算成 snapshot，缺口由它解释。
    #[serde(rename = "journal.truncated")]
    JournalTruncated(JournalTruncated),
    /// 信号按 name 进入 per-run 持久事件信箱（早到不丢、FIFO）。
    #[serde(rename = "signal.queued")]
    SignalQueued(SignalQueued),
    /// 一条信箱事件被等待节点消费（按入队 seq 移除）。
    #[serde(rename = "signal.consumed")]
    SignalConsumed(SignalConsumed),
    /// activity 节点实例的持久工作单元打开（同一事件创建初始排队的 Attempt）。
    #[serde(rename = "workunit.opened")]
    WorkUnitOpened(WorkUnitOpened),
    /// flow 显式结束一个没有活跃 Attempt 的 WorkUnit。
    #[serde(rename = "workunit.changed")]
    WorkUnitChanged(WorkUnitChanged),
    /// 为同一 WorkUnit 创建下一次 Attempt（重试/回答/恢复）。
    #[serde(rename = "attempt.queued")]
    AttemptQueued(AttemptQueued),
    /// Worker 获得 Attempt 的租约与单调 fence。
    #[serde(rename = "attempt.leased")]
    AttemptLeased(AttemptLeased),
    /// 操作员/flow 要求取消一个 Attempt；Worker 在 heartbeat 响应里看到它。
    #[serde(rename = "attempt.cancel_requested")]
    AttemptCancelRequested(AttemptCancelRequested),
    /// Worker finish 的结构化结果；needs_input 可原子携带一个 RequestGroup。
    #[serde(rename = "attempt.finished")]
    AttemptFinished(AttemptFinished),
    /// 租约过期或 daemon 重启后结算未完成的 Attempt。
    #[serde(rename = "attempt.lease_lost")]
    AttemptLeaseLost(AttemptLeaseLost),
    /// 没有活跃 Attempt 的持久等待组（门禁/恢复等）。
    #[serde(rename = "request_group.opened")]
    RequestGroupOpened(RequestGroupOpened),
    /// 一次原子提交解决整个 RequestGroup。
    #[serde(rename = "request_group.resolved")]
    RequestGroupResolved(RequestGroupResolved),
    /// 未回答的 RequestGroup 因取消/到期而关闭。
    #[serde(rename = "request_group.closed")]
    RequestGroupClosed(RequestGroupClosed),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RunQueued {
    /// 这条 run 的 flow id。
    pub flow: String,
    /// 启动时绑定的 flow 版本。
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<Value>,
    /// 起跑时解析好的 `contract.params`（含默认值）；`/params` 作用域的来源。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger: Option<Value>,
    /// 调用方给的绑定清单（未解析）；解析结果在 `run.bound`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bindings: Option<Value>,
    /// 父 run id；根 run 为 `None`。子 run 由父 run 的引擎驱动，`recover`
    /// 只恢复根 run，不单独给子 run 起 worker。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RunBound {
    /// `uses` → 解析结果；飞行中不替换。
    pub bindings: BTreeMap<String, ResolvedBinding>,
}

/// 从失败节点继续同一条 run：`node` 是被选中的失败节点，`nodes` 是沿顶层图
/// 从它可达的节点（含自身）。投影把这些节点重置为 `Pending` 后重新派发，
/// 已成功节点保持 seed，不重跑。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RunRetried {
    pub node: String,
    pub nodes: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RunPaused {
    pub reason: PauseReason,
    /// 停在哪个节点。gate 也记，但 gate 还没写 `node.started`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<String>,
    /// 本次暂停的一次性令牌；提交/批准/信号都按它幂等。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_id: Option<String>,
    /// human 的表单 schema，或 wait 节点显式声明的 `form.schema`（原样进事件，供渲染）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub form: Option<Value>,
    /// human 节点 `display` 映射在暂停时的求值结果（字段名 → 值），供审核页只读展示。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display: Option<Value>,
    /// 超时/wait 的绝对毫秒时间。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline_ms: Option<u64>,
    /// wait 的信号名。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signal: Option<String>,
    /// wait 节点未声明显式 `form.schema` 时，从下游引用推导出的 payload 字段
    /// schema（#828）：只在 `reason = wait` 且下游确实引用了该节点输出时出现。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signal_schema: Option<Value>,
    /// 暂停发生在子 run 里时，子 run 的 id；提交/信号/裁决都路由到它。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child_run: Option<String>,
    /// 子 run 的暂停令牌。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child_wait_id: Option<String>,
    /// journal 上限现场（#800）；只在 `reason = journal_limit` 时出现。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub journal_limit: Option<LimitHit>,
}

/// `run.parked` 的现场：停在哪个 activity 节点、对应的子 WorkUnit。
///
/// 与旧的 `run.paused` 分开投影：Parked 不复用 `pause_reason`，也不走旧
/// `paused(interrupted)` 的自动恢复。仍复用 `run.resumed` 表示从 Parked 回到
/// Running。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RunParked {
    pub node: String,
    pub work_unit_id: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RunSucceeded {
    /// 未超内联上限时的完整输出；超限时是 `None`，完整值在 [`BlobRef`] 指向的文件里。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<Value>,
    /// 输出超过 `flow_output_inline_bytes` 时的 blob 引用。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blob: Option<BlobRef>,
    /// blob 投影时的输出预览（完整序列化文本的前 8 KiB）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
    /// 有被 `on_error: continue` 容忍的失败（含区域/子流内部传播上来的）。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub partial: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RunFailed {
    pub error: RunError,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RunCancelled {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SignalQueued {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(default)]
    pub payload: Value,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SignalConsumed {
    pub seq: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NodeStarted {
    pub node: String,
    /// 第几次尝试/轮次，从 1 开始；同一节点在 loop/map 每轮再次执行都会递增。
    pub attempt: u32,
    /// 准入记录：join 模式与每条入边的 on/when/armed（IR 规格 §6）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admission: Option<Value>,
    /// 这一轮派发实际收到的输入（task 是 `in` 映射的求值结果，subflow 是
    /// `in` 的值）。超过内联预算时这里是 `None`，完整值在 [`BlobRef`] 里。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<Value>,
    /// 输入超过内联预算时的 blob 引用。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_blob: Option<BlobRef>,
    /// blob 投影时的输入预览（完整序列化文本的前 8 KiB）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_preview: Option<String>,
    /// 派发时的求值上下文：`{"frame": …, "item": …, "index": …}`，有几个记几个。
    ///
    /// `value` / `wait` / `human` / `region` 没有 `in`，它们读到的就是这几个根；
    /// 记下来运行图才能显示真实的 `/frame/input`、`/item`、`/index`，而不是等
    /// 节点输出被保留策略删掉后再去猜（#903 / #913）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame: Option<Value>,
    /// 上下文超过内联预算时的 blob 引用。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_blob: Option<BlobRef>,
    /// blob 投影时的上下文预览。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_preview: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NodeAttemptFailed {
    pub node: String,
    /// 这次失败的 attempt 序号。
    pub attempt: u32,
    pub error: RunError,
    /// 下一次派发前的退避。
    #[serde(default)]
    pub retry_in_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NodeSucceeded {
    pub node: String,
    pub attempt: u32,
    /// 未超内联上限时的完整输出；超限时是 `None`，完整值在 [`BlobRef`] 指向的文件里。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<Value>,
    /// 输出超过 `flow_output_inline_bytes` 时的 blob 引用。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blob: Option<BlobRef>,
    /// blob 投影时的输出预览（完整序列化文本的前 8 KiB）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
    /// 输出来自 run 内缓存、没有派发 provider。
    #[serde(default)]
    pub cached: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NodeFailed {
    pub node: String,
    pub attempt: u32,
    pub error: RunError,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NodeSkipped {
    pub node: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reason: String,
    /// 跳过时的准入记录（含各边 armed 与 join 结果）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admission: Option<Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct JournalTruncated {
    pub from: u64,
    pub to: u64,
}

/// `output.pruned` 的作用域（#801）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PruneScope {
    /// 成功迭代构造结算前的一个 item：map 每项 / loop 每轮 / recursion 的
    /// `iterate` 每轮与 `recurse` 每帧（#816）。
    LoopItem,
    /// run 终态后的一条 node 输出。
    Step,
}

/// 逻辑删除一条输出 blob 的审计记录（#801）。
///
/// 事件与历史 `node.succeeded` 都保留；视图把对应节点标成 `pruned`、清掉
/// `blob` 但保留 `preview`，blob 文件由 [`crate::flow::journal::JournalStore`]
/// 按「journal 里是否还有非 prune 引用」回收。写入点有两个：成功迭代构造的
/// 边界（`loop_items`，覆盖 map/loop/recursion 帧）与 run 终态（`step_output`）。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OutputPruned {
    pub scope: PruneScope,
    /// 被清掉输出的事件 id：`node.succeeded` 里的同一个 `node`（含帧前缀）。
    pub node: String,
    /// 迭代 item 序号：map/loop/`iterate` 从 1 开始，`recurse` 是帧深度、
    /// 从 0 开始；`scope = step` 时没有。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item: Option<u32>,
    /// 被释放的 blob 引用；只用于审计与校验，GC 按 `node` 归属删文件。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blob: Option<BlobRef>,
    /// `loop_items` / `step_output`：解释这次 prune 来自哪个策略。
    pub reason: String,
}

/// 操作员对未知 in-flight 节点的裁决。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryAction {
    /// 重新派发；attempt 继续递增，重试预算不重置。
    Retry,
    /// 结算为失败，detail 写明是操作员裁决。
    Fail,
    /// 用操作员给的 mapped output 直接结算，不再跑 `out` 映射。
    Success,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NodeRecovered {
    pub node: String,
    /// 被裁决的那次 attempt。
    pub attempt: u32,
    pub action: RecoveryAction,
    /// `success` 必带；`null` 也是显式值。`retry` / `fail` 不带。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<Value>,
    /// `success` 输出超过内联预算时的 blob 引用（#814）：事件只留引用 + preview。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blob: Option<BlobRef>,
    /// blob 投影时的输出预览。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// 打开一个 activity 节点实例的持久工作单元；初始 Attempt 在同一事件排队。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WorkUnitOpened {
    pub work_unit_id: String,
    /// 根 run id；首期 activity 只在根 run 顶层。
    pub parent_id: String,
    pub creation_key: String,
    pub node: String,
    /// 与 [`WorkUnit`](crate::flow::work::WorkUnit) 的 `uses` 同义；旧事件按空串读。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub uses: String,
    pub revision: String,
    pub binding: ResolvedBinding,
    pub policy: WorkPolicy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_blob: Option<BlobRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_preview: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_context: Option<Value>,
    pub attempt_id: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WorkUnitChanged {
    pub work_unit_id: String,
    pub state: WorkUnitState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<RunError>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<WorkOutput>,
}

/// 为同一 WorkUnit 创建下一次 Attempt（重试/回答/恢复）。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AttemptQueued {
    pub work_unit_id: String,
    pub attempt_id: String,
    pub ordinal: u32,
    pub cause: AttemptCause,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_blob: Option<BlobRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_preview: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_context: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_before_ms: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AttemptLeased {
    pub work_unit_id: String,
    pub attempt_id: String,
    pub session_id: String,
    pub lease_id: String,
    pub fence: u64,
    pub lease_expires_at_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttemptCancelRequested {
    pub work_unit_id: String,
    pub attempt_id: String,
}

/// Worker finish 的结构化结果；needs_input 可原子携带一个 RequestGroup。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AttemptFinished {
    pub work_unit_id: String,
    pub attempt_id: String,
    pub fence: u64,
    pub status: AttemptOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_blob: Option<BlobRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_preview: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<RunError>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_group: Option<RequestGroupSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_context: Option<Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AttemptLeaseLost {
    pub work_unit_id: String,
    pub attempt_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<RunError>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RequestGroupOpened {
    pub work_unit_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt_id: Option<String>,
    pub group: RequestGroupSpec,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RequestGroupResolved {
    pub group_id: String,
    pub submission_id: String,
    pub answers: BTreeMap<String, Value>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestGroupClosed {
    pub group_id: String,
    pub reason: String,
}

#[cfg(test)]
mod tests {
    use super::*;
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
                params: None,
                trigger: None,
                bindings: None,
                parent: None,
            }),
        )
    }

    #[test]
    fn events_round_trip_through_json() {
        let event = queued();
        let text = serde_json::to_value(&event).expect("json");
        assert_eq!(text["type"], "run.queued");
        assert_eq!(text["payload"]["flow"], "demo");
        assert_eq!(text["run_id"], "r-1");
        let back: Event = serde_json::from_value(text).expect("event");
        assert_eq!(back, event);
    }

    /// `parent` 是父子关系的唯一标记：根 run 省略该字段，子 run 带父 run id；
    /// 没有该字段的旧事件按根 run 读（`serde(default)`）。
    #[test]
    fn a_child_run_records_its_parent_and_a_root_run_omits_it() {
        let root = queued();
        let text = serde_json::to_value(&root).expect("json");
        assert!(text["payload"].get("parent").is_none());

        let mut child = queued();
        if let EventKind::RunQueued(queued) = &mut child.kind {
            queued.parent = Some("r-1".into());
        }
        let text = serde_json::to_value(&child).expect("json");
        assert_eq!(text["payload"]["parent"], "r-1");
        assert_eq!(serde_json::from_value::<Event>(text).expect("event"), child);

        let mut legacy = serde_json::to_value(&root).expect("json");
        legacy["payload"]
            .as_object_mut()
            .expect("payload")
            .remove("parent");
        assert_eq!(
            serde_json::from_value::<Event>(legacy).expect("event"),
            root
        );
    }

    #[test]
    fn unit_events_carry_only_the_type() {
        let event = Event::new(
            2,
            "2026-12-08T00:00:01Z".into(),
            "r-1".into(),
            EventKind::RunStarted,
        );
        let text = serde_json::to_value(&event).expect("json");
        assert_eq!(text["type"], "run.started");
        assert!(text.get("payload").is_none());
        let back: Event = serde_json::from_value(text).expect("event");
        assert_eq!(back, event);
    }

    #[test]
    fn barrier_events_are_the_ones_written_before_progress() {
        assert!(queued().is_barrier());
        assert!(!Event::new(
            3,
            "2026-12-08T00:00:02Z".into(),
            "r-1".into(),
            EventKind::NodeSkipped(NodeSkipped {
                node: "x".into(),
                reason: String::new(),
                admission: None,
            }),
        )
        .is_barrier());
    }

    #[test]
    fn output_pruned_carries_scope_owner_blob_and_reason() {
        let pruned = Event::new(
            4,
            "2026-12-08T00:00:03Z".into(),
            "r-1".into(),
            EventKind::OutputPruned(OutputPruned {
                scope: PruneScope::LoopItem,
                node: "loop#2/big".into(),
                item: Some(2),
                blob: Some(BlobRef {
                    id: format!("sha256:{}", "a".repeat(64)),
                    bytes: 9000,
                }),
                reason: "loop_items".into(),
            }),
        );
        assert!(!pruned.is_barrier(), "prune 是审计事件，不是落盘屏障");
        let text = serde_json::to_value(&pruned).expect("json");
        assert_eq!(text["type"], "output.pruned");
        assert_eq!(text["payload"]["scope"], "loop_item");
        assert_eq!(text["payload"]["node"], "loop#2/big");
        assert_eq!(text["payload"]["item"], 2);
        assert_eq!(text["payload"]["blob"]["bytes"], 9000);
        assert_eq!(text["payload"]["reason"], "loop_items");
        assert_eq!(
            serde_json::from_value::<Event>(text).expect("event"),
            pruned
        );

        // `scope = step` 没有 item；字段可省略。
        let step = Event::new(
            5,
            "2026-12-08T00:00:04Z".into(),
            "r-1".into(),
            EventKind::OutputPruned(OutputPruned {
                scope: PruneScope::Step,
                node: "big".into(),
                item: None,
                blob: None,
                reason: "step_output".into(),
            }),
        );
        let text = serde_json::to_value(&step).expect("json");
        assert_eq!(text["payload"]["scope"], "step");
        assert!(text["payload"].get("item").is_none());
        assert!(text["payload"].get("blob").is_none());
        assert_eq!(serde_json::from_value::<Event>(text).expect("event"), step);
    }

    #[test]
    fn binding_and_retry_events_round_trip() {
        let mut bindings = std::collections::BTreeMap::new();
        bindings.insert(
            "echo@1".to_string(),
            super::super::binding::ResolvedBinding {
                provider: "test:echo".into(),
                version: "1.0.0".into(),
                effect: super::super::doc::Effect::Read,
                idempotent: true,
                stream: false,
            },
        );
        let bound = Event::new(
            2,
            "2026-12-08T00:00:01Z".into(),
            "r-1".into(),
            EventKind::RunBound(RunBound {
                bindings: bindings.clone(),
            }),
        );
        assert!(bound.is_barrier());
        let text = serde_json::to_value(&bound).expect("json");
        assert_eq!(text["type"], "run.bound");
        assert_eq!(
            text["payload"]["bindings"]["echo@1"]["provider"],
            "test:echo"
        );
        assert_eq!(serde_json::from_value::<Event>(text).expect("event"), bound);

        let failed = Event::new(
            3,
            "2026-12-08T00:00:02Z".into(),
            "r-1".into(),
            EventKind::NodeAttemptFailed(NodeAttemptFailed {
                node: "echo".into(),
                attempt: 1,
                error: RunError {
                    class: "busy".into(),
                    detail: "try again".into(),
                },
                retry_in_ms: 250,
            }),
        );
        assert!(!failed.is_barrier());
        let text = serde_json::to_value(&failed).expect("json");
        assert_eq!(text["type"], "node.attempt_failed");
        assert_eq!(
            serde_json::from_value::<Event>(text).expect("event"),
            failed
        );
    }
}
