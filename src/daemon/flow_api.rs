//! v4 控制面的 daemon 侧（P4，#726）：把 `FlowCommand` 落到 FlowStore / FlowRuntime。
//!
//! 这一层只做「校验 + 投影」：定义的读写在校验后原子替换；run 的启动只把原始
//! 请求交给 [`crate::daemon::flow_runtime::FlowRuntime::start`]，校验、绑定与
//! 参数解析都在运行时里（与触发器共用同一条路径）。控制动作先对内存投影做
//! 快照校验，再投递给 run 线程。

use serde_json::{json, Value};

use crate::face::flow_control::FlowCommand;
use crate::flow::compile;
use crate::flow::config::{self, ConfigError};
use crate::flow::loader;
use crate::flow::store::{FlowStore, StoreError};
use crate::flow::validate;
use crate::kernel::failure::{Problem, ProblemError};

use super::flow_runtime::{ControlError, StartError, StartRequest};
use super::permissions::{self, Principal};
use super::Daemon;

impl Daemon {
    pub(in crate::daemon) fn flow_command(
        &mut self,
        command: FlowCommand,
        principal: &Principal,
    ) -> Result<Value, ProblemError> {
        let guard = plugin_guard(principal);
        if let Some(plugin) = guard {
            if let Some(flow_id) = denied_flow(&self.flow, &self.config.paths, plugin, &command) {
                return Err(deny_flow(
                    &self.config.paths,
                    principal,
                    "svcd.flow_control",
                    "user",
                    "flow_not_owned",
                    &flow_id,
                    format!("flow {flow_id} 不属于插件 {plugin}，插件只能操作自有 flow"),
                ));
            }
        }
        match command {
            FlowCommand::Defs => {
                let owners = crate::manage::ops::component::app_flow_owners(&self.config.paths);
                let mut entries = self.flow_store().list(
                    &self.config.deployment,
                    &super::flow_targets::capabilities(&self.host),
                );
                if let Some(plugin) = guard {
                    entries.retain(|entry| {
                        permissions::flow_owner(&self.config.paths, &entry.id).as_deref()
                            == Some(plugin)
                    });
                }
                Ok(Value::Array(
                    entries
                        .into_iter()
                        .map(|entry| {
                            // 开关是旁路状态：`FlowStore::list` 不读它，投影时补上。
                            // 读失败按启用处理（`config::read` 记 warn），roster 不会
                            // 因为一个坏配置把整条 flow 藏掉。
                            let armed = config::read(&self.config.paths.flows_dir, &entry.id)
                                .triggers_armed;
                            let owner = owners.get(&entry.id);
                            let flow_name = owner
                                .map(|owner| owner.flow_name.clone())
                                .unwrap_or_else(|| entry.id.clone());
                            json!({
                                "id": entry.id,
                                "flowName": flow_name,
                                "version": entry.version,
                                "desc": entry.desc,
                                "valid": entry.valid,
                                "issues": entry.issues,
                                "triggers": entry.triggers,
                                "revision": entry.revision,
                                "updated_at": entry.updated_at,
                                "armed": armed,
                                "app": owner.map(|owner| owner.app.clone()),
                                "appName": owner.map(|owner| owner.app_name.clone()),
                                "readOnly": owner.is_some(),
                            })
                        })
                        .collect(),
                ))
            }
            FlowCommand::Def { id } => {
                let store = self.flow_store();
                let stored = store.read(&id).map_err(store_error)?;
                let owners = crate::manage::ops::component::app_flow_owners(&self.config.paths);
                let owner = owners.get(&id);
                let (valid, issues) = match &stored.doc {
                    Ok(doc) => {
                        let issues = loader::validate_with_capabilities(
                            doc,
                            &store.catalog(),
                            &super::flow_targets::capabilities(&self.host),
                            &self.config.deployment,
                        );
                        (issues.is_empty(), issues)
                    }
                    Err(issues) => (false, issues.clone()),
                };
                Ok(json!({
                    "id": id,
                    "flowName": owner.map(|owner| owner.flow_name.clone()),
                    "app": owner.map(|owner| owner.app.clone()),
                    "appName": owner.map(|owner| owner.app_name.clone()),
                    "readOnly": owner.is_some(),
                    "definition": stored.value,
                    "revision": stored.revision,
                    "updated_at": stored.updated_at,
                    "valid": valid,
                    "issues": issues,
                }))
            }
            FlowCommand::DefSave {
                id,
                definition,
                revision,
            } => {
                let owners = crate::manage::ops::component::app_flow_owners(&self.config.paths);
                if let Some(owner) = owners.get(&id) {
                    return Err(Problem::Conflict.error(format!(
                        "flow {id} is installed by app {} and is read-only; copy it to the root before editing",
                        owner.app
                    )));
                }
                if let Some(plugin) = guard {
                    let exists = self.flow_store().exists(&id).map_err(store_error)?;
                    let allowed_target = if exists {
                        flow_owned_by(&self.config.paths, &id, plugin)
                    } else {
                        permissions::flow_owner(&self.config.paths, &id).is_none()
                    };
                    if !allowed_target {
                        return Err(deny_flow(
                            &self.config.paths,
                            principal,
                            "svcd.flow_def_put",
                            "admin",
                            "flow_not_owned",
                            &id,
                            format!(
                                "flow {id} 不属于插件 {plugin}（或为用户/应用 flow），不能写入"
                            ),
                        ));
                    }
                    if let Ok(doc) = validate::parse(definition.clone()) {
                        if let Some(bindings) = &doc.bindings {
                            if let Err(reason) = permissions::check_bindings(plugin, bindings) {
                                audit_flow_denial(
                                    &self.config.paths,
                                    principal,
                                    "svcd.flow_def_put",
                                    "admin",
                                    "target_not_allowed",
                                    &id,
                                );
                                return Err(Problem::Conflict.error(reason));
                            }
                        }
                    }
                }
                let stored = self
                    .flow_store()
                    .write(
                        &id,
                        &definition,
                        revision.as_deref(),
                        &self.config.deployment,
                        &super::flow_targets::capabilities(&self.host),
                    )
                    .map_err(store_error)?;
                if let Some(plugin) = guard {
                    permissions::set_flow_owner(&self.config.paths, &id, plugin).map_err(|error| {
                        ProblemError::new(Problem::Internal, format!("记录 flow owner 失败：{error}"))
                    })?;
                }
                // 定义变了：让调度器下一轮 tick 重扫触发器并重新武装。
                self.flow.flows_changed();
                Ok(json!({
                    "id": id,
                    "revision": stored.revision,
                    "updated_at": stored.updated_at,
                }))
            }
            FlowCommand::DefRename {
                from,
                to,
                definition,
                revision,
            } => {
                let owners = crate::manage::ops::component::app_flow_owners(&self.config.paths);
                if let Some(owner) = owners.get(&from) {
                    return Err(Problem::Conflict.error(format!(
                        "flow {from} is installed by app {} and is read-only; copy it to the root before renaming",
                        owner.app
                    )));
                }
                if let Some(plugin) = guard {
                    if !flow_owned_by(&self.config.paths, &from, plugin) {
                        return Err(deny_flow(
                            &self.config.paths,
                            principal,
                            "svcd.flow_def_rename",
                            "admin",
                            "flow_not_owned",
                            &from,
                            format!("flow {from} 不属于插件 {plugin}，不能改名"),
                        ));
                    }
                    if let Some(owner) = permissions::flow_owner(&self.config.paths, &to) {
                        if owner != plugin {
                            return Err(deny_flow(
                                &self.config.paths,
                                principal,
                                "svcd.flow_def_rename",
                                "admin",
                                "flow_not_owned",
                                &to,
                                format!("目标 flow {to} 属于插件 {owner}"),
                            ));
                        }
                    }
                }
                if let Some(owner) = owners.get(&to) {
                    return Err(
                        Problem::Conflict.error(format!("flow {to} is owned by app {}", owner.app))
                    );
                }
                // 改名 = 写新文件 + 删旧文件，内容与 id 一次落盘；旁路配置跟着
                // 搬过去，触发器开关不会因为改名被重置成默认值。
                let store = self.flow_store();
                let definition = match definition {
                    Some(definition) => definition,
                    // 纯改名：旧文件原样搬过去，只把文档 id 换掉。
                    None => {
                        let mut value = store.read(&from).map_err(store_error)?.value;
                        match value.as_object_mut() {
                            Some(object) => {
                                object.insert("id".to_string(), json!(to));
                            }
                            None => {
                                return Err(store_error(StoreError::Corrupt {
                                    id: from,
                                    detail: "定义不是 JSON 对象".to_string(),
                                }))
                            }
                        }
                        value
                    }
                };
                let stored = store
                    .rename(
                        &from,
                        &to,
                        &definition,
                        revision.as_deref(),
                        &self.config.deployment,
                        &super::flow_targets::capabilities(&self.host),
                    )
                    .map_err(store_error)?;
                if let Err(error) = config::rename(&self.config.paths.flows_dir, &from, &to) {
                    crate::platform::log::record(
                        crate::platform::log::Level::Warn,
                        &format!("flow {from} 改名后旁路配置没搬过去：{error}"),
                    );
                }
                permissions::rename_flow_owner(&self.config.paths, &from, &to).map_err(|error| {
                    ProblemError::new(Problem::Internal, format!("迁移 flow owner 失败：{error}"))
                })?;
                self.flow.flows_changed();
                Ok(json!({
                    "id": to,
                    "renamed_from": from,
                    "revision": stored.revision,
                    "updated_at": stored.updated_at,
                }))
            }
            FlowCommand::DefDelete { id } => {
                let owners = crate::manage::ops::component::app_flow_owners(&self.config.paths);
                if let Some(owner) = owners.get(&id) {
                    return Err(Problem::Conflict.error(format!(
                        "flow {id} is installed by app {} and is read-only; uninstall the app to remove it",
                        owner.app
                    )));
                }
                // 定义不存在时先 404：不要顺手清掉同 id 的孤儿 run。只 stat
                // 文件而不解析，损坏的定义也应该能被删掉。
                let store = self.flow_store();
                if !store.exists(&id).map_err(store_error)? {
                    return Err(store_error(StoreError::NotFound(id)));
                }
                // 先删运行数据再删定义：未结束的 run 也取消并清掉；只要还有
                // 运行数据没清掉就保持定义不变，操作员可以重试，不会留下
                // 「定义没了、journal 还在」的孤儿。
                let report = self.flow.clear_runs(Some(&id), true);
                if !report.skipped.is_empty() {
                    return Err(ProblemError::new(
                        Problem::Internal,
                        format!(
                            "flow {id} 的运行数据没有全部清掉：{}；稍后重试",
                            report.skipped.join(", ")
                        ),
                    ));
                }
                let runs_deleted = report.deleted.len();
                let config_path = crate::flow::config::path(&self.config.paths.flows_dir, &id);
                match std::fs::remove_file(&config_path) {
                    Ok(()) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => {
                        return Err(Problem::Internal
                            .error(format!("remove {}: {error}", config_path.display())))
                    }
                }
                store.delete(&id).map_err(store_error)?;
                permissions::remove_flow_owner(&self.config.paths, &id).map_err(|error| {
                    ProblemError::new(Problem::Internal, format!("清理 flow owner 失败：{error}"))
                })?;
                self.flow.flows_changed();
                Ok(json!({ "deleted": true, "runs_deleted": runs_deleted }))
            }
            FlowCommand::DefValidate { definition } => {
                let store = self.flow_store();
                match validate::parse(definition) {
                    Ok(doc) => {
                        let issues = loader::validate_with_capabilities(
                            &doc,
                            &store.catalog(),
                            &super::flow_targets::capabilities(&self.host),
                            &self.config.deployment,
                        );
                        let plan = if issues.is_empty() {
                            compile::compile(&doc).ok().map(|plan| {
                                json!({
                                    "order": plan.order,
                                    "roots": plan.roots,
                                    "hash": plan.hash,
                                })
                            })
                        } else {
                            None
                        };
                        Ok(json!({ "issues": issues, "plan": plan }))
                    }
                    Err(issues) => Ok(json!({ "issues": issues, "plan": null })),
                }
            }
            FlowCommand::RunsStart {
                flow,
                version,
                input,
                params,
                bindings,
                trigger,
            } => {
                if let Some(plugin) = guard {
                    if let Err(reason) = permissions::check_bindings_value(plugin, Some(&bindings)) {
                        audit_flow_denial(
                            &self.config.paths,
                            principal,
                            "svcd.flow_runs_start",
                            "user",
                            "target_not_allowed",
                            &flow,
                        );
                        return Err(Problem::Conflict.error(reason));
                    }
                }
                // 校验、绑定解析与参数解析全部在 `FlowRuntime::start` 里：
                // HTTP 与触发器只有这一条起跑路径，这里只转成原始请求。
                let request = StartRequest {
                    flow,
                    version,
                    input,
                    params,
                    bindings,
                    trigger,
                };
                let run_id = self.flow.start(&self.host, request).map_err(start_error)?;
                Ok(json!({ "run_id": run_id }))
            }
            FlowCommand::RunsList { flow, limit } => {
                let mut rows = self.flow.runs(
                    flow.as_deref(),
                    limit.unwrap_or(super::flow_runtime::RUNS_PAGE),
                );
                if let Some(plugin) = guard {
                    if let Some(flow_id) = flow.as_deref() {
                        if !flow_owned_by(&self.config.paths, flow_id, plugin) {
                            return Err(Problem::Conflict.error(format!(
                                "flow {flow_id} 不属于插件 {plugin}"
                            )));
                        }
                    }
                    rows.retain(|row| flow_owned_by(&self.config.paths, &row.flow, plugin));
                }
                serde_json::to_value(rows)
                    .map_err(|error| ProblemError::new(Problem::Internal, error.to_string()))
            }
            FlowCommand::Run { id } => match self.flow.view(&id) {
                Some(view) => serde_json::to_value(view)
                    .map_err(|error| ProblemError::new(Problem::Internal, error.to_string())),
                None => Err(unknown_run(&id)),
            },
            FlowCommand::RunSubmit {
                id,
                wait_id,
                values,
            } => self
                .flow
                .submit(&id, &wait_id, values)
                .and_then(|outcome| wait_reply(&id, outcome))
                .map_err(|error| control_error(&id, error)),
            FlowCommand::RunApprove { id, wait_id } => self
                .flow
                .approve(&id, &wait_id)
                .and_then(|outcome| wait_reply(&id, outcome))
                .map_err(|error| control_error(&id, error)),
            FlowCommand::RunSignal {
                id,
                wait_id,
                name,
                key,
                payload,
            } => {
                if let Some(wait_id) = wait_id {
                    return self
                        .flow
                        .signal(&id, &wait_id, payload)
                        .and_then(|outcome| wait_reply(&id, outcome))
                        .map_err(|error| control_error(&id, error));
                }
                let payload_name = payload
                    .as_ref()
                    .and_then(|value| value.get("signal"))
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let Some(name) = name.or(payload_name) else {
                    return Err(ProblemError::new(
                        Problem::Invalid,
                        "flow.runs.signal requires wait_id, name/signal, or payload.signal",
                    ));
                };
                let payload_key = payload
                    .as_ref()
                    .and_then(|value| value.get("key"))
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let key = key.or(payload_key);
                self.flow
                    .signal_event(&id, &name, key.as_deref(), payload)
                    .and_then(|outcome| wait_reply(&id, outcome))
                    .map_err(|error| control_error(&id, error))
            }
            FlowCommand::RunRecover {
                id,
                node,
                action,
                output,
                note,
            } => self
                .flow
                .recover_node(&id, &node, action, output, note)
                .map(|()| accepted(&id))
                .map_err(|error| control_error(&id, error)),
            FlowCommand::RunRetry { id, node } => self
                .flow
                .retry_node(&id, &node)
                .map(|()| accepted(&id))
                .map_err(|error| control_error(&id, error)),
            FlowCommand::RunCancel { id, reason } => self
                .flow
                .cancel(&id, reason)
                .map(|()| accepted(&id))
                .map_err(|error| control_error(&id, error)),
            FlowCommand::RunPause { id } => self
                .flow
                .pause(&id)
                .map(|()| accepted(&id))
                .map_err(|error| control_error(&id, error)),
            FlowCommand::RunContinue { id } => self
                .flow
                .continue_run(&id)
                .map(|()| accepted(&id))
                .map_err(|error| control_error(&id, error)),
            FlowCommand::RunCompact { id } => self
                .flow
                .compact(&id)
                .map(|()| accepted(&id))
                .map_err(|error| control_error(&id, error)),
            FlowCommand::RunDelete { id } => self
                .flow
                .delete(&id)
                .map(|()| json!({ "deleted": true }))
                .map_err(|error| control_error(&id, error)),
            FlowCommand::RunInput { id } => match self.flow.input(&id) {
                Some(input) => Ok(input),
                None => Err(unknown_run(&id)),
            },
            FlowCommand::RunDefinition { id } => match self.flow.definition(&id) {
                Ok(Some(value)) => Ok(value),
                Ok(None) => Err(unknown_run(&id)),
                Err(error) => Err(control_error(&id, error)),
            },
            FlowCommand::RunsClear {
                flow,
                include_active,
            } => serde_json::to_value(self.flow.clear_runs(flow.as_deref(), include_active))
                .map_err(|error| ProblemError::new(Problem::Internal, error.to_string())),
            FlowCommand::DefArm { id, armed } => {
                // 不存在的 flow 是 404，不是「写一份没人读的配置」。
                self.flow_store().read(&id).map_err(store_error)?;
                self.flow.arm(&id, armed).map_err(config_error)?;
                Ok(json!({ "id": id, "armed": armed }))
            }
            FlowCommand::Targets { service } => {
                Ok(super::flow_targets::targets(&self.host, service.as_deref()))
            }
            FlowCommand::Descriptors => Ok(super::editor_descriptors::descriptors(
                &self.host,
                &self.flow_store(),
                &self.config.deployment,
            )),
        }
    }

    fn flow_store(&self) -> FlowStore {
        FlowStore::new(self.config.paths.flows_dir.clone())
    }
}

fn accepted(run: &str) -> Value {
    json!({ "run_id": run, "accepted": true })
}

/// 人工暂停动作的回复：新命令已接受回 `{run_id, accepted:true}`（HTTP 202），
/// 重复 `wait_id` 直接回当前 RunView（HTTP 200）。
fn wait_reply(run: &str, outcome: super::flow_runtime::WaitOutcome) -> Result<Value, ControlError> {
    match outcome {
        super::flow_runtime::WaitOutcome::Accepted => Ok(accepted(run)),
        super::flow_runtime::WaitOutcome::Idempotent(view) => show_current(view),
    }
}

fn show_current(view: Box<crate::flow::run::RunView>) -> Result<Value, ControlError> {
    serde_json::to_value(&*view).map_err(|error| ControlError::Io(error.to_string()))
}

fn unknown_run(run: &str) -> ProblemError {
    ProblemError::new(Problem::UnknownService, format!("没有 run {run}"))
}

/// 旁路配置的错误投影：id 不合法是客户端错误，读写文件失败是 daemon 的问题。
fn config_error(error: ConfigError) -> ProblemError {
    let problem = match &error {
        ConfigError::InvalidId(_) => Problem::Invalid,
        ConfigError::Io { .. } | ConfigError::Encode { .. } => Problem::Internal,
    };
    ProblemError::new(problem, error.to_string())
}

/// store 的错误投影：客户端能改的归 400/404/409，其余是 daemon 的问题。
fn store_error(error: StoreError) -> ProblemError {
    let problem = match &error {
        StoreError::NotFound(_) => Problem::UnknownService,
        StoreError::Conflict { .. }
        | StoreError::RevisionRequired { .. }
        | StoreError::TargetExists { .. } => Problem::Conflict,
        StoreError::InvalidId(_)
        | StoreError::IdMismatch { .. }
        | StoreError::Invalid { .. }
        | StoreError::Corrupt { .. } => Problem::Invalid,
        StoreError::Encode { .. } | StoreError::Io { .. } => Problem::Internal,
    };
    ProblemError::new(problem, error.to_string())
}

fn control_error(run: &str, error: ControlError) -> ProblemError {
    match error {
        ControlError::UnknownRun(_) => unknown_run(run),
        ControlError::NotActive(_) => ProblemError::new(
            Problem::Conflict,
            format!("run {run} 没有推进线程（daemon 正在恢复或关闭）"),
        ),
        ControlError::Finished(_) => {
            ProblemError::new(Problem::Conflict, format!("run {run} 已经结束"))
        }
        ControlError::NotPaused(_) => ProblemError::new(
            Problem::Conflict,
            format!("run {run} 不在暂停状态，控制动作没有意义"),
        )
        .with_code("not_paused"),
        ControlError::WaitNotPaused(_) => ProblemError::new(
            Problem::Conflict,
            format!("run {run} 不在对应的人工暂停状态"),
        )
        .with_code("not_paused")
        .with_path("/wait_id"),
        ControlError::InvalidInput { path, message } => {
            ProblemError::new(Problem::Invalid, message)
                .with_code("invalid_input")
                .with_path(path)
        }
        ControlError::NotFailed(_) => ProblemError::new(
            Problem::Conflict,
            format!("run {run} 不是 failed 状态，不能从失败节点重试"),
        ),
        ControlError::NodeNotRetryable(_) => {
            ProblemError::new(Problem::Conflict, "只有 failed 状态的顶层节点可以重试")
        }
        ControlError::NotRunning(_) => ProblemError::new(
            Problem::Conflict,
            format!("run {run} 不在运行状态，不能暂停"),
        ),
        ControlError::NotManualPaused(_) => ProblemError::new(
            Problem::Conflict,
            format!("run {run} 不是操作员暂停（manual），没有可继续的暂停"),
        ),
        ControlError::NotJournalLimit(_) => ProblemError::new(
            Problem::Conflict,
            format!("run {run} 不在 paused(journal_limit)，没有可 compact 的 journal"),
        ),
        ControlError::ChildBound(_) => ProblemError::new(
            Problem::Conflict,
            format!("run {run} 的节点已有 child run，retry 会重复派发；只允许 fail/success"),
        ),
        ControlError::StaleWait(_) => ProblemError::new(
            Problem::Conflict,
            format!("wait_id 已过期或不属于 run {run}"),
        )
        .with_code("stale_wait")
        .with_path("/wait_id"),
        ControlError::Busy(_) => {
            ProblemError::new(Problem::Conflict, format!("run {run} 还在运行"))
        }
        ControlError::MailboxFull(_) => ProblemError::new(
            Problem::Conflict,
            format!("run {run} 的事件信箱已满，等待消费后再投递"),
        )
        .with_code("mailbox_full"),
        ControlError::Io(detail) => ProblemError::new(Problem::Internal, detail),
    }
}

/// 需要 flow 归属校验的主体：用户/操作员与 Agent（旧行为）返回 None。
fn plugin_guard(principal: &Principal) -> Option<&str> {
    match principal {
        Principal::Plugin(plugin) if plugin != "agent" => Some(plugin.as_str()),
        _ => None,
    }
}

/// 插件是否拥有这条 flow（归属表里登记的作者就是它）。
fn flow_owned_by(paths: &crate::platform::paths::Paths, id: &str, plugin: &str) -> bool {
    permissions::flow_owner(paths, id).as_deref() == Some(plugin)
}

/// 记录一条 flow 控制面的拒绝审计（不带 run）。
fn audit_flow_denial(
    paths: &crate::platform::paths::Paths,
    principal: &Principal,
    tool: &str,
    tier: &str,
    reason: &str,
    flow: &str,
) {
    permissions::audit(
        paths,
        permissions::AuditEvent {
            principal,
            tool,
            tier,
            allowed: false,
            reason,
            flow: Some(flow),
            run: None,
        },
    );
}

/// 审计一次拒绝并返回统一的归属冲突错误。
fn deny_flow(
    paths: &crate::platform::paths::Paths,
    principal: &Principal,
    tool: &str,
    tier: &str,
    reason: &str,
    flow_id: &str,
    detail: String,
) -> ProblemError {
    audit_flow_denial(paths, principal, tool, tier, reason, flow_id);
    Problem::Conflict.error(detail)
}

/// 集中判定一个 flow 命令是否触碰了不属于该插件的 flow（返回 flow id 用于
/// 审计/报错）；`DefSave`（新 flow/自有 flow）与 `DefRename` 在各自分支里
/// 另做更细的校验，这里不拦。
fn denied_flow(
    flow: &super::flow_runtime::FlowRuntime,
    paths: &crate::platform::paths::Paths,
    plugin: &str,
    command: &FlowCommand,
) -> Option<String> {
    use FlowCommand::*;
    let owned = |flow_id: &str| flow_owned_by(paths, flow_id, plugin);
    match command {
        // 发布装配需要读取被引用 flow 的定义；webxui 只被放开只读 Def，
        // 写/删/运行仍然只能操作自有 flow。
        Def { id } if plugin == "webxui" => {
            let _ = id;
            None
        }
        Def { id } | DefDelete { id } | DefArm { id, .. } => {
            (!owned(id)).then(|| id.clone())
        }
        RunsStart { flow, .. } => (!owned(flow)).then(|| flow.clone()),
        Run { id }
        | RunSubmit { id, .. }
        | RunApprove { id, .. }
        | RunSignal { id, .. }
        | RunRecover { id, .. }
        | RunRetry { id, .. }
        | RunCancel { id, .. }
        | RunPause { id }
        | RunContinue { id }
        | RunCompact { id }
        | RunDelete { id }
        | RunInput { id }
        | RunDefinition { id } => match flow.view(id) {
            Some(view) => (!owned(&view.flow)).then(|| view.flow),
            None => None,
        },
        _ => None,
    }
}

/// `StartError` → `Problem`：客户端能改的归 400/404/409，其余是 daemon 的
/// 问题。`Busy` 也归 409：同一条路径在并发到顶时明确拒绝，不排队。
fn start_error(error: StartError) -> ProblemError {
    let problem = match &error {
        StartError::UnknownFlow(_) => Problem::UnknownService,
        StartError::Invalid(_) => Problem::Invalid,
        StartError::Conflict(_) | StartError::Busy(_) => Problem::Conflict,
        StartError::Exhausted | StartError::Io(_) => Problem::Internal,
    };
    let detail = match &error {
        StartError::UnknownFlow(id) => format!("没有 flow {id}"),
        StartError::Invalid(detail) | StartError::Conflict(detail) => detail.clone(),
        StartError::Busy(max) => {
            format!("同时推进的 run 已达上限 {max}（flow_max_runs）")
        }
        StartError::Exhausted | StartError::Io(_) => format!("起不了 run：{error}"),
    };
    ProblemError::new(problem, detail)
}
