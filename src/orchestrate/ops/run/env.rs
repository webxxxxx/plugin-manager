//! The run call environment and terminal outcome (#518 split).

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Sender, SyncSender};
use std::sync::Arc;

use crate::kernel::contract::Reply;
use crate::kernel::failure::Failure;
use crate::orchestrate::ops::calls::{StepDone, StepEventMsg};
use crate::orchestrate::ops::eval::EvalCaps;
use crate::orchestrate::ops::store::FileStore;
use crate::platform::log::LogSink;

/// 记录侧的静态上限：管一条记录的形状，不管定义。
pub(super) const PREVIEW_BYTES: usize = crate::orchestrate::ops::PREVIEW_BYTES;
pub(super) const MAX_LOOP_FAILURES: usize = 32;

/// 一个 run 的预算，启动时从 settings 固化（#578）。默认值只存在于
/// `FlowSettings` 一处；`flow_max_run_secs = 0` 表示不限墙钟。
#[derive(Clone, Copy, Debug)]
pub(crate) struct RunBudget {
    pub max_steps: u32,
    pub max_bytes: usize,
    /// 关掉墙钟上限时为 `None`。
    pub timeout: Option<std::time::Duration>,
    /// 表达式求值的 run 级上限（#604），由 `flow_max_eval_*` 固化。
    pub eval: EvalCaps,
}

/// 输出保留配置，启动时从 settings 固化（#694）。流/step 的覆盖在结算点解析。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RetentionSettings {
    pub loop_items: crate::platform::settings::LoopItems,
    pub step_output: crate::platform::settings::StepOutput,
    /// 调试总开关；off 时 loop 边界与终态都不删 output。
    pub prune: bool,
}

impl Default for RetentionSettings {
    fn default() -> RetentionSettings {
        RetentionSettings {
            loop_items: crate::platform::settings::LoopItems::default(),
            step_output: crate::platform::settings::StepOutput::default(),
            prune: true,
        }
    }
}

/// 重试上限，启动时从 settings 固化（#584）。默认值只存在于 `FlowSettings`。
#[derive(Clone, Copy, Debug)]
pub(crate) struct RetryLimits {
    pub attempts: u32,
    pub backoff_max_ms: u64,
}

/// 进程内 run id 分配器。顶层 run 与预分配的子 run 走同一个序列，避免重号；
/// 引擎重启后 boot_ms/pid 变化，自然与上一进程的 id 区分开。
pub(crate) struct RunIds {
    boot_ms: u64,
    pid: u32,
    seq: AtomicU64,
}

impl RunIds {
    pub(crate) fn new(boot_ms: u64, pid: u32) -> RunIds {
        RunIds {
            boot_ms,
            pid,
            seq: AtomicU64::new(0),
        }
    }

    pub(crate) fn mint(&self) -> String {
        let seq = self.seq.fetch_add(1, Ordering::Relaxed);
        format!("r-{}-{}-{}", self.boot_ms, self.pid, seq)
    }
}

pub(crate) struct RunEnv<'a> {
    /// 这次派发要创建子 run 时用的 id 分配器（#700）。
    pub ids: &'a RunIds,
    pub store: &'a FileStore,
    pub log: &'a mut Option<LogSink>,
    pub done: Sender<StepDone>,
    pub events: SyncSender<StepEventMsg>,
    /// Bytes currently in the engine's event queue; the sink's byte budget.
    pub queue_bytes: Arc<AtomicUsize>,
    /// 这个 run 的步数/字节/墙钟预算（#578）。
    pub budget: RunBudget,
    /// 全局重试次数与退避硬帽（#584）。
    pub retry: RetryLimits,
    /// 进程级每 target 在途计数（#585）：派发前占用，结算/取消时释放。
    pub target_in_flight: &'a mut std::collections::BTreeMap<String, u32>,
    /// 每 target 名额上限（#585）；缺省 = 不限。
    pub target_limits: &'a std::collections::BTreeMap<String, u32>,
    /// 步骤级缓存（#594）；advisor，读写失败只记日志。
    pub cache: &'a super::super::cache::CacheStore,
}

/// What `advance` decided for the engine.
pub(crate) enum RunEnd {
    Continue,
    Finished(Result<Reply, Failure>),
}
