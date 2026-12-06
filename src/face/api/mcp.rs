//! MCP system-component endpoints (ADR-0050).
//!
//! The console editor needs two read-only views the package cannot offer by
//! itself: which servers are configured, and which tools a server exposes.
//! Both are host routes because the browser must not talk to the package
//! directly, and neither carries a credential: `servers` returns names and
//! transports only, and `tools` forwards `mcp.tools` and hands back the
//! capability value.

use super::*;

use crate::wire::message::tool::{tools_call_result, ToolReply};

const MCP_ID: &str = crate::manage::ops::mcp_guard::MCP_ID;

impl ApiFace {
    /// `GET /api/v1/mcp/servers` — configured server names, no secrets.
    pub(super) fn mcp_servers(&self, call: &ApiCall<'_>) -> Response {
        if let Err(response) = self.mcp_status(call.budget()) {
            return response;
        }
        let Some(path) = plugin::active_config(&self.config.paths, MCP_ID) else {
            return error_response(
                404,
                "not_found",
                "mcp 还没有配置；在 设置 → 系统组件 → 配置 里添加一个 server",
            );
        };
        let text = match std::fs::read(&path) {
            Ok(text) => text,
            Err(cause) => {
                return error_response(500, "internal", &format!("read mcp config: {}", cause))
            }
        };
        let value: Value = match serde_json::from_slice(&text) {
            Ok(value) => value,
            Err(cause) => {
                return error_response(
                    409,
                    "conflict",
                    &format!("mcp 配置不是 JSON，先在原文编辑器里修正：{}", cause),
                )
            }
        };
        Response::json(200, &json!({ "servers": servers_of(&value) }))
    }

    /// `POST /api/v1/mcp/tools` — `{ server, refresh? }` forwarded to the
    /// component's `mcp.tools` capability.
    pub(super) fn mcp_tools(&self, call: &ApiCall<'_>) -> Response {
        let budget = call.budget();
        let status = match self.mcp_status(budget) {
            Ok(status) => status,
            Err(response) => return response,
        };
        let state = status
            .pointer("/summary/state")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if state != "running" {
            return error_response(
                409,
                "conflict",
                "mcp 系统组件未运行；在 设置 → 系统组件 查看状态或重新保存配置",
            );
        }
        let body: Value = match serde_json::from_slice(call.body()) {
            Ok(body) => body,
            Err(_) => {
                return error_response(400, "bad_request", "请求体必须是 JSON：{\"server\": \"…\"}")
            }
        };
        let Some(server) = body.get("server").and_then(Value::as_str) else {
            return error_response(400, "bad_request", "请求体必须包含 server 字符串");
        };
        if server.is_empty() {
            return error_response(400, "bad_request", "server 不能为空");
        }
        let mut arguments = json!({ "server": server });
        if let Some(refresh) = body.get("refresh").and_then(Value::as_bool) {
            arguments["refresh"] = json!(refresh);
        }
        match self.rpc(
            budget,
            "tools/call",
            json!({ "name": "mcp.tools", "arguments": arguments }),
        ) {
            Ok(result) => match tools_call_result(&result) {
                ToolReply::Value(value) => Response::json(200, &value),
                ToolReply::Error(Some(text)) => {
                    error_response(502, "bad_gateway", &format!("mcp.tools: {}", text))
                }
                ToolReply::Error(None) => {
                    error_response(502, "bad_gateway", "mcp.tools failed without a message")
                }
                // Not an MCP envelope: pass it through rather than hide data.
                ToolReply::Raw => Response::json(200, &result),
            },
            Err(response) => response,
        }
    }

    /// The component must be installed; a missing one is a 404 that points at
    /// the console entry instead of the control channel's "unknown service".
    fn mcp_status(&self, budget: &CallBudget) -> Result<Value, Response> {
        match crate::face::support::rpc_result(
            self.config.paths.control_dir(),
            "svc.status",
            json!({ "id": MCP_ID }),
            budget,
        ) {
            Ok(status) => Ok(status),
            Err(failure) if failure.status == 404 => Err(error_response(
                404,
                "not_found",
                "mcp 系统组件未安装；在 设置 → 系统组件 里安装或升级",
            )),
            Err(failure) => Err(rpc_error(failure)),
        }
    }
}

/// The configured servers as `{name, transport}` rows, sorted by name. Both
/// shapes are accepted while the package contract settles: an array of server
/// objects (form-friendly) and the older object map.
fn servers_of(value: &Value) -> Vec<Value> {
    let mut rows = Vec::new();
    match value.get("servers") {
        Some(Value::Array(items)) => {
            for item in items {
                let Some(name) = item.get("name").and_then(Value::as_str) else {
                    continue;
                };
                rows.push(json!({ "name": name, "transport": transport_of(item) }));
            }
        }
        Some(Value::Object(map)) => {
            for (name, item) in map {
                rows.push(json!({ "name": name, "transport": transport_of(item) }));
            }
        }
        _ => {}
    }
    rows.sort_by(|left, right| left["name"].as_str().cmp(&right["name"].as_str()));
    rows
}

fn transport_of(server: &Value) -> &str {
    server
        .get("transport")
        .and_then(Value::as_str)
        .unwrap_or("http")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_array_shape_lists_servers_sorted_without_credentials() {
        let value = json!({
            "servers": [
                { "name": "zeta", "transport": "stdio", "url": "https://x", "headers": { "Authorization": "Bearer secret" } },
                { "name": "alpha", "url": "https://y" }
            ]
        });
        let rows = servers_of(&value);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["name"], json!("alpha"));
        assert_eq!(rows[0]["transport"], json!("http"));
        assert_eq!(rows[1]["name"], json!("zeta"));
        assert_eq!(rows[1]["transport"], json!("stdio"));
        assert!(
            !rows[0].to_string().contains("secret"),
            "the server list must not carry credentials: {rows:?}"
        );
    }

    #[test]
    fn the_object_shape_is_accepted_while_the_contract_settles() {
        let value = json!({
            "servers": {
                "one": { "transport": "stdio" },
                "two": { "url": "https://y" }
            }
        });
        let rows = servers_of(&value);
        assert_eq!(rows[0]["name"], json!("one"));
        assert_eq!(rows[0]["transport"], json!("stdio"));
        assert_eq!(rows[1]["name"], json!("two"));
        assert_eq!(rows[1]["transport"], json!("http"));
    }

    #[test]
    fn a_config_without_servers_is_an_empty_list() {
        assert!(servers_of(&json!({})).is_empty());
        assert!(servers_of(&json!({ "servers": null })).is_empty());
        assert!(servers_of(&json!({ "servers": [ { "url": "x" } ] })).is_empty());
    }
}
