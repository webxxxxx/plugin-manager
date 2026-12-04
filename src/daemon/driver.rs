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

use super::{blocking, pending, watchdog, Daemon};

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
            crate::daemon::console_events::snapshot(&self.host, &self.engine, now, &self.config);
        #[cfg(not(feature = "flow"))]
        let snapshot = crate::daemon::console_events::snapshot(&self.host, now, &self.config);
        self.console.publish(snapshot);
    }

    pub(super) fn event_loop(&mut self, clock: &Clock) {
        loop {
            self.drain_completions(clock);
            self.advance_lifecycles(clock);
            self.watchdog.beat(watchdog::Phase::Drain);
            let disconnected = self.drain(clock);
            let now = clock.now();
            self.watchdog.beat(watchdog::Phase::HostTick);
            self.host.tick(now, clock);
            if self.host.take_rescan_request() {
                self.begin_reload_internal();
            }
            // The engine runs after the supervisor pump so step completions
            // fired by that pump are already in its queue. Step calls go back
            // through the supervisor, never around it.
            #[cfg(feature = "flow")]
            {
                self.watchdog.beat(watchdog::Phase::FlowSync);
                let started = Instant::now();
                // Reconcile flow definitions first (boot/reload/rescan), then
                // let the engine fire the triggers that are now due.
                crate::supervise::ops::flow::sync(&mut self.host, &mut self.engine, clock);
                log::note_slow("flow sync", started);
                self.watchdog.beat(watchdog::Phase::EngineTick);
                let started = Instant::now();
                let mut calls = super::flow::HostCalls {
                    host: &mut self.host,
                    paths: &self.config.paths,
                };
                self.engine.tick(now, clock, &mut calls);
                log::note_slow("engine tick", started);
            }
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
                let wait = host_wait.min(self.engine.next_wait(now));
                #[cfg(not(feature = "flow"))]
                let wait = host_wait;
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
        #[cfg(feature = "flow")]
        self.engine.shutdown(clock);
        self.host.stop_all(clock);
        self.blocking.shutdown();
        self.drain_completions(clock);
    }

    /// Handle every queued management request, then report whether the control
    /// channel closed. Blocking requests (start / stop / reload) wait on the
    /// clock, so the drain takes the clock rather than a stale snapshot.
    pub(super) fn drain(&mut self, clock: &Clock) -> bool {
        loop {
            match self.rx.try_recv() {
                Ok(incoming) => self.handle(clock, incoming),
                Err(TryRecvError::Empty) => return false,
                Err(TryRecvError::Disconnected) => return true,
            }
        }
    }

    pub(super) fn handle(&mut self, clock: &Clock, incoming: channel::PendingCall) {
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
            } => {
                self.begin_uninstall(service, purge, force, call, id, incoming.reply, clock);
                return;
            }
            control::Command::Reload => {
                self.begin_reload(call, id, incoming.reply);
                return;
            }
            #[cfg(feature = "flow")]
            control::Command::FlowUpsert { definition } => {
                self.begin_flow_upsert(definition, call, id, incoming.reply);
                return;
            }
            #[cfg(feature = "flow")]
            control::Command::FlowDelete { id: flow, force } => {
                self.begin_flow_delete(flow, force, call, id, incoming.reply, clock);
                return;
            }
            other => other,
        };
        // 纯 I/O 命令整体搬进宿主阻塞池（#551）：日志 tail、配置读写、
        // verify/bundle/export 不需要 Supervisor/Engine，worker 跑完直接回包。
        let command = match blocking::Job::from_command(command, self.config.clone()) {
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
                let response = self.dispatch(clock, call, id, command);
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

    /// 状态类命令每轮推进一步：只查状态机，不 sleep。
    pub(super) fn advance_lifecycles(&mut self, clock: &Clock) {
        for call in self.pending.lifecycle_calls() {
            let Some(mut entry) = self.pending.remove(call) else {
                continue;
            };
            if let pending::Command::Uninstall(state) = &mut entry.command {
                let mut submit = false;
                let mut failure = None;
                match &mut state.phase {
                    pending::UninstallPhase::Stopping(plan) => {
                        match self.host.stop_service_advance(plan, clock) {
                            Ok(Some(_)) => {
                                state.phase = pending::UninstallPhase::Removing;
                                submit = true;
                            }
                            Ok(None) => {}
                            Err(error) => failure = Some(error),
                        }
                    }
                    pending::UninstallPhase::Removing => {}
                }
                if let Some(error) = failure {
                    let response = problem_response(entry.id, -32007, error);
                    entry.reply.send(rpc::to_line(&stamp_call(response, call)));
                } else if submit {
                    self.submit_uninstall(call, entry);
                } else {
                    self.pending.insert(call, entry);
                }
                continue;
            }
            if let pending::Command::Reload(state) = &mut entry.command {
                match self.advance_reload_state(state, clock) {
                    Some(value) => {
                        let response = rpc::ok(entry.id, value);
                        entry.reply.send(rpc::to_line(&stamp_call(response, call)));
                    }
                    None => self.pending.insert(call, entry),
                }
                continue;
            }
            if let pending::Command::InstallStart { id, plan, fallback } = &mut entry.command {
                let mut response = None;
                match self.host.start_service_advance(plan, clock) {
                    Ok(Some(_)) => {
                        let status = self
                            .host
                            .status_for_id(id, clock.now())
                            .unwrap_or_else(|| fallback.clone());
                        response = Some(rpc::ok(entry.id.clone(), status_json(status)));
                    }
                    Ok(None) => {}
                    Err(error) => {
                        warn!(
                            "call={} plugin {}: installed, but could not start it again: {}",
                            call,
                            id,
                            error.detail()
                        );
                        response = Some(rpc::ok(entry.id.clone(), status_json(fallback.clone())));
                    }
                }
                match response {
                    Some(response) => {
                        entry.reply.send(rpc::to_line(&stamp_call(response, call)));
                    }
                    None => self.pending.insert(call, entry),
                }
                continue;
            }
            #[cfg(feature = "flow")]
            if let pending::Command::FlowUpsert(flow) = &mut entry.command {
                let mut response = None;
                let mut keep = false;
                match &mut flow.phase {
                    pending::FlowPhase::UpsertReload(reload, prepared) => {
                        match self.advance_reload_state(reload, clock) {
                            None => keep = true,
                            Some(_) => match crate::supervise::ops::flow_admin::accept_upsert(
                                &self.host,
                                &prepared.applied.id,
                            ) {
                                Ok(()) => {
                                    response = Some(rpc::ok(
                                        entry.id.clone(),
                                        json!({
                                            "id": prepared.applied.id,
                                            "replaced": prepared.applied.replaced,
                                            "path": prepared.applied.path,
                                        }),
                                    ));
                                }
                                Err(error) => {
                                    crate::supervise::ops::flow_admin::restore_upsert(prepared);
                                    match self.host.reload_begin() {
                                        Ok(plan) => {
                                            flow.phase = pending::FlowPhase::UpsertRollback(
                                                pending::PendingReload::from_plan(plan),
                                                error,
                                            );
                                            keep = true;
                                        }
                                        Err(reload_error) => {
                                            log::record(
                                                log::Level::Error,
                                                &format!(
                                                    "flow.upsert: rollback reload failed: {}",
                                                    reload_error.detail()
                                                ),
                                            );
                                            response = Some(problem_response(
                                                entry.id.clone(),
                                                -32023,
                                                error,
                                            ));
                                        }
                                    }
                                }
                            },
                        }
                    }
                    pending::FlowPhase::UpsertRollback(reload, error) => {
                        match self.advance_reload_state(reload, clock) {
                            None => keep = true,
                            Some(_) => {
                                let error = std::mem::replace(
                                    error,
                                    Problem::Internal.error("flow rollback finished"),
                                );
                                response = Some(problem_response(entry.id.clone(), -32023, error));
                            }
                        }
                    }
                    pending::FlowPhase::DeleteReload(_) => {}
                }
                match response {
                    Some(response) => {
                        entry.reply.send(rpc::to_line(&stamp_call(response, call)));
                    }
                    None => {
                        if keep {
                            self.pending.insert(call, entry);
                        }
                    }
                }
                continue;
            }
            #[cfg(feature = "flow")]
            if let pending::Command::FlowDelete(flow) = &mut entry.command {
                let mut response = None;
                let mut keep = false;
                if let pending::FlowPhase::DeleteReload(reload) = &mut flow.phase {
                    match self.advance_reload_state(reload, clock) {
                        None => keep = true,
                        Some(_) => {
                            response = Some(rpc::ok(
                                entry.id.clone(),
                                json!({ "id": flow.id, "deleted": true }),
                            ));
                        }
                    }
                }
                match response {
                    Some(response) => {
                        entry.reply.send(rpc::to_line(&stamp_call(response, call)));
                    }
                    None => {
                        if keep {
                            self.pending.insert(call, entry);
                        }
                    }
                }
                continue;
            }
            let code = pending::Command::error_code(&entry.command);
            let outcome: Option<Result<Status, ProblemError>> = match &mut entry.command {
                pending::Command::Start { plan } => {
                    match self.host.start_service_advance(plan, clock) {
                        Ok(Some(status)) => Some(Ok(status)),
                        Ok(None) => None,
                        Err(error) => Some(Err(error)),
                    }
                }
                pending::Command::Stop { plan } => {
                    match self.host.stop_service_advance(plan, clock) {
                        Ok(Some(status)) => Some(Ok(status)),
                        Ok(None) => None,
                        Err(error) => Some(Err(error)),
                    }
                }
                pending::Command::Restart { service, phase } => match phase {
                    pending::RestartPhase::Stopping(plan) => {
                        match self.host.stop_service_advance(plan, clock) {
                            Ok(Some(_)) => match self.host.start_service_begin(service, clock) {
                                Ok(plan) => {
                                    *phase = pending::RestartPhase::Starting(plan);
                                    None
                                }
                                Err(error) => Some(Err(error)),
                            },
                            Ok(None) => None,
                            Err(error) => Some(Err(error)),
                        }
                    }
                    pending::RestartPhase::Starting(plan) => {
                        match self.host.start_service_advance(plan, clock) {
                            Ok(Some(status)) => Some(Ok(status)),
                            Ok(None) => None,
                            Err(error) => Some(Err(error)),
                        }
                    }
                },
                pending::Command::Install(_) => None,
                // Uninstall is fully handled above and continued; this arm
                // only keeps the match exhaustive.
                pending::Command::Uninstall(_) => None,
                // Reload is fully handled above and continued; this arm only
                // keeps the match exhaustive.
                pending::Command::Reload(_) => None,
                pending::Command::InstallStart { .. } => None,
                #[cfg(feature = "flow")]
                pending::Command::FlowUpsert(_) => None,
                #[cfg(feature = "flow")]
                pending::Command::FlowDelete(_) => None,
            };
            match outcome {
                Some(Ok(status)) => {
                    let response = rpc::ok(entry.id, status_json(status));
                    entry.reply.send(rpc::to_line(&stamp_call(response, call)));
                }
                Some(Err(error)) => {
                    let response = problem_response(entry.id, code, error);
                    entry.reply.send(rpc::to_line(&stamp_call(response, call)));
                }
                None => self.pending.insert(call, entry),
            }
        }
    }

    fn advance_reload_state(
        &mut self,
        state: &mut pending::PendingReload,
        clock: &Clock,
    ) -> Option<Value> {
        let mut done = None;
        loop {
            if let Some(plan) = state.stop.as_mut() {
                match self.host.stop_service_advance(plan, clock) {
                    Ok(Some(_)) => {
                        let id = plan.id.clone();
                        state.stop = None;
                        self.host.reload_remove(&id);
                        state.removed.push(id);
                        continue;
                    }
                    Ok(None) => break,
                    Err(error) => {
                        log::record(
                            log::Level::Error,
                            &format!("reload: stop failed: {}", error.detail()),
                        );
                        let id = plan.id.clone();
                        state.stop = None;
                        self.host.reload_remove(&id);
                        state.removed.push(id);
                        continue;
                    }
                }
            }
            if let Some(id) = state.stops.first().cloned() {
                state.stops.remove(0);
                match self.host.stop_service_begin(&id, clock) {
                    Ok(plan) => state.stop = Some(plan),
                    Err(error) => {
                        log::record(
                            log::Level::Error,
                            &format!("reload: cannot stop {}: {}", id, error.detail()),
                        );
                        self.host.reload_remove(&id);
                        state.removed.push(id);
                    }
                }
                continue;
            }
            if !state.applied {
                let desired = std::mem::take(&mut state.desired);
                let (added, updated) = self.host.apply_definitions(desired);
                state.added = added;
                state.updated = updated;
                state.starts = state
                    .added
                    .iter()
                    .filter(|id| {
                        self.host
                            .registry
                            .get(*id)
                            .map(|service| service.enabled)
                            .unwrap_or(false)
                    })
                    .cloned()
                    .collect();
                state.applied = true;
                continue;
            }
            if let Some(plan) = state.start.as_mut() {
                match self.host.start_service_advance(plan, clock) {
                    Ok(Some(_)) => {
                        state.start = None;
                        continue;
                    }
                    Ok(None) => break,
                    Err(error) => {
                        log::record(
                            log::Level::Error,
                            &format!("reload: start failed: {}", error.detail()),
                        );
                        state.start = None;
                        continue;
                    }
                }
            }
            if let Some(id) = state.starts.first().cloned() {
                state.starts.remove(0);
                match self.host.start_service_begin(&id, clock) {
                    Ok(plan) => state.start = Some(plan),
                    Err(error) => log::record(
                        log::Level::Error,
                        &format!("reload: cannot start {}: {}", id, error.detail()),
                    ),
                }
                continue;
            }
            self.host.sweep_runtime_records();
            self.bump_catalog();
            #[cfg(feature = "flow")]
            crate::supervise::ops::flow::sync(&mut self.host, &mut self.engine, clock);
            done = Some(json!({
                "added": state.added.clone(),
                "removed": state.removed.clone(),
                "updated": state.updated.clone(),
            }));
            break;
        }
        done
    }

    /// verify 完成：核心 id 检查、必要时停旧版本，然后把落盘交给池第二段。
    fn advance_install_verified(
        &mut self,
        call: CallId,
        outcome: Result<pending::VerifiedInstall, ProblemError>,
        clock: &Clock,
    ) {
        let Some(mut entry) = self.pending.remove(call) else {
            return;
        };
        let pending::Command::Install(mut state) = entry.command else {
            self.pending.insert(call, entry);
            return;
        };
        let verified = match outcome {
            Ok(verified) => verified,
            Err(error) => {
                warn!("call={} install failed: {}", call, error.detail());
                let response = problem_response(entry.id, -32006, error);
                entry.reply.send(rpc::to_line(&stamp_call(response, call)));
                super::plugins::cleanup_temp_payload(
                    &self.config.paths,
                    std::path::Path::new(&state.install.path),
                );
                return;
            }
        };
        let id = verified.package.manifest.id().to_string();
        let version = verified.package.manifest.version.clone();
        let name = verified.package.manifest.name.clone();
        let signature_verified = verified.signature_verified;
        if let Err(error) = self.reject_core_service(&id, Some(&name)) {
            warn!("call={} install failed: {}", call, error.detail());
            let response = problem_response(entry.id, -32006, error);
            entry.reply.send(rpc::to_line(&stamp_call(response, call)));
            super::plugins::cleanup_temp_payload(
                &self.config.paths,
                std::path::Path::new(&state.install.path),
            );
            return;
        }
        // 包已经校验进内存，临时副本的使命结束（#286/#432）。
        super::plugins::cleanup_temp_payload(
            &self.config.paths,
            std::path::Path::new(&state.install.path),
        );
        let was_running = self.host.is_running(&id);
        if was_running && state.install.strategy == crate::manage::Strategy::Replace {
            if let Err(error) = self.host.stop_service(&id, clock) {
                warn!("call={} install failed: {}", call, error.detail());
                let response = problem_response(entry.id, -32006, error);
                entry.reply.send(rpc::to_line(&stamp_call(response, call)));
                return;
            }
        }
        let still_running = self.host.is_running(&id);
        let task = blocking::HostTask::InstallCommit {
            call,
            config: self.config.clone(),
            install: state.install.clone(),
            verified,
            still_running,
        };
        match self.blocking.submit(task) {
            Ok(()) => {
                state.commit = Some(pending::InstallCommit {
                    version,
                    was_running,
                    still_running,
                    signature_verified,
                });
                entry.command = pending::Command::Install(state);
                self.pending.insert(call, entry);
            }
            Err((busy, _)) => {
                let response = blocking::busy_response(busy, entry.id);
                entry.reply.send(rpc::to_line(&stamp_call(response, call)));
            }
        }
    }

    /// 落盘完成：起服务、回包。Service 已经在注册表里，错误只剩 start 本身。
    fn advance_install_committed(
        &mut self,
        call: CallId,
        outcome: Result<crate::kernel::registry::Service, ProblemError>,
        clock: &Clock,
    ) {
        let Some(mut entry) = self.pending.remove(call) else {
            return;
        };
        let pending::Command::Install(state) = entry.command else {
            self.pending.insert(call, entry);
            return;
        };
        let response = match (outcome, state.commit.as_ref()) {
            (Ok(service), Some(commit)) => {
                let id = service.id.as_str().to_string();
                match self.finish_install_begin(
                    call,
                    &id,
                    &commit.version,
                    commit.signature_verified,
                    service,
                    commit.still_running,
                    commit.was_running,
                    clock,
                ) {
                    Ok((status, Some(plan))) => {
                        entry.command = pending::Command::InstallStart {
                            id,
                            plan,
                            fallback: status,
                        };
                        self.pending.insert(call, entry);
                        return;
                    }
                    Ok((status, None)) => rpc::ok(entry.id, status_json(status)),
                    Err(error) => {
                        warn!("call={} install failed: {}", call, error.detail());
                        problem_response(entry.id, -32006, error)
                    }
                }
            }
            (Ok(_), None) => problem_response(
                entry.id,
                -32000,
                Problem::Internal.error("install commit completed without its state"),
            ),
            (Err(error), _) => {
                warn!("call={} install failed: {}", call, error.detail());
                problem_response(entry.id, -32006, error)
            }
        };
        super::plugins::cleanup_temp_payload(
            &self.config.paths,
            std::path::Path::new(&state.install.path),
        );
        entry.reply.send(rpc::to_line(&stamp_call(response, call)));
    }

    fn advance_uninstall_removed(&mut self, call: CallId, outcome: Result<(), ProblemError>) {
        let Some(entry) = self.pending.remove(call) else {
            return;
        };
        let pending::Command::Uninstall(state) = entry.command else {
            self.pending.insert(call, entry);
            return;
        };
        let response = match outcome {
            Ok(()) => {
                self.host.forget(&state.id);
                self.bump_catalog();
                if state.purge {
                    crate::manage::remove_logs(&self.config.paths, &state.id);
                    #[cfg(feature = "http")]
                    self.bus.forget(&state.id);
                }
                log::record(
                    log::Level::Info,
                    &format!("plugin {} uninstalled", state.id),
                );
                rpc::ok(entry.id, json!({ "ok": true }))
            }
            Err(error) => problem_response(entry.id, -32007, error),
        };
        entry.reply.send(rpc::to_line(&stamp_call(response, call)));
    }

    /// 把 uninstall 的 hooks + 删树交给宿主池。
    fn submit_uninstall(&mut self, call: CallId, mut entry: pending::PendingEntry) {
        let pending::Command::Uninstall(state) = &mut entry.command else {
            self.pending.insert(call, entry);
            return;
        };
        let task = blocking::HostTask::UninstallRemove {
            call,
            config: self.config.clone(),
            id: state.id.clone(),
            purge: state.purge,
            force: state.force,
        };
        match self.blocking.submit(task) {
            Ok(()) => self.pending.insert(call, entry),
            Err((busy, _)) => {
                let response = blocking::busy_response(busy, entry.id);
                entry.reply.send(rpc::to_line(&stamp_call(response, call)));
            }
        }
    }

    /// uninstall 的入口：先停（若在跑），再把 hooks + 删树交给池。
    fn begin_uninstall(
        &mut self,
        service: String,
        purge: bool,
        force: bool,
        call: CallId,
        id: Option<Value>,
        reply: channel::Reply,
        clock: &Clock,
    ) {
        if let Some(kind) = self.host.registry.get(&service).map(|entry| entry.kind) {
            if kind != crate::kernel::registry::Kind::Plugin {
                let response = problem_response(
                    id,
                    -32007,
                    Problem::NotAPlugin.error(format!("not a plugin: {}", service)),
                );
                reply.send(rpc::to_line(&stamp_call(response, call)));
                return;
            }
        }
        let phase = if self.host.is_running(&service) {
            match self.host.stop_service_begin(&service, clock) {
                Ok(plan) => pending::UninstallPhase::Stopping(plan),
                Err(error) => {
                    let response = problem_response(id, -32007, error);
                    reply.send(rpc::to_line(&stamp_call(response, call)));
                    return;
                }
            }
        } else {
            pending::UninstallPhase::Removing
        };
        let submit_now = matches!(phase, pending::UninstallPhase::Removing);
        let entry = pending::PendingEntry {
            reply,
            id,
            deadline: Instant::now() + pending::INSTALL_DEADLINE,
            command: pending::Command::Uninstall(pending::PendingUninstall {
                id: service,
                purge,
                force,
                phase,
            }),
        };
        if submit_now {
            self.submit_uninstall(call, entry);
        } else {
            self.pending.insert(call, entry);
        }
    }

    /// reload 的入口：扫描在循环上做（不等待进程），停/启由 advance 推进。
    fn begin_reload(&mut self, call: CallId, id: Option<Value>, reply: channel::Reply) {
        match self.host.reload_begin() {
            Ok(plan) => self.pending.insert(
                call,
                pending::PendingEntry {
                    reply,
                    id,
                    deadline: Instant::now() + pending::INSTALL_DEADLINE,
                    command: pending::Command::Reload(pending::PendingReload {
                        desired: plan.desired,
                        stops: plan.stops,
                        stop: None,
                        removed: plan.removed,
                        starts: Vec::new(),
                        start: None,
                        added: Vec::new(),
                        updated: Vec::new(),
                        applied: false,
                    }),
                },
            ),
            Err(error) => {
                let response = problem_response(id, -32009, error);
                reply.send(rpc::to_line(&stamp_call(response, call)));
            }
        }
    }

    /// periodic rescan：没有客户端回包，用一条丢弃的 reply 复用同一条 reload 状态机。
    fn begin_reload_internal(&mut self) {
        let call = CallId::from_raw(u64::MAX);
        if self.pending.contains(call) {
            return;
        }
        let (sender, _receiver) = std::sync::mpsc::channel();
        self.begin_reload(call, None, channel::Reply::plain(sender));
    }

    #[cfg(feature = "flow")]
    fn begin_flow_upsert(
        &mut self,
        definition: Value,
        call: CallId,
        id: Option<Value>,
        reply: channel::Reply,
    ) {
        let prepared =
            match crate::supervise::ops::flow_admin::prepare_upsert(&self.host, &definition) {
                Ok(prepared) => prepared,
                Err(error) => {
                    let response = problem_response(id, -32023, error);
                    reply.send(rpc::to_line(&stamp_call(response, call)));
                    return;
                }
            };
        match self.host.reload_begin() {
            Ok(plan) => {
                let flow = prepared.applied.id.clone();
                self.pending.insert(
                    call,
                    pending::PendingEntry {
                        reply,
                        id,
                        deadline: Instant::now() + pending::INSTALL_DEADLINE,
                        command: pending::Command::FlowUpsert(pending::PendingFlow {
                            id: flow,
                            phase: pending::FlowPhase::UpsertReload(
                                pending::PendingReload::from_plan(plan),
                                prepared,
                            ),
                        }),
                    },
                );
            }
            Err(error) => {
                crate::supervise::ops::flow_admin::restore_upsert(&prepared);
                let response = problem_response(id, -32023, error);
                reply.send(rpc::to_line(&stamp_call(response, call)));
            }
        }
    }

    #[cfg(feature = "flow")]
    fn begin_flow_delete(
        &mut self,
        flow: String,
        force: bool,
        call: CallId,
        id: Option<Value>,
        reply: channel::Reply,
        clock: &Clock,
    ) {
        match crate::supervise::ops::flow_admin::prepare_delete(
            &mut self.host,
            &mut self.engine,
            clock,
            &flow,
            force,
        ) {
            Ok(_) => match self.host.reload_begin() {
                Ok(plan) => self.pending.insert(
                    call,
                    pending::PendingEntry {
                        reply,
                        id,
                        deadline: Instant::now() + pending::INSTALL_DEADLINE,
                        command: pending::Command::FlowDelete(pending::PendingFlow {
                            id: flow,
                            phase: pending::FlowPhase::DeleteReload(
                                pending::PendingReload::from_plan(plan),
                            ),
                        }),
                    },
                ),
                Err(error) => {
                    let response = problem_response(id, -32023, error);
                    reply.send(rpc::to_line(&stamp_call(response, call)));
                }
            },
            Err(error) => {
                let response = problem_response(id, -32023, error);
                reply.send(rpc::to_line(&stamp_call(response, call)));
            }
        }
    }

    /// install 的第一段：登记 pending，把 verify 交给宿主池。
    fn begin_install(
        &mut self,
        install: control::Install,
        call: CallId,
        id: Option<Value>,
        reply: channel::Reply,
    ) {
        let source = install.path.clone();
        let task = blocking::HostTask::InstallVerify {
            call,
            config: self.config.clone(),
            install: install.clone(),
        };
        match self.blocking.submit(task) {
            Ok(()) => self.pending.insert(
                call,
                pending::PendingEntry {
                    reply,
                    id,
                    deadline: Instant::now() + pending::INSTALL_DEADLINE,
                    command: pending::Command::Install(pending::PendingInstall {
                        install,
                        commit: None,
                    }),
                },
            ),
            Err((busy, _)) => {
                let response = blocking::busy_response(busy, id);
                reply.send(rpc::to_line(&stamp_call(response, call)));
                super::plugins::cleanup_temp_payload(
                    &self.config.paths,
                    std::path::Path::new(&source),
                );
            }
        }
    }

    /// start/stop/restart 的入口：flow 仍同步（它们不等待 slot），其余登记
    /// pending，由 `advance_lifecycles` 在后续轮次推进。
    fn begin_lifecycle(
        &mut self,
        op: ServiceOp,
        service: String,
        call: CallId,
        id: Option<Value>,
        reply: channel::Reply,
        clock: &Clock,
    ) {
        #[cfg(feature = "flow")]
        if crate::supervise::ops::flow::is_flow(&self.host, &service) {
            use crate::supervise::ops::flow;
            let (host, engine) = (&mut self.host, &mut self.engine);
            let result = match op {
                ServiceOp::Start => flow::start(host, engine, &service, clock),
                ServiceOp::Stop => flow::stop(host, engine, &service, clock),
                ServiceOp::Restart => flow::restart(host, engine, &service, clock),
            };
            let code = match op {
                ServiceOp::Start => -32003,
                ServiceOp::Stop => -32004,
                ServiceOp::Restart => -32010,
            };
            let response = match result {
                Ok(status) => rpc::ok(id, status_json(status)),
                Err(error) => problem_response(id, code, error),
            };
            reply.send(rpc::to_line(&stamp_call(response, call)));
            return;
        }
        let command = match op {
            ServiceOp::Start => match self.host.start_service_begin(&service, clock) {
                Ok(plan) => pending::Command::Start { plan },
                Err(error) => {
                    let response = problem_response(id, -32003, error);
                    reply.send(rpc::to_line(&stamp_call(response, call)));
                    return;
                }
            },
            ServiceOp::Stop => match self.host.stop_service_begin(&service, clock) {
                Ok(plan) => pending::Command::Stop { plan },
                Err(error) => {
                    let response = problem_response(id, -32004, error);
                    reply.send(rpc::to_line(&stamp_call(response, call)));
                    return;
                }
            },
            ServiceOp::Restart => match self.host.stop_service_begin(&service, clock) {
                Ok(plan) => pending::Command::Restart {
                    service,
                    phase: pending::RestartPhase::Stopping(plan),
                },
                Err(error) => {
                    let response = problem_response(id, -32010, error);
                    reply.send(rpc::to_line(&stamp_call(response, call)));
                    return;
                }
            },
        };
        self.pending.insert(
            call,
            pending::PendingEntry {
                reply,
                id,
                deadline: Instant::now() + pending::INSTALL_DEADLINE,
                command,
            },
        );
    }

    pub(super) fn dispatch(
        &mut self,
        clock: &Clock,
        call: CallId,
        id: Option<Value>,
        command: control::Command,
    ) -> rpc::Response {
        let now = clock.now();
        match command {
            control::Command::Ping => rpc::ok(id, json!({"ok": true})),
            control::Command::Compat => rpc::ok(
                id,
                serde_json::to_value(compat::detect(&self.config.paths, MAX_SCHEMA, MAX_PROTOCOL))
                    .unwrap_or(Value::Null),
            ),
            control::Command::Shutdown => {
                self.shutdown = true;
                rpc::ok(id, json!({"ok": true}))
            }
            control::Command::ToolsPage { cursor, limit } => {
                match self.tools_page(cursor.as_deref(), limit, now) {
                    Ok(value) => rpc::ok(id, value),
                    Err(error) => problem_response(id, -32602, error),
                }
            }
            control::Command::Version => rpc::ok(id, json!({ "version": self.catalog.version() })),
            control::Command::List => {
                let mut statuses = self.host.statuses(now);
                #[cfg(feature = "flow")]
                for status in &mut statuses {
                    crate::supervise::ops::flow::overlay(&self.engine, status, now);
                }
                rpc::ok(id, json!({"services": statuses}))
            }
            control::Command::Status { service, probe } => {
                match self.host.status_for_id(&service, now) {
                    Some(mut status) => {
                        if probe {
                            self.host.probe_status(&service, &mut status);
                        }
                        #[cfg(feature = "flow")]
                        crate::supervise::ops::flow::overlay(&self.engine, &mut status, now);
                        rpc::ok(id, status_json(status))
                    }
                    None => rpc::err_data(
                        id,
                        -32001,
                        &format!("unknown service: {}", service),
                        Problem::UnknownService.error_data(),
                    ),
                }
            }
            control::Command::Start { service } => status_response(
                id,
                -32003,
                self.service_action(ServiceOp::Start, &service, clock),
            ),
            control::Command::Stop { service } => status_response(
                id,
                -32004,
                self.service_action(ServiceOp::Stop, &service, clock),
            ),
            control::Command::Restart { service } => status_response(
                id,
                -32010,
                self.service_action(ServiceOp::Restart, &service, clock),
            ),
            control::Command::Enable { service } => {
                status_response(id, -32005, self.host.set_enabled(&service, true, clock))
            }
            control::Command::Disable { service } => {
                status_response(id, -32005, self.host.set_enabled(&service, false, clock))
            }
            #[cfg(feature = "flow")]
            control::Command::FlowList => rpc::ok(
                id,
                crate::supervise::ops::flow::list(&self.host, &self.engine, clock.now()),
            ),
            #[cfg(feature = "flow")]
            control::Command::FlowGet { flow } => {
                match crate::supervise::ops::flow_definition::definition(&self.host, &flow) {
                    Ok(value) => rpc::ok(id, value),
                    Err(error) => problem_response(id, -32023, error),
                }
            }
            #[cfg(feature = "flow")]
            control::Command::FlowRuns { flow, state, limit } => rpc::ok(
                id,
                crate::supervise::ops::flow_admin::runs(
                    &self.engine,
                    flow.as_deref(),
                    state.as_deref(),
                    limit,
                ),
            ),
            #[cfg(feature = "flow")]
            control::Command::FlowValidate { definition } => rpc::ok(
                id,
                crate::supervise::ops::flow_admin::validation_json(
                    &crate::supervise::ops::flow_admin::validate(&self.host, &definition),
                ),
            ),
            #[cfg(feature = "flow")]
            control::Command::FlowTargets { service } => rpc::ok(
                id,
                crate::supervise::ops::flow_admin::targets(&self.host, service.as_deref()),
            ),
            #[cfg(feature = "flow")]
            #[cfg(feature = "flow")]
            control::Command::FlowLogs { lines, level } => blocking::Job::Logs {
                config: self.config.clone(),
                base: blocking::LogBase::Flow,
                service: None,
                lines,
                level,
            }
            .run(id),
            #[cfg(feature = "flow")]
            control::Command::FlowLogsClear => match self.engine.clear_log(clock) {
                Ok(files) => rpc::ok(id, json!({ "cleared": "flows", "files": files })),
                Err(error) => problem_response(
                    id,
                    -32013,
                    Problem::Internal.error(format!("clear flows.log: {}", error)),
                ),
            },
            #[cfg(feature = "flow")]
            control::Command::FlowUpsert { definition } => {
                match crate::supervise::ops::flow_admin::upsert(
                    &mut self.host,
                    &mut self.engine,
                    clock,
                    &definition,
                ) {
                    Ok(applied) => rpc::ok(
                        id,
                        json!({
                            "id": applied.id,
                            "replaced": applied.replaced,
                            "path": applied.path,
                        }),
                    ),
                    Err(error) => problem_response(id, -32023, error),
                }
            }
            #[cfg(feature = "flow")]
            control::Command::FlowDelete { id: flow, force } => {
                match crate::supervise::ops::flow_admin::delete(
                    &mut self.host,
                    &mut self.engine,
                    clock,
                    &flow,
                    force,
                ) {
                    Ok(value) => rpc::ok(id, value),
                    Err(error) => problem_response(id, -32023, error),
                }
            }
            #[cfg(feature = "flow")]
            control::Command::FlowResume { run, from, force } => {
                match crate::supervise::ops::flow_admin::resume(
                    &mut self.host,
                    &mut self.engine,
                    clock,
                    &run,
                    from.as_deref(),
                    force,
                ) {
                    Ok(value) => rpc::ok(id, value),
                    Err(error) => problem_response(id, -32023, error),
                }
            }
            #[cfg(feature = "flow")]
            control::Command::FlowCheckpoints { flow } => rpc::ok(
                id,
                crate::supervise::ops::flow_admin::checkpoints(&self.host, flow.as_deref()),
            ),
            #[cfg(feature = "flow")]
            control::Command::FlowCheckpointClean {
                flow,
                older_than_days,
                all,
            } => match crate::supervise::ops::flow_admin::clean_checkpoints(
                &self.host,
                clock,
                flow.as_deref(),
                older_than_days,
                all,
            ) {
                Ok(value) => rpc::ok(id, value),
                Err(error) => problem_response(id, -32023, error),
            },
            #[cfg(feature = "flow")]
            control::Command::FlowRun { run } => match self.engine.get(&run) {
                Some(record) => {
                    // The console may offer a per-step retry only when the run
                    // kept a per-step checkpoint; expose the marker without
                    // changing the persisted RunRecord schema.
                    let checkpoint =
                        self.engine
                            .load_checkpoint(&record.flow, &record.id)
                            .map(|checkpoint| {
                                json!({
                                    "mode": checkpoint.meta.mode,
                                    "steps": checkpoint.steps.keys().cloned().collect::<Vec<_>>(),
                                })
                            });
                    let mut value = json!(record);
                    value["checkpoint"] = checkpoint.unwrap_or(Value::Null);
                    value["retry"] = crate::supervise::ops::flow_admin::retry_projection(
                        &self.host,
                        &self.engine,
                        &run,
                    );
                    rpc::ok(id, value)
                }
                None => rpc::err_data(
                    id,
                    -32001,
                    &format!("unknown run: {}", run),
                    Problem::UnknownService.error_data(),
                ),
            },
            #[cfg(feature = "flow")]
            control::Command::FlowRunDelete { run } => {
                match crate::supervise::ops::flow_admin::delete_run(&mut self.engine, &run) {
                    Ok(value) => rpc::ok(id, value),
                    Err(error) => problem_response(id, -32023, error),
                }
            }
            #[cfg(feature = "flow")]
            control::Command::FlowRunsClear { flow } => {
                match crate::supervise::ops::flow_admin::clear_runs(&mut self.engine, &flow) {
                    Ok(value) => rpc::ok(id, value),
                    Err(error) => problem_response(id, -32023, error),
                }
            }
            #[cfg(feature = "flow")]
            control::Command::FlowCancel { run } => {
                if self.engine.cancel(&run, clock) {
                    rpc::ok(id, json!({ "cancelled": true }))
                } else {
                    rpc::err_data(
                        id,
                        -32001,
                        &format!("unknown run: {}", run),
                        Problem::UnknownService.error_data(),
                    )
                }
            }
            #[cfg(feature = "flow")]
            control::Command::FlowTrigger { flow, input } => {
                match crate::supervise::ops::flow::trigger(
                    &mut self.host,
                    &mut self.engine,
                    &flow,
                    input,
                    clock,
                ) {
                    Ok(value) => rpc::ok(id, value),
                    Err(error) => problem_response(id, -32003, error),
                }
            }
            control::Command::Reload => match self.host.reload(clock) {
                Ok(summary) => {
                    #[cfg(feature = "flow")]
                    crate::supervise::ops::flow::sync(&mut self.host, &mut self.engine, clock);
                    rpc::ok(id, summary)
                }
                Err(error) => problem_response(id, -32009, error),
            },
            control::Command::Install(install) => match self.install_plugin(install, call, clock) {
                Ok(status) => rpc::ok(id, status_json(status)),
                Err(error) => {
                    warn!("call={} install failed: {}", call, error.detail());
                    problem_response(id, -32006, error)
                }
            },
            control::Command::InstallStaged(install) => {
                match self.install_staged(install, call, clock) {
                    Ok(status) => rpc::ok(id, status_json(status)),
                    Err(error) => {
                        warn!("call={} install failed: {}", call, error.detail());
                        problem_response(id, -32006, error)
                    }
                }
            }
            control::Command::Uninstall {
                service,
                purge,
                force,
            } => match self.uninstall_plugin(&service, purge, force, clock) {
                Ok(()) => rpc::ok(id, json!({ "ok": true })),
                Err(error) => problem_response(id, -32007, error),
            },
            control::Command::AuthStatus => match self.auth_status() {
                Ok(status) => rpc::ok(id, auth_json(&status)),
                Err(error) => problem_response(id, -32008, error),
            },
            control::Command::RestartDaemon => match self.restart_daemon() {
                Ok(value) => rpc::ok(id, value),
                Err(error) => problem_response(id, -32013, error),
            },
            control::Command::LogsClear { service } => match self.clear_logs(service) {
                Ok(value) => rpc::ok(id, value),
                Err(error) => problem_response(id, -32013, error),
            },
            control::Command::LogsRead {
                service,
                lines,
                level,
            } => blocking::Job::Logs {
                config: self.config.clone(),
                base: blocking::LogBase::Svcd,
                service,
                lines,
                level,
            }
            .run(id),
            control::Command::Location { service } => match self.plugin_where(&service) {
                Ok(value) => rpc::ok(id, value),
                Err(error) => problem_response(id, -32014, error),
            },
            control::Command::ConfigRead { service } => blocking::Job::ConfigRead {
                config: self.config.clone(),
                service,
            }
            .run(id),
            control::Command::ConfigWrite { service, candidate } => blocking::Job::ConfigWrite {
                config: self.config.clone(),
                service,
                candidate,
            }
            .run(id),
            control::Command::Export {
                service,
                config_only,
                out,
            } => blocking::Job::Export {
                config: self.config.clone(),
                service,
                config_only,
                out,
            }
            .run(id),
            control::Command::Verify { path, pubkey } => blocking::Job::Verify {
                config: self.config.clone(),
                path,
                pubkey,
            }
            .run(id),
            control::Command::Bundle(options) => blocking::Job::Bundle { options }.run(id),
            control::Command::AuthPasswd { password } => match self.auth_passwd(&password) {
                Ok(status) => rpc::ok(id, auth_json(&status)),
                Err(error) => problem_response(id, -32008, error),
            },
            // handle() routes streaming tool calls to the reply sink; a direct
            // caller has no sink, so refuse instead of dropping the call.
            control::Command::ToolCall(_) => rpc::err_data(
                id,
                -32603,
                "tools/call needs a control reply sink",
                Problem::Internal.error_data(),
            ),
        }
    }

    /// Restart the daemon after a settings save.
    ///
    /// The route is the one `svcd restart` and an upgrade take (#317): a user
    /// daemon is replaced by a detached helper, a service daemon is handed to
    /// the init system that will respawn it, and a host with neither gets the
    /// command to run by hand. The save already happened, so a helper that
    /// cannot start is a hint, not a failed request.
    pub(super) fn restart_daemon(&mut self) -> Result<serde_json::Value, ProblemError> {
        let restarted = crate::selfinstall::restart_now(None);
        if let Some(helper) = restarted.helper {
            // The helper stops this daemon itself, after a short grace period
            // that lets the HTTP response carrying `restarting: true` flush.
            // Shutting down here could kill the process before the reply
            // reaches the browser.
            return Ok(json!({"restarting": true, "helper": helper}));
        }
        let hint = restarted
            .hint
            .unwrap_or_else(crate::selfinstall::manual_hint);
        Ok(json!({"restarting": false, "hint": format!("saved; {}", hint)}))
    }

    /// Clear the daemon log or one plugin's logs. The daemon log goes through
    /// its writer because that writer holds the open handle; a plugin's service
    /// log goes through the slot for the same reason, and its hooks log is
    /// removed directly (no hook writer outlives the hook).
    pub(super) fn clear_logs(
        &mut self,
        service: Option<String>,
    ) -> Result<serde_json::Value, ProblemError> {
        let Some(id) = service else {
            let files = log::reset_svcd()
                .map_err(|error| Problem::Internal.error(format!("clear svcd.log: {}", error)))?;
            log::record(
                log::Level::Info,
                &format!("logs cleared: svcd ({} files)", files),
            );
            return Ok(json!({"cleared": "svcd", "files": files}));
        };
        if self.host.service(&id).is_none() {
            return Err(Problem::UnknownPlugin.error(format!("unknown plugin: {}", id)));
        }
        let files = self
            .host
            .clear_logs(&id)
            .map_err(|error| Problem::Internal.error(format!("clear {} logs: {}", id, error)))?;
        Ok(json!({"cleared": id, "files": files}))
    }

    #[cfg(feature = "http")]
    pub(super) fn auth_status(&self) -> Result<LanStatus, ProblemError> {
        self.api
            .as_ref()
            .ok_or_else(|| ProblemError::new(Problem::Internal, "HTTP API is not running"))?
            .status()
            .map_err(|detail| ProblemError::new(Problem::Internal, detail))
    }

    #[cfg(not(feature = "http"))]
    pub(super) fn auth_status(&self) -> Result<LanStatus, ProblemError> {
        Err(ProblemError::new(
            Problem::Internal,
            "HTTP API is disabled in this build",
        ))
    }

    #[cfg(feature = "http")]
    pub(super) fn auth_passwd(&self, password: &str) -> Result<LanStatus, ProblemError> {
        if password.is_empty() {
            return Err(ProblemError::new(
                Problem::Internal,
                "password must not be empty",
            ));
        }
        let path =
            self.config.settings_path.as_deref().ok_or_else(|| {
                ProblemError::new(Problem::Internal, "svcd.conf path is unavailable")
            })?;
        let hash = crate::platform::auth::hash_password(password)
            .map_err(|detail| ProblemError::new(Problem::Internal, detail))?;
        settings::update_value(path, "auth_passwd", &hash)
            .map_err(|detail| ProblemError::new(Problem::Internal, detail))?;
        self.api
            .as_ref()
            .ok_or_else(|| ProblemError::new(Problem::Internal, "HTTP API is not running"))?
            .set_password(hash)
            .map_err(|detail| ProblemError::new(Problem::Internal, detail))
    }

    #[cfg(not(feature = "http"))]
    pub(super) fn auth_passwd(&self, _password: &str) -> Result<LanStatus, ProblemError> {
        Err(ProblemError::new(
            Problem::Internal,
            "HTTP API is disabled in this build",
        ))
    }
}

/// One lifecycle verb a service id can take. Composite (flow) services go to
/// the flow lifecycle; slot-backed services go to the supervisor.
#[derive(Clone, Copy)]
enum ServiceOp {
    Start,
    Stop,
    Restart,
}

impl Daemon {
    /// One service lifecycle verb. The flow/slot split lives here so the three
    /// request arms stay one line each.
    fn service_action(
        &mut self,
        op: ServiceOp,
        service: &str,
        clock: &Clock,
    ) -> Result<Status, ProblemError> {
        #[cfg(feature = "flow")]
        if crate::supervise::ops::flow::is_flow(&self.host, service) {
            use crate::supervise::ops::flow;
            let (host, engine) = (&mut self.host, &mut self.engine);
            return match op {
                ServiceOp::Start => flow::start(host, engine, service, clock),
                ServiceOp::Stop => flow::stop(host, engine, service, clock),
                ServiceOp::Restart => flow::restart(host, engine, service, clock),
            };
        }
        match op {
            ServiceOp::Start => self.host.start_service(service, clock),
            ServiceOp::Stop => self.host.stop_service(service, clock),
            ServiceOp::Restart => self.host.restart_service(service, clock),
        }
    }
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
    rpc::err_data(id, code, error.detail(), error.problem.error_data())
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
