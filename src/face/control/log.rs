//! `svc.logs` / `flow.logs` 的尾部参数解析。

use super::*;
/// `svc.logs` 的默认条数，CLI 的 `--lines` 用同一个 200；上限防止一次把整个
/// 日志文件拉进模型上下文。
pub(crate) const DEFAULT_LOG_LINES: usize = 200;

/// `svc.logs` 与 `flow.logs` 共用尾部参数：`lines` 在 `0..=MAX_TAIL_LINES`，
/// `level` 必须是已知级别。
#[allow(clippy::result_large_err)] // 错误就是线上的响应值。
pub(crate) fn log_tail(
    id: Option<Value>,
    params: &Value,
) -> Result<(usize, Option<Level>), rpc::Response> {
    let level = match params.get("level").and_then(Value::as_str) {
        Some(text) => Some(Level::parse(text).ok_or_else(|| {
            rpc::err_data(
                id.clone(),
                -32602,
                "unknown level",
                Problem::Invalid.error_data(),
            )
        })?),
        None => None,
    };
    let max = crate::platform::log::MAX_TAIL_LINES as u64;
    let lines = match params.get("lines") {
        Some(value) => value
            .as_u64()
            .filter(|lines| *lines <= max)
            .ok_or_else(|| {
                rpc::err_data(
                    id,
                    -32602,
                    &format!("lines must be between 0 and {}", max),
                    Problem::Invalid.error_data(),
                )
            })? as usize,
        None => DEFAULT_LOG_LINES,
    };
    Ok((lines, level))
}
