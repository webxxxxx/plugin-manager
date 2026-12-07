//! The control-channel parser for the orchestration methods (#498, #508).
//!
//! Split out of `control.rs` so that file stays inside its size budget, and so
//! the flow method set has one home beside its MCP table row. The caller
//! matched the `flow.` prefix; an unknown suffix here is the same `-32601` the
//! main parser's default arm returns.

use serde_json::{json, Value};

use crate::kernel::failure::Problem;
use crate::supervise::ops::flow_admin::Precondition;
use crate::wire::message::rpc;

use super::control::{log_tail, required_string, Command};

/// Parse one `flow.*` request.
#[allow(clippy::result_large_err)] // The response is the wire value, not an allocation per request.
pub(crate) fn parse(
    method: &str,
    id: Option<Value>,
    params: &Value,
) -> Result<Command, rpc::Response> {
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
        "flow.runs.clear" => Ok(Command::FlowRunsClear {
            flow: required_string(id, params, "flow", "flow.runs.clear requires flow")?,
        }),
        "flow.cancel" => Ok(Command::FlowCancel {
            run: required_string(id, params, "id", "flow.cancel requires id")?,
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
        "flow.checkpoints" => Ok(Command::FlowCheckpoints {
            flow: optional_string(params, "flow"),
        }),
        "flow.checkpoint.clean" => {
            let all = params.get("all").and_then(Value::as_bool).unwrap_or(false);
            let older_than_days = optional_days(id.clone(), params)?;
            if !all && older_than_days.is_none() {
                return Err(rpc::err_data(
                    id,
                    -32602,
                    "flow.checkpoint.clean needs older_than_days or all",
                    Problem::Invalid.error_data(),
                ));
            }
            Ok(Command::FlowCheckpointClean {
                flow: optional_string(params, "flow"),
                older_than_days,
                all,
            })
        }
        _ => Err(rpc::err_data(
            id,
            -32601,
            "method not found",
            Problem::Invalid.error_data(),
        )),
    }
}

fn optional_string(params: &Value, key: &str) -> Option<String> {
    params.get(key).and_then(Value::as_str).map(str::to_string)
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

#[allow(clippy::result_large_err)] // The response is the wire value.
fn optional_days(id: Option<Value>, params: &Value) -> Result<Option<u32>, rpc::Response> {
    match params
        .get("older_than_days")
        .or_else(|| params.get("older_than"))
    {
        None | Some(Value::Null) => Ok(None),
        Some(value) => match value.as_u64().filter(|days| (1..=365).contains(days)) {
            Some(days) => Ok(Some(days as u32)),
            None => Err(rpc::err_data(
                id,
                -32602,
                "older_than_days must be between 1 and 365",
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
