//! `POST /api/v1/call` (#645): the console reaches a capability by name.
//!
//! The console is the host's own surface, so it calls `registry.call` over the
//! control channel instead of borrowing a plugin UI token. The handler runs on
//! the blocking pool; the daemon owns the capability's timeout and backpressure,
//! and the console's own per-call deadline sits above this control round trip.

use serde_json::{json, Value};

use super::*;
use crate::face::reply::rpc_error;
use crate::face::support;
use crate::wire::message::tool::{tools_call_result, ToolReply};

impl ApiFace {
    pub(super) fn call_capability(&self, call: &ApiCall<'_>) -> Response {
        let body: Value = match serde_json::from_slice(call.body()) {
            Ok(body) => body,
            Err(error) => {
                return error_response(400, "invalid", &format!("invalid call body: {error}"))
            }
        };
        let Some(name) = body.get("name").and_then(Value::as_str) else {
            return error_response(400, "invalid", "name is required");
        };
        let Some((service, capability)) = name.split_once('.') else {
            return error_response(400, "invalid", "name must be <service>.<capability>");
        };
        // The service id is a registry id. The capability half is not checked
        // with `valid_id`: dotted capability names are legal for older
        // non-hook packages, and the daemon's resolver is the authority on
        // what exists. A missing/unknown name comes back from `registry.call`.
        if !crate::kernel::registry::valid_id(service) || capability.is_empty() {
            return error_response(400, "invalid", "invalid capability name");
        }
        let arguments = match body.get("arguments") {
            None | Some(Value::Null) => json!({}),
            Some(arguments) if arguments.is_object() => arguments.clone(),
            Some(_) => return error_response(400, "invalid", "arguments must be an object"),
        };
        let mut request = json!({ "name": name, "arguments": arguments });
        if let Some(timeout_ms) = body.get("timeout_ms") {
            request["timeout_ms"] = timeout_ms.clone();
        }

        let response = match support::rpc_response(
            self.config.paths.control_dir(),
            "registry.call",
            request,
            call.budget(),
        ) {
            Ok(response) => response,
            Err(failure) => return rpc_error(failure),
        };
        if let Some(error) = response.error {
            // `registry.call` uses -32601 for an absent service and -32602 for
            // an absent tool (the daemon's typed error code); a shape rejection
            // is also -32602. Read the code, never the message (#151).
            let (status, code) = match error.code {
                -32601 => (404, "not_found"),
                -32602 => (400, "invalid"),
                _ => (502, "call_failed"),
            };
            return error_response(status, code, &error.message);
        }
        let Some(result) = response.result else {
            return error_response(502, "call_failed", "the capability returned no result");
        };
        project_call_result(result)
    }
}

/// The same `tools_call_result` projection the MCP face uses: a capability
/// value is the response, a tool error is a `capability_failed` 502. A
/// non-envelope result is returned as the value here (the caller asked for the
/// capability's value); the MCP face treats that shape as a broken component.
fn project_call_result(result: Value) -> Response {
    match tools_call_result(&result) {
        ToolReply::Value(value) => Response::json(200, &value),
        ToolReply::Error(Some(message)) => error_response(502, "capability_failed", &message),
        ToolReply::Error(None) => error_response(502, "capability_failed", "the capability failed"),
        ToolReply::Raw => Response::json(200, &result),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(response: &Response) -> Value {
        serde_json::from_slice(&response.body).expect("json body")
    }

    #[test]
    fn a_json_text_block_becomes_the_value() {
        let response = project_call_result(json!({
            "content": [{ "type": "text", "text": "{\"items\":[1]}" }],
            "isError": false
        }));
        assert_eq!(response.status, 200);
        assert_eq!(body(&response), json!({ "items": [1] }));
    }

    #[test]
    fn a_tool_error_is_a_capability_failure() {
        let response = project_call_result(json!({
            "content": [{ "type": "text", "text": "插件商店返回 HTTP 502" }],
            "isError": true
        }));
        assert_eq!(response.status, 502);
        let body = body(&response);
        assert_eq!(body["error"]["code"], "capability_failed");
        assert_eq!(body["error"]["message"], "插件商店返回 HTTP 502");
    }

    #[test]
    fn a_non_envelope_result_is_returned_raw() {
        let response = project_call_result(json!({ "version": "1.2.3" }));
        assert_eq!(response.status, 200);
        assert_eq!(body(&response), json!({ "version": "1.2.3" }));
    }
}
