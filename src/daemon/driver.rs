use std::sync::mpsc::TryRecvError;
use std::time::Instant;

use serde_json::{json, Value};

use crate::face::control;
use crate::kernel::call::CallId;
use crate::kernel::failure::{Problem, ProblemError};
use crate::kernel::projection::Status;
use crate::kernel::schema::{MAX_PROTOCOL, MAX_SCHEMA};
use crate::platform::clock::Clock;
use crate::platform::compat;
use crate::platform::log;
#[cfg(feature = "http")]
use crate::platform::settings;
use crate::server::auth::lan::LanStatus;
use crate::wire::control::channel;
use crate::wire::message::rpc;

use super::job_api::JobCaller;
use super::{blocking, pending, watchdog, Daemon};

mod dispatch;
mod install;
mod lifecycle;

impl Daemon {
    /// 控制台快照：有订阅者且状态可能变了才构建；最多 250ms 一次，避免
    /// 每个事件循环迭代都做一遍投影。发布去重由 hub 负责。
    #[cfg(feature = "http")]
    fn publish_console(&mut self, now: crate::platform::clock::Now, _clock: &Clock) {
        if !self.console.has_subscribers() {
            return;
        }
        if now.mono_ms < self.next_console_at {
            return;
        }
        self.next_console_at = now.mono_ms.saturating_add(250);
        #[cfg(feature = "flow")]
        let snapshot =
            crate::daemon::console_events::snapshot(&self.host, &self.flow, now, &self.config);
        #[cfg(not(feature = "flow"))]
        let snapshot = crate::daemon::console_events::snapshot(&self.host, now, &self.config);
        self.console.publish(snapshot);
    }

    pub(super) fn event_loop(&mut self, clock: &Clock) {
        loop {
            self.drain_completions(clock);
            self.drain_install_bridges(clock);
            self.advance_lifecycles(clock);
            self.watchdog.beat(watchdog::Phase::Drain);
            let disconnected = self.drain(clock);
            let now = clock.now();
            self.watchdog.beat(watchdog::Phase::HostTick);
            self.host.tick(now);
            // #618: a plugin's `svcd.call` was queued by a slot during the
            // pump above; answer it before the loop sleeps again. One more
            // stdio pass carries the reply frame out in this same iteration.
            if self.drain_bridge(clock) {
                self.host.pump(now);
            }
            if self.dispatch_host_events(now) {
                self.host.pump(now);
            }
            if self.host.take_rescan_request() {
                self.begin_reload_internal();
            }
            if self.host.take_rescan_request() {
                self.begin_reload_internal();
            }
            // v4 控制面：worker 的 provider 请求在这里派发。管理调用与
            // CLI/MCP 走同一条控制面路径（`dispatch_control`），每个 run
            // 线程只在自己那边阻塞。
            #[cfg(feature = "flow")]
            {
                let control = self.flow.pump(&mut self.host, &self.blocking, &self.jobs);
                self.dispatch_control(clock, control);
                self.flow.tick(&self.host);
            }
            // 调用作业的执行预算、同步等待窗口、`job_wait` 截止与 TTL 清理。
            // 放在 host.tick 之后：载体自己的超时先答复时，作业仍保留载体的
            // 失败细节；没有答复的由这里补发 Timeout 并把取消令牌交给载体。
            self.jobs.tick();
            #[cfg(feature = "http")]
            self.publish_console(now, clock);
            self.sync_catalog();
            self.shutdown |= crate::platform::host::signal::requested();
            if self.shutdown || disconnected {
                break;
            }
            // Management requests and plugin stdout wake this immediately; the
            // bounded wait is only for shutdown and timer deadlines. A timer
            // that comes due sooner shortens the wait.
            let wait = {
                let host_wait = self.host.next_wait(now);
                #[cfg(feature = "flow")]
                let wait = host_wait
                    // 触发器的下一次开火并入 wait：整秒触发不会被心跳粒度拖后。
                    .min(
                        self.flow
                            .next_wait(now.epoch_secs * 1000 + u64::from(now.epoch_frac_ms)),
                    );
                #[cfg(not(feature = "flow"))]
                let wait = host_wait;
                let wait = match self.jobs.next_wait() {
                    Some(jobs_wait) => wait.min(jobs_wait),
                    None => wait,
                };
                // 有控制台订阅者时，循环至少每 250ms 醒一次，让新订阅者拿到
                // 首份快照、状态变化在合并窗口内发出；没有订阅者时按原定时器。
                #[cfg(feature = "http")]
                let wait = if self.console.has_subscribers() {
                    wait.min(std::time::Duration::from_millis(250))
                } else {
                    wait
                };
                wait
            };
            self.watchdog.beat(watchdog::Phase::Idle);
            self.host.wait_for_work(wait);
        }
        // 还没回包的异步命令：daemon 要退出，先给每个连接一个终止帧，再把
        // 已完成但还没消费的结果清掉（连接已断，结果只用于释放资源）。
        for (call, entry) in self.pending.drain() {
            let response = problem_response(
                entry.id,
                -32000,
                Problem::Internal.error("daemon is shutting down"),
            );
            entry.reply.send(rpc::to_line(&stamp_call(response, call)));
            if let pending::Command::Install(state) = &entry.command {
                super::plugins::cleanup_temp_payload(
                    &self.config.paths,
                    std::path::Path::new(&state.install.path),
                );
            }
        }
        // Unblock install workers still waiting for a post-install action:
        // the event loop is about to stop servicing the bridge.
        for (_, mut session) in std::mem::take(&mut self.install_bridges) {
            let _ = session
                .host
                .replies
                .send(Err(Problem::Internal.error("daemon is shutting down")));
            if let Some(mut runtime) = session.runtime.take() {
                super::install_bridge::cleanup_runtime(&mut self.host, &mut runtime, clock);
            }
        }
        #[cfg(feature = "flow")]
        self.flow.shutdown();
        // 运行中的作业先标 interrupted，再停载体：停止过程中的迟到结果一律丢弃。
        self.jobs.shutdown();
        self.host.stop_all(clock);
        self.blocking.shutdown();
        self.drain_completions(clock);
    }

    /// Handle every queued management request, then report whether the control
    /// channel closed. Blocking requests (start / stop / reload) wait on the
    /// clock, so the drain takes the clock rather than a stale snapshot.
    pub(super) fn drain(&mut self, clock: &Clock) -> bool {
        let closed = loop {
            match self.rx.try_recv() {
                Ok(incoming) => self.handle(clock, incoming),
                Err(TryRecvError::Empty) => break false,
                Err(TryRecvError::Disconnected) => break true,
            }
        };
        #[cfg(feature = "flow")]
        self.pump_control();
        closed
    }

    pub(super) fn handle(&mut self, clock: &Clock, incoming: channel::PendingCall) {
        self.handle_with_job_caller(clock, incoming, None, crate::daemon::permissions::Principal::Operator);
    }

    /// `handle` 的内部版本：flow 注入的 `svcd.job_*` 调用带着 run owner 与节点
    /// 剩余等待预算走同一条解析与分发路径。
    pub(super) fn handle_with_job_caller(
        &mut self,
        clock: &Clock,
        incoming: channel::PendingCall,
        job_caller: Option<JobCaller>,
        principal: crate::daemon::permissions::Principal,
    ) {
        let started = Instant::now();
        // One request, one number, allocated before anything can fail: a
        // malformed frame and an unauthorized method are still this call, and
        // the caller needs a name for whatever went wrong (#343).
        let call = self.allocate_call();
        let request = match rpc::parse(&incoming.line) {
            Ok(request) => request,
            Err(response) => {
                incoming
                    .reply
                    .send(rpc::to_line(&stamp_call(response, call)));
                return;
            }
        };
        let id = request.id.clone();
        let method = request.method.clone();
        if incoming.endpoint == channel::Endpoint::User
            && channel::Endpoint::for_method(&method) == channel::Endpoint::Admin
        {
            let response =
                rpc::err_data(id, -32000, "unauthorized", Problem::Internal.error_data());
            incoming
                .reply
                .send(rpc::to_line(&stamp_call(response, call)));
            return;
        }
        let parsed = match control::parse(request) {
            Ok(parsed) => parsed,
            Err(response) => {
                incoming
                    .reply
                    .send(rpc::to_line(&stamp_call(response, call)));
                return;
            }
        };
        let control::Call { id, command } = parsed;
        // install 分两段（#554）：池里 verify+解包，循环里 commit 与 stop/start。
        let command = match command {
            control::Command::Install(install) => {
                self.begin_install(install, call, id, incoming.reply);
                return;
            }
            control::Command::Start { service } => {
                self.begin_lifecycle(ServiceOp::Start, service, call, id, incoming.reply, clock);
                return;
            }
            control::Command::Stop { service } => {
                self.begin_lifecycle(ServiceOp::Stop, service, call, id, incoming.reply, clock);
                return;
            }
            control::Command::Restart { service } => {
                self.begin_lifecycle(ServiceOp::Restart, service, call, id, incoming.reply, clock);
                return;
            }
            control::Command::Uninstall {
                service,
                purge,
                force,
                allow_core,
            } => {
                self.begin_uninstall(
                    service,
                    purge,
                    force,
                    allow_core,
                    call,
                    id,
                    incoming.reply,
                    clock,
                );
                return;
            }
            control::Command::Reload => {
                self.begin_reload(call, id, incoming.reply);
                return;
            }
            control::Command::Job(job) => {
                self.handle_job_command(
                    clock,
                    call,
                    id,
                    job,
                    job_caller.unwrap_or_else(JobCaller::operator),
                    incoming.reply,
                );
                return;
            }
            control::Command::UiJob { scope, command } => {
                self.handle_job_command(
                    clock,
                    call,
                    id,
                    command,
                    JobCaller::ui(scope),
                    incoming.reply,
                );
                return;
            }
            other => other,
        };
        // 纯 I/O 命令整体搬进宿主阻塞池（#551）：日志 tail、配置读写、
        // verify/bundle/export 不需要 Supervisor/Engine，worker 跑完直接回包。
        let command = match blocking::Job::from_command(
            command,
            self.config.clone(),
            self.host_events.clone(),
        ) {
            Ok(job) => {
                let work = blocking::Work {
                    job,
                    reply: incoming.reply,
                    call,
                    id,
                };
                match self.blocking.submit(blocking::HostTask::Reply(work)) {
                    Ok(()) => {}
                    Err((busy, task)) => {
                        // The only task submitted here is a Reply, so the pool
                        // hands the same Work back and the reply is still ours.
                        let blocking::HostTask::Reply(work) = task else {
                            unreachable!("only Reply tasks are submitted here")
                        };
                        let response = blocking::busy_response(busy, work.id);
                        work.reply
                            .send(rpc::to_line(&stamp_call(response, work.call)));
                    }
                }
                return;
            }
            Err(command) => command,
        };
        match command {
            control::Command::ToolCall(tool) => {
                self.handle_tool_call(clock, call, id, tool, incoming.reply)
            }
            command => {
                let response = self.dispatch(clock, call, id, command, &principal);
                incoming
                    .reply
                    .send(rpc::to_line(&stamp_call(response, call)));
            }
        }
        self.sync_catalog();
        log::note_slow(&format!("request {} call={}", method, call), started);
    }

    /// 池完成的结果回到循环，推进 pending 的下一段；超时的先回 timeout。
    pub(super) fn drain_completions(&mut self, clock: &Clock) {
        for (call, entry) in self.pending.expire(Instant::now()) {
            let code = pending::Command::error_code(&entry.command);
            if let pending::Command::Install(state) = &entry.command {
                warn!(
                    "call={} install failed: install timed out waiting for the host pool ({})",
                    call, state.install.path
                );
            }
            let response = problem_response(
                entry.id,
                code,
                Problem::Timeout.error("command timed out waiting for the host pool"),
            );
            entry.reply.send(rpc::to_line(&stamp_call(response, call)));
            if let pending::Command::Install(state) = &entry.command {
                if let Some(mut session) = self.install_bridges.remove(&call) {
                    self.cleanup_install_bridge(&mut session, clock);
                }
                super::plugins::cleanup_temp_payload(
                    &self.config.paths,
                    std::path::Path::new(&state.install.path),
                );
            }
        }
        while let Some(completion) = self.pending.try_completion() {
            match completion {
                pending::Completion::InstallVerified { call, outcome } => {
                    self.advance_install_verified(call, outcome, clock);
                }
                pending::Completion::InstallCommitted { call, outcome } => {
                    self.advance_install_committed(call, outcome, clock);
                }
                pending::Completion::UninstallRemoved { call, outcome } => {
                    self.advance_uninstall_removed(call, outcome);
                }
            }
        }
    }
}

/// One lifecycle verb a service id can take.
#[derive(Clone, Copy)]
pub(in crate::daemon) enum ServiceOp {
    Start,
    Stop,
    Restart,
}

pub(super) fn status_response(
    id: Option<Value>,
    error_code: i32,
    result: Result<Status, ProblemError>,
) -> rpc::Response {
    match result {
        Ok(status) => match serde_json::to_value(status) {
            Ok(value) => rpc::ok(id, value),
            Err(error) => rpc::err_data(
                id,
                -32603,
                &error.to_string(),
                Problem::Internal.error_data(),
            ),
        },
        Err(error) => problem_response(id, error_code, error),
    }
}

/// One management error -> one JSON-RPC frame. Funnelling every dispatch arm
/// through here keeps the `data.kind` and the code together.
pub(super) fn problem_response(id: Option<Value>, code: i32, error: ProblemError) -> rpc::Response {
    let mut data = error.problem.error_data();
    if let Some(custom) = &error.code {
        data["code"] = json!(custom);
    }
    if let Some(path) = &error.path {
        data["path"] = json!(path);
    }
    rpc::err_data(id, code, error.detail(), data)
}

/// Put the request's call number into the structured error payload.
///
/// Only errors carry it: a successful response has no request metadata, and
/// the number exists to name a failure in the log (`call=7`). The category
/// (`kind`) stays exactly where it was, so a reader that only knows the old
/// shape keeps working.
pub(super) fn stamp_call(mut response: rpc::Response, call: CallId) -> rpc::Response {
    let Some(error) = response.error.as_mut() else {
        return response;
    };
    let data = error.data.get_or_insert_with(|| json!({}));
    if let Value::Object(map) = data {
        map.insert("call".to_string(), json!(call));
    }
    response
}

pub(super) fn status_json(status: Status) -> Value {
    serde_json::to_value(status).unwrap_or(Value::Null)
}

pub(super) fn auth_json(status: &LanStatus) -> Value {
    json!({
        "bind": status.bind.to_string(),
        "requestedBind": status.requested_bind.to_string(),
        "authRequired": status.require_auth,
        "passwordSet": status.password_set,
    })
}
