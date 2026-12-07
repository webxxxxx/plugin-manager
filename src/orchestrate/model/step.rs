//! One node of the flow graph.

use super::expr::Expr;
use super::fanin::Join;
use crate::platform::settings::{LoopItems, StepOutput};

/// `"<service>.<capability>"` split at the first dot. A service id never
/// contains a dot, so the split is unambiguous (491 §2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub service: String,
    pub capability: String,
}

/// The array for-each attached to a step (488 §3; 并发见 #582).
///
/// The executor (#498) reads these fields; #497 only builds and validates them.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq)]
pub struct Loop {
    /// Evaluated once after `needs` settle; must produce an array.
    pub over: Expr,
    /// Iteration budget, `1..=1000`; checked before any call is made.
    pub max: u32,
    /// Optional per-item predicate; `/item` and `/index` are visible here.
    pub filter: Option<Expr>,
    /// Items in flight at once, `1..=64`，默认 1（#571 的决议）：
    /// 超过 1 时副作用的发生顺序不再等于 item 顺序。
    pub parallel: u32,
    /// 容忍多少个 item 永久失败，`0..=max`，默认 0 = fail-fast（#587）。
    /// 失败 item 在输出里占 null 位；超过上限才让整个 step 失败。
    pub max_failures: u32,
}

/// 步骤的失败策略（#587）：`fail`（默认）让失败的步骤把整条 run 判为 failed；
/// `continue` 仍把步骤记为 Failed、输出仍缺席、下游 join 仍按 Failed 判，
/// 但这条失败不再让 run 失败（`partial` 为 true）。入口步骤不允许 `continue`。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OnError {
    #[default]
    Fail,
    Continue,
}

/// How a step turns its event stream into the single output value (#524).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamMode {
    /// Accumulate every data event into an array (default).
    Collect,
    /// Fold each data event through the two expressions.
    Fold,
}

/// A step's `stream` policy. Omitted entirely means "record events, keep the
/// call's reply as the output" — the pre-#524 behaviour.
#[derive(Clone, Debug, PartialEq)]
pub struct Stream {
    pub mode: StreamMode,
    /// Collect: accepted event count cap (default 4096); fold rejects it.
    pub max_events: u32,
    /// Collect: framed array byte cap; defaults to and never exceeds the
    /// inline limit. Fold rejects it.
    pub max_bytes: usize,
    /// Fold: the two expressions; `None` for collect.
    pub fold: Option<Fold>,
}

/// The fold pair: `chunk` maps one raw event, `acc` combines it with the
/// previous accumulator. `/acc` and `/chunk` are the only roots visible.
#[derive(Clone, Debug, PartialEq)]
pub struct Fold {
    /// `acc = eval(acc, {/acc, /chunk})`. `/acc` is absent before the first
    /// event, so `$default` can supply the initial value; the result is capped
    /// at the 1 MiB inline limit.
    pub acc: Expr,
    /// `chunk = eval(chunk, {/acc, /chunk: raw event})` for each data event;
    /// the `acc` expression then sees the mapped chunk as `/chunk`.
    pub chunk: Expr,
}

/// One step. The executor (#498) reads every field; the skeleton builds them so
/// a reload can hand the same validated model to the scheduler.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq)]
pub struct Step {
    pub id: String,
    /// Explicit incoming edges; the empty vector means "no predecessors".
    pub needs: Vec<String>,
    /// 这一步调用的能力；`None` 表示值节点（#601）：不求值 `input`、不派发调用，
    /// 只求值 `output`，结果就是它的值。值节点不占名额、不计调用预算，唯一可能
    /// 的失败是表达式错（`implementation_error`）。
    pub target: Option<Target>,
    /// Mapping for the call arguments; the root is `/input`, `/const` and
    /// the ancestors' `/steps/<id>`. 值节点不读它（加载期拒绝 `input`）。
    pub input: Expr,
    /// `None` means "return the target reply unchanged" (491 §5). `/reply` is
    /// only visible here.
    pub output: Option<Expr>,
    pub join: Join,
    pub when: Option<Expr>,
    #[allow(dead_code)]
    pub loop_: Option<Loop>,
    /// Per-call timeout in seconds, bounded by the platform `max_timeout`.
    pub timeout_secs: Option<u64>,
    /// How to turn the call's event stream into the output value (#524).
    pub stream: Option<Stream>,
    /// Per-step retry override (#584): attempts and backoff only. The failure
    /// class still decides eligibility and the safety gate still applies.
    pub retry: Option<RetryPolicy>,
    /// Failure policy (#587); the entry step may not use `continue`.
    pub on_error: OnError,
    /// 人工闸门（#591）：派发这一步之前整条 run 暂停，等 `flow.approve`。
    pub gate: bool,
    /// 条件循环（#592）：同一个能力重复调用到 `until` 成立。
    pub repeat: Option<Repeat>,
    /// 参与步骤级缓存（#594）；只允许 `effect: Read` 的能力。
    pub cache: bool,
    /// loop 成功边界释放 item output 的 step 级覆盖（#694）；只对 loop step 有效。
    pub loop_items: Option<LoopItems>,
    /// run 终态保留 step output 的 step 级覆盖（#694）。
    pub step_output: Option<StepOutput>,
}

/// `repeat` 条件循环（#592）：每轮结算后求值 `until`，真则停；轮数到
/// `max` 仍不成立判 `ImplementationError`。输出是最后一轮的 reply。
#[derive(Clone, Debug, PartialEq)]
pub struct Repeat {
    pub max: u32,
    pub until: Expr,
    pub interval_ms: u64,
}

/// `steps[].retry` (#584): `attempts` 1..=10, `backoff_ms` 0..=30000.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RetryPolicy {
    pub attempts: Option<u8>,
    pub backoff_ms: Option<u64>,
}
