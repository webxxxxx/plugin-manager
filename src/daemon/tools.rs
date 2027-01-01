use std::collections::HashMap;

use serde_json::{json, Value};

use crate::face::catalog;
use crate::face::control;
use crate::face::mcp_tools;
use crate::kernel::call::CallId;
use crate::kernel::contract::{CapabilityName, Invocation, Reply, ReplySink};
use crate::kernel::failure::{Failure, Problem, ProblemError};
use crate::kernel::job::JobOwner;
use crate::kernel::registry::Kind;
use crate::platform::clock::{Clock, Now};
use crate::supervise::ops::invoke::{self, Outcome};
use crate::wire::message::rpc;

use super::driver::status_json;
use super::job_api::projector_for;
use super::jobs::JobSpec;
use super::Daemon;

/// 宿主能力目录的静态排除规则，与 Agent 现有口径一致。文件/Web 能力是否被
/// 原生工具替代取决于 Agent 的配置，留给 Agent 侧判断。
pub(super) fn host_catalog_tool_allowed(name: &str) -> bool {
    if name.starts_with("agent.") || name.starts_with("mcp.") || name.ends_with(".start") {
        return false;
    }
    if let Some(capability) = name.strip_prefix("svcd.") {
        if matches!(
            capability,
            "start"
                | "stop"
                | "restart"
                | "enable"
                | "disable"
                | "reload"
                | "install"
                | "uninstall"
                | "restart_daemon"
                | "shutdown"
                | "upgrade"
                // Request 待办是 operator 管理入口；Worker 插件只经保留服务
                // flow 访问自己 provider 的 Request。
                | "flow_requests_list"
                | "flow_request"
                | "flow_request_answer"
        ) {
            return false;
        }
    }
    true
}

impl Daemon {
    pub(super) fn tool_list(&self, now: Now) -> Vec<Value> {
        let mut tools = mcp_tools::tools(&self.host.registry, |id| self.host.is_live(id, now));
        // The daemon's own management surface is a fixed table, not a service
        // contract (#420): `svcd.*` is projected from the control-channel
        // method table, so a page is still cut from one stable snapshot.
        tools.extend(mcp_tools::management_tools());
        tools.sort_by(|left, right| left["name"].as_str().cmp(&right["name"].as_str()));
        tools
    }

    /// Invalidate the cached tool projection. The cache is keyed by the
    /// catalog version so a page is always cut from one stable snapshot.
    /// The supervisor reports a moved projection; the cache lives here.
    pub(super) fn sync_catalog(&mut self) {
        if self.host.take_catalog_dirty() {
            self.bump_catalog();
        }
    }

    pub(super) fn bump_catalog(&mut self) {
        self.catalog.bump();
    }

    pub(super) fn tool_list_cached(&mut self, now: Now) -> &[Value] {
        if !self.catalog.is_fresh() {
            let tools = self.tool_list(now);
            self.catalog.store(tools);
        }
        self.catalog.cached()
    }

    /// 插件桥的只读宿主能力目录页。与 `registry.tools` 共用同一份版本化
    /// 快照、分页和版本号；每个条目额外带来源插件（服务）id 与显示名。
    /// 这个查询只给插件桥用，不进入 `tools/list`、管理工具表或流程目标目录。
    pub(super) fn host_catalog_page(
        &mut self,
        now: Now,
        cursor: Option<&str>,
        limit: Option<usize>,
    ) -> Result<Value, ProblemError> {
        self.sync_catalog();
        let version = self.catalog.version();
        let display_names: HashMap<String, String> = self
            .host
            .registry
            .values()
            .filter_map(|service| {
                service
                    .display_name
                    .as_ref()
                    .map(|display| (service.id.clone(), display.clone()))
            })
            .collect();
        let tools: Vec<Value> = self
            .tool_list_cached(now)
            .iter()
            .filter(|tool| {
                tool.get("name")
                    .and_then(Value::as_str)
                    .is_some_and(host_catalog_tool_allowed)
            })
            .cloned()
            .collect();
        let page = catalog::page(&tools, version, cursor, limit)
            .map_err(|error| ProblemError::new(Problem::Invalid, error.to_string()))?;
        let tools: Vec<Value> = page
            .tools
            .into_iter()
            .map(|mut tool| {
                if let Some(name) = tool.get("name").and_then(Value::as_str).map(str::to_string) {
                    let plugin = name
                        .split_once('.')
                        .map(|(plugin, _)| plugin.to_string())
                        .unwrap_or(name);
                    let display = display_names
                        .get(&plugin)
                        .cloned()
                        .unwrap_or_else(|| plugin.clone());
                    tool["plugin"] = json!(plugin);
                    tool["pluginName"] = json!(display);
                }
                tool
            })
            .collect();
        let mut result = json!({ "version": version, "tools": tools });
        if let Some(next) = page.next_cursor {
            result["next"] = json!(next);
        }
        Ok(result)
    }

    pub(super) fn tools_page(
        &mut self,
        cursor: Option<&str>,
        limit: Option<usize>,
        now: Now,
    ) -> Result<Value, ProblemError> {
        let version = self.catalog.version();
        let page =
            catalog::page(self.tool_list_cached(now), version, cursor, limit).map_err(|error| {
                let problem = match error {
                    crate::face::catalog::PageError::InvalidCursor => Problem::Invalid,
                    // Both today fall through to 500; keep that projection.
                    crate::face::catalog::PageError::VersionMismatch
                    | crate::face::catalog::PageError::PastEnd => Problem::Internal,
                };
                ProblemError::new(problem, error.to_string())
            })?;
        // The control channel carries a face-neutral page; the MCP face renders
        // the protocol field `nextCursor` (ADR-0025: protocol projection is the
        // face's job). Keep `next` neutral here so the composition root never
        // spells an MCP key.
        let mut result = json!({ "tools": page.tools });
        if let Some(cursor) = page.next_cursor {
            result["next"] = json!(cursor);
        }
        Ok(result)
    }

    /// Handle tools/call. Plugin calls are deferred: the plugin response arrives
    /// on the slot pump, so the control connection stays open without blocking
    /// the daemon's event loop. A start tool is synchronous because starting is
    /// defined as synchronous in the service contract.
    pub(super) fn handle_tool_call(
        &mut self,
        clock: &Clock,
        call: CallId,
        id: Option<Value>,
        tool: control::ToolCall,
        reply: crate::wire::control::channel::Reply,
    ) {
        let control::ToolCall {
            name,
            mut arguments,
            progress: progress_token,
            timeout_ms,
        } = tool;

        // Only a known plugin's <id>.start is the lifecycle tool. A capability
        // named "foo.start" falls through to the capability lookup below.
        let start_id = name.strip_suffix(".start").filter(|service_id| {
            self.host
                .registry
                .get(service_id)
                .map(|service| {
                    service.kind == Kind::Plugin || !service.contract.surface().is_empty()
                })
                .unwrap_or(false)
        });
        if let Some(service_id) = start_id {
            let response = match self.host.start_service(service_id, clock) {
                Ok(status) => {
                    mcp_tools::tool_result(id, status_json(status).to_string(), false, call)
                }
                Err(error) => mcp_tools::tool_error(id, error.detail(), call),
            };
            send(&reply, response);
            return;
        }

        let Some((service_id, capability)) = name.split_once('.') else {
            send(&reply, unknown_tool(&id, &name, call));
            return;
        };
        let Some(service) = self.host.service(service_id) else {
            send(&reply, unknown_tool(&id, &name, call));
            return;
        };
        // 严格别名（`<id>.tool.<cap>`）的解析与“服务是否已停”的判定都在
        // supervise 层；装配点只投影结果，不再读运行状态。
        let capability =
            match invoke::resolve_tool_alias(&self.host, service, capability, clock.now()) {
                invoke::ToolAlias::Plain(name) | invoke::ToolAlias::Tool(name) => name,
                invoke::ToolAlias::Refused(failure) => {
                    send(&reply, mcp_tools::tool_error(id, &failure.detail, call));
                    return;
                }
            };
        // A service is callable when its contract declares the capability and
        // the assembly point knows how to reach it. `svc` is builtin and has no
        // supervised process; a tool-only package (plugin or core) has no slot
        // either and is answered by one short-lived hook per call (#624/#919).
        // Everything else keeps the SlotWire path.
        let builtin = service.is_builtin();
        let known = service
            .contract
            .capability(&CapabilityName::new(capability))
            .is_some();
        if !known || !invoke::can_call(&self.host, service) {
            send(&reply, unknown_tool(&id, &name, call));
            return;
        }
        if builtin && !self.host.is_live(service_id, clock.now()) {
            send(
                &reply,
                mcp_tools::tool_result(
                    id,
                    format!("service {} is not running", service_id),
                    true,
                    call,
                ),
            );
            return;
        }
        let service = service.clone();

        if let Err(message) =
            crate::platform::storage::resolve_args(&self.config.paths, &mut arguments)
        {
            send(
                &reply,
                mcp_tools::tool_error(
                    id,
                    &format!("cannot resolve blob argument: {}", message),
                    call,
                ),
            );
            return;
        }
        let progress_token = progress_token;
        let timeout = timeout_ms
            .map(std::time::Duration::from_millis)
            .unwrap_or(self.config.limits.default_timeout);
        let mut invocation = Invocation::new(capability, arguments, timeout);
        invocation.progress = progress_token;
        // The call number rides with the invocation so the slot and the hook
        // worker can name the request in their log lines (#348).
        invocation.trace = Some(call.to_string());
        if let Err(rejection) = service.contract.prepare(&mut invocation) {
            reply.send(rpc::to_line(&mcp_tools::project_rejection(
                id, rejection, call,
            )));
            return;
        }

        // The carrier is known before the call, so one sink can carry its
        // projection; the slot path also keeps the caller's progress channel.
        let project = if service.is_builtin() {
            mcp_tools::project_builtin_outcome
        } else {
            mcp_tools::project_slot_outcome
        };
        let sync_done = projected_done(reply.clone(), id.clone(), call, project);
        let spec = JobSpec {
            owner: JobOwner::Operator,
            service: service.id.as_str().to_string(),
            capability: invocation.capability.as_str().to_string(),
            purpose: None,
            timeout: invocation.timeout,
            persist: false,
            projector: projector_for(&service),
        };
        let handle = self.jobs.start_sync(spec, sync_done);
        invocation.cancel = handle.cancel.clone();
        let done = self.jobs.track(&handle.id);
        match invoke::call(
            &mut self.host,
            &service,
            invocation,
            Some(reply.clone()),
            None,
            done,
        ) {
            Outcome::Started => {}
            Outcome::NoRuntime => {
                self.jobs.track(&handle.id)(Err(invoke::no_runtime_failure(format!(
                    "service {} has no runtime",
                    service_id
                ))));
            }
            Outcome::BuiltinFailed(failure)
            | Outcome::SlotFailed(failure)
            | Outcome::Disabled(failure) => {
                self.jobs.track(&handle.id)(Err(failure));
            }
            Outcome::ToolHook(hook) => self.submit_hook(&hook.id, hook.concurrent, hook.task),
            Outcome::Rejected(rejection) => {
                self.jobs
                    .reject(&handle.id, invoke::rejection_failure(rejection.clone()));
                reply.send(rpc::to_line(&mcp_tools::project_rejection(
                    id, rejection, call,
                )));
            }
        }
    }
}

/// Build the completion sink for one tools/call; the final value/failure is
/// projected by the face.
pub(super) fn projected_done(
    reply: crate::wire::control::channel::Reply,
    external_id: Option<Value>,
    call: CallId,
    project: fn(Option<Value>, Result<Value, Failure>, CallId) -> String,
) -> ReplySink {
    Box::new(move |outcome| {
        let outcome = match outcome {
            Ok(Reply::Value(value)) => Ok(value),
            Err(failure) => Err(failure),
        };
        reply.send(project(external_id, outcome, call));
    })
}

fn send(reply: &crate::wire::control::channel::Reply, response: rpc::Response) {
    reply.send(rpc::to_line(&response));
}

fn unknown_tool(id: &Option<Value>, name: &str, call: CallId) -> rpc::Response {
    mcp_tools::named_error(
        rpc::err(id.clone(), -32602, &format!("unknown tool: {}", name)),
        call,
    )
}
