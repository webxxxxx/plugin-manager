//! Run records: the serialized shape of one flow execution (#490).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// A run's lifecycle. `partial` is a flag on the record, not a state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RunState {
    Queued,
    Running,
    /// 人工闸门前停住：不占运行名额、墙钟暂停，等 `flow.approve`（#591）。
    Paused,
    Succeeded,
    Failed,
    Cancelled,
}

impl RunState {
    pub fn as_str(self) -> &'static str {
        match self {
            RunState::Queued => "queued",
            RunState::Running => "running",
            RunState::Paused => "paused",
            RunState::Succeeded => "succeeded",
            RunState::Failed => "failed",
            RunState::Cancelled => "cancelled",
        }
    }

    pub fn is_finished(self) -> bool {
        matches!(
            self,
            RunState::Succeeded | RunState::Failed | RunState::Cancelled
        )
    }
}

/// One step's state. `skipped` is not a failure class; it is a graph decision.
/// RunRecord.pause_reason 的取值（#692）。旧记录为 None，按 gate 处理。
pub const PAUSE_GATE: &str = "gate";
pub const PAUSE_INTERRUPTED: &str = "interrupted";
pub const PAUSE_JOURNAL_LIMIT: &str = "journal_limit";
/// 操作员从控制台手动暂停的 run；与 gate/interrupted 不同，恢复时直接续跑。
pub const PAUSE_MANUAL: &str = "manual";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StepState {
    Pending,
    Running,
    Succeeded,
    Failed,
    Skipped,
    Cancelled,
}

impl StepState {
    pub fn as_str(self) -> &'static str {
        match self {
            StepState::Pending => "pending",
            StepState::Running => "running",
            StepState::Succeeded => "succeeded",
            StepState::Failed => "failed",
            StepState::Skipped => "skipped",
            StepState::Cancelled => "cancelled",
        }
    }

    /// A step whose outcome no longer changes. `pending`/`running` are the only
    /// states a scheduler may still act on.
    pub fn is_settled(self) -> bool {
        !matches!(self, StepState::Pending | StepState::Running)
    }
}

/// What started a run. 487 fills the manual/timer variants; 498 already records
/// the shape so the file format does not change when triggers land.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Trigger {
    Capability {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        call: Option<u64>,
    },
    Manual {
        source: String,
    },
    Timer {
        schedule: String,
    },
}

/// Why a step was skipped.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SkipReason {
    /// The step's `when` evaluated to false.
    When,
    /// The fan-in policy did not admit the step.
    Join,
    /// The run was cancelled before the step started.
    Cancel,
}

/// Which terminal hook fired: a success notification or a failure one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NotificationKind {
    #[default]
    Complete,
    Error,
}

/// The `notification` slot (#486). The run finish writes `pending`; the engine
/// rewrites it once the capability call settles.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NotificationState {
    Pending,
    Succeeded,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Notification {
    #[serde(default)]
    pub kind: NotificationKind,
    #[serde(default)]
    pub target: String,
    pub state: NotificationState,
    #[serde(default)]
    pub attempts: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub class: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rejection: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default)]
    pub started_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_bytes: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunError {
    pub class: String,
    pub detail: String,
}

/// `loop` aggregate for one looped step (490 §5): counts plus the first 32
/// item failures.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoopRecord {
    pub total: u32,
    pub filtered: u32,
    pub succeeded: u32,
    pub failed: u32,
    /// Declared item concurrency (`loop.parallel`); 1 for records written
    /// before #582.
    #[serde(default = "default_parallel")]
    pub parallel: u32,
    pub failures: Vec<LoopFailure>,
}

fn default_parallel() -> u32 {
    1
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepeatRecord {
    pub rounds: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoopFailure {
    pub index: u32,
    pub class: String,
    /// 失败的可读原因；旧记录没有该字段时为空（#587）。
    #[serde(default)]
    pub detail: String,
}

/// One event recorded while a step's call was in flight (#523).
///
/// `data` is the event payload as JSON text, truncated to the same 8 KiB
/// preview the step output uses; `bytes` is the full payload length. `seq` and
/// `at_ms` are stamped by the engine when it accepts the event (relative to the
/// step's first dispatch), never by the producer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepEvent {
    pub seq: u32,
    pub attempt: u32,
    pub at_ms: u64,
    pub kind: String,
    pub data: String,
    pub bytes: usize,
}

fn is_zero(value: &u32) -> bool {
    *value == 0
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// #625: the admission decision for one step.
///
/// Present when the step reached its readiness barrier; absent for a step that
/// never became ready (for example, cancelled before admission). `when` is
/// absent when the join denied the step (the condition was not evaluated) or
/// the step declares no `when`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdmissionRecord {
    /// The effective join mode: `all_success`, `any_success`, `quorum`,
    /// `best_effort` or `no_failure`.
    pub join: String,
    /// Only present for `quorum`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count: Option<u32>,
    /// Whether the join admitted the step.
    pub admitted: bool,
    /// Each declared `needs` id and its settled state at admission time.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub needs: BTreeMap<String, String>,
    /// The `when` result; absent when it was not evaluated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when: Option<bool>,
}

/// One step in a run record. The full output is never persisted: only its byte
/// count, the first 8 KiB, and the `$blob` id when the value is one.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StepRecord {
    pub id: String,
    /// `"<service>.<capability>"`；值节点没有 target，因此该字段在记录里省略（#601）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    pub state: StepState,
    pub attempts: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub class: Option<String>,
    /// 失败的可读原因，供控制台排查。
    /// 旧记录没有该字段时为 `None`；未失败的步骤也不写，重试成功的步骤不会残留上一次的 detail。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip_reason: Option<SkipReason>,
    /// #625: why the step was admitted or skipped at the barrier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admission: Option<AdmissionRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_bytes: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_preview: Option<String>,
    /// 这次派发的输入示意（序列化后前 8 KiB）；旧记录没有该字段。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_preview: Option<String>,
    #[serde(default)]
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blob: Option<String>,
    /// The bounded events this step recorded; empty entries are omitted.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<StepEvent>,
    /// Events that did not fit the per-step or per-run budget were dropped.
    #[serde(default, skip_serializing_if = "is_false")]
    pub events_truncated: bool,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub events_dropped: u32,
    #[serde(default, rename = "loop", skip_serializing_if = "Option::is_none")]
    pub loop_: Option<LoopRecord>,
    /// Inherited from the journal instead of running again.
    #[serde(default)]
    pub resumed: bool,
    /// 条件循环的轮数汇总（#592）；非 repeat step 为 None。
    #[serde(default, rename = "repeat", skip_serializing_if = "Option::is_none")]
    pub repeat_: Option<RepeatRecord>,
    /// 这次输出来自缓存而不是调用（#594）。
    #[serde(default, skip_serializing_if = "is_false")]
    pub cached: bool,
    /// 首次就绪 → 首次派发的等待毫秒数（#585）；不含重试退避。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue_ms: Option<u64>,
    /// 这一步的终态由 `flow.recover --success` 给出（#692）：输出是操作员
    /// 提供的 mapped output，不是能力调用结果。
    #[serde(default, skip_serializing_if = "is_false")]
    pub operator: bool,
}

/// The persisted run record, schema 1.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RunRecord {
    pub schema: u32,
    pub id: String,
    pub flow: String,
    pub trigger: Trigger,
    pub state: RunState,
    #[serde(default)]
    pub partial: bool,
    #[serde(default)]
    pub input_bytes: usize,
    /// 输入示意：序列化后的前 8 KiB（#579）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_preview: Option<String>,
    /// 输入是否被截断（预览放不下）。
    #[serde(default)]
    pub input_truncated: bool,
    /// 超限输入的完整内容，`sha256:<hex>` 引用（#579）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_blob: Option<String>,
    pub queued_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<String>,
    #[serde(default)]
    pub steps: Vec<StepRecord>,
    #[serde(default)]
    pub error: Option<RunError>,
    #[serde(default)]
    pub notification: Option<Notification>,
    /// The run this one continues from; absent for a fresh run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resumed_from: Option<String>,
    /// 重跑（或恢复）的起点 step（#593）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resumed_step: Option<String>,
    /// 重跑的起点 loop item（#693，来自 --from step#item）；非 loop 恢复为 None。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resumed_item: Option<u64>,
    /// 子流的父 run / 父 step（#589）；顶层 run 为 None。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_run: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_step: Option<String>,
    /// 这一次派发的坐标（#700）：父 step 的 attempt、loop item、repeat round。
    /// 与父 journal 的 `step.dispatched` 一起构成子 run 的确定性身份。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_attempt: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_item: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_round: Option<u64>,
    /// 终态 reply 的 blob 引用（#700）：子 run 的父 step 崩溃后靠它重接 reply。
    /// 只对 succeeded 且输出写成功的 run 有值；blob 缺失时父侧 fail closed。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_blob: Option<String>,
    /// The resume was forced past the effect gate.
    #[serde(default)]
    pub resumed_force: bool,
    /// 人工闸门：暂停于哪一步、什么时候批准、批准备注（#591）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate_step: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paused_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approved_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approve_note: Option<String>,
    /// 每一道闸门的批准记录（#591）：多道闸门不会互相覆盖。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub approvals: Vec<GateApproval>,
    /// 暂停原因（#692）：`gate` 只等 `flow.approve`；`interrupted` 有未知
    /// 副作用，等 `flow.recover`；`journal_limit` 等 `flow.journal.compact`
    /// 或提额。旧记录没有该字段时为 `None`（等价于 gate）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pause_reason: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GateApproval {
    pub step: String,
    pub approved_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl RunRecord {
    /// The step a `flow.run` detail view shows; absent id means the record is
    /// malformed. A run always has at least one step (the loader rejected an
    /// empty `steps` array).
    #[allow(dead_code)] // the run-detail projection reads it
    pub fn step(&self, id: &str) -> Option<&StepRecord> {
        self.steps.iter().find(|step| step.id == id)
    }
}
