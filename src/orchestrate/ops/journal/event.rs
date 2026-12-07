//! journal 事件 schema（#691，ADR-0055 §3）。
//!
//! 一行一个 JSON。大对象（step 输入/输出）先写内容寻址 blob，journal 只存
//! `sha256:` 引用；单行有 [`MAX_EVENT_BYTES`] 上限。事件里的 `seq`、`at`、
//! `run`、`v` 由 store 盖章，调用方只给 [`EventKind`]。

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::orchestrate::model::run::{NotificationKind, RunError, RunState, StepState};

/// 事件 schema 版本。读到别的版本按损坏处理（fail closed）。
pub const SCHEMA: u32 = 1;

/// 单行上限。超过它的值必须先写成 blob；宁可拒绝也不写一条放不下的审计。
pub const MAX_EVENT_BYTES: usize = 64 * 1024;

/// 一条 journal 事件。字段与 ADR-0055 §3 的示例一致；`type` 由内部标签枚举
/// 经 `flatten` 平铺在同一层。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Event {
    pub v: u32,
    pub seq: u64,
    pub at: String,
    pub run: String,
    #[serde(flatten)]
    pub kind: EventKind,
}

impl Event {
    pub fn new(seq: u64, at: String, run: String, kind: EventKind) -> Event {
        Event {
            v: SCHEMA,
            seq,
            at,
            run,
            kind,
        }
    }

    /// 强制 fsync 的事件集合（ADR-0055 §4）。`event` 模式下这些事件 append
    /// 后立即落盘；`tick` 模式下它们只把 writer 标脏，由 `commit` 统一落盘。
    pub fn is_forced(&self) -> bool {
        self.kind.is_forced()
    }
}

/// 事件类型与各自的字段。`type` 是 JSON 里的平铺标签（内部标签枚举 + flatten）。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum EventKind {
    #[serde(rename = "run.queued")]
    RunQueued {
        /// 这条 run 的 flow 服务 id；恢复要按它找回定义（#692）。
        #[serde(default)]
        flow: String,
        /// 输入 blob 的 `sha256:` 引用；输入为空时也可以缺省。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        input: Option<String>,
        #[serde(default)]
        trigger: Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        revision: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        binding: Option<String>,
        /// 子流的父 run / 父 step（#589）；顶层 run 缺省。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent_run: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent_step: Option<String>,
        /// 这一次派发的坐标（#700），与父 journal 的 `step.dispatched` 对齐。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent_attempt: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent_item: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent_round: Option<u64>,
    },
    #[serde(rename = "run.started")]
    RunStarted,
    #[serde(rename = "step.admitted")]
    StepAdmitted {
        step: String,
        join: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        count: Option<u32>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        needs: BTreeMap<String, String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        when: Option<bool>,
    },
    #[serde(rename = "step.dispatched")]
    StepDispatched {
        step: String,
        /// `"<service>.<capability>"`；值节点没有 target。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<String>,
        attempt: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        item: Option<u64>,
        /// 解析后的调用输入 blob。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        input: Option<String>,
        /// 能力调用 id（`c-...`）。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        call: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        capability_version: Option<String>,
        /// 派发时使用的 flow revision（`sha256:` 引用），供 verify replay 对齐。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        revision: Option<String>,
        /// 恢复重试沿用的幂等键（#692）：同一 step/item 的所有 attempt 共用一个
        /// 键，至少一次投递靠它收敛。能力契约是 `idempotent: true` 时才有。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        idempotency: Option<String>,
        /// repeat 的第几轮（1 起）；loop item 用 `item`，两者互斥（#693）。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        round: Option<u64>,
        /// 这次派发预分配给子 run 的 id（#700）；非复合调用缺省。
        /// 父 step 恢复时靠它认出「这一次派发」已经创建了哪条 child。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        child: Option<String>,
    },
    #[serde(rename = "step.completed")]
    StepCompleted {
        step: String,
        attempt: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        item: Option<u64>,
        state: StepState,
        /// 调用结果 blob。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        class: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
        /// `flow.recover --success` 写出的完成：输出由操作员给出（#692）。
        #[serde(default)]
        operator: bool,
        /// repeat 的第几轮（1 起）；loop item 用 `item`（#693）。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        round: Option<u64>,
    },
    #[serde(rename = "step.settled")]
    StepSettled {
        step: String,
        state: StepState,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        item: Option<u64>,
        /// repeat 的第几轮（1 起）；loop item 用 `item`（#693）。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        round: Option<u64>,
        /// mapped output（下游 `/steps/<id>/output` 看到的值）的 blob。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output: Option<String>,
        #[serde(default)]
        cached: bool,
        #[serde(default)]
        resumed: bool,
        /// item settle 的失败类别/原因（被容忍的 item 失败，供 replay 重建，#693）。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        class: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
    },
    #[serde(rename = "gate.paused")]
    GatePaused {
        step: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
    #[serde(rename = "gate.approved")]
    GateApproved {
        step: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
    #[serde(rename = "run.paused")]
    RunPaused {
        reason: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from: Option<String>,
    },
    #[serde(rename = "run.resumed")]
    RunResumed {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from: Option<String>,
    },
    #[serde(rename = "step.recovery_decided")]
    StepRecoveryDecided {
        step: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        item: Option<u64>,
        /// repeat 的轮次；与 `item` 一样用于逐项/逐轮裁决（#693）。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        round: Option<u64>,
        action: RecoveryAction,
        /// `--success` 的 mapped output；其余动作缺省。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
    #[serde(rename = "run.finished")]
    RunFinished {
        state: RunState,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<RunError>,
        /// succeeded run 的 reply blob 引用（#700）：子流父 step 的 reply 重接用。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output: Option<String>,
    },
    #[serde(rename = "notification.queued")]
    NotificationQueued {
        /// `<service>.<capability>`。
        target: String,
        #[serde(default)]
        kind: NotificationKind,
        /// 重发去重键；outbox 用它在至少一次投递里收敛。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        idempotency_key: Option<String>,
        /// 已求值的调用参数 blob；重启后 outbox 靠它重发（#692）。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        input: Option<String>,
    },
    #[serde(rename = "notification.sent")]
    NotificationSent {
        target: String,
        #[serde(default)]
        kind: NotificationKind,
    },
    #[serde(rename = "notification.failed")]
    NotificationFailed {
        target: String,
        #[serde(default)]
        kind: NotificationKind,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        class: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
    },
    #[serde(rename = "output.pruned")]
    OutputPruned {
        scope: PruneScope,
        /// 被删输出所属的 step；GC 靠它把引用归属到 (step, item)。
        step: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        item: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output: Option<String>,
        reason: String,
    },
    /// compact 删掉了一段连续 seq。`from`/`to` 是闭区间；缺口只能在 snapshot
    /// 之后、由这条事件解释，否则读取器按缺号截断。
    #[serde(rename = "journal.truncated")]
    JournalTruncated { from: u64, to: u64 },
}

impl EventKind {
    pub fn type_name(&self) -> &'static str {
        match self {
            EventKind::RunQueued { .. } => "run.queued",
            EventKind::RunStarted => "run.started",
            EventKind::StepAdmitted { .. } => "step.admitted",
            EventKind::StepDispatched { .. } => "step.dispatched",
            EventKind::StepCompleted { .. } => "step.completed",
            EventKind::StepSettled { .. } => "step.settled",
            EventKind::GatePaused { .. } => "gate.paused",
            EventKind::GateApproved { .. } => "gate.approved",
            EventKind::RunPaused { .. } => "run.paused",
            EventKind::RunResumed { .. } => "run.resumed",
            EventKind::StepRecoveryDecided { .. } => "step.recovery_decided",
            EventKind::RunFinished { .. } => "run.finished",
            EventKind::NotificationQueued { .. } => "notification.queued",
            EventKind::NotificationSent { .. } => "notification.sent",
            EventKind::NotificationFailed { .. } => "notification.failed",
            EventKind::OutputPruned { .. } => "output.pruned",
            EventKind::JournalTruncated { .. } => "journal.truncated",
        }
    }

    pub fn is_forced(&self) -> bool {
        matches!(
            self,
            EventKind::RunQueued { .. }
                | EventKind::StepDispatched { .. }
                | EventKind::StepCompleted { .. }
                | EventKind::GatePaused { .. }
                | EventKind::GateApproved { .. }
                | EventKind::StepRecoveryDecided { .. }
                | EventKind::RunFinished { .. }
                | EventKind::NotificationQueued { .. }
        )
    }

    /// 事件里所有 blob 引用；有任何一个不是 `sha256:<64 hex>` 就返回它。
    /// 大对象必须先进内容寻址 blob，journal 只接受引用（ADR-0055 §3）。
    pub fn invalid_blob_ref(&self) -> Option<&str> {
        fn check<'a>(ids: &[Option<&'a str>]) -> Option<&'a str> {
            ids.iter().flatten().copied().find(|id| !valid_blob_ref(id))
        }
        match self {
            EventKind::RunQueued {
                input,
                revision,
                binding,
                ..
            } => check(&[input.as_deref(), revision.as_deref(), binding.as_deref()]),
            EventKind::StepDispatched {
                input, revision, ..
            } => check(&[input.as_deref(), revision.as_deref()]),
            EventKind::StepCompleted { output, .. }
            | EventKind::StepSettled { output, .. }
            | EventKind::StepRecoveryDecided { output, .. }
            | EventKind::OutputPruned { output, .. } => check(&[output.as_deref()]),
            EventKind::NotificationQueued { input, .. } => check(&[input.as_deref()]),
            _ => None,
        }
    }
}

/// `sha256:` + 64 个十六进制字符；不合法的事件在写入前就被拒绝。
fn valid_blob_ref(id: &str) -> bool {
    id.strip_prefix("sha256:")
        .is_some_and(|hex| hex.len() == 64 && hex.bytes().all(|byte| byte.is_ascii_hexdigit()))
}

/// `flow.recover` 的动作（ADR-0055 §6）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RecoveryAction {
    Retry,
    Fail,
    Success,
}

/// `output.pruned` 的作用域。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PruneScope {
    Item,
    Step,
    Run,
}
