//! The executor's two seams: how a step reaches a service, and the facts it
//! needs from that service's contract.
//!
//! The implementation lives in `daemon` (it owns the supervisor), so the
//! orchestrate domain never imports supervise — that would close a module cycle
//! with the loader, which already calls into orchestrate.

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use serde_json::Value;

use crate::kernel::contract::{CancelToken, EventKind, EventSink, ReplySink};
use crate::kernel::failure::{Class, Failure, Rejection, Retry};

/// Contract facts for one step target. The engine reads them at dispatch and
/// keeps them for the retry decision.
#[derive(Clone, Copy, Debug)]
pub struct TargetFacts {
    pub effect: crate::kernel::contract::Effect,
    pub idempotent: bool,
    pub default_timeout: Duration,
}

/// Why a call never reached the carrier. A `Rejected` invocation was not
/// attempted, so a notification records its code instead of a failure class.
pub enum CallError {
    Rejected(Rejection),
    Failure(Failure),
}

impl CallError {
    /// The step boundary's view: a rejection is a permanent implementation
    /// failure, exactly the shape the daemon used to build at the seam.
    pub fn into_failure(self) -> Failure {
        match self {
            CallError::Failure(failure) => failure,
            CallError::Rejected(rejection) => Failure::new(
                Class::ImplementationError,
                Retry::Never,
                format!("target rejected the step: {}", rejection.as_str()),
            ),
        }
    }
}

/// A step was accepted by the carrier; the completion arrives through the sink.
pub trait StepCalls {
    /// `None` means the target service/capability disappeared (reload/removal).
    fn target(&self, service: &str, capability: &str) -> Option<TargetFacts>;
    /// The flow service's current binding, to detect a definition change before
    /// a queued run starts.
    fn binding(&self, service: &str) -> Option<Value>;

    /// 目标服务是不是另一条 flow（子流，#700）。只有真实 registry 知道答案；
    /// 测试替身默认 false，复合测试载体覆盖它。
    fn is_composite(&self, _service: &str) -> bool {
        false
    }
    /// 目标服务的契约版本；进缓存键，升级后不命中旧值（#594）。
    /// 默认 `None`（测试替身可以不给）。
    fn version(&self, _service: &str) -> Option<String> {
        None
    }
    /// Submit one call. `Err` never reached the carrier. `events` is `Some` for
    /// a flow step: the carrier must deliver events there instead of a
    /// control-channel reply. `flow` is the calling flow's service id; the
    /// carrier records it as the caller so builtins can pick a data root.
    #[allow(clippy::too_many_arguments)]
    fn invoke(
        &mut self,
        flow: &str,
        service: &str,
        capability: &str,
        arguments: Value,
        timeout: Duration,
        events: Option<EventSink>,
        parent: Option<crate::kernel::contract::ParentRef>,
        // 至少一次重试的幂等键（#692）；只有能力契约 idempotent 时才有。
        idempotency: Option<&str>,
        done: ReplySink,
    ) -> Result<CancelToken, CallError>;
}

/// One step completion, sent from the sink into the engine's queue.
pub struct StepDone {
    pub run: String,
    pub step: String,
    pub attempt: u32,
    /// The loop item this completion belongs to; `None` for a one-shot step.
    pub item: Option<usize>,
    /// 这次调用可以写入的缓存键（#594）；None = 不缓存。
    pub cache_key: Option<String>,
    /// 这次完成来自缓存命中：没有真实调用，不释放名额、不减 in-flight（#594）。
    pub cached: bool,
    pub outcome: Result<Value, Failure>,
}

/// Event bounds (#523). The record is observability: overflow truncates and
/// counts, it never fails the step.
pub(crate) const EVENT_QUEUE: usize = 1024;
/// One event larger than this can never fit the per-step record budget.
pub(crate) const MAX_SINGLE_EVENT_BYTES: usize = 64 * 1024;
/// In-flight bytes across the queue: the message bound above alone would allow
/// `EVENT_QUEUE * MAX_SINGLE_EVENT_BYTES` of memory (64 MiB), so the sink also
/// holds a byte budget and drops with a count when it is full.
pub(crate) const MAX_EVENT_QUEUE_BYTES: usize = 1024 * 1024;
pub(crate) const MAX_STEP_EVENTS: usize = 256;
pub(crate) const MAX_STEP_EVENT_BYTES: usize = 64 * 1024;
pub(crate) const MAX_RUN_EVENT_BYTES: usize = 256 * 1024;

/// One event in flight from a carrier to the engine. The payload is serialized
/// once by the sink, so the queue is bounded by bytes rather than by JSON
/// values, and the engine only parses what it records.
pub struct StepEventMsg {
    pub run: String,
    pub step: String,
    pub attempt: u32,
    pub kind: EventKind,
    pub json: String,
    pub bytes: usize,
}

/// Per-step drop tally shared between the sink (producer thread) and the record
/// (engine thread). A dropped event is never a call failure.
#[derive(Default)]
pub struct EventTally {
    dropped: AtomicU32,
}

impl EventTally {
    pub(crate) fn drop_one(&self) {
        self.dropped.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn dropped(&self) -> u32 {
        self.dropped.load(Ordering::Relaxed)
    }

    pub(crate) fn truncated(&self) -> bool {
        self.dropped() > 0
    }
}
