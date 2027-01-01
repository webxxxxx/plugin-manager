//! The control-channel parser for the orchestration methods (#498, #508).
//!
//! Split out of `control.rs` so that file stays inside its size budget, and so
//! the flow method set has one home beside its MCP table row. The caller
//! matched the `flow.` prefix; an unknown suffix here is the same `-32601` the
//! main parser's default arm returns.

use serde_json::Value;

use crate::flow::event::RecoveryAction;
use crate::kernel::failure::Problem;
use crate::wire::message::rpc;

use super::control::{log_tail, required_string, Command};

/// v4 控制面命令（#726）。
///
/// 方法名用 `flow.def*` / `flow.runs.*`；v1 的 `flow.list` / `flow.runs` 已
/// 随旧引擎删除，控制面现在只有这一套名字。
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
    /// 改名 + 替换：把 `from` 的定义换成 `to`，内容一次写入。目标已存在时拒绝。
    DefRename {
        from: String,
        to: String,
        /// 不带就是纯改名：daemon 读旧文件、只把 `id` 换成 `to`。
        definition: Option<Value>,
        revision: Option<String>,
    },
    DefDelete {
        id: String,
    },
    /// 只校验不落盘；返回 issues（有 issue 也是正常结果）。
    DefValidate {
        definition: Value,
    },
    /// 起一条 run；普通 flow 的 `bindings` 必填但可为空对象，固定 bindings 的
    /// 应用 flow 可以省略（缺省用 `Value::Null` 表示未指定）。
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
        /// 旧语义：定向到当前暂停令牌；与按 name 投递二选一。
        wait_id: Option<String>,
        /// 按 name 投递到 per-run 事件信箱（早到不丢）。
        name: Option<String>,
        /// 可选去重键（全 run 生命周期内）。
        key: Option<String>,
        payload: Option<Value>,
    },
    RunRecover {
        id: String,
        node: String,
        action: RecoveryAction,
        output: Option<Value>,
        note: Option<String>,
    },
    RunRetry {
        id: String,
        node: String,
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
    /// 压缩一条 `paused(journal_limit)` 的 journal 并继续（#800）。
    RunCompact {
        id: String,
    },
    RunDelete {
        id: String,
    },
    /// 一条 run 的完整输入投影（`flow.runs.input`）。
    RunInput {
        id: String,
    },
    /// 一条 run 的起跑文档快照与 revision（`flow.runs.definition`）。
    RunDefinition {
        id: String,
    },
    /// 清空 run 的运行数据；`flow` 缺省表示全部 flow。`include_active` 为真时
    /// 未结束的 run 先取消再删，默认只删终态。
    RunsClear {
        flow: Option<String>,
        include_active: bool,
    },
    /// durable activity 的待办查询。`status` 省略时包含全部状态。
    RequestsList {
        run: Option<String>,
        flow: Option<String>,
        kind: Option<String>,
        provider: Option<String>,
        status: Option<String>,
        deadline: Option<Value>,
        work_unit_id: Option<String>,
        cursor: Option<String>,
        limit: Option<usize>,
    },
    RequestGet {
        id: String,
        run: Option<String>,
    },
    RequestAnswer {
        run: Option<String>,
        group_id: Option<String>,
        request_id: Option<String>,
        submission_id: String,
        answers: Value,
    },
    /// 触发器开关：写 `<flows>/<id>.config.json` 并让调度器重扫。
    DefArm {
        id: String,
        armed: bool,
    },
    /// 可被 `uses` 命中的步骤目标（P4 起由 daemon 直接投影 registry）。
    Targets {
        service: Option<String>,
    },
    /// 只读拖入描述符：插件能力 + 有效 flow（#951）。
    Descriptors,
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
        "flow.targets" => Ok(v4(FlowCommand::Targets {
            service: optional_string(params, "service"),
        })),
        "flow.descriptors" => Ok(v4(FlowCommand::Descriptors)),
        "flow.logs" => {
            let (lines, level) = log_tail(id, params)?;
            Ok(Command::FlowLogs { lines, level })
        }
        "flow.logs.clear" => Ok(Command::FlowLogsClear),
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
        "flow.def.rename" => {
            let from =
                required_string(id.clone(), params, "from", "flow.def.rename requires from")?;
            let to = required_string(id, params, "to", "flow.def.rename requires to")?;
            Ok(v4(FlowCommand::DefRename {
                from,
                to,
                // 不带 definition 就是纯改名：daemon 读旧文件、只换 id。
                definition: optional_object(
                    rpc_id.clone(),
                    params,
                    "definition",
                    "flow.def.rename definition must be an object",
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
                bindings: optional_object(
                    rpc_id.clone(),
                    params,
                    "bindings",
                    "flow.runs.start bindings must be an object",
                )?
                .unwrap_or(Value::Null),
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
            let optional = |key: &str| {
                params
                    .get(key)
                    .and_then(Value::as_str)
                    .filter(|value| !value.is_empty())
                    .map(str::to_string)
            };
            let wait_id = optional("wait_id");
            let name = optional("name").or_else(|| optional("signal"));
            let key = optional("key");
            if wait_id.is_none() && name.is_none() {
                return Err(rpc::err_data(
                    rpc_id,
                    -32602,
                    "flow.runs.signal requires wait_id or name/signal",
                    Problem::Invalid.error_data(),
                ));
            }
            Ok(v4(FlowCommand::RunSignal {
                wait_id,
                name,
                key,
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
        "flow.runs.retry" => Ok(v4(FlowCommand::RunRetry {
            id: required_string(id.clone(), params, "id", "flow.runs.retry requires id")?,
            node: required_string(
                rpc_id.clone(),
                params,
                "node",
                "flow.runs.retry requires node",
            )?,
        })),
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
        "flow.runs.compact" => Ok(v4(FlowCommand::RunCompact {
            id: required_string(id, params, "id", "flow.runs.compact requires id")?,
        })),
        "flow.runs.delete" => Ok(v4(FlowCommand::RunDelete {
            id: required_string(id, params, "id", "flow.runs.delete requires id")?,
        })),
        "flow.runs.input" => Ok(v4(FlowCommand::RunInput {
            id: required_string(id, params, "id", "flow.runs.input requires id")?,
        })),
        "flow.runs.definition" => Ok(v4(FlowCommand::RunDefinition {
            id: required_string(id, params, "id", "flow.runs.definition requires id")?,
        })),
        "flow.runs.clear" => Ok(v4(FlowCommand::RunsClear {
            flow: optional_string(params, "flow"),
            include_active: optional_bool(
                rpc_id,
                params,
                "include_active",
                "flow.runs.clear include_active must be a boolean",
            )?,
        })),
        "flow.requests.list" => {
            let deadline = match params.get("deadline") {
                None | Some(Value::Null) => None,
                Some(value) if value.is_u64() || value.is_boolean() => Some(value.clone()),
                Some(_) => {
                    return Err(rpc::err_data(
                        id,
                        -32602,
                        "flow.requests.list deadline must be a non-negative integer or boolean",
                        Problem::Invalid.error_data(),
                    ))
                }
            };
            Ok(v4(FlowCommand::RequestsList {
                run: optional_string(params, "run").or_else(|| optional_string(params, "run_id")),
                flow: optional_string(params, "flow"),
                kind: optional_string(params, "kind"),
                provider: optional_string(params, "provider"),
                status: optional_string(params, "status"),
                deadline,
                work_unit_id: optional_string(params, "work_unit_id")
                    .or_else(|| optional_string(params, "work_unit")),
                cursor: optional_string(params, "cursor"),
                limit: run_limit(id.clone(), params)?,
            }))
        }
        "flow.requests.get" => {
            let request_id = optional_string(params, "id")
                .or_else(|| optional_string(params, "request_id"))
                .ok_or_else(|| {
                    rpc::err_data(
                        id.clone(),
                        -32602,
                        "flow.requests.get requires id",
                        Problem::Invalid.error_data(),
                    )
                })?;
            Ok(v4(FlowCommand::RequestGet {
                id: request_id,
                run: optional_string(params, "run").or_else(|| optional_string(params, "run_id")),
            }))
        }
        "flow.requests.answer" => {
            let group_id =
                optional_string(params, "group_id").or_else(|| optional_string(params, "group"));
            let request_id =
                optional_string(params, "request_id").or_else(|| optional_string(params, "id"));
            if group_id.is_some() == request_id.is_some() {
                return Err(rpc::err_data(
                    id,
                    -32602,
                    "flow.requests.answer requires exactly one of group_id or request_id",
                    Problem::Invalid.error_data(),
                ));
            }
            Ok(v4(FlowCommand::RequestAnswer {
                run: optional_string(params, "run").or_else(|| optional_string(params, "run_id")),
                group_id,
                request_id,
                submission_id: required_string(
                    id.clone(),
                    params,
                    "submission_id",
                    "flow.requests.answer requires submission_id",
                )?,
                answers: required_object(
                    id.clone(),
                    params,
                    "answers",
                    "flow.requests.answer requires answers object",
                )?,
            }))
        }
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

/// 可选布尔：缺键按 `false`，给了就必须是布尔，避免字符串把开关读偏。
#[allow(clippy::result_large_err)]
fn optional_bool(
    id: Option<Value>,
    params: &Value,
    key: &str,
    message: &str,
) -> Result<bool, rpc::Response> {
    match params.get(key) {
        None => Ok(false),
        Some(Value::Bool(value)) => Ok(*value),
        Some(_) => Err(rpc::err_data(
            id,
            -32602,
            message,
            Problem::Invalid.error_data(),
        )),
    }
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

/// 把 v4 命令装进 `Command`；装箱让 `Command` 的其它分支不被 v4 的参数表撑大。
fn v4(command: FlowCommand) -> Command {
    Command::FlowV4(Box::new(command))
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

/// 可选对象：缺键或 `null` 是「没带」，类型不对才是参数错误。
#[allow(clippy::result_large_err)] // The response is the wire value, not an allocation per request.
fn optional_object(
    id: Option<Value>,
    params: &Value,
    key: &str,
    message: &str,
) -> Result<Option<Value>, rpc::Response> {
    match params.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) if value.is_object() => Ok(Some(value.clone())),
        Some(_) => Err(rpc::err_data(
            id,
            -32602,
            message,
            Problem::Invalid.error_data(),
        )),
    }
}

/// `flow.runs.list` 的 `limit` 上限；daemon 侧同一份上限。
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
