//! v4 控制面的 daemon 侧（P4，#726）：把 `FlowCommand` 落到 FlowStore / FlowRuntime。
//!
//! 这一层只做「校验 + 投影」：定义的读写在校验后原子替换；run 的启动在执行前
//! 强制走同一条 loader 路径（结构 + 部署档 + 跨 flow 递归组），绑定在 run 起点
//! 解析并冻结。控制动作先对内存投影做快照校验，再投递给 run 线程。

use serde_json::{json, Value};

use crate::face::flow_control::FlowCommand;
use crate::flow::binding::{self, Bindings};
use crate::flow::compile;
use crate::flow::loader;
use crate::flow::store::{FlowStore, StoreError};
use crate::flow::validate;
use crate::kernel::failure::{Problem, ProblemError};

use super::flow_runtime::{ControlError, StartRequest};
use super::Daemon;

impl Daemon {
    pub(in crate::daemon) fn flow_command(
        &mut self,
        command: FlowCommand,
    ) -> Result<Value, ProblemError> {
        match command {
            FlowCommand::Defs => Ok(Value::Array(
                self.flow_store()
                    .list(&self.config.deployment)
                    .into_iter()
                    .map(|entry| {
                        json!({
                            "id": entry.id,
                            "version": entry.version,
                            "valid": entry.valid,
                            "issues": entry.issues,
                            "triggers": entry.triggers,
                            "revision": entry.revision,
                            "updated_at": entry.updated_at,
                        })
                    })
                    .collect(),
            )),
            FlowCommand::Def { id } => {
                let store = self.flow_store();
                let stored = store.read(&id).map_err(store_error)?;
                let (valid, issues) = match &stored.doc {
                    Ok(doc) => {
                        let issues = loader::validate_with_catalog(
                            doc,
                            &store.catalog(),
                            &self.config.deployment,
                        );
                        (issues.is_empty(), issues)
                    }
                    Err(issues) => (false, issues.clone()),
                };
                Ok(json!({
                    "id": id,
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
                let stored = self
                    .flow_store()
                    .write(
                        &id,
                        &definition,
                        revision.as_deref(),
                        &self.config.deployment,
                    )
                    .map_err(store_error)?;
                // 定义变了：让调度器下一轮 tick 重扫触发器并重新武装。
                self.flow.flows_changed();
                Ok(json!({
                    "id": id,
                    "revision": stored.revision,
                    "updated_at": stored.updated_at,
                }))
            }
            FlowCommand::DefDelete { id } => {
                self.flow_store().delete(&id).map_err(store_error)?;
                self.flow.flows_changed();
                Ok(json!({ "deleted": true }))
            }
            FlowCommand::DefValidate { definition } => {
                let store = self.flow_store();
                match validate::parse(definition) {
                    Ok(doc) => {
                        let issues = loader::validate_with_catalog(
                            &doc,
                            &store.catalog(),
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
                let store = self.flow_store();
                let stored = store.read(&flow).map_err(store_error)?;
                let doc = stored
                    .doc
                    .map_err(|issues| ProblemError::new(Problem::Invalid, describe(&issues)))?;
                if let Some(version) = version {
                    if version != doc.version {
                        return Err(ProblemError::new(
                            Problem::Conflict,
                            format!("flow {flow} 的版本是 {}，不是 {version}", doc.version),
                        ));
                    }
                }
                let catalog = store.catalog();
                let issues = loader::validate_with_catalog(&doc, &catalog, &self.config.deployment);
                if !issues.is_empty() {
                    return Err(ProblemError::new(Problem::Invalid, describe(&issues)));
                }
                let parsed = Bindings::parse(&bindings).map_err(|error| {
                    ProblemError::new(
                        Problem::Invalid,
                        format!("bindings 不合法：{}", error.detail),
                    )
                })?;
                let requirements = binding::requirements(&doc);
                // 显式绑定：每条 `uses` 都必须有 provider，不猜默认。空对象只在
                // 文档没有任何外部调用（例如纯 human 流程）时成立——那种 run
                // 没有可歧义的目标，强行要一个假绑定只会挡住它。
                let missing: Vec<String> = requirements
                    .into_iter()
                    .filter(|uses| !parsed.0.contains_key(uses))
                    .collect();
                if !missing.is_empty() {
                    return Err(ProblemError::new(
                        Problem::Invalid,
                        format!("缺少绑定：{}", missing.join(", ")),
                    ));
                }
                let plan = compile::compile(&doc)
                    .map_err(|issues| ProblemError::new(Problem::Invalid, describe(&issues)))?;
                // 参数在起跑前解析：缺值/类型不符是客户端错误，不落 run。
                let params = crate::flow::params::resolve(&doc, params.as_ref())
                    .map_err(|error| ProblemError::new(Problem::Invalid, error.detail))?;
                // 绑定也要在起跑前真正解析一次：未注册/契约不符不能等到 worker
                // 里才失败——那会先写 run.queued 再写 run.failed。
                for uses in binding::requirements(&doc) {
                    self.flow
                        .check_binding(&self.host, &uses, &parsed)
                        .map_err(|error| ProblemError::new(Problem::Invalid, error.detail))?;
                }
                let run_id = self
                    .flow
                    .start(
                        doc,
                        plan,
                        catalog,
                        StartRequest {
                            input,
                            params: Some(params),
                            bindings,
                            trigger,
                        },
                    )
                    .map_err(|error| {
                        ProblemError::new(Problem::Internal, format!("起不了 run：{error}"))
                    })?;
                Ok(json!({ "run_id": run_id }))
            }
            FlowCommand::RunsList { flow, limit } => {
                let rows = self.flow.runs(
                    flow.as_deref(),
                    limit.unwrap_or(super::flow_runtime::RUNS_PAGE),
                );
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
                .map(|()| accepted(&id))
                .map_err(|error| control_error(&id, error)),
            FlowCommand::RunApprove { id, wait_id } => self
                .flow
                .approve(&id, &wait_id)
                .map(|()| accepted(&id))
                .map_err(|error| control_error(&id, error)),
            FlowCommand::RunSignal {
                id,
                wait_id,
                payload,
            } => self
                .flow
                .signal(&id, &wait_id, payload)
                .map(|()| accepted(&id))
                .map_err(|error| control_error(&id, error)),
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
            FlowCommand::RunCancel { id, reason } => self
                .flow
                .cancel(&id, reason)
                .map(|()| accepted(&id))
                .map_err(|error| control_error(&id, error)),
            FlowCommand::RunDelete { id } => self
                .flow
                .delete(&id)
                .map(|()| json!({ "deleted": true }))
                .map_err(|error| control_error(&id, error)),
        }
    }

    fn flow_store(&self) -> FlowStore {
        FlowStore::new(self.config.paths.flows_dir.clone())
    }
}

fn accepted(run: &str) -> Value {
    json!({ "run_id": run, "accepted": true })
}

fn unknown_run(run: &str) -> ProblemError {
    ProblemError::new(Problem::UnknownService, format!("没有 run {run}"))
}

/// store 的错误投影：客户端能改的归 400/404/409，其余是 daemon 的问题。
fn store_error(error: StoreError) -> ProblemError {
    let problem = match &error {
        StoreError::NotFound(_) => Problem::UnknownService,
        StoreError::Conflict { .. } | StoreError::RevisionRequired { .. } => Problem::Conflict,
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
        ),
        ControlError::StaleWait(_) => ProblemError::new(
            Problem::Conflict,
            format!("wait_id 已过期或不属于 run {run}"),
        ),
        ControlError::Busy(_) => {
            ProblemError::new(Problem::Conflict, format!("run {run} 还在运行"))
        }
        ControlError::Io(detail) => ProblemError::new(Problem::Internal, detail),
    }
}

fn describe(issues: &[crate::flow::validate::Issue]) -> String {
    issues
        .iter()
        .map(|issue| format!("{} {} ({})", issue.path, issue.code, issue.detail))
        .collect::<Vec<_>>()
        .join("; ")
}
