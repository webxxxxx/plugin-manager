//! `svcd.job_*` 能力面（ADR-0070）：控制通道 / MCP 管理工具、`svcd.call` 桥
//! 与 flow 的 `svcd.*` 目标共用的作业操作与回复投影。

use std::sync::mpsc::SyncSender;
use std::time::Duration;

use serde_json::{json, Value};

use crate::face::control::JobCommand;
use crate::kernel::call::CallId;
use crate::kernel::contract::{Caller, CapabilityName, Invocation};
use crate::kernel::failure::{Problem, ProblemError};
use crate::kernel::job::{JobOwner, JobView};
use crate::supervise::ops::invoke::{self, Outcome};
use crate::wire::control::channel;
use crate::wire::message::rpc;

use super::driver::{problem_response, stamp_call};
use super::jobs::{duration_ms, JobProjector, JobSpec, WaitError, MAX_WAIT_MS};
use super::Daemon;

/// 一次作业操作的上下文：谁在调用、调用方自己的等待预算（毫秒）。
#[derive(Debug, Clone)]
pub(crate) struct JobCaller {
    pub owner: JobOwner,
    /// `flow` 传入节点剩余 deadline；其它入口用 `control_timeout`。
    pub wait_budget_ms: Option<u64>,
}

impl JobCaller {
    pub(crate) fn operator() -> JobCaller {
        JobCaller {
            owner: JobOwner::Operator,
            wait_budget_ms: None,
        }
    }

    /// 插件页面（`/plugin-ui/{id}/{token}/rpc`）提交的作业：owner 绑定页面
    /// token 的实例作用域（普通插件 id 或复合应用 `<app>:<dep>`）。
    pub(crate) fn ui(scope: String) -> JobCaller {
        JobCaller {
            owner: JobOwner::Ui(scope),
            wait_budget_ms: None,
        }
    }
}

/// 作业命令的回复通道：控制通道的 JSON-RPC 回复与 `svcd.call` 的帧回复共用
/// 同一套状态/投影与错误码规则（未知作业 `-32602`；等待表满 `-32000 busy`；
/// 持久化结果不可读 `-32000`）。
#[derive(Clone)]
pub(crate) enum JobReplyTarget {
    Control {
        call: CallId,
        id: Option<Value>,
        reply: channel::Reply,
    },
    Bridge {
        request: u64,
        reply: SyncSender<String>,
        transform: Option<crate::wire::control::channel::FrameTransform>,
    },
}

impl JobReplyTarget {
    fn send_line(&self, line: String) {
        match self {
            JobReplyTarget::Control { reply, .. } => reply.send(line),
            JobReplyTarget::Bridge {
                reply, transform, ..
            } => {
                let line = match transform {
                    Some(transform) => transform(line),
                    None => line,
                };
                if reply.try_send(line).is_err() {
                    warn!("svcd.call reply dropped: the slot is gone");
                }
            }
        }
    }

    fn send_value(&self, value: Value) {
        match self {
            JobReplyTarget::Control { call, id, reply } => {
                let response = rpc::ok(id.clone(), value);
                reply.send(rpc::to_line(&stamp_call(response, *call)));
            }
            JobReplyTarget::Bridge { request, .. } => {
                self.send_line(rpc::to_line(&rpc::ok(Some(json!(request)), value)));
            }
        }
    }

    fn send_error(&self, error: ProblemError) {
        let code = if matches!(&error.problem, Problem::Internal) {
            -32000
        } else {
            -32602
        };
        match self {
            JobReplyTarget::Control { call, id, reply } => {
                let response = problem_response(id.clone(), code, error);
                reply.send(rpc::to_line(&stamp_call(response, *call)));
            }
            JobReplyTarget::Bridge { request, .. } => {
                self.send_line(rpc::to_line(&rpc::err(
                    Some(json!(request)),
                    code,
                    error.detail(),
                )));
            }
        }
    }

    fn send_busy(&self, detail: &str) {
        match self {
            JobReplyTarget::Control { call, id, reply } => {
                let response =
                    rpc::err_data(id.clone(), -32000, detail, json!({ "class": "busy" }));
                reply.send(rpc::to_line(&stamp_call(response, *call)));
            }
            JobReplyTarget::Bridge { request, .. } => {
                self.send_line(rpc::to_line(&rpc::err_data(
                    Some(json!(request)),
                    -32000,
                    detail,
                    json!({ "failure": "busy" }),
                )));
            }
        }
    }

    fn send_result(&self, result: Result<Value, ProblemError>) {
        match result {
            Ok(value) => self.send_value(value),
            Err(error) => self.send_error(error),
        }
    }
}

impl Daemon {
    /// 控制通道 / flow 注入的 job 命令入口。五个分支都交给
    /// [`Daemon::dispatch_job_command`]，与 `svcd.call` 桥用同一份实现。
    pub(super) fn handle_job_command(
        &mut self,
        _clock: &crate::platform::clock::Clock,
        call: CallId,
        id: Option<Value>,
        command: JobCommand,
        caller: JobCaller,
        reply: channel::Reply,
    ) {
        let target = JobReplyTarget::Control { call, id, reply };
        self.dispatch_job_command(command, &caller, &target);
    }

    /// 五个作业能力的唯一分发：`job_wait` 只是登记等待者，不阻塞事件循环。
    pub(crate) fn dispatch_job_command(
        &mut self,
        command: JobCommand,
        caller: &JobCaller,
        reply: &JobReplyTarget,
    ) {
        match command {
            JobCommand::Wait { id, wait_ms } => {
                let budget = self.job_wait_budget(caller.wait_budget_ms);
                let target = reply.clone();
                let done = Box::new(move |view: JobView| target.send_value(job_json(view)));
                match self
                    .jobs
                    .wait(&caller.owner, &id, wait_ms, Some(budget), done)
                {
                    Ok(()) => {}
                    Err(WaitError::Unknown(id)) => {
                        reply.send_error(Problem::Invalid.error(format!("unknown job {id}")));
                    }
                    Err(WaitError::Busy) => {
                        reply.send_busy("busy: too many job waits are in flight; retry");
                    }
                    Err(WaitError::Unavailable(error)) => {
                        reply.send_error(error);
                    }
                }
            }
            JobCommand::Get { id } => {
                let result = self.jobs.get(&caller.owner, &id).map(job_json);
                reply.send_result(result);
            }
            JobCommand::Cancel { id } => {
                let result = self.jobs.cancel(&caller.owner, &id).map(job_json);
                reply.send_result(result);
            }
            JobCommand::List {
                state,
                service,
                limit,
            } => {
                let jobs = self.jobs.list(
                    &caller.owner,
                    state,
                    service.as_deref(),
                    limit.unwrap_or(100),
                );
                let jobs: Vec<Value> = jobs.into_iter().map(job_json).collect();
                reply.send_value(json!({ "jobs": jobs }));
            }
            JobCommand::Start {
                service,
                capability,
                arguments,
                timeout_ms,
                purpose,
            } => {
                let result = self
                    .start_job(
                        &service,
                        &capability,
                        arguments,
                        timeout_ms,
                        &caller.owner,
                        purpose,
                    )
                    .map(job_json);
                reply.send_result(result);
            }
        }
    }

    /// 提交一个通过 job API 提交的调用作业（非内部落盘、owner 隔离）。
    pub(crate) fn start_job(
        &mut self,
        service_id: &str,
        capability: &str,
        mut arguments: Value,
        timeout_ms: Option<u64>,
        owner: &JobOwner,
        purpose: Option<String>,
    ) -> Result<JobView, ProblemError> {
        // 插件不能经桥对自已提交作业，否则会排在自己进程上（与直接 svcd.call
        // 的自调用拒绝同一条规则）。页面作用域不是插件进程内的自调用，允许
        // 给本插件/本复合应用作用域的能力起作业。
        if let JobOwner::Plugin(plugin) = owner {
            if plugin == service_id {
                return Err(Problem::Invalid
                    .error("a plugin cannot call its own capabilities through svcd.call"));
            }
        }
        if let JobOwner::Ui(scope) = owner {
            if !ui_scope_allows(scope, service_id, capability) {
                return Err(Problem::Invalid.error(format!(
                    "plugin UI scope {scope} cannot start {service_id}.{capability}"
                )));
            }
        }
        let Some(service) = self.host.service(service_id).cloned() else {
            return Err(Problem::Invalid.error(format!("unknown service {service_id}")));
        };
        if service
            .contract
            .capability(&CapabilityName::new(capability))
            .is_none()
        {
            return Err(
                Problem::Invalid.error(format!("unknown capability {service_id}.{capability}"))
            );
        }
        if !invoke::can_call(&self.host, &service) {
            return Err(Problem::Invalid.error(format!("service {service_id} has no runtime")));
        }
        if let Err(message) =
            crate::platform::storage::resolve_args(&self.config.paths, &mut arguments)
        {
            return Err(Problem::Invalid.error(format!("cannot resolve blob argument: {message}")));
        }
        let timeout = timeout_ms
            .map(Duration::from_millis)
            .unwrap_or(self.config.limits.default_timeout);
        if timeout.is_zero() {
            return Err(Problem::Invalid.error("timeout must be greater than zero"));
        }
        let mut invocation = Invocation::new(capability, arguments, timeout);
        invocation.caller = match owner {
            JobOwner::Plugin(id) => Some(Caller::Plugin(id.clone())),
            JobOwner::Flow(run) => Some(Caller::Flow(run.clone())),
            JobOwner::Ui(_) | JobOwner::Operator => None,
        };
        service
            .contract
            .prepare(&mut invocation)
            .map_err(|rejection| {
                Problem::Invalid.error(match rejection {
                    crate::kernel::failure::Rejection::UnknownCapability { capability } => {
                        format!("unknown capability {capability}")
                    }
                    crate::kernel::failure::Rejection::BadArguments { detail } => detail,
                })
            })?;
        let spec = JobSpec {
            owner: owner.clone(),
            service: service_id.to_string(),
            capability: capability.to_string(),
            purpose,
            timeout: invocation.timeout,
            persist: true,
            projector: projector_for(&service),
        };
        let handle = self.jobs.start_api(spec);
        invocation.cancel = handle.cancel.clone();
        let done = self.jobs.track(&handle.id);
        match invoke::call(&mut self.host, &service, invocation, None, None, done) {
            Outcome::Started => {}
            Outcome::ToolHook(hook) => self.submit_hook(&hook.id, hook.concurrent, hook.task),
            Outcome::BuiltinFailed(failure)
            | Outcome::SlotFailed(failure)
            | Outcome::Disabled(failure) => {
                self.jobs.track(&handle.id)(Err(failure));
            }
            Outcome::NoRuntime => {
                self.jobs.track(&handle.id)(Err(invoke::no_runtime_failure(format!(
                    "service {service_id} has no runtime"
                ))));
            }
            Outcome::Rejected(rejection) => {
                self.jobs.track(&handle.id)(Err(invoke::rejection_failure(rejection)));
            }
        }
        self.jobs.get(owner, &handle.id)
    }

    /// 等待作业时调用方自己的等待预算（`wait_ms` 不能超过它）。`None` 用配置
    /// 的 `control_timeout`。
    pub(crate) fn job_wait_budget(&self, override_ms: Option<u64>) -> u64 {
        override_ms
            .unwrap_or_else(|| duration_ms(self.config.limits.control_timeout))
            .min(MAX_WAIT_MS)
    }
}

/// 插件页面作用域能起的作业范围（ADR-0072）：普通插件页面只能调自己的服务；
/// 复合应用页面只能调当前依赖 `<dep>.` 前缀下的聚合能力。
fn ui_scope_allows(scope: &str, service_id: &str, capability: &str) -> bool {
    if let Some((app, dep)) = crate::manage::parse_ui_scope(scope) {
        return service_id == app
            && capability
                .strip_prefix(dep)
                .and_then(|rest| rest.strip_prefix('.'))
                .is_some_and(|rest| !rest.is_empty());
    }
    crate::kernel::registry::valid_id(scope) && service_id == scope && !capability.is_empty()
}

/// 载体投影：内置实现直接回能力值；其余（slot、工具型包、复合应用）回 MCP
/// tools/call 信封，作业视图要的是能力值。
pub(crate) fn projector_for(service: &crate::kernel::registry::Service) -> JobProjector {
    if service.is_builtin() {
        JobProjector::Builtin
    } else {
        JobProjector::Slot
    }
}

pub(crate) fn job_json(view: JobView) -> Value {
    serde_json::to_value(view).unwrap_or(Value::Null)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::face::control::parse_job_command;
    use crate::kernel::job::JobOwner;

    #[test]
    fn job_commands_reject_bad_budgets_and_missing_ids() {
        assert!(parse_job_command(
            "job_start",
            &json!({"service": "a", "capability": "b", "timeout_ms": 0})
        )
        .is_err());
        assert!(parse_job_command(
            "job_start",
            &json!({"service": "a", "capability": "b", "timeout_ms": -1})
        )
        .is_err());
        assert!(parse_job_command(
            "job_start",
            &json!({"service": "a", "capability": "b", "timeout_ms": "10"})
        )
        .is_err());
        assert!(parse_job_command(
            "job_start",
            &json!({"service": "a", "capability": "b", "timeout_ms": 1.5})
        )
        .is_err());
        assert!(parse_job_command(
            "job_start",
            &json!({"service": "a", "capability": "b", "timeout_ms": 10})
        )
        .is_ok());
        let purpose = parse_job_command(
            "job_start",
            &json!({"service": "a", "capability": "b", "purpose": "prefetch"}),
        )
        .expect("purpose");
        assert!(matches!(
            purpose,
            JobCommand::Start {
                purpose: Some(ref purpose),
                ..
            } if purpose == "prefetch"
        ));
        for bad in [json!(1), json!(true), json!("  ")] {
            assert!(parse_job_command(
                "job_start",
                &json!({"service": "a", "capability": "b", "purpose": bad})
            )
            .is_err());
        }
        assert!(parse_job_command("job_wait", &json!({"id": "x", "wait_ms": 0})).is_ok());
        assert!(parse_job_command("job_wait", &json!({"id": "x", "wait_ms": -1})).is_err());
        assert!(parse_job_command("job_wait", &json!({})).is_err());
        assert!(parse_job_command("job_get", &json!({"id": "x"})).is_ok());
        assert!(parse_job_command("job_list", &json!({"state": "running"})).is_ok());
        assert!(parse_job_command("job_list", &json!({"state": "stopping"})).is_err());
    }

    #[test]
    fn job_owners_map_to_the_invocation_caller() {
        // 只验证枚举映射不越界：实际调用路径在集成与 daemon 单测里。
        assert_eq!(JobOwner::Plugin("p".into()).key(), "plugin:p");
        assert_eq!(JobOwner::Flow("run-1".into()).key(), "flow:run-1");
        assert_eq!(JobOwner::Ui("p".into()).key(), "ui:p");
        assert_eq!(JobOwner::Operator.key(), "operator");
    }

    #[test]
    fn a_plugin_ui_scope_only_starts_its_own_services() {
        assert!(ui_scope_allows("webxui", "webxui", "publish_app"));
        assert!(!ui_scope_allows("webxui", "store", "publish"));
        assert!(!ui_scope_allows("webxui", "webxui", ""));
        assert!(ui_scope_allows("app:dep", "app", "dep.alpha"));
        assert!(!ui_scope_allows("app:dep", "app", "other.alpha"));
        assert!(!ui_scope_allows("app:dep", "dep", "dep.alpha"));
        assert!(!ui_scope_allows("app:dep", "app", "dep"));
    }
}
