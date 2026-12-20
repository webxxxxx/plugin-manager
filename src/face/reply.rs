//! Response builders for the management face: a value the face already has,
//! turned into the HTTP reply the caller expects.
//!
//! The route table (`face/routes.rs`), the macro tables and handlers
//! (`face/api.rs`) and these builders are three separate jobs; keeping the
//! builders here keeps each file inside the size budget.

use std::path::Path;

use serde_json::{json, Value};

use crate::kernel::failure::ProblemError;
use crate::platform::paths::Paths;
use crate::server::http::model as http;
use crate::server::http::Response;

use super::support;

pub(crate) fn decode(value: &str) -> String {
    http::percent_decode(value, true)
}

pub(crate) fn cap_log(mut text: String, log_max_bytes: u64) -> String {
    if text.len() <= log_max_bytes as usize {
        return text;
    }
    let mut start = text.len() - log_max_bytes as usize;
    while start < text.len() && !text.is_char_boundary(start) {
        start += 1;
    }
    if let Some(newline) = text[start..].find('\n') {
        // Keep complete lines when possible; a single line longer than the
        // budget keeps its tail rather than becoming empty.
        let candidate = start + newline + 1;
        if candidate < text.len() {
            start = candidate;
        }
    }
    text.drain(..start);
    text
}

pub(crate) fn error_response(status: u16, code: &str, message: &str) -> Response {
    error_response_with_path(status, code, message, None)
}

/// 结构化错误信封：`error.path` 只在有字段定位时出现。
pub(crate) fn error_response_with_path(
    status: u16,
    code: &str,
    message: &str,
    path: Option<&str>,
) -> Response {
    let mut body = json!({ "error": { "code": code, "message": message } });
    if let Some(path) = path {
        body["error"]["path"] = json!(path);
    }
    Response::json(status, &body)
}

pub(crate) fn rpc_error(failure: support::RpcFailure) -> Response {
    let response = error_response_with_path(
        failure.status,
        &failure.code,
        &failure.message,
        failure.path.as_deref(),
    );
    match failure.call {
        // The body shape stays `{code, message}` (#346); the number that names
        // this request in `svcd.log` travels in the header instead.
        Some(call) => response.with_header(support::REQUEST_ID_HEADER, call.to_string()),
        None => response,
    }
}

/// One projection for every typed management failure: the category raised
/// where the operation failed decides the status (#151).
pub(crate) fn problem_error_response(error: &ProblemError) -> Response {
    let status = support::status_for_problem_error(error);
    error_response_with_path(
        status,
        error
            .code
            .as_deref()
            .unwrap_or_else(|| support::code_for(status)),
        error.detail(),
        error.path.as_deref(),
    )
}

pub(crate) fn method_not_allowed(allow: &str) -> Response {
    Response::json(
        405,
        &json!({
            "error": {
                "code": "method_not_allowed",
                "message": format!("method not allowed; use {}", allow),
            }
        }),
    )
    .with_header("Allow", allow)
}

pub(crate) fn summary_response(status: Value) -> Response {
    Response::json(
        200,
        &json!({
            "summary": status.get("summary").cloned().unwrap_or(Value::Null)
        }),
    )
}

pub(crate) fn download_response(filename: &str, data: &[u8]) -> Response {
    Response::new(200, "application/octet-stream", data)
        .with_header(
            "Content-Disposition",
            format!("attachment; filename=\"{}\"", filename),
        )
        .with_header("Cache-Control", "no-store")
}

pub(crate) fn safe_filename(value: &str) -> String {
    value
        .chars()
        .filter(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '.' | '-' | '_')
        })
        .collect()
}

pub(crate) fn project_service(status: &Value, paths: &Paths) -> Option<Value> {
    let has_config = status
        .pointer("/details/config")
        .and_then(Value::as_str)
        .is_some();
    let summary_id = status
        .get("summary")
        .and_then(|summary| summary.get("id"))
        .and_then(Value::as_str);
    let has_ui = summary_id
        .map(|id| crate::manage::web_assets(paths, id).is_some())
        .unwrap_or(false);
    let install_dir = status
        .pointer("/summary/installDir")
        .and_then(Value::as_str)
        .map(Path::new);
    let root_index = install_dir.and_then(|install_dir| root_index(paths, install_dir));
    // 宿主托管的 core 包（ADR-0050）由安装域判定：同一个包格式，住在 cores 域就是
    // 由宿主信任；控制台据此把它从插件列表移到「设置 → 系统组件」。
    let host_managed =
        install_dir.is_some_and(|install_dir| install_dir.starts_with(&paths.cores_dir));
    // 系统组件列表显示包大小：只对宿主托管的 core 读一次 manifest（`files`
    // 之和），不遍历目录、也不进普通插件行。版本用行上的 summary，不按 id
    // 重新解析 `current`：升级替换指针时行上的版本才是一起展示的那一个。
    let version = status.pointer("/summary/version").and_then(Value::as_str);
    let size = if host_managed {
        install_dir
            .zip(version)
            .and_then(|(directory, version)| installed_size(&directory.join(version)))
    } else {
        None
    };
    // 复合应用包（#955）：把组件条目从 details 抬到列表行，控制台手风琴直接
    // 从同一份快照渲染各依赖的状态/版本/配置/UI 入口。
    let components = status
        .pointer("/details/components")
        .and_then(Value::as_array)
        .filter(|items| !items.is_empty())
        .cloned();
    let composite = status
        .pointer("/summary/isComposite")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || components.is_some();
    let has_config = has_config
        || composite
            && components.as_ref().is_some_and(|items| {
                items
                    .iter()
                    .any(|item| item.get("hasConfig").and_then(Value::as_bool) == Some(true))
            });
    let mut summary = status.get("summary").cloned()?;
    if let Some(object) = summary.as_object_mut() {
        object.insert("hasConfig".into(), Value::Bool(has_config));
        object.insert("hasUI".into(), Value::Bool(has_ui));
        object.insert("hostManaged".into(), Value::Bool(host_managed));
        if composite {
            object.insert("isComposite".into(), Value::Bool(true));
            object.insert(
                "components".into(),
                Value::Array(components.unwrap_or_default()),
            );
        }
        if let Some(size) = size {
            object.insert("size".into(), json!(size));
        }
        if let Some(id) = summary_id {
            if crate::manage::icon_asset(paths, id).is_some() {
                object.insert(
                    "icon".into(),
                    Value::String(format!("/api/v1/plugins/{}/icon", id)),
                );
            }
        }
        if let Some(index) = root_index {
            object.insert("installRootIndex".into(), json!(index));
        }
        if let Some(extensions) = object.get("agentExtensions").cloned() {
            match crate::manage::compact_agent_extensions(&extensions) {
                Some(compact) => {
                    object.insert("agentExtensions".into(), compact);
                }
                None => {
                    object.remove("agentExtensions");
                }
            }
        }
    }
    Some(summary)
}

/// 已安装包声明的 payload 大小（manifest `files` 之和）。
///
/// 只读一个 manifest，不遍历目录：控制台快照最多 250ms 一次。读不到时返回
/// `None`，行照常列出、只是不显示大小。
fn installed_size(version_dir: &Path) -> Option<u64> {
    let manifest = crate::manage::ops::scan::read_manifest(version_dir).ok()?;
    Some(manifest.files.iter().map(|file| file.size).sum())
}

/// The 1-based position of the configured root that holds `install_dir`, in the
/// order the settings list shows (#313). Nested roots resolve to the most
/// specific one, so `/data` listed before `/data/plugins` does not claim every
/// plugin under the latter.
fn root_index(paths: &Paths, install_dir: &Path) -> Option<usize> {
    paths
        .plugin_roots
        .iter()
        .enumerate()
        .filter(|(_, root)| install_dir.starts_with(root))
        .max_by_key(|(_, root)| root.components().count())
        .map(|(index, _)| index + 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kernel::call::CallId;

    /// `/api/v1/services` 的行是状态摘要的克隆：列表投影不能吃掉 `category`（#513）。
    #[test]
    fn a_service_row_keeps_the_category_from_the_summary() {
        let paths = Paths::under(std::path::Path::new("category-row"));
        let status = json!({
            "summary": {"id": "demo", "category": "storage"},
            "details": {"config": null},
        });
        let row = project_service(&status, &paths).expect("row");
        assert_eq!(row["category"], "storage");
    }

    /// #1132：列表行只带徽标/详情所需的扩展摘要；模型贡献与入口路径留给
    /// `svcd.services` / 清单接口，不跟着每秒刷新的列表快照走。
    #[test]
    fn a_service_row_compacts_agent_extensions() {
        let paths = Paths::under(std::path::Path::new("agent-ext-row"));
        let status = json!({
            "summary": {
                "id": "deck",
                "agentExtensions": {
                    "protocol": 1,
                    "count": 1,
                    "types": ["panel"],
                    "permissions": ["context.read"],
                    "extensions": [{
                        "id": "board",
                        "qualifiedId": "deck/board",
                        "title": "任务板",
                        "type": "panel",
                        "entry": "extensions/board/index.html",
                        "permissions": ["context.read"],
                        "model": {"syntax": []}
                    }]
                }
            },
            "details": {"config": null},
        });
        let row = project_service(&status, &paths).expect("row");
        assert_eq!(row["agentExtensions"]["count"], 1);
        assert_eq!(
            row["agentExtensions"]["extensions"][0]["qualifiedId"],
            "deck/board"
        );
        assert!(row["agentExtensions"]["extensions"][0]
            .get("model")
            .is_none());
        assert!(row["agentExtensions"]["extensions"][0]
            .get("entry")
            .is_none());

        let plain = json!({
            "summary": {"id": "plain"},
            "details": {"config": null},
        });
        let row = project_service(&plain, &paths).expect("row");
        assert!(row.get("agentExtensions").is_none());
    }

    /// A tool-only core is absent from the service list but still appears in
    /// the `cores` inventory; the row keeps the marker the settings page uses
    /// to say 已安装 instead of a service state it does not have.
    #[test]
    fn a_tool_only_core_row_keeps_the_marker() {
        let paths = Paths::under(std::path::Path::new("core-row"));
        let version_dir = paths.cores_dir.join("openai").join("0.1.0");
        let status = json!({
            "summary": {
                "id": "openai",
                "kind": "core",
                "version": "0.1.0",
                "toolOnly": true,
                "installDir": version_dir.to_string_lossy(),
            },
            "details": {"config": null},
        });
        let row = project_service(&status, &paths).expect("row");
        assert_eq!(row["hostManaged"], true);
        assert_eq!(row["toolOnly"], true);
    }

    fn named(call: Option<CallId>) -> Response {
        rpc_error(support::RpcFailure {
            status: 500,
            code: "internal".into(),
            message: "boom".into(),
            call,
            path: None,
        })
    }

    #[test]
    fn a_named_failure_carries_the_call_in_a_response_header() {
        let response = named(Some(CallId::from_raw(7)));
        assert_eq!(response.status, 500);
        assert_eq!(
            response.headers,
            vec![(support::REQUEST_ID_HEADER.to_string(), "7".to_string())]
        );
        assert_eq!(
            String::from_utf8(response.body).expect("utf8"),
            r#"{"error":{"code":"internal","message":"boom"}}"#
        );
    }

    #[test]
    fn an_unnamed_failure_stays_headerless() {
        assert!(named(None).headers.is_empty());
    }
}
