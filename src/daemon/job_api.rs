//! `svcd.job_*` 能力面（ADR-0070）：控制通道 / MCP 管理工具、`svcd.call` 桥
//! 与 flow 的 `svcd.*` 目标共用的作业操作。

use std::time::Duration;

use serde_json::{json, Value};

use crate::face::control::JobCommand;
use crate::kernel::call::CallId;
use crate::kernel::contract::{Caller, CapabilityName, Invocation};
use crate::kernel::failure::{Class, Failure, Problem, ProblemError, Retry};
use crate::kernel::job::{JobOwner, JobView};
use crate::kernel::registry::Kind;
use crate::platform::clock::Clock;
use crate::supervise::ops::invoke::{self, Outcome};
use crate::wire::control::channel;
use crate::wire::message::rpc;

use super::driver::{problem_response, stamp_call};
use super::jobs::{JobProjector, JobSpec, MAX_WAIT_MS};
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
}

impl Daemon {
    /// 控制通道 / flow 注入的 job 命令入口。`job_wait` 在这里登记等待者后
    /// 立即返回；最终回复由等待者或完成回调发送，不阻塞事件循环。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn handle_job_command(
        &mut self,
        _clock: &Clock,
        call: CallId,
        id: Option<Value>,
        command: JobCommand,
        caller: JobCaller,
        reply: channel::Reply,
    ) {
        let budget = caller.wait_budget_ms.or_else(|| {
            Some(
                self.config
                    .limits
                    .control_timeout
                    .as_millis()
                    .min(u128::from(u64::MAX)) as u64,
            )
        });
        match command {
            JobCommand::Wait { id: job, wait_ms } => {
                let response_reply = reply.clone();
                let response_id = id.clone();
                let done = Box::new(move |view: JobView| {
                    let response = rpc::ok(
                        response_id.clone(),
                        serde_json::to_value(&view).unwrap_or(Value::Null),
                    );
                    response_reply.send(rpc::to_line(&stamp_call(response, call)));
                });
                if let Err(error) = self.jobs.wait(&caller.owner, &job, wait_ms, budget, done) {
                    let response = problem_response(id, -32602, error);
                    reply.send(rpc::to_line(&stamp_call(response, call)));
                }
            }
            JobCommand::Get { id: job } => {
                let result = self.jobs.get(&caller.owner, &job).map(job_json);
                send_job_result(reply, call, id, result);
            }
            JobCommand::Cancel { id: job } => {
                let result = self.jobs.cancel(&caller.owner, &job).map(job_json);
                send_job_result(reply, call, id, result);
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
                send_job_result(reply, call, id, Ok(json!({ "jobs": jobs })));
            }
            JobCommand::Start {
                service,
                capability,
                arguments,
                timeout_ms,
            } => {
                let result = self
                    .start_job(&service, &capability, arguments, timeout_ms, &caller.owner)
                    .map(job_json);
                send_job_result(reply, call, id, result);
            }
        }
    }

    /// 提交一个通过 job API 提交的调用作业（落盘、owner 隔离）。
    pub(crate) fn start_job(
        &mut self,
        service_id: &str,
        capability: &str,
        mut arguments: Value,
        timeout_ms: Option<u64>,
        owner: &JobOwner,
    ) -> Result<JobView, ProblemError> {
        let Some(service) = self.host.service(service_id).cloned() else {
            return Err(Problem::Invalid.error(format!("unknown service {service_id}")));
        };
        let known = service
            .contract
            .capability(&CapabilityName::new(capability))
            .is_some();
        if !known {
            return Err(
                Problem::Invalid.error(format!("unknown capability {service_id}.{capability}"))
            );
        }
        let builtin = service.impl_ref.is_some();
        let callable = builtin
            || service.kind == Kind::Plugin
            || service.is_tool_only()
            || self.host.slots.contains_key(service_id);
        if !callable {
            return Err(Problem::Invalid.error(format!("service {service_id} has no runtime")));
        }
        if let Err(message) =
            crate::platform::storage::resolve_args(&self.config.paths, &mut arguments)
        {
            return Err(Problem::Invalid.error(format!("cannot resolve blob argument: {message}")));
        }
        let mut timeout = timeout_ms
            .map(Duration::from_millis)
            .unwrap_or(self.config.limits.default_timeout);
        if timeout.is_zero() {
            return Err(Problem::Invalid.error("timeout must be greater than zero"));
        }
        timeout = timeout.min(service.contract.limits.max_timeout);
        let mut invocation = Invocation::new(capability, arguments, timeout);
        invocation.caller = match owner {
            JobOwner::Plugin(id) => Some(Caller::Plugin(id.clone())),
            JobOwner::Flow(run) => Some(Caller::Flow(run.clone())),
            JobOwner::Operator => None,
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
        let projector = projector_for(&service);
        let spec = JobSpec {
            owner: owner.clone(),
            service: service_id.to_string(),
            capability: capability.to_string(),
            timeout: invocation.timeout,
            persist: true,
            projector,
        };
        let handle = self.jobs.start_api(spec);
        invocation.cancel = handle.cancel.clone();
        let done = self.jobs.track(&handle.id);
        match invoke::call(&mut self.host, &service, invocation, None, None, done) {
            Outcome::Started => {}
            Outcome::ToolHook(hook) => self.submit_hook(&hook.id, hook.concurrent, hook.task),
            Outcome::BuiltinFailed(failure) | Outcome::SlotFailed(failure) => {
                self.jobs.track(&handle.id)(Err(failure));
            }
            Outcome::Disabled(failure) => {
                self.jobs.track(&handle.id)(Err(failure));
            }
            Outcome::NoRuntime => {
                self.jobs.track(&handle.id)(Err(Failure::new(
                    Class::NotRunning,
                    Retry::After(Duration::from_secs(1)),
                    format!("service {service_id} has no runtime"),
                )));
            }
            Outcome::Rejected(rejection) => {
                let failure = match rejection {
                    crate::kernel::failure::Rejection::BadArguments { detail } => {
                        Failure::new(Class::FrameTooLarge, Retry::Never, detail)
                    }
                    crate::kernel::failure::Rejection::UnknownCapability { capability } => {
                        Failure::new(
                            Class::ImplementationError,
                            Retry::Never,
                            format!("unknown capability {capability}"),
                        )
                    }
                };
                self.jobs.track(&handle.id)(Err(failure));
            }
        }
        self.jobs.get(owner, &handle.id)
    }

    /// 等待作业时调用方自己的等待预算（`wait_ms` 不能超过它）。`None` 用配置
    /// 的 `control_timeout`。
    pub(crate) fn job_wait_budget(&self, override_ms: Option<u64>) -> u64 {
        override_ms
            .unwrap_or_else(|| {
                self.config
                    .limits
                    .control_timeout
                    .as_millis()
                    .min(u128::from(u64::MAX)) as u64
            })
            .min(MAX_WAIT_MS)
    }
}

/// 载体投影：内置实现直接回能力值；其余（slot、工具型包、复合应用）回 MCP
/// tools/call 信封，作业视图要的是能力值。
pub(crate) fn projector_for(service: &crate::kernel::registry::Service) -> JobProjector {
    if service
        .impl_ref
        .as_ref()
        .is_some_and(|reference| reference.tag == "builtin")
    {
        JobProjector::Builtin
    } else {
        JobProjector::Slot
    }
}

pub(crate) fn job_json(view: JobView) -> Value {
    serde_json::to_value(view).unwrap_or(Value::Null)
}

fn send_job_result(
    reply: channel::Reply,
    call: CallId,
    id: Option<Value>,
    result: Result<Value, ProblemError>,
) {
    let response = match result {
        Ok(value) => rpc::ok(id, value),
        Err(error) => problem_response(id, -32602, error),
    };
    reply.send(rpc::to_line(&stamp_call(response, call)));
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
        assert_eq!(JobOwner::Operator.key(), "operator");
    }
}
