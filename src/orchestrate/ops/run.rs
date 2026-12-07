//! One live run: the DAG scheduler, retries, loops, joins and the run record.
//!
//! The engine admits and cancels runs; `ActiveRun` owns everything that happens
//! between admission and the terminal state. Step calls only leave through
//! `StepCalls`, so the scheduler can be tested with a scripted caller.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;

use crate::kernel::contract::{CancelToken, Reply, ReplySink};
use crate::kernel::failure::{Class, Failure, Retry, RetryShape};
use crate::orchestrate::model::run::{
    LoopFailure, LoopRecord, Notification, NotificationState, RepeatRecord, RunError, RunRecord,
    RunState, SkipReason, StepRecord, StepState, Trigger,
};
use crate::orchestrate::model::step::{OnError, Step};
use crate::orchestrate::model::Join;
use crate::platform::clock::{iso8601, Clock, Now};
use crate::platform::log::Level;

use super::calls::{EventTally, StepCalls, StepDone, TargetFacts};
use super::eval::{evaluate_bool_in, evaluate_in, EvalCaps, EvalError, EvalWork, Scope, StepView};
use super::log_line;
use dispatch::release_target;

pub(crate) use env::{RetentionSettings, RetryLimits, RunBudget, RunEnd, RunEnv, RunIds};
use env::{MAX_LOOP_FAILURES, PREVIEW_BYTES};
pub(crate) use journal::{put_blob, read_blob, RunJournal};
pub(crate) use settle::preview;

mod active;
mod control;
mod dispatch;
mod end;
mod env;
mod eval;
mod events;
mod items;
mod journal;
mod loops;
mod resume;
mod retention;
mod retry;
mod schedule;
mod settle;
mod stream;
pub(super) const MAX_ATTEMPTS: u32 = 3;
pub(super) const MAX_BACKOFF_MS: u64 = 5_000;

struct StepRun {
    record_index: usize,
    state: StepState,
    attempts: u32,
    /// Attempts for the current loop item; reset when the item succeeds.
    item_attempts: u32,
    /// When the step first became ready to run (#585): the queue clock base.
    ready_ms: Option<u64>,
    /// A gated step was approved once; it will not pause again（#591）.
    gate_approved: bool,
    /// 条件循环的运行态（#592）：已完成轮数与下一轮时间。
    repeat_state: Option<RepeatState>,
    /// 这次输出命中了步骤缓存（#594）。
    cached: bool,
    /// 这一步至少有一次真实派发（缓存未命中）：混合 loop 不算「全命中」。
    cache_missed: bool,
    facts: Option<TargetFacts>,
    token: Option<CancelToken>,
    deadline_ms: Option<u64>,
    started_ms: Option<u64>,
    /// Monotonic dispatch time; `at_ms` on an event is relative to this.
    started_mono_ms: Option<u64>,
    started_at: Option<String>,
    retry_at_ms: Option<u64>,
    last_failure: Option<Failure>,
    class: Option<String>,
    detail: Option<String>,
    output: Option<Value>,
    /// The mapped argument tree computed at dispatch; the journal keeps it
    /// before the daemon resolves blob refs.
    current_input: Option<Value>,
    /// A resume pins the failing/selected step's stored input so a retry or a
    /// changed mapping cannot alter what the step receives.
    fixed_input: Option<Value>,
    when_checked: bool,
    loop_state: Option<LoopState>,
    /// 已结算 loop 的容忍失败数（#696）：重启后 loop_state 不再重建，partial
    /// 与记录仍需要它。
    tolerated_failures: u32,
    current_index: Option<usize>,
    /// Shared with the call's event sink; read into the record at settle.
    tally: Arc<EventTally>,
    /// Monotonic per step across attempts, stamped by the engine on receipt.
    event_seq: u32,
    /// Accepted payload bytes for this step, mirroring `record.events`.
    event_bytes: usize,
    /// The current attempt's stream accumulator (#524).
    stream: Option<stream::StreamState>,
    /// 写进 journal 的 mapped output blob（#692）：snapshot 与恢复都用它。
    journal_output: Option<String>,
    /// 恢复重试沿用的幂等键（#692）：同一 step/item 的每次 attempt 共用。
    idempotency: Option<String>,
    /// 这一次派发预分配给子 run 的 id（#700）。key 区分同一 step 的不同
    /// attempt/item/round；恢复靠它认出「这次派发已经建了哪条 child」。
    /// 只有复合目标会进这张表。
    children: BTreeMap<ChildKey, String>,
    /// 恢复时要求「复用这个 child id 再派发」的暂存（#700）。派发成功即消费。
    forced_children: BTreeMap<ChildKey, String>,
    /// 崩溃在 step.completed 之后、step.settled 之前：结果已经在 journal 里，
    /// 恢复时直接按它结算，不重放调用（#692）。
    recovered_completion: Option<RecoveredCompletion>,
    /// loop item 的逐项重放状态（#693）；恢复首 tick 消费。
    loop_replay: Option<LoopReplay>,
    /// repeat 的逐轮重放状态（#693）；恢复首 tick 消费。
    repeat_replay: Option<RepeatReplay>,
    /// 暂停在某个未知 repeat 轮次上（#693）；等 flow.recover。
    recovered_round: Option<u64>,
}

/// 一次 subflow 派发的身份（#700）：同一 step 的 attempt 由 `step.attempts`
/// 区分，item/round 进 key。父 journal 的 `step.dispatched` 与子 run 记录都
/// 用这套坐标对齐。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum ChildKey {
    /// 普通 step（非 loop / repeat）。
    Step,
    /// loop 的第 index 项。
    Item(u64),
    /// repeat 的第 round 轮（1 起）。
    Round(u64),
}

impl ChildKey {
    /// 从 journal 事件的 `(item, round)` 还原派发键：两者互斥。
    pub(crate) fn of(item: Option<u64>, round: Option<u64>) -> ChildKey {
        match (item, round) {
            (Some(item), _) => ChildKey::Item(item),
            (_, Some(round)) => ChildKey::Round(round),
            _ => ChildKey::Step,
        }
    }
}

/// 一次 child 结算尝试的结果（#700）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ChildSettle {
    /// child 已终态并结算。
    Done,
    /// child 还在跑，继续等。
    Alive,
    /// 读不回 / 找不到 child：fail closed，由调用方暂停并点名。
    Blocked(String),
}

/// 父 step 恢复时对已派发 child 的判定（#700）。
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ChildOutcome {
    /// child run 还在引擎里（queued / running / paused）。
    Alive,
    /// child 已经成功：用它终态 reply 结算父 step。
    Succeeded(Value),
    /// child 已失败：按既有失败策略结算父 step。
    Failed { class: String, detail: String },
    /// child 被外部取消（不是父取消的级联）。
    Cancelled { detail: String },
    /// child 记录在，但 reply / 记录读不回：fail closed，不静默重派。
    Unreadable { detail: String },
}

/// loop item 在 journal 里的最后状态（#693）。
#[derive(Clone)]
pub(super) enum ItemReplay {
    SettledSucceeded {
        value: Option<Value>,
        blob: Option<String>,
    },
    SettledFailed {
        class: Option<String>,
        detail: Option<String>,
    },
    SettledSkipped,
    SettledPending,
    Completed {
        state: StepState,
        reply: Option<Value>,
        class: Option<String>,
        detail: Option<String>,
    },
    Dispatched,
}

#[derive(Clone, Default)]
pub(super) struct LoopReplay {
    pub(super) items: BTreeMap<usize, ItemReplay>,
    pub(super) attempts: BTreeMap<usize, u32>,
}

#[derive(Clone)]
pub(super) struct RoundReplay {
    pub(super) state: StepState,
    pub(super) reply: Option<Value>,
    pub(super) class: Option<String>,
    pub(super) detail: Option<String>,
}

#[derive(Clone, Default)]
pub(super) struct RepeatReplay {
    pub(super) completed: BTreeMap<u64, RoundReplay>,
    pub(super) settled: std::collections::BTreeSet<u64>,
    pub(super) dispatched_round: Option<u64>,
}

/// 旧 run 里一个 loop item 的结算记录，用来给新 run 做种子（#693）。
#[derive(Clone)]
pub(crate) struct ItemSeed {
    pub(crate) state: StepState,
    pub(crate) value: Option<Value>,
    pub(crate) blob: Option<String>,
    pub(crate) class: Option<String>,
    pub(crate) detail: Option<String>,
    /// 这一项的 output 被 `output.pruned` 逻辑删除（#694），不能当继承值。
    pub(crate) pruned: bool,
}

impl ItemSeed {
    /// 这一项的 output 是否已经不能继承：逻辑 prune，或 blob 引用读不回。
    pub(crate) fn unavailable(&self) -> bool {
        self.pruned || (self.value.is_none() && self.blob.is_some())
    }
}

/// journal 里已经记下的调用结果（#692）：恢复时只要跑 output 映射与结算。
#[derive(Clone)]
pub(super) struct RecoveredCompletion {
    pub(super) state: StepState,
    pub(super) output: Option<Value>,
    pub(super) class: Option<String>,
    pub(super) detail: Option<String>,
}

/// One loop item's lifecycle (#582). A filtered item never dispatches; a
/// failed item becomes `Pending` again while its retry is due.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LoopItemStatus {
    Pending,
    Inflight,
    Done,
    /// 永久失败但被 `loop.max_failures` 容忍：输出里占 null 位（#587）。
    Failed,
    Filtered,
}

struct RepeatState {
    /// 已完成（已求值 until）的轮数。
    rounds: u32,
    /// 下一轮最早派发的单调毫秒时间；`None` = 立即。
    next_at_ms: Option<u64>,
}

struct LoopState {
    items: Vec<Value>,
    /// The step's declared concurrency, recorded in the loop summary.
    parallel: u32,
    /// Per-item status, indexed like `items` (#582).
    status: Vec<LoopItemStatus>,
    /// Per-item output, filled when the item succeeds; `None` until then.
    outputs: Vec<Option<Value>>,
    /// 每个成功项的 output blob 引用（#693）：snapshot 只存引用，不复制值。
    blobs: Vec<Option<String>>,
    /// Dispatches per item; drives the per-item retry budget.
    attempts: Vec<u32>,
    /// Earliest retry time (monotonic ms) for a failed-but-retryable item.
    retry_at: Vec<Option<u64>>,
    /// Items currently awaiting a completion.
    inflight: std::collections::BTreeSet<usize>,
    /// Per-item deadlines and cancel tokens, only for in-flight items.
    deadlines: BTreeMap<usize, u64>,
    tokens: BTreeMap<usize, CancelToken>,
    filtered: u32,
    succeeded: u32,
    failed: u32,
    failures: Vec<LoopFailure>,
}

pub(crate) struct ActiveRun {
    pub(crate) record: RunRecord,
    pub(crate) flow: Arc<crate::orchestrate::model::Flow>,
    pub(crate) binding: Arc<Value>,
    pub(crate) service: String,
    pub(crate) input: Value,
    pub(crate) reply: Option<ReplySink>,
    /// 输出保留配置（#694）：全局默认，流/step 在结算点覆盖。
    retention: RetentionSettings,
    steps: BTreeMap<String, StepRun>,
    order: Vec<String>,
    parallel_steps: usize,
    in_flight: usize,
    budget_steps: u32,
    bytes: usize,
    /// Accepted event payload bytes for this run (the record budget).
    event_bytes: usize,
    /// 表达式求值的工作量与上限（#604），按 run 计。
    eval_work: Cell<EvalWork>,
    eval_caps: EvalCaps,
    pub(crate) finished: bool,
    cancelled: bool,
    /// 进入 Paused 的单调时刻，用于批准后把暂停时长从墙钟预算里扣掉（#591）。
    pub(crate) paused_mono_ms: Option<u64>,
    /// 父 step 的取消 token（#589）：父 run 取消或该 step 超时都会触发它。
    parent_cancel: Option<crate::kernel::contract::CancelToken>,
    /// 这条 run 的 journal 写入端（#692）；`None` 只出现在单元测试直接构造的
    /// run 上，引擎派生的 run 一定有。
    journal: Option<RunJournal>,
    /// 从 journal 恢复出来、还没分流未知 in-flight step（#692）。
    pending_triage: bool,
    /// 这条 run 是从 journal 恢复出来的（#692）：级联取消要补上丢失的
    /// parent_cancel token 的缺口。
    recovered: bool,
    /// run.queued 的输入/定义 blob 引用（#693）：compact 删掉 run.queued 之后，
    /// snapshot 靠它们恢复 run 的输入与 flow 定义。
    input_ref: Option<String>,
    binding_ref: Option<String>,
    /// 子 run 暂停期间冻结的 step（#591 × #589）：不再判超时。
    pub(crate) suspended_steps: std::collections::BTreeSet<String>,
    end_outcome: Option<Result<Reply, Failure>>,
    queued_ms: u64,
    started_ms: Option<u64>,
    /// Monotonic start, for the wall-clock budget (`flow_max_run_secs`).
    start_mono_ms: Option<u64>,
}

fn eval_failure(error: EvalError) -> Failure {
    Failure::new(Class::ImplementationError, Retry::Never, error.detail)
}

/// 一次输入采集的结果（#579）：记录字段与 blob 引用一起走，避免三处
/// 重复赋值。
pub(crate) struct InputCapture {
    preview: String,
    truncated: bool,
    blob: Option<String>,
}

impl InputCapture {
    pub(crate) fn apply(self, record: &mut crate::orchestrate::model::run::RunRecord) {
        record.input_preview = Some(self.preview);
        record.input_truncated = self.truncated;
        record.input_blob = self.blob;
    }
}

/// 记录一条 run 的输入（#579）：前 8 KiB 进预览，超限时把完整序列化内容写成
/// `sha256:` blob。写 blob 失败只影响 `input_blob`，预览照记，并留一条 warn
/// （失败不能静默，否则丢的正是排障要的输入）。
pub(crate) fn capture_input(
    store: &crate::orchestrate::ops::store::FileStore,
    log: &mut Option<crate::platform::log::LogSink>,
    now_ms: u64,
    run_id: &str,
    input: &Value,
) -> InputCapture {
    let (preview, truncated, text) = settle::preview_parts(input);
    let blob = if truncated {
        match store.put_blob(text.as_bytes()) {
            Ok(id) => Some(id),
            Err(error) => {
                log_line(
                    log,
                    now_ms,
                    Level::Warn,
                    &format!("run {run_id} input blob write failed: {error}"),
                );
                None
            }
        }
    } else {
        None
    };
    InputCapture {
        preview,
        truncated,
        blob,
    }
}

/// 写一条缓存；失败与「值太大跳过」都只记日志，绝不影响 step（#594）。
fn store_cache(env: &mut RunEnv, now_ms: u64, key: &str, value: &Value) {
    match env.cache.put(key, value) {
        Ok(true) => {}
        Ok(false) => log_line(
            env.log,
            now_ms,
            Level::Warn,
            "flow-cache entry skipped: value is larger than the cache limit",
        ),
        Err(error) => log_line(
            env.log,
            now_ms,
            Level::Warn,
            &format!("flow-cache write failed: {error}"),
        ),
    }
}

fn save(record: &RunRecord, env: &mut RunEnv) {
    if let Err(error) = env.store.save(record) {
        log_line(
            env.log,
            0,
            Level::Error,
            &format!("run {} record write failed: {}", record.id, error),
        );
    }
}

/// 类别建议的退避值，不在这里夹帽：步骤的硬帽（`flow_retry_backoff_max_ms`）
/// 由 [`retry_backoff`] 统一施加（#584）。
pub(super) fn class_backoff(failure: &Failure) -> u64 {
    match failure.retry {
        Retry::After(delay) => delay.as_millis() as u64,
        Retry::Never | Retry::Now => 0,
    }
}

/// 通知重试沿用自己的 5s 上限；步骤重试走 [`retry_backoff`]（#584）。
pub(super) fn backoff_ms(failure: &Failure) -> u64 {
    class_backoff(failure).min(MAX_BACKOFF_MS)
}

/// 生效的重试次数（#584）：显式 `retry.attempts` > stream 的 1 > 全局
/// `flow_retry_attempts`。stream 的默认 1 不受全局键影响。
pub(super) fn effective_attempts(step: &Step, limits: RetryLimits) -> u32 {
    if let Some(attempts) = step.retry.as_ref().and_then(|retry| retry.attempts) {
        return u32::from(attempts);
    }
    if step.stream.is_some() {
        1
    } else {
        limits.attempts.max(1)
    }
}

/// 生效的退避（#584）：显式 `backoff_ms` 覆盖类别建议值，再夹到全局帽。
pub(super) fn retry_backoff(failure: &Failure, step: &Step, limits: RetryLimits) -> u64 {
    let base = step
        .retry
        .as_ref()
        .and_then(|retry| retry.backoff_ms)
        .unwrap_or_else(|| class_backoff(failure));
    base.min(limits.backoff_max_ms)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_backoff_is_capped_at_five_seconds() {
        let after = Failure::new(
            Class::Timeout,
            Retry::After(Duration::from_secs(60)),
            "slow",
        );
        assert_eq!(backoff_ms(&after), MAX_BACKOFF_MS);
        let never = Failure::new(Class::ImplementationError, Retry::Never, "no");
        assert_eq!(backoff_ms(&never), 0);
    }
}
