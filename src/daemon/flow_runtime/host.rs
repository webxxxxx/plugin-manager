//! run worker 与 daemon 之间的宿主桥（P4，#726）。
//!
//! 引擎是同步的：每个 run 在自己的线程上阻塞地调用 provider。`Supervisor`
//! 只能由 daemon 事件循环独占，所以一次调用变成「worker 发请求 → 事件循环
//! 派发 → 结果回送」。worker 只阻塞自己的线程，事件循环从不阻塞。

use std::sync::mpsc::Sender;
use std::time::Duration;

use serde_json::Value;

use crate::daemon::blocking::{BoundedPool, HostTask};
use crate::daemon::permissions;
use crate::flow::binding::{
    Bindings, ResolvedBinding, CLASS_CONTRACT, CLASS_MISSING, CLASS_PROVIDER_UNKNOWN,
};
use crate::flow::doc::Effect;
use crate::flow::policy::{Clock, SystemClock};
use crate::flow::provider::{CallError, Retry};
use crate::flow::run::RunError;
use crate::kernel::contract::{
    Caller, CancelToken, CapabilityName, EventKind, EventSink, Invocation, Reply, ReplySink,
};
use crate::kernel::failure::{Class, Failure, Rejection, RetryShape};
use crate::kernel::job::JobOwner;
use crate::supervise::ops::host::Supervisor;
use crate::supervise::ops::invoke::{self, Outcome};
use crate::wire::control::management;
use crate::wire::message::tool::{tools_call_result, ToolReply};

use super::control::ControlCall;

/// worker → daemon 的一条请求。每个 worker 同一时刻最多一条在途。
pub(in crate::daemon) enum HostRequest {
    /// run 起点的绑定解析：读 registry，不改任何状态。
    Resolve {
        uses: String,
        bindings: Bindings,
        reply: Sender<Result<ResolvedBinding, RunError>>,
    },
    /// 一次 provider 调用。
    Call(CallRequest),
}

pub(in crate::daemon) struct CallRequest {
    pub flow: String,
    /// flow run id：作业 owner 与 `svcd.job_*` 的 owner 隔离都按 run 算。
    pub run: String,
    pub uses: String,
    pub binding: ResolvedBinding,
    pub input: Value,
    pub deadline_ms: Option<u64>,
    pub reply: Sender<CallMessage>,
}

/// 一次调用回给 worker 的消息：数据块先来，`Done` 收尾。
pub(in crate::daemon) enum CallMessage {
    Stream(Value),
    Done(Result<Value, CallError>),
}

/// `uses` 里的能力名（去掉 `@<major>` 后缀）。
fn uses_capability(uses: &str) -> &str {
    uses.rsplit_once('@')
        .map(|(capability, _)| capability)
        .unwrap_or(uses)
}

/// 把 `uses` 的能力名归一到 provider 契约里的裸名。
///
/// 契约只存裸能力名（`file` 服务的 `read`）；编辑器与文档还允许写
/// `<service>.<capability>`（`file.read`）。前缀与 provider 不一致时原样保留，
/// 让契约检查报出写错的那条 `uses`，而不是猜一个近似能力。
fn capability_name<'a>(provider: &str, capability: &'a str) -> &'a str {
    capability
        .strip_prefix(provider)
        .and_then(|rest| rest.strip_prefix('.'))
        .filter(|rest| !rest.is_empty())
        .unwrap_or(capability)
}

/// `uses: "<capability>@<major>"` → provider 声明。
///
/// 规则（ADR-0058 的宿主侧实现）：
/// - bindings 里没有这条 `uses` → `binding_missing`，不落默认 provider；
/// - provider 不在 registry → `provider_unknown`；
/// - provider 的契约没有这条能力、或契约主版本与 `uses` 的 major 不符 →
///   `provider_contract`；
/// - `svcd`（管理工具）是宿主自身，能力表就是管理工具表，不参与版本匹配。
pub(super) fn resolve(
    host: &Supervisor,
    uses: &str,
    bindings: &Bindings,
) -> Result<ResolvedBinding, RunError> {
    let Some(capability) = uses.rsplit_once('@').map(|(capability, _)| capability) else {
        return Err(RunError {
            class: "binding_invalid".to_string(),
            detail: format!("uses {uses:?} 必须是 <capability>@<major>"),
        });
    };
    let Some(request) = bindings.0.get(uses) else {
        return Err(RunError {
            class: CLASS_MISSING.to_string(),
            detail: format!("bindings 里没有 {uses:?}；不猜默认 provider"),
        });
    };
    let provider = request.provider.clone();
    if provider == management::SERVICE {
        let name = capability_name(management::SERVICE, capability);
        let Some(tool) = management::find(name) else {
            return Err(RunError {
                class: CLASS_CONTRACT.to_string(),
                detail: format!("svcd 没有管理工具 {capability}"),
            });
        };
        return Ok(ResolvedBinding {
            provider,
            version: env!("CARGO_PKG_VERSION").to_string(),
            effect: match tool.effect {
                management::ToolEffect::Read => Effect::Read,
                management::ToolEffect::Write => Effect::Write,
            },
            idempotent: tool.idempotent,
            stream: false,
        });
    }
    let Some(service) = host.registry.get(&provider) else {
        return Err(RunError {
            class: CLASS_PROVIDER_UNKNOWN.to_string(),
            detail: format!("provider {provider:?} 没有注册"),
        });
    };
    let name = capability_name(&provider, capability);
    let Some(declared) = service.contract.capability(&CapabilityName::new(name)) else {
        return Err(RunError {
            class: CLASS_CONTRACT.to_string(),
            detail: format!("provider {provider:?} 的契约里没有能力 {capability:?}"),
        });
    };
    let contract_version = capability_contract_version(host, &provider, service, name);
    if !major_matches(uses, &contract_version) {
        return Err(RunError {
            class: CLASS_CONTRACT.to_string(),
            detail: format!(
                "provider {provider:?} 的契约版本 {contract_version} 对不上 {uses}（实际主版本 {:?}）",
                contract_major(&contract_version),
            ),
        });
    }
    Ok(ResolvedBinding {
        provider,
        version: service.contract.version.clone(),
        effect: match declared.effect {
            crate::kernel::contract::Effect::Pure | crate::kernel::contract::Effect::Read => {
                Effect::Read
            }
            crate::kernel::contract::Effect::Write => Effect::Write,
        },
        idempotent: declared.idempotent,
        stream: declared.stream,
    })
}

/// 契约版本的主版本；`"1.2.3"` → `1`。解析不出来返回 `None`（不猜）。
fn contract_major(version: &str) -> Option<u64> {
    version.split('.').next()?.parse().ok()
}

/// The contract version a capability's `uses` major refers to.
///
/// A composite app service (`impl_ref.tag == "component"`) aggregates its
/// components' capabilities under the app's own version, while each `uses`
/// string was generated against the providing component's version (e.g. app
/// `0.1.0` depending on component `1.0.0` gives `dep.echo@1`). Resolve the
/// major against the component's manifest version for `<dep>.<cap>` names; a
/// plain plugin/core service keeps its own contract version.
fn capability_contract_version(
    host: &Supervisor,
    provider: &str,
    service: &crate::kernel::registry::Service,
    name: &str,
) -> String {
    if crate::supervise::ops::component::is_component_app(service) {
        if let Some((dep, _)) = name.split_once('.') {
            if let Some(app) = host.components.catalog.apps.get(provider) {
                if let Some(binding) = app.bindings.iter().find(|binding| binding.dep_id == dep) {
                    return binding.install.manifest.version.clone();
                }
            }
        }
    }
    service.contract.version.clone()
}

/// `uses: "<capability>@<major>"` 声明的主版本；形状不对或解析不出来返回
/// `None`（不猜）。
pub(super) fn declared_major(uses: &str) -> Option<u64> {
    uses.rsplit_once('@')?.1.parse().ok()
}

/// provider 的契约版本是否满足 `uses` 声明的主版本。run 起点的 [`resolve`]
/// 与触发器的候选筛选（`bindings_for_trigger`）共用这一份比较，不各写一套。
pub(super) fn major_matches(uses: &str, contract_version: &str) -> bool {
    declared_major(uses).is_some_and(|wanted| contract_major(contract_version) == Some(wanted))
}

/// 把一次调用交给 registry / 管理工具。`svcd.*` 走控制面：调用排队后由
/// `Daemon::dispatch_control` 注入成普通命令，回复再回到 worker。
pub(super) fn call(
    host: &mut Supervisor,
    blocking: &BoundedPool<HostTask>,
    jobs: &crate::daemon::jobs::CallJobs,
    control: &mut Vec<ControlCall>,
    request: CallRequest,
) {
    let CallRequest {
        flow,
        run,
        uses,
        binding,
        input,
        deadline_ms,
        reply,
    } = request;
    let capability = uses_capability(&uses).to_string();
    if binding.provider == management::SERVICE {
        let name = capability_name(management::SERVICE, &capability);
        let Some(tool) = management::find(name) else {
            let _ = reply.send(CallMessage::Done(Err(CallError::never(
                "provider_unknown",
                format!("svcd 没有管理工具 {capability}"),
            ))));
            return;
        };
        let principal = permissions::principal_for_flow(&host.config.paths, &flow);
        let mut allowed = permissions::svcd_tool_allowed(&principal, tool);
        let mut reason = if allowed {
            "flow_allowed"
        } else {
            "flow_denied"
        };
        let mut denial = None;
        if allowed && principal.plugin() == Some("webxui") && tool.name == "svcd.install" {
            // 与桥同一份受限本地安装策略：未签名安装只在宿主开启
            // allow_insecure_install 且包路径在允许的本地根内时放行。
            match permissions::install_allowed(
                &host.config.paths,
                &input,
                host.config.settings.allow_insecure_install,
            ) {
                Ok(()) => reason = "flow_install_allowed",
                Err(detail) => {
                    allowed = false;
                    reason = "flow_install_denied";
                    denial = Some(detail);
                }
            }
        }
        permissions::audit(
            &host.config.paths,
            permissions::AuditEvent {
                principal: &principal,
                tool: tool.name,
                tier: permissions::tier_label(tool),
                allowed,
                reason,
                flow: Some(&flow),
                run: Some(&run),
            },
        );
        if !allowed {
            let detail = match denial {
                Some(detail) => format!(
                    "flow {flow} 的作者无权调用 {}（{}）：{detail}",
                    tool.name,
                    permissions::tier_label(tool)
                ),
                None => format!(
                    "flow {flow} 的作者无权调用 {}（{}）",
                    tool.name,
                    permissions::tier_label(tool)
                ),
            };
            let _ = reply.send(CallMessage::Done(Err(CallError::never(
                "permission_denied",
                detail,
            ))));
            return;
        }
        let done: ReplySink = Box::new(move |outcome| {
            let message = match outcome {
                Ok(Reply::Value(value)) => CallMessage::Done(Ok(value)),
                Err(failure) => CallMessage::Done(Err(failure_error(failure))),
            };
            let _ = reply.send(message);
        });
        let is_job = tool.name.starts_with("svcd.job_");
        control.push(ControlCall {
            method: tool.method,
            params: input,
            done,
            cancel: CancelToken::default(),
            owner: is_job.then(|| JobOwner::Flow(run.clone())),
            wait_budget_ms: if is_job {
                deadline_ms.map(|deadline| deadline.saturating_sub(SystemClock.now_ms()).max(1))
            } else {
                None
            },
            principal,
        });
        return;
    }

    let Some(target) = host.registry.get(&binding.provider).cloned() else {
        let _ = reply.send(CallMessage::Done(Err(CallError::never(
            "provider_unknown",
            format!("provider {:?} 已经不在 registry 里", binding.provider),
        ))));
        return;
    };
    // 绑定是 run 起点的快照；provider 在 run 期间变了就不能再派发。
    let name = capability_name(&binding.provider, &capability);
    let changed = match target.contract.capability(&CapabilityName::new(name)) {
        None => true,
        Some(declared) => {
            has_effect(declared.effect) != binding.effect
                || declared.idempotent != binding.idempotent
                || declared.stream != binding.stream
        }
    };
    if changed {
        let _ = reply.send(CallMessage::Done(Err(CallError::never(
            "provider_changed",
            format!(
                "provider {} 的调用契约在 run 绑定后变了（需求 {uses} / effect {:?} / idempotent {} / stream {}）",
                binding.provider, binding.effect, binding.idempotent, binding.stream
            ),
        ))));
        return;
    }

    let timeout = timeout_for(deadline_ms, target.contract.limits.default_timeout);
    // 只有绑定声明 stream 才接数据块；其余调用不注册事件消费者。
    let events = if binding.stream {
        let sink = reply.clone();
        let sink: EventSink = Box::new(move |event| {
            if event.kind == EventKind::Data {
                let _ = sink.send(CallMessage::Stream(event.data));
            }
        });
        Some(sink)
    } else {
        None
    };
    let mut invocation = Invocation::new(name, input, timeout).with_caller(Caller::Flow(flow));
    if let Err(rejection) = target.contract.prepare(&mut invocation) {
        let _ = reply.send(CallMessage::Done(Err(rejection_error(rejection))));
        return;
    }
    // 插件 slot 的回复是 MCP tools/call 结果，不是能力值；launcher 已经回值。
    // 复合应用包的能力也在组件实例槽里执行，同样按 slot 回复投影。
    let slot_reply =
        target.impl_ref.is_none() || crate::supervise::ops::component::is_component_app(&target);
    let immediate = reply.clone();
    let done: ReplySink = Box::new(move |outcome| {
        let message = match outcome {
            Ok(Reply::Value(value)) => {
                if slot_reply {
                    match step_value(value) {
                        Ok(value) => CallMessage::Done(Ok(value)),
                        Err(failure) => CallMessage::Done(Err(failure_error(failure))),
                    }
                } else {
                    CallMessage::Done(Ok(value))
                }
            }
            Err(failure) => CallMessage::Done(Err(failure_error(failure))),
        };
        let _ = reply.send(message);
    });
    let spec = crate::daemon::jobs::JobSpec {
        owner: JobOwner::Flow(run),
        service: binding.provider.clone(),
        capability: capability.clone(),
        purpose: None,
        timeout: invocation.timeout,
        persist: false,
        projector: crate::daemon::job_api::projector_for(&target),
    };
    let handle = jobs.start_sync(spec, done);
    invocation.cancel = handle.cancel.clone();
    let tracked = jobs.track(&handle.id);
    match invoke::call(host, &target, invocation, None, events, tracked) {
        Outcome::Started => {}
        Outcome::ToolHook(hook) => {
            let launcher = crate::daemon::blocking::hook_lane_launcher(blocking.handle());
            let lane = host.hook_lane(&hook.id, hook.concurrent, launcher);
            crate::daemon::blocking::submit_to_hook_lane(&lane, hook.task);
        }
        Outcome::Disabled(failure) => {
            jobs.track(&handle.id)(Err(failure));
        }
        Outcome::NoRuntime => {
            jobs.track(&handle.id)(Err(invoke::no_runtime_failure(format!(
                "service {:?} 没有 runtime",
                binding.provider
            ))));
        }
        Outcome::BuiltinFailed(failure) | Outcome::SlotFailed(failure) => {
            jobs.track(&handle.id)(Err(failure));
        }
        Outcome::Rejected(rejection) => {
            jobs.reject(&handle.id, invoke::rejection_failure(rejection.clone()));
            let _ = immediate.send(CallMessage::Done(Err(rejection_error(rejection))));
        }
    }
}

fn has_effect(effect: crate::kernel::contract::Effect) -> Effect {
    match effect {
        crate::kernel::contract::Effect::Pure | crate::kernel::contract::Effect::Read => {
            Effect::Read
        }
        crate::kernel::contract::Effect::Write => Effect::Write,
    }
}

/// 节点 deadline 是 run 内的绝对毫秒；没有声明时用服务的默认超时。
fn timeout_for(deadline_ms: Option<u64>, fallback: Duration) -> Duration {
    match deadline_ms {
        Some(deadline) => {
            Duration::from_millis(deadline.saturating_sub(SystemClock.now_ms())).max(MIN_TIMEOUT)
        }
        None => fallback,
    }
}

/// 0 毫秒的超时在若干实现里等于「不超时」；下限保成 1ms，语义才一致。
const MIN_TIMEOUT: Duration = Duration::from_millis(1);

fn failure_error(failure: Failure) -> CallError {
    let retry = match failure.retry.shape() {
        RetryShape::Retryable => Retry::Transient,
        RetryShape::Never => Retry::Never,
    };
    CallError {
        error: RunError {
            class: failure.class.as_str().to_string(),
            detail: failure.detail,
        },
        retry,
    }
}

fn rejection_error(rejection: Rejection) -> CallError {
    let detail = match &rejection {
        Rejection::UnknownCapability { capability } => {
            format!("能力 {capability:?} 不在契约里")
        }
        Rejection::BadArguments { detail } => detail.clone(),
    };
    CallError::never(rejection.as_str(), detail)
}

/// 事件循环一侧：把 worker 的请求派发掉。管理调用排进 `control`，由
/// `Daemon::dispatch_control` 走后继的控制通道。
pub(super) fn dispatch(
    host: &mut Supervisor,
    blocking: &BoundedPool<HostTask>,
    jobs: &crate::daemon::jobs::CallJobs,
    request: HostRequest,
    control: &mut Vec<ControlCall>,
) {
    match request {
        HostRequest::Resolve {
            uses,
            bindings,
            reply,
        } => {
            let _ = reply.send(resolve(host, &uses, &bindings));
        }
        HostRequest::Call(request) => call(host, blocking, jobs, control, request),
    }
}

/// Project a slot reply, which is an MCP tools/call result, to the capability
/// value. Only slots take this path: a launcher already answers with a value.
/// The projection rule itself lives in `wire::message::tool`; only the failure
/// mapping is the flow boundary's (#620).
pub(in crate::daemon) fn step_value(value: Value) -> Result<Value, Failure> {
    match tools_call_result(&value) {
        ToolReply::Value(projected) => Ok(projected),
        ToolReply::Raw => Ok(value),
        ToolReply::Error(detail) => Err(Failure::new(
            Class::ImplementationError,
            crate::kernel::failure::Retry::Never,
            detail.unwrap_or_else(|| "the plugin reported an error".into()),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_projected_value_is_the_step_value() {
        assert_eq!(
            step_value(json!({
                "content": [{"type":"text","text":"{\"ok\":true}"}],
                "isError": false
            }))
            .expect("value"),
            json!({"ok":true})
        );
    }

    #[test]
    fn an_error_result_is_a_step_failure() {
        let failure = step_value(json!({
            "content": [{"type":"text","text":"disk full"}],
            "isError": true
        }))
        .expect_err("failure");
        assert_eq!(failure.class, Class::ImplementationError);
        assert_eq!(failure.retry, crate::kernel::failure::Retry::Never);
        assert!(failure.detail.contains("disk full"), "{}", failure.detail);
    }

    #[test]
    fn a_plain_value_passes_through() {
        assert_eq!(
            step_value(json!({"version":"0.1"})).expect("value"),
            json!({"version":"0.1"})
        );
    }

    #[test]
    fn both_qualified_and_bare_capability_names_resolve_to_the_contract_name() {
        assert_eq!(uses_capability("file.read@0"), "file.read");
        assert_eq!(uses_capability("read"), "read");
        assert_eq!(capability_name("file", "file.read"), "read");
        assert_eq!(capability_name("file", "read"), "read");
        assert_eq!(capability_name("svcd", "svcd.version"), "version");
        // 前缀不是 provider 时原样返回，由契约检查报错，不猜近似能力。
        assert_eq!(capability_name("file", "url.get"), "url.get");
        assert_eq!(capability_name("file", "file.read.deep"), "read.deep");
    }
}
