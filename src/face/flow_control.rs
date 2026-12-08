//! The control-channel parser for the orchestration methods (#498, #508).
//!
//! Split out of `control.rs` so that file stays inside its size budget, and so
//! the flow method set has one home beside its MCP table row. The caller
//! matched the `flow.` prefix; an unknown suffix here is the same `-32601` the
//! main parser's default arm returns.

use serde_json::{json, Value};

use crate::flow::event::RecoveryAction;
use crate::kernel::failure::Problem;
use crate::supervise::ops::flow_admin::Precondition;
use crate::wire::message::rpc;

use super::control::{log_tail, required_string, Command};

/// v4 控制面命令（#726）。
///
/// 方法名用 `flow.def*` / `flow.runs.*`，与 v1 的 `flow.list` / `flow.runs`
/// 并存到旧引擎删除；两边不共享参数形状，免得一个改名把另一边的调用点带崩。
#[derive(Debug)]
pub(crate) enum FlowCommand {
    /// flows 目录的 roster。
    Defs,
    /// 一条定义的原始文档 + 版本令牌。
    Def {
        id: String,
    },
    /// 校验后原子替换；`revision` 是乐观并发令牌。
    DefSave {
        id: String,
        definition: Value,
        revision: Option<String>,
    },
    DefDelete {
        id: String,
    },
    /// 只校验不落盘；返回 issues（有 issue 也是正常结果）。
    DefValidate {
        definition: Value,
    },
    /// 起一条 run；bindings 必填。
    RunsStart {
        flow: String,
        version: Option<String>,
        input: Option<Value>,
        params: Option<Value>,
        bindings: Value,
        trigger: Option<Value>,
    },
    RunsList {
        flow: Option<String>,
        limit: Option<usize>,
    },
    Run {
        id: String,
    },
    RunSubmit {
        id: String,
        wait_id: String,
        values: Value,
    },
    RunApprove {
        id: String,
        wait_id: String,
    },
    RunSignal {
        id: String,
        wait_id: String,
        payload: Option<Value>,
    },
    RunRecover {
        id: String,
        node: String,
        action: RecoveryAction,
        output: Option<Value>,
        note: Option<String>,
    },
    RunCancel {
        id: String,
        reason: Option<String>,
    },
    /// 操作员暂停一条 running 的 run；已派发的调用收尾，下一次派发前停下。
    RunPause {
        id: String,
    },
    /// 继续一条 `paused(manual)` 的 run，不重跑已完成节点。
    RunContinue {
        id: String,
    },
    RunDelete {
        id: String,
    },
    /// 一条 run 的完整输入投影（`flow.runs.input`）。
    RunInput {
        id: String,
    },
    /// 清空已结束 run 的运行数据；`flow` 缺省表示全部 flow。
    RunsClear {
        flow: Option<String>,
    },
    /// 触发器开关：写 `<flows>/<id>.config.json` 并让调度器重扫。
    DefArm {
        id: String,
        armed: bool,
    },
}

/// Parse one `flow.*` request.
#[allow(clippy::result_large_err)] // The response is the wire value, not an allocation per request.
pub(crate) fn parse(
    method: &str,
    id: Option<Value>,
    params: &Value,
) -> Result<Command, rpc::Response> {
    // 错误帧里始终带请求 id；v4 的复合命令要消费 `id` 再报参数错误，
    // 先留一份，别让后续错误丢成无名。
    let rpc_id = id.clone();
    match method {
        "flow.list" => Ok(Command::FlowList),
        "flow.get" => Ok(Command::FlowGet {
            flow: required_string(id, params, "id", "flow.get requires id")?,
        }),
        "flow.runs" => Ok(Command::FlowRuns {
            flow: optional_string(params, "flow"),
            state: run_state(id.clone(), params)?,
            limit: run_limit(id.clone(), params)?,
        }),
        "flow.run" => Ok(Command::FlowRun {
            run: required_string(id, params, "id", "flow.run requires id")?,
        }),
        "flow.run.input" => Ok(Command::FlowRunInput {
            run: required_string(id, params, "id", "flow.run.input requires id")?,
        }),
        "flow.estimate" => Ok(Command::FlowEstimate {
            definition: required_object(
                id,
                params,
                "definition",
                "flow.estimate requires a definition object",
            )?,
        }),
        "flow.stats" => Ok(Command::FlowStats {
            flow: optional_string(params, "flow"),
            since_secs: optional_u64(id.clone(), params, "since_secs")?,
        }),
        "flow.run.delete" => Ok(Command::FlowRunDelete {
            run: required_string(id, params, "id", "flow.run.delete requires id")?,
        }),
        "flow.runs.clear_all" => Ok(Command::FlowRunsClearAll),
        "flow.cancel" => Ok(Command::FlowCancel {
            run: required_string(id, params, "id", "flow.cancel requires id")?,
        }),
        "flow.pause" => Ok(Command::FlowPause {
            run: required_string(id, params, "id", "flow.pause requires id")?,
        }),
        "flow.continue" => Ok(Command::FlowContinue {
            run: required_string(id, params, "id", "flow.continue requires id")?,
        }),
        "flow.trigger" => {
            let flow = required_string(id.clone(), params, "flow", "flow.trigger requires flow")?;
            let input = match params.get("input") {
                None | Some(Value::Null) => json!({}),
                Some(value) if value.is_object() => value.clone(),
                Some(_) => {
                    return Err(rpc::err_data(
                        id,
                        -32602,
                        "flow.trigger input must be a JSON object",
                        Problem::Invalid.error_data(),
                    ))
                }
            };
            Ok(Command::FlowTrigger { flow, input })
        }
        "flow.validate" => Ok(Command::FlowValidate {
            definition: required_object(
                id,
                params,
                "definition",
                "flow.validate requires a definition object",
            )?,
        }),
        "flow.targets" => Ok(Command::FlowTargets {
            service: optional_string(params, "service"),
        }),
        "flow.logs" => {
            let (lines, level) = log_tail(id, params)?;
            Ok(Command::FlowLogs { lines, level })
        }
        "flow.logs.clear" => Ok(Command::FlowLogsClear),
        "flow.upsert" => Ok(Command::FlowUpsert(
            required_object(
                id,
                params,
                "definition",
                "flow.upsert requires a definition object",
            )?,
            Precondition {
                if_match: optional_string(params, "if_match"),
                required: params
                    .get("require_if_match")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            },
        )),
        "flow.delete" => Ok(Command::FlowDelete {
            id: required_string(id.clone(), params, "id", "flow.delete requires id")?,
            force: params
                .get("force")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        }),
        "flow.migrate" => Ok(Command::FlowMigrate(
            params
                .get("apply")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        )),
        "flow.approve" => Ok(Command::FlowApprove {
            run: params
                .get("id")
                .or_else(|| params.get("run"))
                .and_then(Value::as_str)
                .map(str::to_string)
                .ok_or_else(|| {
                    rpc::err_data(
                        id.clone(),
                        -32602,
                        "flow.approve requires id or run",
                        Problem::Invalid.error_data(),
                    )
                })?,
            note: optional_string(params, "note"),
        }),
        "flow.recover" => {
            let action = match params.get("action").and_then(Value::as_str) {
                Some("retry") => crate::orchestrate::ops::journal::RecoveryAction::Retry,
                Some("fail") => crate::orchestrate::ops::journal::RecoveryAction::Fail,
                Some("success") => crate::orchestrate::ops::journal::RecoveryAction::Success,
                Some(other) => {
                    return Err(rpc::err_data(
                        id.clone(),
                        -32602,
                        &format!("flow.recover action must be retry|fail|success, got {other:?}"),
                        Problem::Invalid.error_data(),
                    ))
                }
                None => {
                    return Err(rpc::err_data(
                        id.clone(),
                        -32602,
                        "flow.recover requires action: retry|fail|success",
                        Problem::Invalid.error_data(),
                    ))
                }
            };
            Ok(Command::FlowRecover {
                run: params
                    .get("id")
                    .or_else(|| params.get("run"))
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .ok_or_else(|| {
                        rpc::err_data(
                            id.clone(),
                            -32602,
                            "flow.recover requires id or run",
                            Problem::Invalid.error_data(),
                        )
                    })?,
                step: optional_string(params, "step"),
                item: params.get("item").and_then(Value::as_u64),
                action,
                // 显式 null 也是一次合法输出（ADR-0055 §6）：只有键不存在才是缺。
                output: params.get("output").cloned(),
                note: optional_string(params, "note"),
            })
        }
        "flow.replay" => Ok(Command::FlowReplay {
            run: params
                .get("id")
                .or_else(|| params.get("run"))
                .and_then(Value::as_str)
                .map(str::to_string)
                .ok_or_else(|| {
                    rpc::err_data(
                        id.clone(),
                        -32602,
                        "flow.replay requires id or run",
                        Problem::Invalid.error_data(),
                    )
                })?,
            verify: params
                .get("verify")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        }),
        "flow.journal.compact" => Ok(Command::FlowJournalCompact {
            run: params
                .get("id")
                .or_else(|| params.get("run"))
                .and_then(Value::as_str)
                .map(str::to_string)
                .ok_or_else(|| {
                    rpc::err_data(
                        id.clone(),
                        -32602,
                        "flow.journal.compact requires id or run",
                        Problem::Invalid.error_data(),
                    )
                })?,
        }),
        "flow.resume" => Ok(Command::FlowResume {
            run: params
                .get("id")
                .or_else(|| params.get("run"))
                .and_then(Value::as_str)
                .map(str::to_string)
                .ok_or_else(|| {
                    rpc::err_data(
                        id.clone(),
                        -32602,
                        "flow.resume requires id or run",
                        Problem::Invalid.error_data(),
                    )
                })?,
            from: optional_string(params, "from"),
            force: params
                .get("force")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        }),
        "flow.defs" => Ok(v4(FlowCommand::Defs)),
        "flow.def" => Ok(v4(FlowCommand::Def {
            id: required_string(id, params, "id", "flow.def requires id")?,
        })),
        "flow.def.put" => {
            let id = required_string(id.clone(), params, "id", "flow.def.put requires id")?;
            Ok(v4(FlowCommand::DefSave {
                id,
                definition: required_object(
                    rpc_id.clone(),
                    params,
                    "definition",
                    "flow.def.put requires definition",
                )?,
                revision: optional_string(params, "revision"),
            }))
        }
        "flow.def.delete" => Ok(v4(FlowCommand::DefDelete {
            id: required_string(id, params, "id", "flow.def.delete requires id")?,
        })),
        "flow.def.validate" => Ok(v4(FlowCommand::DefValidate {
            definition: required_object(
                id,
                params,
                "definition",
                "flow.def.validate requires definition",
            )?,
        })),
        "flow.runs.start" => {
            let flow =
                required_string(id.clone(), params, "flow", "flow.runs.start requires flow")?;
            Ok(v4(FlowCommand::RunsStart {
                flow,
                version: optional_string(params, "version"),
                input: params.get("input").cloned(),
                params: params.get("params").cloned(),
                bindings: required_object(
                    rpc_id.clone(),
                    params,
                    "bindings",
                    "flow.runs.start requires bindings (uses -> provider)",
                )?,
                trigger: params.get("trigger").cloned(),
            }))
        }
        "flow.runs.list" => Ok(v4(FlowCommand::RunsList {
            flow: optional_string(params, "flow"),
            limit: run_limit(id, params)?,
        })),
        "flow.runs.get" => Ok(v4(FlowCommand::Run {
            id: required_string(id, params, "id", "flow.runs.get requires id")?,
        })),
        "flow.runs.submit" => {
            let id = required_string(id.clone(), params, "id", "flow.runs.submit requires id")?;
            Ok(v4(FlowCommand::RunSubmit {
                wait_id: required_string(
                    rpc_id.clone(),
                    params,
                    "wait_id",
                    "flow.runs.submit requires wait_id",
                )?,
                values: required_object(
                    rpc_id.clone(),
                    params,
                    "values",
                    "flow.runs.submit requires values",
                )?,
                id,
            }))
        }
        "flow.runs.approve" => {
            let id = required_string(id.clone(), params, "id", "flow.runs.approve requires id")?;
            Ok(v4(FlowCommand::RunApprove {
                wait_id: required_string(
                    rpc_id.clone(),
                    params,
                    "wait_id",
                    "flow.runs.approve requires wait_id",
                )?,
                id,
            }))
        }
        "flow.runs.signal" => {
            let id = required_string(id.clone(), params, "id", "flow.runs.signal requires id")?;
            Ok(v4(FlowCommand::RunSignal {
                wait_id: required_string(
                    rpc_id.clone(),
                    params,
                    "wait_id",
                    "flow.runs.signal requires wait_id",
                )?,
                payload: params.get("payload").cloned(),
                id,
            }))
        }
        "flow.runs.recover" => {
            let id = required_string(id.clone(), params, "id", "flow.runs.recover requires id")?;
            Ok(v4(FlowCommand::RunRecover {
                node: required_string(
                    rpc_id.clone(),
                    params,
                    "node",
                    "flow.runs.recover requires node",
                )?,
                action: recovery_action(rpc_id.clone(), params)?,
                output: params.get("output").cloned(),
                note: optional_string(params, "note"),
                id,
            }))
        }
        "flow.runs.cancel" => Ok(v4(FlowCommand::RunCancel {
            id: required_string(id, params, "id", "flow.runs.cancel requires id")?,
            reason: optional_string(params, "reason"),
        })),
        "flow.runs.pause" => Ok(v4(FlowCommand::RunPause {
            id: required_string(id, params, "id", "flow.runs.pause requires id")?,
        })),
        "flow.runs.continue" => Ok(v4(FlowCommand::RunContinue {
            id: required_string(id, params, "id", "flow.runs.continue requires id")?,
        })),
        "flow.runs.delete" => Ok(v4(FlowCommand::RunDelete {
            id: required_string(id, params, "id", "flow.runs.delete requires id")?,
        })),
        "flow.runs.input" => Ok(v4(FlowCommand::RunInput {
            id: required_string(id, params, "id", "flow.runs.input requires id")?,
        })),
        "flow.runs.clear" => Ok(v4(FlowCommand::RunsClear {
            flow: optional_string(params, "flow"),
        })),
        "flow.def.arm" => Ok(v4(FlowCommand::DefArm {
            id: required_string(id.clone(), params, "id", "flow.def.arm requires id")?,
            armed: required_bool(rpc_id, params, "armed", "flow.def.arm requires armed")?,
        })),
        _ => Err(rpc::err_data(
            id,
            -32601,
            "method not found",
            Problem::Invalid.error_data(),
        )),
    }
}

/// `flow.runs.recover` 的 `action`：只有三种裁决，未知值直接报参数错误。
#[allow(clippy::result_large_err)]
fn recovery_action(id: Option<Value>, params: &Value) -> Result<RecoveryAction, rpc::Response> {
    match params.get("action").and_then(Value::as_str) {
        Some("retry") => Ok(RecoveryAction::Retry),
        Some("fail") => Ok(RecoveryAction::Fail),
        Some("success") => Ok(RecoveryAction::Success),
        _ => Err(rpc::err_data(
            id,
            -32602,
            "action must be retry, fail or success",
            Problem::Invalid.error_data(),
        )),
    }
}

fn optional_string(params: &Value, key: &str) -> Option<String> {
    params.get(key).and_then(Value::as_str).map(str::to_string)
}

/// 必填布尔；缺键或类型不对都是参数错误（`false` 本身是合法值）。
#[allow(clippy::result_large_err)]
fn required_bool(
    id: Option<Value>,
    params: &Value,
    key: &str,
    message: &str,
) -> Result<bool, rpc::Response> {
    match params.get(key).and_then(Value::as_bool) {
        Some(value) => Ok(value),
        None => Err(rpc::err_data(
            id,
            -32602,
            message,
            Problem::Invalid.error_data(),
        )),
    }
}

/// 把 v4 命令装进 `Command`；装箱让 v1 的小分支不被 v4 的参数表撑大。
fn v4(command: FlowCommand) -> Command {
    Command::FlowV4(Box::new(command))
}

/// 可选的正整数秒（`flow.stats` 的 `since_secs`）；0 与负数都算非法。
#[allow(clippy::result_large_err)] // The response is the wire value.
fn optional_u64(
    id: Option<Value>,
    params: &Value,
    key: &str,
) -> Result<Option<u64>, rpc::Response> {
    match params.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => match value.as_u64().filter(|value| *value > 0) {
            Some(value) => Ok(Some(value)),
            None => Err(rpc::err_data(
                id,
                -32602,
                &format!("{key} must be a positive integer"),
                Problem::Invalid.error_data(),
            )),
        },
    }
}

#[allow(clippy::result_large_err)] // The response is the wire value, not an allocation per request.
fn required_object(
    id: Option<Value>,
    params: &Value,
    key: &str,
    message: &str,
) -> Result<Value, rpc::Response> {
    match params.get(key) {
        Some(value) if value.is_object() => Ok(value.clone()),
        _ => Err(rpc::err_data(
            id,
            -32602,
            message,
            Problem::Invalid.error_data(),
        )),
    }
}

/// The five run states `flow.runs` may filter on. An unknown state is a
/// parameter error, not an empty result that reads as "no runs".
const RUN_STATES: [&str; 6] = [
    "queued",
    "running",
    "paused",
    "succeeded",
    "failed",
    "cancelled",
];

#[allow(clippy::result_large_err)] // The response is the wire value.
fn run_state(id: Option<Value>, params: &Value) -> Result<Option<String>, rpc::Response> {
    match params.get("state") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(state)) if RUN_STATES.contains(&state.as_str()) => {
            Ok(Some(state.clone()))
        }
        Some(_) => Err(rpc::err_data(
            id,
            -32602,
            &format!("state must be one of {}", RUN_STATES.join(", ")),
            Problem::Invalid.error_data(),
        )),
    }
}

const MAX_RUN_FILTER: u64 = 1000;

#[allow(clippy::result_large_err)] // The response is the wire value.
fn run_limit(id: Option<Value>, params: &Value) -> Result<Option<usize>, rpc::Response> {
    match params.get("limit") {
        None | Some(Value::Null) => Ok(None),
        Some(value) => match value
            .as_u64()
            .filter(|limit| (1..=MAX_RUN_FILTER).contains(limit))
        {
            Some(limit) => Ok(Some(limit as usize)),
            None => Err(rpc::err_data(
                id,
                -32602,
                &format!("limit must be between 1 and {}", MAX_RUN_FILTER),
                Problem::Invalid.error_data(),
            )),
        },
    }
}
