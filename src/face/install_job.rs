//! Host-owned install jobs for catalog packages.
//!
//! One job owns the whole transaction: the store downloads (its internal
//! `install` / `install_status` / `package_blob` tools), the host installs the
//! handed-over file through the same `plugin.install` path the CLI uses, and
//! the state the console polls is this job — not a second status in the store.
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
                run(&config, &thread_job, &thread_request, &root)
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
    error: Option<String>,
    started_at: u64,
    finished_at: Option<u64>,
    cancel: Arc<AtomicBool>,
}

impl Job {
    fn new(id: u64, store: String, request: &Request, root: &Path) -> Job {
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

/// The transaction. Every exit path either hands the result to the store or
/// releases the handover blob; a failure after `package_blob` must not leave the
/// package pinned in the temp store.
fn run(
    config: &Config,
    job: &Arc<Mutex<Job>>,
    request: &Request,
    root: &Path,
) -> Result<(), JobError> {
    let store = request
        .store
        .clone()
        .unwrap_or_else(|| crate::selfinstall::upgrade::STORE_ID.to_string());
    ensure_store(config, &store).map_err(JobError::Failed)?;
    let entry = entry_json(request);
    update(job, |job| {
        job.phase = "downloading";
        job.message = "正在下载".to_string();
    });
    let started =
        payload(&tool_call(config, &store, "install", entry.clone()).map_err(JobError::Failed)?);
    apply_store_job(job, &started);

    let deadline = Instant::now() + DOWNLOAD_TIMEOUT;
    loop {
        if cancelled(job) {
            cancel_store(config, &store);
            return Err(JobError::Cancelled);
        }
        if Instant::now() > deadline {
            cancel_store(config, &store);
            return Err(JobError::Failed("下载超时".to_string()));
        }
        let status = payload(
            &tool_call(config, &store, "install_status", json!({})).map_err(JobError::Failed)?,
        );
        let store_job = status.get("job").cloned().unwrap_or(Value::Null);
        apply_store_job(job, &status);
        let phase = store_job.get("phase").and_then(Value::as_str).unwrap_or("");
        match phase {
            "ready" => break,
            "error" => {
                let message = store_job
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("下载失败")
                    .to_string();
                fail_store(config, &store, &message);
                return Err(JobError::Failed(message));
            }
            _ => thread::sleep(POLL),
        }
    }

    if cancelled(job) {
        cancel_store(config, &store);
        return Err(JobError::Cancelled);
    }
    let handed = tool_call(config, &store, "package_blob", entry).map_err(|message| {
        fail_store(config, &store, &message);
        JobError::Failed(message)
    })?;
    let blob = handed
        .pointer("/structuredContent/$blob")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            let message = format!("{} did not return a blob", store);
            fail_store(config, &store, &message);
            JobError::Failed(message)
        })?;
    // Own the handover from the moment the store names it: every exit path,
    // including a panic, releases the temp blob.
    let _handover = BlobGuard {
        paths: config.paths.clone(),
        id: blob.to_string(),
    };
    let path = match crate::platform::storage::locate(&config.paths, blob) {
        Ok(path) => path,
        Err(error) => {
            let message = format!("locate blob {}: {}", blob, error);
            fail_store(config, &store, &message);
            return Err(JobError::Failed(message));
        }
    };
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
        }),
    );
    let result = match installed {
        Ok(_) => Ok(()),
        Err(message) => Err(message),
    };
    match result {
        Ok(()) => {
            finish_store(config, &store, true, "安装完成");
            Ok(())
        }
        Err(message) => {
            fail_store(config, &store, &message);
            Err(JobError::Failed(message))
        }
    }
}

/// Release one host-temp blob when the transaction leaves, however it leaves.
struct BlobGuard {
    paths: Arc<crate::platform::paths::Paths>,
    id: String,
}

impl Drop for BlobGuard {
    fn drop(&mut self) {
        crate::platform::storage::release_id(&self.paths, &self.id);
    }
}

fn entry_json(request: &Request) -> Value {
    json!({
        "name": request.name,
        "version": request.version,
        "platform": request.platform,
        "device": request.device.clone().unwrap_or_default(),
    })
}

/// Unwrap the MCP content block. `plugin-store` answers with
/// `{"content":[{"type":"text","text":"<json>"}],"isError":false}`; a blob
/// result stays raw and is handled by the caller.
fn payload(result: &Value) -> Value {
    if let Some(text) = result.pointer("/content/0/text").and_then(Value::as_str) {
        if let Ok(value) = serde_json::from_str(text) {
            return value;
        }
    }
    result.clone()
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
    if result
        .get("isError")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        let message = result
            .pointer("/content/0/text")
            .and_then(Value::as_str)
            .unwrap_or("the plugin reported an error");
        return Err(format!("{}: {}", name, message));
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

fn cancel_store(config: &Config, store: &str) {
    let _ = tool_call(config, store, "install_cancel", json!({}));
    finish_store(config, store, false, "已取消");
}

fn fail_store(config: &Config, store: &str, message: &str) {
    finish_store(config, store, false, message);
}

fn finish_store(config: &Config, store: &str, ok: bool, message: &str) {
    let _ = tool_call(
        config,
        store,
        "install_result",
        json!({ "ok": ok, "message": message }),
    );
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}
