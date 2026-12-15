//! flow 管理路由的响应/请求体辅助（#953）。
//!
//! 从 `flow.rs` 拆出，避免路由文件超过行数预算；只做控制面调用的状态码投影和
//! 错误信封。

#![cfg(feature = "flow")]

use super::super::*;

use crate::face::reply::error_response_with_path;

/// One control round trip, rendered the same way the other management routes
/// render theirs: 200 + the daemon's result, or the daemon's error status.
pub(super) fn flow_rpc(
    face: &ApiFace,
    call: &ApiCall<'_>,
    method: &str,
    params: Value,
) -> Response {
    match face.rpc(call.budget(), method, params) {
        Ok(value) => Response::json(200, &value),
        Err(response) => response,
    }
}

/// 起 run / 投递控制动作是异步的：202 表示「已接受」，结果看 run 投影。
pub(super) fn flow_rpc_accepted(
    face: &ApiFace,
    call: &ApiCall<'_>,
    method: &str,
    params: Value,
) -> Response {
    match face.rpc(call.budget(), method, params) {
        Ok(value) => Response::json(202, &value),
        Err(response) => response,
    }
}

/// 人工暂停动作：新命令被接受回 202；同一 `wait_id` 重复投递幂等回当前
/// RunView（200）。控制方法用 `accepted: true` 区分两种结果。
pub(super) fn flow_rpc_wait(
    face: &ApiFace,
    call: &ApiCall<'_>,
    method: &str,
    params: Value,
) -> Response {
    match face.rpc(call.budget(), method, params) {
        Ok(value) if value.get("accepted") == Some(&Value::Bool(true)) => {
            Response::json(202, &value)
        }
        Ok(value) => Response::json(200, &value),
        Err(response) => response,
    }
}

pub(super) fn json_object(body: &[u8]) -> Result<Value, Response> {
    let value: Value =
        serde_json::from_slice(body).map_err(|_| bad_request("the body must be a JSON object"))?;
    if value.is_object() {
        Ok(value)
    } else {
        Err(bad_request("the body must be a JSON object"))
    }
}

pub(super) fn bad_request(message: &str) -> Response {
    error_response(400, "bad_request", message)
}

pub(super) fn bad_request_field(message: &str, path: &str) -> Response {
    error_response_with_path(400, "bad_request", message, Some(path))
}
