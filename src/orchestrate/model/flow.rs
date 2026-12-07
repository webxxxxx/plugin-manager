//! The flow section of a `services.d/<id>.json` definition.

use std::collections::BTreeMap;

use serde_json::Value;

use crate::kernel::contract::Effect;

use super::cron::Cron;
use super::expr::Expr;
use super::run::{NotificationKind, RunState};
use super::step::{Step, Target};
use crate::platform::settings::{LoopItems, StepOutput};

/// The optional synchronous entrance (491 §5).
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub name: String,
    pub desc: String,
    /// Declared only; the kernel does not validate arguments against it.
    pub input_schema: Value,
    /// #625: the declared shape of the reply value, when the author
    /// supplies one. Projected to `flow.targets` / MCP `tools/list`; the
    /// kernel does not validate the runtime reply against it.
    pub output_schema: Option<Value>,
    /// The step whose mapped output is the capability reply.
    pub output: String,
    pub effect: Effect,
    pub idempotent: bool,
}

/// Per-flow overrides of the global executor defaults (490 §1). `None` means
/// "use the configured `flow_runs_per_flow` / `flow_parallel_steps`"; the
/// executor resolves them, the loader only bounds them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Limits {
    pub max_runs: Option<u32>,
    pub max_parallel_steps: Option<u32>,
}

/// One declared timer (#499). Manual triggers are not modeled here: they are
/// always available and never carry state.
#[derive(Clone, Debug, PartialEq)]
pub struct FlowTrigger {
    pub id: String,
    pub spec: TriggerSpec,
}

#[derive(Clone, Debug, PartialEq)]
pub enum TriggerSpec {
    /// Fire every N seconds, first fire one interval after arming.
    Interval { every_secs: u64 },
    /// A parsed 5-field POSIX expression with a fixed offset.
    Cron(Cron),
}

impl TriggerSpec {
    /// The wire name used by run records and service status.
    pub fn kind(&self) -> &'static str {
        match self {
            TriggerSpec::Interval { .. } => "interval",
            TriggerSpec::Cron(cron) => cron.kind(),
        }
    }
}

/// One completion notification (#486): a plugin capability called after the
/// run reaches its terminal state. The input is the same closed mapping tree a
/// step uses, with `/run` added to its scope.
#[derive(Clone, Debug, PartialEq)]
pub struct Notify {
    pub target: Target,
    pub input: Expr,
}

/// 未知 in-flight step 的分流策略（ADR-0055 §5）：每流可覆盖默认 pause。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RecoveryPolicy {
    /// 即使写不幂等也自动重试（至少一次；契约作者自己承担重复副作用）。
    Auto,
    /// 只自动重试只读或幂等写；其余停进 paused(interrupted)。
    #[default]
    Pause,
    /// 直接让 run 失败，保留 journal 现场。
    Fail,
}

impl RecoveryPolicy {
    pub fn parse(text: &str) -> Option<RecoveryPolicy> {
        match text {
            "auto" => Some(RecoveryPolicy::Auto),
            "pause" => Some(RecoveryPolicy::Pause),
            "fail" => Some(RecoveryPolicy::Fail),
            _ => None,
        }
    }
}

/// 输出保留的流级覆盖（ADR-0055 §8，#694）：没写的项跟随全局
/// `flow_loop_items` / `flow_step_output`，再往下的 step 级字段覆盖这里。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Retention {
    pub loop_items: Option<LoopItems>,
    pub step_output: Option<StepOutput>,
}

/// A validated flow graph.
#[derive(Clone, Debug, PartialEq)]
pub struct Flow {
    /// Literal constants; never evaluated, so a `$` key inside one is data.
    pub consts: BTreeMap<String, Value>,
    /// Per-flow checkpoint opt-in; `None` uses the global default.
    pub checkpoint: Option<bool>,
    pub steps: Vec<Step>,
    pub capability: Option<Entry>,
    pub limits: Limits,
    pub triggers: Vec<FlowTrigger>,
    pub on_complete: Option<Notify>,
    pub on_error: Option<Notify>,
    /// 未知 in-flight step 的分流策略（#692）。
    pub recovery: RecoveryPolicy,
    /// 输出保留的流级覆盖（#694）。
    pub retention: Retention,
}

impl Flow {
    /// Unique target service ids, in first-use order.
    ///
    /// The two reserved ids name daemon-owned services that are always running;
    /// they are callable but must not become start-order dependencies.
    pub fn deps(&self) -> Vec<String> {
        let mut seen = std::collections::BTreeSet::new();
        let mut deps = Vec::new();
        for step in &self.steps {
            let Some(target) = step.target.as_ref() else {
                continue;
            };
            let service = &target.service;
            if crate::kernel::registry::is_reserved_id(service) {
                continue;
            }
            if seen.insert(service.clone()) {
                deps.push(service.clone());
            }
        }
        deps
    }

    /// The entrance step lookup the executor will use; #497 only builds the
    /// model.
    #[allow(dead_code)]
    pub fn step(&self, id: &str) -> Option<&Step> {
        self.steps.iter().find(|step| step.id == id)
    }

    /// The notification a terminal state selects (#486): success runs
    /// `on_complete`, every other terminal state runs `on_error`.
    pub fn notify_for(&self, state: RunState) -> Option<(&Notify, NotificationKind)> {
        match state {
            RunState::Succeeded => self
                .on_complete
                .as_ref()
                .map(|notify| (notify, NotificationKind::Complete)),
            RunState::Failed | RunState::Cancelled => self
                .on_error
                .as_ref()
                .map(|notify| (notify, NotificationKind::Error)),
            RunState::Queued | RunState::Running | RunState::Paused => None,
        }
    }
}
