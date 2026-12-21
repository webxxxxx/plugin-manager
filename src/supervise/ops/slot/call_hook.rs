//! A capability answered by a one-shot action (#342).
//!
//! A plugin with `exec.ready = "exec"` or `"port"` has no protocol channel, so
//! a capability is one process per call: the arguments JSON on stdin, the
//! result text on stdout. The work runs on its own short-lived thread — the slot
//! event loop is single threaded and owns every plugin pipe — and hands the
//! outcome straight to the caller's sink.
//!
//! stdout and stderr go to temp files instead of reader threads: a hook that
//! leaves a grandchild holding stdout must not pin a thread of ours.

use std::io::Write;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;

use crate::platform::log::Level;
use crate::supervise::ops::hook_proc::{self, Capture, Unfinished};

use super::*;

use std::time::Instant;

/// One call's inputs, moved to its worker thread.
pub(crate) struct HookCall {
    pub(super) id: String,
    pub(super) hook: Hook,
    /// The request this call belongs to (`call=N`) and the capability it asks
    /// for; together they make the start line in the hook log (#348).
    pub(super) trace: Option<String>,
    pub(super) capability: String,
    pub(super) arguments: Value,
    pub(super) timeout: Duration,
    /// 调用方的截止时刻，在任务构造时就定下（不是启动时）：在服务的 lane 里
    /// 排队也花同一份预算。
    pub(super) deadline: Instant,
    pub(super) cancel: crate::kernel::contract::CancelToken,
    pub(super) paths: Arc<Paths>,
    pub(super) plugin_dir: Option<PathBuf>,
    /// The daemon's own listener, exported only to a host-managed core
    /// package (ADR-0050).
    pub(super) self_bind: Option<String>,
    /// The authorization the plugin's hook inherits (#618).
    pub(super) token: Option<String>,
    pub(super) limits: Arc<crate::platform::limits::Limits>,
    /// A result may not exceed the contract's inline limit: it is the amount the
    /// MCP face and a page can carry back in one reply. Over that it is a failed
    /// call, not a truncated result that looks like a real answer.
    pub(super) max_result: usize,
}

impl HookCall {
    /// Build one call from the pieces its owner supplies. `timeout` is already
    /// the caller/hook minimum: the hook never extends the caller's budget.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        id: &str,
        hook: Hook,
        invocation: Invocation,
        timeout: Duration,
        paths: Arc<Paths>,
        plugin_dir: Option<PathBuf>,
        self_bind: Option<String>,
        token: Option<String>,
        limits: Arc<crate::platform::limits::Limits>,
        max_result: usize,
    ) -> HookCall {
        HookCall {
            id: id.to_string(),
            hook,
            trace: invocation.trace,
            capability: invocation.capability.as_str().to_string(),
            arguments: invocation.arguments,
            timeout,
            deadline: Instant::now() + timeout,
            cancel: invocation.cancel,
            paths,
            plugin_dir,
            self_bind,
            token,
            limits,
            max_result,
        }
    }
}

/// One prepared hook call owned by whoever runs it. A slot runs it on its own
/// worker thread; a tool-only package hands it to the daemon's bounded blocking
/// pool (#624). The caller's sink runs exactly once — from `run`, from
/// `answer`, or from `Drop` when a task is discarded before it starts.
pub(crate) struct HookTask {
    call: HookCall,
    sink: Option<ReplySink>,
}

impl HookTask {
    pub(crate) fn new(call: HookCall, sink: ReplySink) -> HookTask {
        HookTask {
            call,
            sink: Some(sink),
        }
    }

    /// Run the hook and answer the caller. Called on the worker.
    pub(crate) fn run(mut self) {
        // 任务可能先在服务的 lane 里等。预算从构造时就开始，所以已经过期
        // （或等待期间被取消）的调用直接答复，不 spawn。
        if self.call.cancel.is_cancelled() {
            self.reply(Err(Failure::new(
                Class::Cancelled,
                Retry::Never,
                "the call was cancelled",
            )));
            return;
        }
        let remaining = self.call.deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            self.reply(Err(Failure::new(
                Class::Timeout,
                Retry::After(Duration::from_secs(1)),
                "the hook call timed out before it started",
            )));
            return;
        }
        self.call.timeout = self.call.timeout.min(remaining);
        // The sink is the only way the caller learns the outcome, so a panic in
        // the hook path must still answer instead of dropping it on the floor.
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(&self.call)))
            .unwrap_or_else(|_| Err(implementation("the hook call panicked")));
        self.reply(outcome);
    }

    /// 只替换完成 sink，不运行任何东西。并发 lane 用它观察答复并释放名额。
    pub(crate) fn map_sink(mut self, map: impl FnOnce(ReplySink) -> ReplySink) -> HookTask {
        if let Some(sink) = self.sink.take() {
            self.sink = Some(map(sink));
        }
        self
    }

    /// Answer without running: the host refused the call before it started.
    pub(crate) fn answer(mut self, failure: Failure) {
        self.reply(Err(failure));
    }

    fn reply(&mut self, outcome: Result<Value, Failure>) {
        if let Some(sink) = self.sink.take() {
            sink(outcome.map(Reply::Value));
        }
    }
}

impl Drop for HookTask {
    fn drop(&mut self) {
        self.reply(Err(Failure::new(
            Class::Busy,
            Retry::After(Duration::from_millis(100)),
            "the hook call was dropped before it ran",
        )));
    }
}

/// One in-flight call: it holds the caller's sink and one unit of the in-flight
/// budget. The unit is released *before* the sink runs, so a caller that gets a
/// reply and immediately issues the next call already sees the unit back (#362).
///
/// The sink and the budget live in one owner because they are one ownership:
/// releasing somewhere else produced exactly the two bugs this shape removes — a
/// double release (the budget wrapped, and every later call was refused) and a
/// caller left without any reply. `Drop` is the fallback for a worker that never
/// started.
pub(super) struct Answer {
    sink: Option<ReplySink>,
    inflight: Arc<std::sync::atomic::AtomicUsize>,
    released: bool,
}

impl Answer {
    pub(super) fn new(sink: ReplySink, inflight: Arc<std::sync::atomic::AtomicUsize>) -> Self {
        Answer {
            sink: Some(sink),
            inflight,
            released: false,
        }
    }

    /// Give the unit back exactly once. Never after the sink has run.
    fn release(&mut self) {
        if !self.released {
            self.released = true;
            self.inflight.fetch_sub(1, Ordering::SeqCst);
        }
    }

    pub(super) fn reply(&mut self, outcome: Result<Reply, Failure>) {
        self.release();
        if let Some(sink) = self.sink.take() {
            sink(outcome);
        }
    }
}

impl Drop for Answer {
    fn drop(&mut self) {
        self.reply(Err(Failure::new(
            Class::Busy,
            Retry::After(Duration::from_millis(100)),
            "cannot start a worker for the hook call",
        )));
    }
}

impl Slot {
    /// The hook that answers `capability`, if this service has no channel and
    /// the capability declared one.
    pub(super) fn capability_hook(&self, capability: &str) -> Option<Hook> {
        self.capability_hooks.get(capability).cloned()
    }

    /// Hand one call to a hook worker. The caller's sink runs on that thread,
    /// exactly where the channel path's reply runs.
    pub(super) fn spawn_hook_call(
        &mut self,
        _capability: &str,
        hook: Hook,
        invocation: Invocation,
        timeout: Duration,
        sink: ReplySink,
    ) {
        self.hook_calls.fetch_add(1, Ordering::SeqCst);
        // Both budgets apply: the hook declares how long its own action may
        // take, the caller declares how long it will wait.
        let timeout = timeout.min(Duration::from_millis(hook.timeout_ms));
        let call = HookCall::new(
            &self.id,
            hook,
            invocation,
            timeout,
            self.paths.clone(),
            self.plugin_dir.clone(),
            self.self_bind.clone(),
            self.service_token.clone(),
            self.limits.clone(),
            self.max_result(),
        );
        let mut answer = Answer::new(sink, self.hook_calls.clone());
        let task = HookTask::new(call, Box::new(move |outcome| answer.reply(outcome)));
        // 启动还是排队由 lane 决定：`concurrent: false` 的包轮流跑，其余最多
        // 到共享上限。被拒绝时任务原样退回，计数器和调用方都在这里释放。
        if let Err((_, task)) = self.hook_lane.submit(task) {
            task.answer(Failure::new(
                Class::Busy,
                Retry::After(Duration::from_millis(100)),
                "too many in-flight hook calls",
            ));
        }
    }

    /// How large a result may be: the contract's inline limit is what a `tools/call`
    /// reply carries on both faces; a scripted wire with no contract falls back to
    /// one call frame.
    fn max_result(&self) -> usize {
        self.contract
            .as_ref()
            .map(|contract| contract.limits.max_inline)
            .unwrap_or(crate::wire::message::ipc::CALL_FRAME_MAX)
    }
}

/// Run one hook call on the worker thread.
pub(super) fn run(call: &HookCall) -> Result<Value, Failure> {
    note_start(call);
    let out = Capture::new(&call.id, "call-out", &call.paths).map_err(|error| {
        implementation(format!("cannot create the call's output file: {error}"))
    })?;
    let err = Capture::new(&call.id, "call-err", &call.paths)
        .map_err(|error| implementation(format!("cannot create the call's error file: {error}")))?;
    let out_file = out
        .open()
        .map_err(|error| implementation(format!("cannot open the call's output file: {error}")))?;
    let err_file = err
        .open()
        .map_err(|error| implementation(format!("cannot open the call's error file: {error}")))?;
    let mut command = hook_command(
        &call.id,
        "call",
        &call.hook,
        &call.paths,
        call.plugin_dir.as_deref(),
        call.token.as_deref(),
        call.self_bind.as_deref(),
    );
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::from(out_file))
        .stderr(Stdio::from(err_file));
    let mut child = command
        .spawn()
        .map_err(|error| implementation(format!("cannot start the hook: {error}")))?;
    let _ = crate::platform::host::process::adopt(&child);
    // The arguments go in as one JSON object and then stdin closes: a hook that
    // reads to EOF must not wait for a caller who will never write again.
    if let Some(mut stdin) = child.stdin.take() {
        let body = format!("{}\n", call.arguments);
        if let Err(error) = stdin.write_all(body.as_bytes()) {
            // EPIPE means the read end is gone: the hook already exited, or it
            // closed stdin itself. That is not a failed delivery — the hook's
            // exit status and stdout are the answer, and the wait below still
            // has them (#349). Any other write error is real: kill the child so
            // it cannot linger, and answer with it.
            if error.kind() != std::io::ErrorKind::BrokenPipe {
                crate::platform::host::process::kill_now(&mut child);
                let _ = child.wait();
                return Err(implementation(format!(
                    "cannot send the arguments to the hook: {error}"
                )));
            }
        }
    }
    // No reactor pump here: the hook runs on its own thread, so the slot loop
    // keeps draining plugin stdio while this waits.
    let outcome = hook_proc::wait(
        &mut child,
        call.timeout,
        Some(&call.cancel),
        &mut || {},
        Duration::from_millis(20),
    );
    let (output, overflow) = out.read(call.max_result);
    let (stderr, _) = err.read(8 * 1024);
    log_stderr(call, &stderr);
    match outcome {
        Ok(status) if status.success() => {
            if overflow {
                return Err(Failure::new(
                    Class::FrameTooLarge,
                    Retry::Never,
                    format!(
                        "the hook wrote more than {} bytes; a call result may not exceed the \
                         contract's inline limit",
                        call.max_result
                    ),
                ));
            }
            hook_result(&call.paths, &output)
        }
        Ok(status) => {
            // A hook has one channel for saying why it failed: its stderr (stdout is the
            // result). Carry it into the failure so the caller sees the reason instead of
            // only "exit code 1".
            let stderr_reason = if stderr.trim().is_empty() {
                String::new()
            } else {
                format!(" (stderr: {})", clip(stderr.trim(), 2000))
            };
            Err(implementation(format!(
                "the hook exited {}{}{}",
                status,
                if output.trim().is_empty() {
                    String::new()
                } else {
                    format!(": {}", clip(output.trim(), 160))
                },
                stderr_reason
            )))
        }
        Err(Unfinished::Cancelled) => Err(Failure::new(
            Class::Cancelled,
            Retry::Never,
            "the call was cancelled",
        )),
        Err(Unfinished::TimedOut) => Err(Failure::new(
            Class::Timeout,
            Retry::After(Duration::from_secs(1)),
            format!(
                "the hook call timed out after {}ms",
                call.timeout.as_millis()
            ),
        )),
        Err(Unfinished::Failed(reason)) => Err(implementation(reason)),
    }
}

fn implementation(detail: impl Into<String>) -> Failure {
    Failure::new(Class::ImplementationError, Retry::Never, detail)
}

/// One line in the hook log names the request before the hook runs: the hook's
/// own output is appended after it, so two runs of the same hook no longer run
/// together with nothing in between (#348).
fn note_start(call: &HookCall) {
    let Ok(mut log) = LogWriter::open(
        &call.paths.logs_dir,
        &format!("{}-hooks", call.id),
        &format!("hook:{}", call.id),
        &call.limits,
        log::clock(),
        false,
    ) else {
        return;
    };
    let line = match call.trace.as_deref() {
        Some(trace) => format!("call={} {} start", trace, call.capability),
        None => format!("{} start", call.capability),
    };
    let _ = log.record(Level::Info, &line);
}

/// The hook's stderr belongs in the plugin's hook log, not in the result; stdout
/// is the result and is not logged.
fn log_stderr(call: &HookCall, text: &str) {
    if text.trim().is_empty() {
        return;
    }
    let Ok(mut log) = LogWriter::open(
        &call.paths.logs_dir,
        &format!("{}-hooks", call.id),
        &format!("hook:{}", call.id),
        &call.limits,
        log::clock(),
        false,
    ) else {
        return;
    };
    for line in text.lines().map(str::trim).filter(|line| !line.is_empty()) {
        let _ = log.record(Level::Info, line);
    }
}

/// Turn a hook's stdout into the same result shape the channel path answers.
///
/// A hook prints plain text for an ordinary result; that text is wrapped as one
/// text content part (the shell/PowerShell SDK does the same wrapping on the
/// plugin side). A hook that prints a `$blobPath` object is a blob result: the
/// host imports the file exactly as it does for the channel path, so a
/// dual-mode plugin's one-shot fallback can answer with a `$blob` too.
pub(super) fn hook_result(
    paths: &crate::platform::paths::Paths,
    output: &str,
) -> Result<Value, Failure> {
    let text = output.trim_end_matches(['\r', '\n']);
    if let Ok(mut value) = serde_json::from_str::<Value>(text) {
        if value.get("$blobPath").is_some() {
            crate::platform::storage::materialize_result(paths, &mut value).map_err(|error| {
                implementation(format!(
                    "cannot materialize the hook's blob result: {}",
                    error.detail
                ))
            })?;
            return Ok(value);
        }
    }
    Ok(text_result(output))
}

/// The channel path answers a `tools/call` with the handler's stdout wrapped as
/// one text content part. A hook produces exactly that text, so the shape
/// matches and a page's `invoke()` keeps meaning the same thing on both paths.
fn text_result(output: &str) -> Value {
    let text = output.trim_end_matches(['\r', '\n']);
    serde_json::json!({
        "content": [{ "type": "text", "text": text }],
        "isError": false,
    })
}

fn clip(text: &str, limit: usize) -> String {
    let mut clipped: String = text.chars().take(limit).collect();
    if text.chars().count() > limit {
        clipped.push('…');
    }
    clipped
}
