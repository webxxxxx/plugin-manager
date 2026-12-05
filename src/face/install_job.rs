//! Host-owned install jobs for catalog packages.
//!
//! One job owns the whole transaction: the store downloads into host temp
//! (`download(kind="plugin")` / `download_status` / `download_cancel`), the host
//! installs the handed-over file through the same `plugin.install` path the CLI
//! uses, and the state the console polls is this job — not a second status in
//! the store.
//!
//! The registry is bounded: one active job plus a few recent results. A
//! restart loses in-memory jobs; the temp file is cleaned by the blob store's
//! retention, and the UI reports the job as gone and retries.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use serde_json::{json, Value};

use crate::platform::config::Config;
use crate::wire::control::channel;
use crate::wire::message::tool::{tools_call_result, ToolReply};

const CONTROL_TIMEOUT: Duration = Duration::from_secs(300);
const POLL: Duration = Duration::from_millis(200);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// One active job plus this many finished ones are kept for polling.
const RECENT: usize = 8;

/// The request body of `POST /api/v1/installs`.
#[derive(Debug, Clone, Deserialize)]
pub struct Request {
    pub source: Option<String>,
    pub store: Option<String>,
    /// The plugin id the host checks space/root for.
    pub id: String,
    /// The catalog row's `name`, which the store uses to find its entry.
    pub name: String,
    pub version: String,
    pub platform: String,
    #[serde(default)]
    pub device: Option<String>,
    /// The catalog row's package size, used for the pre-download space check.
    pub size: u64,
    #[serde(default)]
    pub strategy: Option<String>,
    #[serde(default, rename = "allowHooks")]
    pub allow_hooks: bool,
    #[serde(default)]
    pub root: Option<String>,
    /// `plugin` (default) or `core` (ADR-0050). The host decides the root and
    /// the signature policy from this, never from the manifest.
    #[serde(default)]
    pub domain: Option<String>,
}

pub enum StartError {
    /// A job is already running; the caller answers 409 with this id.
    Busy(u64),
    Spawn(String),
}

struct Registry {
    active: Option<u64>,
    jobs: HashMap<u64, Arc<Mutex<Job>>>,
    order: VecDeque<u64>,
}

pub struct Jobs {
    next: AtomicU64,
    registry: Mutex<Registry>,
}

impl Jobs {
    pub fn new() -> Jobs {
        Jobs {
            next: AtomicU64::new(1),
            registry: Mutex::new(Registry {
                active: None,
                jobs: HashMap::new(),
                order: VecDeque::new(),
            }),
        }
    }

    /// Start one job. The caller has already run the space/root precheck and
    /// passes the chosen root in, so the store download and the install cannot
    /// disagree about where the package is going.
    pub fn start(
        self: &Arc<Self>,
        config: Arc<Config>,
        request: Request,
        root: PathBuf,
        domain: crate::manage::Domain,
    ) -> Result<Value, StartError> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let job = Arc::new(Mutex::new(Job::new(
            id,
            request
                .store
                .clone()
                .unwrap_or_else(|| crate::selfinstall::upgrade::STORE_ID.to_string()),
            &request,
            &root,
            domain,
        )));
        {
            let mut registry = self
                .registry
                .lock()
                .map_err(|_| StartError::Spawn("install job registry is poisoned".to_string()))?;
            if let Some(active) = registry.active {
                return Err(StartError::Busy(active));
            }
            registry.active = Some(id);
            registry.jobs.insert(id, Arc::clone(&job));
            registry.order.push_back(id);
        }

        let jobs = Arc::clone(self);
        let thread_job = Arc::clone(&job);
        let thread_request = request.clone();
        let name = format!("svcd-install-{id}");
        if let Err(error) = thread::Builder::new().name(name).spawn(move || {
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                run(&config, &thread_job, &thread_request, &root, domain)
            }));
            match outcome {
                Ok(Ok(())) => finish(&jobs, &thread_job, "done", "安装完成".to_string(), None),
                Ok(Err(JobError::Cancelled)) => {
                    finish(&jobs, &thread_job, "cancelled", "已取消".to_string(), None)
                }
                Ok(Err(JobError::Failed(message))) => {
                    finish(&jobs, &thread_job, "failed", message.clone(), Some(message))
                }
                Err(_) => finish(
                    &jobs,
                    &thread_job,
                    "failed",
                    "install job panicked".to_string(),
                    Some("install job panicked".to_string()),
                ),
            }
        }) {
            let mut registry = self.registry.lock().ok();
            if let Some(registry) = registry.as_mut() {
                registry.active = None;
                registry.jobs.remove(&id);
                registry.order.retain(|candidate| *candidate != id);
            }
            return Err(StartError::Spawn(error.to_string()));
        }
        job.lock()
            .map(|job| job.to_json())
            .map_err(|_| StartError::Spawn("install job is poisoned".to_string()))
    }

    pub fn get(&self, id: u64) -> Option<Value> {
        let job = self.registry.lock().ok()?.jobs.get(&id).map(Arc::clone)?;
        job.lock().ok().map(|job| job.to_json())
    }

    pub fn list(&self) -> Vec<Value> {
        let Ok(registry) = self.registry.lock() else {
            return Vec::new();
        };
        registry
            .order
            .iter()
            .rev()
            .filter_map(|id| registry.jobs.get(id))
            .filter_map(|job| job.lock().ok().map(|job| job.to_json()))
            .collect()
    }

    pub fn cancel(&self, id: u64) -> Option<Value> {
        let job = self.registry.lock().ok()?.jobs.get(&id).map(Arc::clone)?;
        let job = job.lock().ok()?;
        job.cancel.store(true, Ordering::SeqCst);
        Some(job.to_json())
    }

    /// The active job id when it is downloading through `store`. Stopping that
    /// store would cut the control channel mid-transfer, so the service face
    /// refuses the stop until the job finishes or is cancelled.
    pub fn busy_store(&self, store: &str) -> Option<u64> {
        let job = {
            let registry = self.registry.lock().ok()?;
            let active = registry.active?;
            registry.jobs.get(&active).cloned()?
        };
        let job = job.lock().ok()?;
        (job.store == store).then_some(job.id)
    }

    fn complete(&self, id: u64) {
        let Ok(mut registry) = self.registry.lock() else {
            return;
        };
        if registry.active == Some(id) {
            registry.active = None;
        }
        while registry.order.len() > RECENT + 1 {
            let Some(oldest) = registry.order.front().copied() else {
                break;
            };
            if Some(oldest) == registry.active {
                break;
            }
            registry.order.pop_front();
            registry.jobs.remove(&oldest);
        }
    }
}

struct Job {
    id: u64,
    store: String,
    plugin: String,
    name: String,
    version: String,
    platform: String,
    device: Option<String>,
    phase: &'static str,
    downloaded: u64,
    total: Option<u64>,
    message: String,
    root: Option<String>,
    domain: crate::manage::Domain,
    error: Option<String>,
    started_at: u64,
    finished_at: Option<u64>,
    cancel: Arc<AtomicBool>,
}

impl Job {
    fn new(
        id: u64,
        store: String,
        request: &Request,
        root: &Path,
        domain: crate::manage::Domain,
    ) -> Job {
        Job {
            id,
            store,
            plugin: request.id.clone(),
            name: request.name.clone(),
            version: request.version.clone(),
            platform: request.platform.clone(),
            device: request.device.clone(),
            phase: "queued",
            downloaded: 0,
            total: (request.size > 0).then_some(request.size),
            message: "排队中".to_string(),
            root: Some(root.to_string_lossy().into_owned()),
            domain,
            error: None,
            started_at: now_secs(),
            finished_at: None,
            cancel: Arc::new(AtomicBool::new(false)),
        }
    }

    fn to_json(&self) -> Value {
        let percent = self
            .total
            .filter(|total| *total > 0)
            .map(|total| self.downloaded.min(total) * 100 / total);
        json!({
            "job": self.id,
            "store": self.store,
            "plugin": self.plugin,
            "name": self.name,
            "version": self.version,
            "platform": self.platform,
            "device": self.device,
            "phase": self.phase,
            "verdict": "fits",
            "downloaded": self.downloaded,
            "total": self.total,
            "percent": percent,
            "message": self.message,
            "root": self.root,
            "domain": self.domain.as_str(),
            "error": self.error,
            "startedAt": self.started_at,
            "finishedAt": self.finished_at,
        })
    }
}

enum JobError {
    Failed(String),
    Cancelled,
}

fn finish(
    jobs: &Arc<Jobs>,
    job: &Arc<Mutex<Job>>,
    phase: &'static str,
    message: String,
    error: Option<String>,
) {
    let id = {
        let Ok(mut job) = job.lock() else {
            return;
        };
        job.phase = phase;
        job.message = message;
        job.error = error;
        job.finished_at = Some(now_secs());
        job.id
    };
    jobs.complete(id);
}

fn update(job: &Arc<Mutex<Job>>, change: impl FnOnce(&mut Job)) {
    if let Ok(mut job) = job.lock() {
        change(&mut job);
    }
}

/// The transaction. Every exit path either clears the store's download job or
/// removes the host-temp package; a failure after the download must not leave
/// the file pinned in temp.
fn run(
    config: &Config,
    job: &Arc<Mutex<Job>>,
    request: &Request,
    root: &Path,
    domain: crate::manage::Domain,
) -> Result<(), JobError> {
    let store = request
        .store
        .clone()
        .unwrap_or_else(|| crate::selfinstall::upgrade::STORE_ID.to_string());
    ensure_store(config, &store).map_err(JobError::Failed)?;
    let entry = entry_json(request, domain);
    update(job, |job| {
        job.phase = "downloading";
        job.message = "正在下载".to_string();
    });
    let started = payload(&tool_call(config, &store, "download", entry).map_err(JobError::Failed)?);
    apply_store_job(job, &started);
    let mut downloaded_path = started
        .get("path")
        .and_then(Value::as_str)
        .map(str::to_string);

    let deadline = Instant::now() + DOWNLOAD_TIMEOUT;
    loop {
        if cancelled(job) {
            cancel_download(config, &store);
            discard_package(config, downloaded_path.as_deref());
            return Err(JobError::Cancelled);
        }
        if Instant::now() > deadline {
            cancel_download(config, &store);
            discard_package(config, downloaded_path.as_deref());
            return Err(JobError::Failed("下载超时".to_string()));
        }
        let status = payload(
            &tool_call(config, &store, "download_status", json!({})).map_err(JobError::Failed)?,
        );
        let store_job = status.get("job").cloned().unwrap_or(Value::Null);
        apply_store_job(job, &status);
        if let Some(path) = status.get("path").and_then(Value::as_str) {
            downloaded_path = Some(path.to_string());
        }
        let phase = store_job.get("phase").and_then(Value::as_str).unwrap_or("");
        match phase {
            "ready" => break,
            "error" => {
                let message = store_job
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("下载失败")
                    .to_string();
                cancel_download(config, &store);
                discard_package(config, downloaded_path.as_deref());
                return Err(JobError::Failed(message));
            }
            _ => thread::sleep(POLL),
        }
    }

    if cancelled(job) {
        cancel_download(config, &store);
        discard_package(config, downloaded_path.as_deref());
        return Err(JobError::Cancelled);
    }
    let raw = downloaded_path.ok_or_else(|| {
        cancel_download(config, &store);
        JobError::Failed(format!("{} 下载完成但没有返回 path", store))
    })?;
    let path = match host_temp_path(config, &raw) {
        Ok(path) => path,
        Err(message) => {
            cancel_download(config, &store);
            discard_package(config, Some(&raw));
            return Err(JobError::Failed(message));
        }
    };
    // The package is ours from here: every exit path removes it, including a
    // panic. The store's own cancel is called too, to clear its job slot.
    let _package = TempFileGuard { path: path.clone() };
    // A delete that lands between the loop and `plugin.install` still wins; the
    // guard above removes the file, and the store clears its slot.
    if cancelled(job) {
        cancel_download(config, &store);
        return Err(JobError::Cancelled);
    }
    update(job, |job| {
        job.phase = "installing";
        job.message = "正在安装".to_string();
    });
    let strategy = request.strategy.as_deref().unwrap_or("replace");
    let installed = control(
        config,
        "plugin.install",
        json!({
            "path": path.to_string_lossy(),
            "strategy": strategy,
            "allowHooks": request.allow_hooks,
            "root": root.to_string_lossy(),
            "domain": domain.as_str(),
        }),
    );
    cancel_download(config, &store);
    installed.map(|_| ()).map_err(JobError::Failed)
}

/// The store must only hand the host a file inside its own temp directory.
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

/// Drop the host-temp package when a job ends before `plugin.install` owns it.
/// The store's `download_cancel` clears its transfer and cache; this is the
/// host copy, so a cancel must not leave the `.spk` sitting in `temp_dir`.
fn discard_package(config: &Config, raw: Option<&str>) {
    let Some(raw) = raw else {
        return;
    };
    let temp = config
        .paths
        .temp_dir
        .canonicalize()
        .unwrap_or_else(|_| config.paths.temp_dir.clone());
    let path = PathBuf::from(raw);
    let path = path.canonicalize().unwrap_or(path);
    if path.starts_with(&temp) {
        let _ = std::fs::remove_file(path);
    }
}

/// Remove one host-temp package when the transaction leaves, however it leaves.
struct TempFileGuard {
    path: PathBuf,
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// The catalog entry the store is asked for. `kind` is the install domain, so a
/// core request looks in the core catalog instead of the plugin one.
fn entry_json(request: &Request, domain: crate::manage::Domain) -> Value {
    json!({
        "kind": domain.as_str(),
        "name": request.name,
        "version": request.version,
        "platform": request.platform,
        "device": request.device.clone().unwrap_or_default(),
    })
}

/// Unwrap the MCP content block with the host-wide projection rule (#620).
/// `plugin-store` answers with
/// `{"content":[{"type":"text","text":"<json>"}],"isError":false}`; a blob
/// result and a multi-block result stay raw and are handled by the caller.
fn payload(result: &Value) -> Value {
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

fn apply_store_job(job: &Arc<Mutex<Job>>, value: &Value) {
    let Some(store_job) = value.get("job").filter(|job| !job.is_null()) else {
        return;
    };
    let downloaded = store_job
        .get("downloaded")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let total = store_job.get("total").and_then(Value::as_u64);
    let message = store_job
        .get("message")
        .and_then(Value::as_str)
        .map(str::to_string);
    update(job, |job| {
        job.downloaded = downloaded;
        if total.is_some() {
            job.total = total;
        }
        if let Some(message) = message {
            job.message = message;
        }
    });
}

fn cancelled(job: &Arc<Mutex<Job>>) -> bool {
    job.lock()
        .map(|job| job.cancel.load(Ordering::SeqCst))
        .unwrap_or(true)
}

fn ensure_store(config: &Config, store: &str) -> Result<(), String> {
    let status =
        control(config, "svc.status", json!({ "id": store, "probe": false })).map_err(|error| {
            if error.contains("unknown service") {
                format!("{store} is not installed")
            } else {
                error
            }
        })?;
    if status.pointer("/summary/state").and_then(Value::as_str) == Some("running") {
        return Ok(());
    }
    control(config, "svc.start", json!({ "id": store }))
        .map(|_| ())
        .map_err(|error| format!("cannot start {store}: {error}"))
}

fn tool_call(config: &Config, store: &str, tool: &str, arguments: Value) -> Result<Value, String> {
    let name = format!("{store}.{tool}");
    let response = channel::request_stream(
        config.paths.control_dir(),
        "tools/call",
        json!({ "name": name, "arguments": arguments }),
        Some(CONTROL_TIMEOUT),
        || false,
        |_notification| {},
    )
    .map_err(|error| format!("svcd control request: {}", error))?;
    if let Some(error) = response.error {
        return Err(format!("{}: {}", name, error.message));
    }
    let result = response
        .result
        .ok_or_else(|| format!("{} returned no result", name))?;
    if let ToolReply::Error(detail) = tools_call_result(&result) {
        return Err(format!(
            "{}: {}",
            name,
            detail.unwrap_or_else(|| "the plugin reported an error".into())
        ));
    }
    Ok(result)
}

fn control(config: &Config, method: &str, params: Value) -> Result<Value, String> {
    let response = channel::request_stream(
        config.paths.control_dir(),
        method,
        params,
        Some(CONTROL_TIMEOUT),
        || false,
        |_notification| {},
    )
    .map_err(|error| format!("svcd control request: {}", error))?;
    if let Some(error) = response.error {
        return Err(format!("{}: {}", method, error.message));
    }
    Ok(response.result.unwrap_or(Value::Null))
}

/// Clear the store's download slot and its target file. The host temp package
/// is owned by `TempFileGuard`; this is only the store-side state.
fn cancel_download(config: &Config, store: &str) {
    let _ = tool_call(config, store, "download_cancel", json!({}));
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn payload_keeps_the_face_narrowing_around_the_shared_projection() {
        let text = json!({
            "content": [{"type": "text", "text": "{\"job\":{\"phase\":\"ready\"}}"}],
            "isError": false
        });
        assert_eq!(payload(&text)["job"]["phase"], json!("ready"));

        let structured = json!({
            "content": [{"type": "text", "text": "ignored"}],
            "structuredContent": {"job": {"phase": "ready"}}
        });
        assert_eq!(payload(&structured)["job"]["phase"], json!("ready"));

        let multi = json!({
            "content": [
                {"type": "text", "text": "{\"job\":{\"phase\":\"ready\"}}"},
                {"type": "text", "text": "extra"}
            ]
        });
        assert_eq!(payload(&multi), multi);

        let blob = json!({
            "content": [{"type": "text", "text": "blob b1"}],
            "structuredContent": {"$blob": "b1", "size": 4}
        });
        assert_eq!(payload(&blob), blob);

        let raw = json!({"job": {"phase": "ready"}});
        assert_eq!(payload(&raw), raw);
    }
}
