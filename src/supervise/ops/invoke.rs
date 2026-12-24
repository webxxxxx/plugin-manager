//! Pick the carrier for one capability call.
//!
//! A service with an `impl_ref` is a launcher; a tool-only package is one
//! short-lived process per call (#624); everything else is a supervised slot.
//! One completion sink is passed to whichever carrier owns the call; the
//! external `tools/call` path chooses the projection by carrier before it calls,
//! and the flow engine passes `None` as the client so a step never carries the
//! caller's progress channel. Events travel beside both: a flow step supplies
//! an `EventSink`, the management face leaves it `None` and keeps its
//! control-channel progress projection.

use std::time::Duration;

use crate::kernel::contract::{
    normalize, CapabilityName, EventSink, Instance, Invocation, ReplySink,
};
use crate::kernel::failure::Rejection;
use crate::kernel::failure::{Class, Failure, Retry};
use crate::kernel::registry::{Kind, Service, State};
use crate::platform::clock::Now;
use crate::supervise::ops::host::Supervisor;
use crate::supervise::ops::slot::{HookCall, HookTask, SlotWire};
use crate::wire::control::channel::Reply;

/// What compose must do after `call` returns.
/// 一个已经准备好的工具型 hook：包的 id、并发策略和待跑的任务。
///
/// 三样东西总是一起出现，打成一个类型，daemon 和 flow 两条路径都不用手写
/// 三个字段的解构。
pub(crate) struct ToolHook {
    pub id: String,
    pub concurrent: bool,
    pub task: Box<HookTask>,
}

pub(crate) enum Outcome {
    /// The carrier owns the invocation; the completion sink will fire.
    Started,
    /// No carrier can answer: no launcher, no slot, and no tool hook.
    NoRuntime,
    BuiltinFailed(Failure),
    SlotFailed(Failure),
    /// 工具型包的 hook 已准备好：宿主的有界阻塞池会跑它，完成 sink 答复调用方
    /// （#624）。
    ToolHook(ToolHook),
    /// 操作员把工具型包关了。hook 还在，但包不可调用；失败要报出这个开关，
    /// 不要假装能力不存在。
    Disabled(Failure),
    /// The carrier refused the invocation before accepting it.
    Rejected(Rejection),
}

/// 这个服务当前有没有可承载调用的载体（launcher、槽、工具型 hook 或插件）。
///
/// 与 [`call`] 的分支判定同一口径；装配点与 job API 不再各自拼一遍。
pub(crate) fn can_call(host: &Supervisor, service: &Service) -> bool {
    service.impl_ref.is_some()
        || service.kind == Kind::Plugin
        || service.is_tool_only()
        || host.slots.contains_key(&service.id)
}

/// 派发前被内核拒绝：`Rejection` 没有失败类别，按各面既有的回复投影折回
/// `Failure`，供作业表记录「未尝试」的终态。
pub(crate) fn rejection_failure(rejection: Rejection) -> Failure {
    match rejection {
        Rejection::BadArguments { detail } => {
            Failure::new(Class::FrameTooLarge, Retry::Never, detail)
        }
        Rejection::UnknownCapability { capability } => Failure::new(
            Class::ImplementationError,
            Retry::Never,
            format!("unknown capability {capability}"),
        ),
    }
}

/// 没有可用载体时的 `NotRunning` 失败（延迟与类别与既有各面一致）。
pub(crate) fn no_runtime_failure(detail: impl Into<String>) -> Failure {
    Failure::new(
        Class::NotRunning,
        Retry::After(Duration::from_secs(1)),
        detail,
    )
}

/// `<id>.<capability>` 在严格一次性别名上的解析结果。
pub(crate) enum ToolAlias<'a> {
    /// 不是严格别名；按普通能力名继续解析（找不到就是 unknown tool）。
    Plain(&'a str),
    /// 是 `<id>.tool.<capability>`，且服务已停：可以走一次性 hook。
    Tool(&'a str),
    /// 是严格别名，但服务仍拥有数据：拒绝，并给出两条出路。
    Refused(Failure),
}

/// 解析严格一次性别名 `<id>.tool.<capability>`。
///
/// 普通名优先：如果包本来就声明了 `tool.<capability>` 这个能力，它按普通名走，
/// 不会被别名规则误伤。别名只对声明了 `tool` 且该能力有 hook 的包生效；服务状态
/// 不是 `Stopped`（含 Starting/Stopping/Backoff/Failed）时拒绝——宿主无法给服务
/// 进程加锁，第二个进程只会和服务抢数据。
pub(crate) fn resolve_tool_alias<'a>(
    host: &Supervisor,
    service: &Service,
    capability: &'a str,
    now: Now,
) -> ToolAlias<'a> {
    if service
        .contract
        .capability(&CapabilityName::new(capability))
        .is_some()
    {
        return ToolAlias::Plain(capability);
    }
    let Some(inner) = capability.strip_prefix("tool.") else {
        return ToolAlias::Plain(capability);
    };
    let tool_declared = service.exec.as_ref().is_some_and(|exec| exec.modes.tool);
    if !tool_declared || !service.capability_hooks.contains_key(inner) {
        return ToolAlias::Plain(capability);
    }
    let state = host
        .status_for_id(&service.id, now)
        .map(|status| status.summary.state)
        .unwrap_or(State::Stopped);
    if state != State::Stopped {
        return ToolAlias::Refused(Failure::new(
            Class::NotRunning,
            Retry::Never,
            format!(
                "service {} is {}; tool mode requires it stopped: call svc.stop {}, \
                 then {}.tool.{}; or call {}.{}",
                service.id,
                state.as_str(),
                service.id,
                service.id,
                inner,
                service.id,
                inner
            ),
        ));
    }
    ToolAlias::Tool(inner)
}

pub(crate) fn call(
    host: &mut Supervisor,
    service: &Service,
    invocation: Invocation,
    client: Option<Reply>,
    events: Option<EventSink>,
    done: ReplySink,
) -> Outcome {
    // `enabled` 对受监督服务是开机自启位；对工具型**插件**它是包的调用开关——
    // 工具包没有自启可 arm，剩下的唯一诚实含义就是“这个包是否允许被调用”。
    // core 包不适用：它们由宿主托管，安装即启用，行为保持不变。
    if service.kind == Kind::Plugin && service.is_tool_only() && !service.enabled {
        return Outcome::Disabled(Failure::new(
            Class::NotRunning,
            Retry::Never,
            format!(
                "plugin {} is disabled; enable it with svc.enable {}",
                service.id, service.id
            ),
        ));
    }

    if let Some(spec) = service.impl_ref.as_ref() {
        if crate::supervise::ops::component::is_component_app(service) {
            return host.component_call(service, invocation, events, done);
        }
        let mut instance = match host.launchers.launch(service.contract.clone(), spec) {
            Ok(instance) => instance,
            Err(error) => return Outcome::BuiltinFailed(error.into_failure()),
        };
        return match instance.call(invocation, events, done) {
            Ok(()) => Outcome::Started,
            Err(rejection) => Outcome::Rejected(rejection),
        };
    }

    if !host.slots.contains_key(&service.id) {
        return tool_call(host, service, invocation, done);
    }
    let slot = host
        .slots
        .get_mut(&service.id)
        .expect("the slot was checked above");
    let handle = slot.handle();
    let mut instance = match Instance::new(
        service.contract.clone(),
        Box::new(SlotWire::new(handle, client)),
    ) {
        Ok(instance) => instance,
        Err(error) => {
            return Outcome::SlotFailed(Failure::new(
                Class::ImplementationError,
                Retry::Never,
                error,
            ))
        }
    };
    match instance.call(invocation, events, done) {
        Ok(()) => Outcome::Started,
        Err(rejection) => Outcome::Rejected(rejection),
    }
}

/// #624: a tool-only package keeps `exec` for its one-shot calls but has no
/// supervised slot. The capability hook is the carrier, so it is prepared with
/// the same kernel checks and failure-class normalization a slot call gets and
/// returned as [`Outcome::ToolHook`] for the host's bounded blocking pool.
///
/// A service with a slot does not come through here: its stopped fallback is the
/// slot's own hook path (`request_invocation_sink`).
fn tool_call(
    host: &Supervisor,
    service: &Service,
    mut invocation: Invocation,
    done: ReplySink,
) -> Outcome {
    if !service.is_tool_only() {
        return Outcome::NoRuntime;
    }
    let Some(hook) = service
        .capability_hooks
        .get(invocation.capability.as_str())
        .cloned()
    else {
        return Outcome::NoRuntime;
    };
    if let Err(rejection) = service.contract.prepare(&mut invocation) {
        return Outcome::Rejected(rejection);
    }
    // The hook is one more implementation of the same contract, so its failure
    // classes are normalized exactly like the slot path's hook results.
    let failures = service.contract.failures.clone();
    let done: ReplySink = Box::new(move |outcome| done(normalize(&failures, outcome)));
    // The slot wire refuses a call cancelled before it was submitted without
    // spawning anything; a one-shot call keeps that shape.
    if invocation.cancel.is_cancelled() {
        done(Err(Failure::new(
            Class::Cancelled,
            Retry::Never,
            "call was cancelled before it reached the service",
        )));
        return Outcome::Started;
    }
    // Both budgets apply, exactly as on the slot hook path: the caller's
    // timeout (already clamped to the contract ceiling) and the hook's own.
    let timeout = invocation
        .timeout
        .min(Duration::from_millis(hook.timeout_ms));
    let hook_call = HookCall::new(
        &service.id,
        hook,
        invocation,
        timeout,
        host.config.paths.clone(),
        service.install_dir.as_ref().map(std::path::PathBuf::from),
        Some(crate::manage::ops::mcp_guard::host_bind(host.config.settings.bind).to_string()),
        // There is no spawn, so there is no per-process authorization to
        // inherit (#618); a hook has no stdio channel to present one on either.
        None,
        host.config.limits.clone(),
        service.contract.limits.max_inline,
    );
    let concurrent = service
        .exec
        .as_ref()
        .map(|exec| exec.modes.concurrent)
        .unwrap_or(true);
    Outcome::ToolHook(ToolHook {
        id: service.id.clone(),
        concurrent,
        task: Box::new(HookTask::new(hook_call, done)),
    })
}
