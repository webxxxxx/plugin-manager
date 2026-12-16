//! 宿主通过控制通道调用 `store` 系统组件下载包的事务边界（#956）。
//!
//! 一次下载只走 `download` / `download_status` / `download_cancel`；拿到
//! store 写进宿主临时目录的文件后，再复制成宿主自己持有的临时副本，随后
//! 清掉 store 的下载槽。调用方在这份副本上做校验/安装，并在结束时删除。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::kernel::failure::{Problem, ProblemError};
use crate::platform::config::Config;
use crate::wire::control::channel;
use crate::wire::message::tool::{tools_call_result, ToolReply};

const CONTROL_TIMEOUT: Duration = Duration::from_secs(300);
const POLL: Duration = Duration::from_millis(200);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// 精确下载一个包所需的字段。
pub(crate) struct PackageRequest<'a> {
    pub kind: &'a str,
    pub name: &'a str,
    pub version: &'a str,
    pub platform: &'a str,
    pub device: Option<&'a str>,
}

/// store 下载失败的带类型类别：取消、缺包/缺 store、协议或传输失败。
#[derive(Debug, Clone)]
pub(crate) enum StoreError {
    Cancelled,
    Unavailable(String),
    Failed(String),
}

impl StoreError {
    pub(crate) fn message(&self) -> String {
        match self {
            StoreError::Cancelled => "下载已取消".to_string(),
            StoreError::Unavailable(message) | StoreError::Failed(message) => message.clone(),
        }
    }

    pub(crate) fn into_problem(self) -> ProblemError {
        match self {
            StoreError::Cancelled => Problem::Timeout.error("下载已取消"),
            StoreError::Unavailable(message) => Problem::MissingDependency.error(message),
            StoreError::Failed(message) => Problem::Internal.error(message),
        }
    }
}

/// 确认 store 已安装并处于可调用状态；必要时启动它。
pub(crate) fn ensure_store(config: &Config, store: &str) -> Result<(), StoreError> {
    let status = match control(config, "svc.status", json!({ "id": store, "probe": false })) {
        Ok(status) => status,
        Err(StoreError::Unavailable(_)) => {
            return Err(StoreError::Unavailable(format!("{store} 系统组件未安装")))
        }
        Err(error) => return Err(error),
    };
    if crate::selfinstall::upgrade::store_ready(&status) {
        return Ok(());
    }
    control(config, "svc.start", json!({ "id": store }))
        .map(|_| ())
        .map_err(|error| StoreError::Failed(format!("cannot start {store}: {}", error.message())))
}

/// 下载一个包到宿主临时目录，返回宿主自己持有的副本路径。
///
/// 无论成功失败，store 的下载槽都会被清理；失败时已经落下的临时文件也删掉。
pub(crate) fn download_to_temp(
    config: &Config,
    store: &str,
    request: PackageRequest<'_>,
    cancelled: &dyn Fn() -> bool,
    progress: &mut dyn FnMut(u64, Option<u64>, Option<&str>),
) -> Result<PathBuf, StoreError> {
    let entry = json!({
        "kind": request.kind,
        "name": request.name,
        "version": request.version,
        "platform": request.platform,
        "device": request.device.unwrap_or_default(),
    });
    let started = payload(&tool_call(config, store, "download", entry)?);
    apply_progress(progress, &started);
    let mut downloaded_path = started
        .get("path")
        .and_then(Value::as_str)
        .map(str::to_string);

    let deadline = Instant::now() + DOWNLOAD_TIMEOUT;
    loop {
        if cancelled() {
            cancel_and_discard(config, store, downloaded_path.as_deref());
            return Err(StoreError::Cancelled);
        }
        if Instant::now() > deadline {
            cancel_and_discard(config, store, downloaded_path.as_deref());
            return Err(StoreError::Failed("下载超时".to_string()));
        }
        let status = match tool_call(config, store, "download_status", json!({})) {
            Ok(result) => payload(&result),
            Err(error) => {
                cancel_and_discard(config, store, downloaded_path.as_deref());
                return Err(error);
            }
        };
        apply_progress(progress, &status);
        if let Some(path) = status.get("path").and_then(Value::as_str) {
            downloaded_path = Some(path.to_string());
        }
        let store_job = status.get("job").cloned().unwrap_or(Value::Null);
        let phase = store_job.get("phase").and_then(Value::as_str).unwrap_or("");
        match phase {
            "ready" => break,
            "error" => {
                let message = store_job
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("下载失败")
                    .to_string();
                cancel_and_discard(config, store, downloaded_path.as_deref());
                return Err(StoreError::Unavailable(message));
            }
            _ => std::thread::sleep(POLL),
        }
    }

    let raw = match downloaded_path {
        Some(raw) => raw,
        None => {
            cancel_and_discard(config, store, None);
            return Err(StoreError::Failed(
                "store returned no download path".to_string(),
            ));
        }
    };
    let source = match host_temp_path(config, &raw) {
        Ok(path) => path,
        Err(message) => {
            cancel_and_discard(config, store, Some(&raw));
            return Err(StoreError::Failed(message));
        }
    };
    let owned = match copy_to_host_temp(config, &source) {
        Ok(path) => path,
        Err(message) => {
            cancel_and_discard(config, store, Some(&raw));
            return Err(StoreError::Failed(message));
        }
    };
    // store 的下载槽只服务这一笔下载；副本已经在宿主手里，原始文件清掉。
    cancel_download(config, store);
    let _ = fs::remove_file(&source);
    Ok(owned)
}

fn apply_progress(progress: &mut dyn FnMut(u64, Option<u64>, Option<&str>), value: &Value) {
    let Some(store_job) = value.get("job").filter(|job| !job.is_null()) else {
        return;
    };
    let downloaded = store_job
        .get("downloaded")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let total = store_job.get("total").and_then(Value::as_u64);
    let message = store_job.get("message").and_then(Value::as_str);
    progress(downloaded, total, message);
}

fn host_temp_path(config: &Config, raw: &str) -> Result<PathBuf, String> {
    let temp = config
        .paths
        .temp_dir
        .canonicalize()
        .unwrap_or_else(|_| config.paths.temp_dir.clone());
    let path = PathBuf::from(raw)
        .canonicalize()
        .map_err(|error| format!("download path {}: {}", raw, error))?;
    if !path.starts_with(&temp) {
        return Err(format!(
            "download path {} is outside host temp {}",
            path.display(),
            temp.display()
        ));
    }
    Ok(path)
}

fn copy_to_host_temp(config: &Config, source: &Path) -> Result<PathBuf, String> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let root = config
        .paths
        .temp_dir
        .canonicalize()
        .unwrap_or_else(|_| config.paths.temp_dir.clone());
    fs::create_dir_all(&root)
        .map_err(|error| format!("create host temp {}: {}", root.display(), error))?;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let target = root.join(format!(
        "component-download-{}-{}-{}.spk",
        std::process::id(),
        nanos,
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    fs::copy(source, &target)
        .map_err(|error| format!("copy downloaded package {}: {}", source.display(), error))?;
    Ok(target)
}

fn cancel_and_discard(config: &Config, store: &str, raw: Option<&str>) {
    cancel_download(config, store);
    if let Some(raw) = raw {
        let temp = config
            .paths
            .temp_dir
            .canonicalize()
            .unwrap_or_else(|_| config.paths.temp_dir.clone());
        let path = PathBuf::from(raw);
        let path = path.canonicalize().unwrap_or(path);
        if path.starts_with(&temp) {
            let _ = fs::remove_file(path);
        }
    }
}

/// Unwrap the MCP content block with the host-wide projection rule (#620).
pub(crate) fn payload(result: &Value) -> Value {
    if result.pointer("/structuredContent/$blob").is_some()
        || result
            .get("content")
            .and_then(Value::as_array)
            .is_some_and(|blocks| blocks.len() > 1)
    {
        return result.clone();
    }
    match tools_call_result(result) {
        ToolReply::Value(value) if !value.is_string() && !value.is_null() => value,
        _ => result.clone(),
    }
}

fn tool_call(
    config: &Config,
    store: &str,
    tool: &str,
    arguments: Value,
) -> Result<Value, StoreError> {
    let name = format!("{store}.{tool}");
    let response = channel::request_stream(
        config.paths.control_dir(),
        "registry.call",
        json!({ "name": name, "arguments": arguments }),
        Some(CONTROL_TIMEOUT),
        || false,
        |_notification| {},
    )
    .map_err(|error| StoreError::Failed(format!("svcd control request: {}", error)))?;
    if let Some(error) = response.error {
        let message = format!("{}: {}", name, error.message);
        return Err(
            if Problem::from_error_data(error.data.as_ref()) == Some(Problem::MissingDependency) {
                StoreError::Unavailable(message)
            } else {
                StoreError::Failed(message)
            },
        );
    }
    let result = response
        .result
        .ok_or_else(|| StoreError::Failed(format!("{} returned no result", name)))?;
    if let ToolReply::Error(detail) = tools_call_result(&result) {
        return Err(StoreError::Unavailable(format!(
            "{}: {}",
            name,
            detail.unwrap_or_else(|| "the plugin reported an error".into())
        )));
    }
    Ok(result)
}

pub(crate) fn control(config: &Config, method: &str, params: Value) -> Result<Value, StoreError> {
    let response = channel::request_stream(
        config.paths.control_dir(),
        method,
        params,
        Some(CONTROL_TIMEOUT),
        || false,
        |_notification| {},
    )
    .map_err(|error| StoreError::Failed(format!("svcd control request: {}", error)))?;
    if let Some(error) = response.error {
        return Err(
            if Problem::from_error_data(error.data.as_ref()) == Some(Problem::UnknownService) {
                StoreError::Unavailable(format!("{}: unknown service", method))
            } else {
                StoreError::Failed(format!("{}: {}", method, error.message))
            },
        );
    }
    Ok(response.result.unwrap_or(Value::Null))
}

fn cancel_download(config: &Config, store: &str) {
    let _ = tool_call(config, store, "download_cancel", json!({}));
}

/// 把 store 下载接到组件安装事务的下载器；同一批组件只确认一次 store。
pub(crate) struct StoreComponentDownloader<'a> {
    config: &'a Config,
    store: String,
    store_check: Option<Result<(), StoreError>>,
    cancelled: Option<&'a dyn Fn() -> bool>,
}

impl<'a> StoreComponentDownloader<'a> {
    pub(crate) fn new(
        config: &'a Config,
        store: &str,
        cancelled: Option<&'a dyn Fn() -> bool>,
    ) -> Self {
        StoreComponentDownloader {
            config,
            store: store.to_string(),
            store_check: None,
            cancelled,
        }
    }
}

impl crate::manage::ops::component::ComponentDownloader for StoreComponentDownloader<'_> {
    fn download(
        &mut self,
        reference: &crate::manage::model::component::ComponentRef,
    ) -> Result<PathBuf, ProblemError> {
        if self.store_check.is_none() {
            self.store_check = Some(ensure_store(self.config, &self.store));
        }
        if let Some(Err(error)) = &self.store_check {
            return Err(error.clone().into_problem());
        }
        let request = PackageRequest {
            kind: "plugin",
            name: &reference.id,
            version: &reference.version,
            platform: &reference.platform,
            device: reference.device.as_deref(),
        };
        let cancelled = self.cancelled;
        download_to_temp(
            self.config,
            &self.store,
            request,
            &|| cancelled.is_some_and(|cancelled| cancelled()),
            &mut |_, _, _| {},
        )
        .map_err(StoreError::into_problem)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    #[test]
    fn payload_keeps_the_face_narrowing_around_the_shared_projection() {
        let text = json!({
            "content": [{"type": "text", "text": "{\"job\":{\"phase\":\"ready\"}}"}],
            "isError": false
        });
        assert_eq!(super::payload(&text)["job"]["phase"], json!("ready"));

        let structured = json!({
            "content": [{"type": "text", "text": "ignored"}],
            "structuredContent": {"job": {"phase": "ready"}}
        });
        assert_eq!(super::payload(&structured)["job"]["phase"], json!("ready"));

        let multi = json!({
            "content": [
                {"type": "text", "text": "{\"job\":{\"phase\":\"ready\"}}"},
                {"type": "text", "text": "extra"}
            ]
        });
        assert_eq!(super::payload(&multi), multi);

        let blob = json!({
            "content": [{"type": "text", "text": "blob b1"}],
            "structuredContent": {"$blob": "b1", "size": 4}
        });
        assert_eq!(super::payload(&blob), blob);

        let raw = json!({"job": {"phase": "ready"}});
        assert_eq!(super::payload(&raw), raw);
    }
}
