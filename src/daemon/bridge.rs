//! 入站 `svcd.call`：插件向宿主请求共享能力（#618）。
//!
//! 槽已证明调用方的服务票据，所以本模块只做路由：查目标、走与其他调用方
//! 相同的调用路径，再在插件自己的管道上回复。
//!
//! 预算：执行预算取 `timeout_ms`（可选，缺省 `default_timeout`，由契约
//! `max_timeout` 夹取），并发背压沿用目标服务自己的有界队列，超过 [`RESULT_MAX`]
//! 的结果落成 `$blob`，不塞进超长帧。
//!
//! 宿主内置 `svcd` 向插件开放 `job_*` 五个调用作业能力（ADR-0070）、只读的
//! `capability_catalog` 宿主能力目录查询（ADR-0071）、宿主事件订阅
//! `events_subscribe` / `events_unsubscribe` / `events_publish`（ADR-0074/0078），以及宿主能力目录中的
//! 非生命周期 `svcd.*` 管理工具（供 Agent 的 HostProvider 直连宿主工具）。
//! 生命周期操作仍不允许经桥调用，插件始终以 `JobOwner::Plugin` 作为 owner。

use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};

use crate::face::control::parse_job_command;
use crate::kernel::contract::{Caller, CapabilityName, Invocation, ReplySink};
use crate::kernel::failure::{Failure, Problem, ProblemError};
use crate::kernel::job::JobOwner;
use crate::platform::clock::Clock;
use crate::supervise::ops::invoke::{self, Outcome};
use crate::supervise::ops::slot::BridgeCall;
use crate::wire::control::channel::FrameTransform;
use crate::wire::control::channel::{Endpoint, PendingCall, Reply};
use crate::wire::control::management;
use crate::wire::message::rpc;

use super::job_api::{projector_for, JobCaller, JobReplyTarget};
use super::jobs::{JobProjector, JobSpec};
use super::permissions::{self, Principal};
use super::Daemon;

/// 结果超过这个字节数就离开帧、变成 `$blob`。预算取工具调用帧上限减去
/// JSON-RPC 信封的余量，这样能放进这里的回复一定放得进槽写出的帧。
const RESULT_MAX: usize = crate::wire::message::ipc::CALL_FRAME_MAX - 1024;
/// 宿主能力目录查询与非生命周期管理工具只对 Agent 插件开放（ADR-0071）。
const AGENT_TOOL_PLUGIN: &str = "agent";

impl Daemon {
    /// 处理自上个 pump 以来槽排队的每一条 `svcd.call`。至少处理了一条时返回
    /// true，调用方可以在循环睡眠前把回复刷回槽。
    pub(super) fn drain_bridge(&mut self, clock: &Clock) -> bool {
        let mut handled = false;
        while let Some(call) = self.host.next_bridge_call() {
            self.handle_bridge(clock, call);
            handled = true;
        }
        handled
    }

    pub(super) fn handle_bridge(&mut self, clock: &Clock, call: BridgeCall) {
        let BridgeCall {
            plugin,
            request,
            service,
            capability,
            arguments,
            timeout_ms,
            reply,
        } = call;
        let id = json!(request);
        // 插件没有理由经桥调用自己，而且调用会排在自己等待答复的进程后面。
        if service == plugin {
            reply_error(
                reply,
                id,
                -32602,
                "a plugin cannot call its own capabilities through svcd.call",
                None,
            );
            return;
        }
        if service == management::SERVICE {
            self.handle_svcd_bridge(
                clock, plugin, request, capability, arguments, timeout_ms, reply,
            );
            return;
        }
        #[cfg(feature = "flow")]
        if service == "flow" {
            self.handle_flow_worker_bridge(clock, &plugin, request, &capability, &arguments, reply);
            return;
        }
        let Some(target) = self.host.service(&service).cloned() else {
            warn!(
                "{}: svcd.call target service {} does not exist",
                plugin, service
            );
            reply_error(
                reply,
                id,
                -32001,
                &format!("unknown service {}", service),
                None,
            );
            return;
        };
        if target
            .contract
            .capability(&CapabilityName::new(&capability))
            .is_none()
        {
            warn!(
                "{}: svcd.call target {}.{} does not exist",
                plugin, service, capability
            );
            reply_error(
                reply,
                id,
                -32601,
                &format!("unknown capability {}.{}", service, capability),
                None,
            );
            return;
        }
        let timeout = timeout_ms
            .map(Duration::from_millis)
            .unwrap_or(self.config.limits.default_timeout);
        let mut invocation = Invocation::new(capability.clone(), arguments, timeout);
        // 内置载体的默认数据根按调用方选；经桥的调用永远是插件，不是 flow。
        invocation.caller = Some(Caller::Plugin(plugin.clone()));
        if let Err(rejection) = target.contract.prepare(&mut invocation) {
            warn!(
                "{}: svcd.call {}.{} rejected: {}",
                plugin,
                service,
                capability,
                rejection.as_str()
            );
            reply_error(
                reply,
                id,
                -32602,
                rejection.as_str(),
                Some(rejection.as_str()),
            );
            return;
        }
        let paths = self.config.paths.clone();
        let caller_reply = reply.clone();
        let caller = plugin.clone();
        let done_id = id.clone();
        // 插件桥的同步回复也是能力值：非 builtin 载体返回 MCP 信封，
        // 必须与作业视图、flow 与 MCP 面共用同一投影规则。投影只在这里做一次，
        // 之后 fit_result 按能力值判断是否落 blob。
        let projector = projector_for(&target);
        let done: ReplySink = Box::new(move |outcome| {
            let frame = bridge_reply_frame(projector, &paths, done_id, outcome);
            send_reply(&caller_reply, frame, &caller);
        });
        let spec = JobSpec {
            owner: JobOwner::Plugin(plugin.clone()),
            service: service.clone(),
            capability: capability.clone(),
            purpose: None,
            timeout: invocation.timeout,
            persist: false,
            projector,
        };
        let handle = self.jobs.start_sync(spec, done);
        invocation.cancel = handle.cancel.clone();
        let tracked = self.jobs.track(&handle.id);
        match invoke::call(&mut self.host, &target, invocation, None, None, tracked) {
            Outcome::Started => {}
            Outcome::ToolHook(hook) => self.submit_hook(&hook.id, hook.concurrent, hook.task),
            Outcome::BuiltinFailed(failure)
            | Outcome::SlotFailed(failure)
            | Outcome::Disabled(failure) => {
                self.jobs.track(&handle.id)(Err(failure));
            }
            Outcome::NoRuntime => {
                self.jobs.reject(
                    &handle.id,
                    invoke::no_runtime_failure(format!("service {} has no runtime", service)),
                );
                reply_error(
                    reply,
                    id,
                    -32001,
                    &format!("service {} has no runtime", service),
                    None,
                );
            }
            Outcome::Rejected(rejection) => {
                self.jobs
                    .reject(&handle.id, invoke::rejection_failure(rejection.clone()));
                reply_error(
                    reply,
                    id,
                    -32602,
                    rejection.as_str(),
                    Some(rejection.as_str()),
                );
            }
        }
    }

    /// `flow` 是 durable activity 的保留服务名：能力名是
    /// `worker.register/claim/heartbeat/finish` 与 `requests.list/get/answer`
    /// （完整方法名 `flow.worker.*` / `flow.requests.*`）。
    /// 它不注册到服务表、管理工具表或 flow target 目录。
    #[cfg(feature = "flow")]
    fn handle_flow_worker_bridge(
        &mut self,
        clock: &Clock,
        plugin: &str,
        request: u64,
        capability: &str,
        arguments: &Value,
        reply: std::sync::mpsc::SyncSender<String>,
    ) {
        let id = json!(request);
        let principal = Principal::Plugin(plugin.to_string());
        let version = self
            .host
            .registry
            .get(plugin)
            .map(|service| service.contract.version.clone());
        self.flow.observe_provider_version(plugin, version);
        let frame = match self.flow.flow_service_command(
            &principal,
            capability,
            arguments,
            clock.epoch_ms(),
        ) {
            Ok(value) => match fit_result(&self.config.paths, value) {
                Ok(value) => rpc::to_line(&rpc::ok(Some(id), value)),
                Err(message) => error_frame(id, -32603, &message, None),
            },
            Err(error) => {
                let code = match error.problem {
                    Problem::UnknownService => -32601,
                    Problem::Invalid => -32602,
                    Problem::Conflict | Problem::Timeout => -32000,
                    _ => -32603,
                };
                error_frame(id, code, &error.detail, None)
            }
        };
        send_reply(&reply, frame, plugin);
    }

    /// `svcd.call` 桥对管理面开放五个调用作业能力、只读的宿主能力目录查询和
    /// 非生命周期管理工具；其余 `svcd.*` 一律按未知能力拒绝。
    fn handle_svcd_bridge(
        &mut self,
        clock: &Clock,
        plugin: String,
        request: u64,
        capability: String,
        arguments: Value,
        timeout_ms: Option<u64>,
        reply: std::sync::mpsc::SyncSender<String>,
    ) {
        let id = json!(request);
        let method = format!("svcd.{capability}");
        let principal = Principal::Plugin(plugin.clone());
        if let Some(tool) = management::named(&method) {
            // `job_*` 五个调用作业能力从 ADR-0070 起就对所有插件开放（owner
            // 隔离由 JobOwner::Plugin 保证），每次桥调用都先落审计再派发。
            if capability.starts_with("job_") {
                permissions::audit(
                    &self.config.paths,
                    permissions::AuditEvent {
                        principal: &principal,
                        tool: tool.name,
                        tier: permissions::tier_label(tool),
                        allowed: true,
                        reason: "bridge_job_allowed",
                        flow: None,
                        run: None,
                    },
                );
                let command = match parse_job_command(&capability, &arguments) {
                    Ok(command) => command,
                    Err(error) => {
                        reply_error(reply, id, -32602, error.detail(), None);
                        return;
                    }
                };
                let caller = JobCaller {
                    owner: JobOwner::Plugin(plugin),
                    wait_budget_ms: timeout_ms,
                };
                let target = JobReplyTarget::Bridge {
                    request,
                    reply,
                    transform: Some(fitted_reply(self.config.paths.clone())),
                };
                self.dispatch_job_command(command, &caller, &target);
                return;
            }
            let allowed = permissions::svcd_tool_allowed(&principal, tool);
            if !allowed {
                permissions::audit(
                    &self.config.paths,
                    permissions::AuditEvent {
                        principal: &principal,
                        tool: tool.name,
                        tier: permissions::tier_label(tool),
                        allowed: false,
                        reason: "bridge_denied",
                        flow: None,
                        run: None,
                    },
                );
                reply_error(
                    reply,
                    id,
                    -32601,
                    &format!(
                        "the svcd.call bridge does not expose svcd.{capability} to plugin {plugin}"
                    ),
                    None,
                );
                return;
            }
            if plugin == "webxui" && tool.name == "svcd.install" {
                // webxui 的未签名本地安装：允许清单放行后，运行期还要按
                // `allow_insecure_install` 与本地根策略校验安装包路径。
                let decision = permissions::install_allowed(
                    &self.config.paths,
                    &arguments,
                    self.config.settings.allow_insecure_install,
                );
                permissions::audit(
                    &self.config.paths,
                    permissions::AuditEvent {
                        principal: &principal,
                        tool: tool.name,
                        tier: permissions::tier_label(tool),
                        allowed: decision.is_ok(),
                        reason: if decision.is_ok() {
                            "bridge_install_allowed"
                        } else {
                            "bridge_install_denied"
                        },
                        flow: None,
                        run: None,
                    },
                );
                if let Err(reason) = decision {
                    reply_error(
                        reply,
                        id,
                        -32601,
                        &format!(
                            "the svcd.call bridge does not allow svcd.{capability} for plugin {plugin}: {reason}"
                        ),
                        None,
                    );
                    return;
                }
            } else {
                permissions::audit(
                    &self.config.paths,
                    permissions::AuditEvent {
                        principal: &principal,
                        tool: tool.name,
                        tier: permissions::tier_label(tool),
                        allowed: true,
                        reason: "bridge_allowed",
                        flow: None,
                        run: None,
                    },
                );
            }
        }
        match capability.as_str() {
            "events_subscribe" => {
                let frame = match self.host_events_subscribe(clock, &plugin, &arguments) {
                    Ok(value) => rpc::to_line(&rpc::ok(Some(id), value)),
                    Err(error) => rpc::to_line(&rpc::err(Some(id), -32602, error.detail())),
                };
                send_reply(&reply, frame, &plugin);
            }
            "events_unsubscribe" => {
                let frame = match self.host_events_unsubscribe(&plugin, &arguments) {
                    Ok(value) => rpc::to_line(&rpc::ok(Some(id), value)),
                    Err(error) => rpc::to_line(&rpc::err(Some(id), -32602, error.detail())),
                };
                send_reply(&reply, frame, &plugin);
            }
            "events_publish" => {
                let frame = match self.host_events_publish(&plugin, &arguments) {
                    Ok(value) => rpc::to_line(&rpc::ok(Some(id), value)),
                    Err(error) => rpc::to_line(&rpc::err(Some(id), -32602, error.detail())),
                };
                send_reply(&reply, frame, &plugin);
            }
            "capability_catalog" => {
                if plugin != AGENT_TOOL_PLUGIN {
                    reply_error(
                        reply,
                        id,
                        -32601,
                        "the svcd.call bridge only exposes capability_catalog to the agent plugin",
                        None,
                    );
                    return;
                }
                let (cursor, limit) = match parse_catalog_query(&arguments) {
                    Ok(query) => query,
                    Err(error) => {
                        reply_error(reply, id, -32602, error.detail(), None);
                        return;
                    }
                };
                let frame = match self.host_catalog_page(clock.now(), cursor.as_deref(), limit) {
                    Ok(value) => match fit_result(&self.config.paths, value) {
                        Ok(value) => rpc::to_line(&rpc::ok(Some(id), value)),
                        Err(message) => error_frame(id, -32603, &message, None),
                    },
                    Err(error) => rpc::to_line(&rpc::err(Some(id), -32602, error.detail())),
                };
                send_reply(&reply, frame, &plugin);
            }
            _ => {
                let Some(tool) = management::named(&method) else {
                    reply_error(
                        reply,
                        id,
                        -32601,
                        &format!("the svcd.call bridge does not expose svcd.{capability}"),
                        None,
                    );
                    return;
                };
                let line = json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "method": tool.method,
                    "params": arguments,
                })
                .to_string();
                let incoming = PendingCall {
                    line,
                    reply: Reply::bridge_with_transform(
                        reply,
                        fitted_reply(self.config.paths.clone()),
                    ),
                    endpoint: Endpoint::for_method(tool.method),
                };
                let caller = JobCaller {
                    owner: JobOwner::Plugin(plugin),
                    wait_budget_ms: timeout_ms,
                };
                self.handle_with_job_caller(clock, incoming, Some(caller), principal);
            }
        }
    }
}

/// 解析宿主能力目录查询的 `cursor` / `limit`；类型不对按参数错误拒绝。
fn parse_catalog_query(arguments: &Value) -> Result<(Option<String>, Option<usize>), ProblemError> {
    let Some(object) = arguments.as_object() else {
        return Err(Problem::Invalid.error("capability_catalog arguments must be an object"));
    };
    let cursor = match object.get("cursor") {
        None => None,
        Some(Value::String(cursor)) => Some(cursor.clone()),
        Some(_) => {
            return Err(Problem::Invalid.error("capability_catalog cursor must be a string"));
        }
    };
    let limit = match object.get("limit") {
        None => None,
        Some(limit) => {
            let value = limit.as_u64().ok_or_else(|| {
                Problem::Invalid.error("capability_catalog limit must be a non-negative integer")
            })?;
            Some(value.min(usize::MAX as u64) as usize)
        }
    };
    Ok((cursor, limit))
}

/// 把一次桥调用的结果编码成插件可见的 JSON-RPC 帧：先按载体投影成能力值，
/// 再判断是否超过帧预算并转 `$blob`。与 job 视图、flow step 使用同一投影规则。
pub(super) fn bridge_reply_frame(
    projector: JobProjector,
    paths: &crate::platform::paths::Paths,
    id: Value,
    outcome: Result<crate::kernel::contract::Reply, Failure>,
) -> String {
    match projector.project(outcome) {
        Ok(value) => match fit_result(paths, value) {
            Ok(value) => rpc::to_line(&rpc::ok(Some(id), value)),
            Err(message) => error_frame(id, -32603, &message, None),
        },
        Err(failure) => failure_frame(id, &failure),
    }
}

/// 只计数、不保留序列化字节的 writer，用来判断结果是否超过帧上限。
struct ByteCounter(usize);

impl std::io::Write for ByteCounter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0 += bytes.len();
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// 把超长回答移出帧；其它原样通过。先计数，只有确实超限才生成一份
/// 序列化字节写入 blob，避免普通结果多复制一份 JSON 文本。
pub(super) fn fit_result(
    paths: &crate::platform::paths::Paths,
    value: Value,
) -> Result<Value, String> {
    let mut counter = ByteCounter(0);
    serde_json::to_writer(&mut counter, &value)
        .map_err(|error| format!("result is not serializable: {}", error))?;
    if counter.0 <= RESULT_MAX {
        return Ok(value);
    }
    let bytes = serde_json::to_vec(&value)
        .map_err(|error| format!("result is not serializable: {}", error))?;
    let meta = crate::platform::storage::put_bytes(paths, &bytes).map_err(|error| {
        format!(
            "result is {} bytes and the blob store failed: {}",
            bytes.len(),
            error
        )
    })?;
    Ok(json!({ "$blob": meta.id, "size": meta.size }))
}

/// 管理调用/调用作业经桥回复的帧变换：结果超过安全帧预算时交给
/// `fit_result` 落成 `$blob`（与能力调用结果同一语义），避免超 1MiB 帧把
/// 插件 SDK 的读循环打断。
fn fitted_reply(paths: Arc<crate::platform::paths::Paths>) -> FrameTransform {
    Arc::new(move |line| fit_bridge_reply_line(&paths, line))
}

pub(super) fn fit_bridge_reply_line(paths: &crate::platform::paths::Paths, line: String) -> String {
    if line.len() <= RESULT_MAX {
        return line;
    }
    let Ok(frame) = serde_json::from_str::<Value>(&line) else {
        return error_frame(
            Value::Null,
            -32603,
            "reply exceeds the frame budget and is not valid JSON",
            None,
        );
    };
    let id = frame.get("id").cloned().unwrap_or(Value::Null);
    let Some(result) = frame.get("result").cloned() else {
        // 错误帧通常很小；仍超限时给一个明确的错误，不把超大帧发给插件。
        return error_frame(id, -32603, "reply exceeds the svcd.call frame budget", None);
    };
    match fit_result(paths, result) {
        Ok(fitted) => rpc::to_line(&rpc::ok(Some(id), fitted)),
        Err(message) => error_frame(id, -32603, &message, None),
    }
}

fn failure_frame(id: Value, failure: &Failure) -> String {
    error_frame(id, -32000, &failure.detail, Some(failure.class.as_str()))
}

fn error_frame(id: Value, code: i32, message: &str, class: Option<&str>) -> String {
    match class {
        Some(class) => rpc::to_line(&rpc::err_data(
            Some(id),
            code,
            message,
            json!({ "failure": class }),
        )),
        None => rpc::to_line(&rpc::err(Some(id), code, message)),
    }
}

fn reply_error(
    reply: std::sync::mpsc::SyncSender<String>,
    id: Value,
    code: i32,
    message: &str,
    class: Option<&str>,
) {
    let frame = error_frame(id, code, message, class);
    if reply.try_send(frame).is_err() {
        warn!("svcd.call reply dropped: the slot is gone");
    }
}

fn send_reply(reply: &std::sync::mpsc::SyncSender<String>, frame: String, plugin: &str) {
    if reply.try_send(frame).is_err() {
        // 槽已经超时或退出；插件看不到这条答复。调用本身已经结束，所以这是
        // 日志行，不是调用失败。
        warn!("{}: svcd.call reply dropped: the slot is gone", plugin);
    }
}
