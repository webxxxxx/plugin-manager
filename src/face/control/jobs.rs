//! `svcd.job_*` 能力的参数解析（ADR-0070）。
//!
//! 控制通道、MCP 管理工具、`svcd.call` 桥与 flow 的 `svcd.*` 目标共用这份
//! 校验，避免同一个能力在不同入口对零/负数/非整数的判断不一致。

use serde_json::{json, Value};

use crate::kernel::failure::{Problem, ProblemError};
use crate::kernel::job::JobState;

/// 调用作业的五个能力；参数已经在解析期校验（零/负数/非整数拒绝）。
#[derive(Debug)]
pub enum JobCommand {
    Start {
        service: String,
        capability: String,
        arguments: Value,
        timeout_ms: Option<u64>,
        purpose: Option<String>,
    },
    Wait {
        id: String,
        wait_ms: Option<u64>,
    },
    Get {
        id: String,
    },
    Cancel {
        id: String,
    },
    List {
        state: Option<JobState>,
        service: Option<String>,
        limit: Option<usize>,
    },
}

/// 解析一个 job 能力（短名 `job_start` 等，或带 `svcd.` 前缀）的参数。
pub(crate) fn parse_job_command(method: &str, params: &Value) -> Result<JobCommand, ProblemError> {
    let name = method.strip_prefix("svcd.").unwrap_or(method);
    match name {
        "job_start" => {
            let service = job_required_string(params, "service", "job_start requires service")?;
            let capability =
                job_required_string(params, "capability", "job_start requires capability")?;
            let arguments = match params.get("arguments") {
                None | Some(Value::Null) => json!({}),
                Some(value) if value.is_object() => value.clone(),
                Some(_) => {
                    return Err(Problem::Invalid.error("job_start arguments must be an object"))
                }
            };
            let timeout_ms = job_optional_ms(params, "timeout_ms", false)?;
            let purpose = job_optional_purpose(params)?;
            Ok(JobCommand::Start {
                service,
                capability,
                arguments,
                timeout_ms,
                purpose,
            })
        }
        "job_wait" => {
            let id = job_required_string(params, "id", "job_wait requires id")?;
            let wait_ms = job_optional_ms(params, "wait_ms", true)?;
            Ok(JobCommand::Wait { id, wait_ms })
        }
        "job_get" => Ok(JobCommand::Get {
            id: job_required_string(params, "id", "job_get requires id")?,
        }),
        "job_cancel" => Ok(JobCommand::Cancel {
            id: job_required_string(params, "id", "job_cancel requires id")?,
        }),
        "job_list" => {
            let state = match params.get("state") {
                None | Some(Value::Null) => None,
                Some(Value::String(name)) => Some(JobState::parse(name).ok_or_else(|| {
                    Problem::Invalid.error(format!("unknown job state {name:?}"))
                })?),
                Some(_) => return Err(Problem::Invalid.error("job_list state must be a string")),
            };
            let service = match params.get("service") {
                None | Some(Value::Null) => None,
                Some(Value::String(service)) => Some(service.clone()),
                Some(_) => return Err(Problem::Invalid.error("job_list service must be a string")),
            };
            let limit = match params.get("limit") {
                None | Some(Value::Null) => None,
                Some(value) => match value.as_u64() {
                    Some(0) | None => {
                        return Err(
                            Problem::Invalid.error("job_list limit must be a positive integer")
                        )
                    }
                    Some(limit) => Some(limit.min(1000) as usize),
                },
            };
            Ok(JobCommand::List {
                state,
                service,
                limit,
            })
        }
        other => Err(Problem::Invalid.error(format!("unknown job capability {other:?}"))),
    }
}

fn job_required_string(params: &Value, key: &str, message: &str) -> Result<String, ProblemError> {
    params
        .get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| Problem::Invalid.error(message))
}

/// 可选的毫秒数：必须是正整数（`wait_ms` 另允许 `0`）；负数、浮点、字符串
/// 一律拒绝，不静默当成缺省。
fn job_optional_ms(
    params: &Value,
    key: &str,
    allow_zero: bool,
) -> Result<Option<u64>, ProblemError> {
    let Some(value) = params.get(key) else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    let Some(ms) = value.as_u64() else {
        return Err(Problem::Invalid.error(format!("{key} must be a positive integer")));
    };
    if ms == 0 && !allow_zero {
        return Err(Problem::Invalid.error(format!("{key} must be greater than zero")));
    }
    Ok(Some(ms))
}

/// 可选的内部用途标记：非空字符串表示这是内部作业；缺省/null 是普通作业。
fn job_optional_purpose(params: &Value) -> Result<Option<String>, ProblemError> {
    let Some(value) = params.get("purpose") else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    let Some(purpose) = value.as_str() else {
        return Err(Problem::Invalid.error("job_start purpose must be a string"));
    };
    if purpose.trim().is_empty() {
        return Err(Problem::Invalid.error("job_start purpose must not be empty"));
    }
    Ok(Some(purpose.to_string()))
}

/// 可选的 `timeout_ms`（`tools/call` / `registry.call`）：零/负数/非整数拒绝。
pub(crate) fn optional_timeout_ms(params: &Value) -> Result<Option<u64>, ProblemError> {
    job_optional_ms(params, "timeout_ms", false)
}
