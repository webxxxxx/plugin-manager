//! durable activity 的持久工作实体（ADR-0083）。
//!
//! 这些类型只描述 flow 拥有的工作台账；Worker 只上报结果，不拥有这些状态。

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::flow::binding::ResolvedBinding;
use crate::flow::event::BlobRef;
use crate::flow::run::RunError;

/// 子 WorkUnit 的公开状态。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkUnitState {
    Queued,
    Running,
    Waiting,
    Completed,
    Failed,
    Cancelled,
}

impl WorkUnitState {
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }
}

/// Attempt 的状态。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttemptState {
    Queued,
    Leased,
    Completed,
    NeedsInput,
    Failed,
    Cancelled,
}

impl AttemptState {
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Completed | Self::NeedsInput | Self::Failed | Self::Cancelled
        )
    }
}

/// Worker finish 携带的结果状态（Attempt 的终态）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttemptOutcome {
    Completed,
    NeedsInput,
    Failed,
    Cancelled,
}

impl AttemptOutcome {
    pub fn state(self) -> AttemptState {
        match self {
            Self::Completed => AttemptState::Completed,
            Self::NeedsInput => AttemptState::NeedsInput,
            Self::Failed => AttemptState::Failed,
            Self::Cancelled => AttemptState::Cancelled,
        }
    }
}

/// 创建 Attempt 的原因；它不影响 Attempt 的状态，只用于审计与重试预算。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttemptCause {
    #[default]
    Initial,
    Retry,
    Answer,
    Recovery,
}

/// 一个 Attempt 的租约身份；新租约会带来新的 fence。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttemptLease {
    pub session_id: String,
    pub lease_id: String,
    pub fence: u64,
    pub lease_expires_at_ms: u64,
}

/// WorkUnit 创建时固定的策略；重试预算不随后续定义变更。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkPolicy {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
    #[serde(default)]
    pub retry_attempts: u8,
    #[serde(default)]
    pub retry_backoff_ms: u64,
}

/// activity 节点实例的工作单元；根 run 本身不在这里重复存一份。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WorkUnit {
    pub id: String,
    /// 根 run id；首期 activity 只在根 run 顶层，父级就是 run。
    pub parent_id: String,
    pub creation_key: String,
    pub node: String,
    /// 解析前的能力引用（`<capability>@<major>`）。ADR-0083 §4 要求旧
    /// work-bearing journal/snapshot 仍可重放，所以缺少该字段时按空串读。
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
    pub state: WorkUnitState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_attempt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<RunError>,
    /// 显式成功输出（恢复命令 `mark_success`）；普通 Worker finish 会由
    /// completed Attempt 的输出补齐到同一字段。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<WorkOutput>,
}

/// WorkUnit 的最终输出：`value` 允许是 JSON null（显式输出）；大值投影成
/// blob 时 `value` 置 null，读取端优先按 `blob` 解析。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WorkOutput {
    #[serde(default)]
    pub value: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blob: Option<BlobRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
}

/// Worker 对 WorkUnit 的一次有界执行。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Attempt {
    pub id: String,
    pub work_unit_id: String,
    pub ordinal: u32,
    pub state: AttemptState,
    #[serde(default)]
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
    pub lease: Option<AttemptLease>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cancel_requested: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_blob: Option<BlobRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_preview: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<RunError>,
    /// 自动重试的退避截止时刻；缺省表示立即可领取。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_before_ms: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestKind {
    Question,
    Approval,
    Gate,
    Recovery,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestGroupState {
    Open,
    Resolved,
    Closed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestState {
    Pending,
    Resolved,
    Cancelled,
}

/// 打开一个 RequestGroup 时提交的单个请求定义。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RequestSpec {
    pub id: String,
    pub kind: RequestKind,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default)]
    pub schema: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
}

/// 原子提交单元；来自 Worker finish 的 needs_input，或独立的门禁/恢复请求。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RequestGroupSpec {
    pub id: String,
    pub kind: RequestKind,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requests: Vec<RequestSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline_ms: Option<u64>,
}

/// RequestGroup 视图。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RequestGroup {
    pub id: String,
    pub work_unit_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt_id: Option<String>,
    pub kind: RequestKind,
    pub state: RequestGroupState,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requests: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub submission_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed_reason: Option<String>,
}

/// 单个等待项视图。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Request {
    pub id: String,
    pub group_id: String,
    pub work_unit_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt_id: Option<String>,
    pub kind: RequestKind,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default)]
    pub schema: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    pub state: RequestState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<Value>,
}

/// durable activity 的持久工作视图；根 WorkUnit 由 run 本身表示，不在这里重复存。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkView {
    /// 第一次 work 事件所属的 run；根 WorkUnit 即这个 id。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub run_id: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub work_units: BTreeMap<String, WorkUnit>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub attempts: BTreeMap<String, Attempt>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub request_groups: BTreeMap<String, RequestGroup>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub requests: BTreeMap<String, Request>,
    /// creation_key → work_unit_id；用于重放/恢复时避免重复创建。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub creation_index: BTreeMap<String, String>,
}
