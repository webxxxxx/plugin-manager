//! 安装/卸载/启动的状态机推进：从 `driver.rs` 拆出。

use super::*;

use crate::daemon::install_bridge::{
    self, cleanup_runtime, prepare_runtime, BridgeReply, BridgeRequest, InstallBridgeSession,
};

impl Daemon {
    /// verify 完成：核心 id 检查、必要时停旧版本，然后把落盘交给池第二段。
    pub(crate) fn advance_install_verified(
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
                crate::daemon::plugins::cleanup_temp_payload(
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
        // The package may have routed itself: a `kind: core` manifest lands in
        // the core domain even though the caller asked for a plugin, and the
        // core-service guard has to judge the domain that will actually commit.
        if let Err(error) = self.reject_core_service(verified.domain, &id, Some(&name)) {
            warn!("call={} install failed: {}", call, error.detail());
            let response = problem_response(entry.id, -32006, error);
            entry.reply.send(rpc::to_line(&stamp_call(response, call)));
            crate::daemon::plugins::cleanup_temp_payload(
                &self.config.paths,
                std::path::Path::new(&state.install.path),
            );
            return;
        }
        // 包已经校验进内存，临时副本的使命结束（#286/#432）。
        crate::daemon::plugins::cleanup_temp_payload(
            &self.config.paths,
            std::path::Path::new(&state.install.path),
        );
        // 升级事务会删掉新版本不再声明的 flow 定义；定义消失后由收尾按
        // 删除 flow 的同一套逻辑清它们的运行数据（含未结束的 run）。
        #[cfg(feature = "flow")]
        let stale_flows = self.stale_app_flows(&id, &verified.package.manifest);
        #[cfg(not(feature = "flow"))]
        let stale_flows = Vec::new();
        let was_running = self.host.is_running(&id);
        let has_post_install = verified.package.manifest.has_post_install();
        if was_running
            && (state.install.strategy == crate::manage::Strategy::Replace || has_post_install)
        {
            if let Err(error) = self.host.stop_service(&id, clock) {
                warn!("call={} install failed: {}", call, error.detail());
                let response = problem_response(entry.id, -32006, error);
                entry.reply.send(rpc::to_line(&stamp_call(response, call)));
                return;
            }
        }
        let still_running = self.host.is_running(&id);
        let (bridge_host, bridge_worker) = install_bridge::channels();
        self.install_bridges
            .insert(call, InstallBridgeSession::new(bridge_host, id.clone()));
        let task = blocking::HostTask::InstallCommit {
            call,
            config: self.config.clone(),
            install: state.install.clone(),
            verified,
            still_running,
            bridge: bridge_worker,
        };
        match self.blocking.submit(task) {
            Ok(()) => {
                state.commit = Some(pending::InstallCommit {
                    version,
                    was_running,
                    still_running,
                    signature_verified,
                    stale_flows,
                });
                entry.command = pending::Command::Install(state);
                self.pending.insert(call, entry);
            }
            Err((busy, _)) => {
                self.install_bridges.remove(&call);
                let response = blocking::busy_response(busy, entry.id);
                entry.reply.send(rpc::to_line(&stamp_call(response, call)));
            }
        }
    }

    /// 落盘完成：起服务、回包。Service 已经在注册表里，错误只剩 start 本身。
    pub(crate) fn advance_install_committed(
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
        let mut bridge_session = self.install_bridges.remove(&call);
        let prestarted = bridge_session
            .as_ref()
            .is_some_and(|session| session.runtime.is_some());
        let response = match (outcome, state.commit.as_ref()) {
            (Ok(service), Some(commit)) => {
                let id = service.id.as_str().to_string();
                // 新定义已经落盘、被删掉的旧 flow 定义已经消失；这时再清
                // 它们的运行数据，启动窗口已经关闭，也不会在失败时误删数据。
                #[cfg(feature = "flow")]
                self.clear_flows_after_removal(&commit.stale_flows);
                match self.finish_install(
                    call,
                    &id,
                    &commit.version,
                    commit.signature_verified,
                    service,
                    commit.still_running,
                    commit.was_running,
                    true,
                    prestarted,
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
                if let Some(session) = bridge_session.as_mut() {
                    self.cleanup_install_bridge(session, clock);
                }
                warn!("call={} install failed: {}", call, error.detail());
                problem_response(entry.id, -32006, error)
            }
        };
        crate::daemon::plugins::cleanup_temp_payload(
            &self.config.paths,
            std::path::Path::new(&state.install.path),
        );
        entry.reply.send(rpc::to_line(&stamp_call(response, call)));
    }

    pub(crate) fn advance_uninstall_removed(
        &mut self,
        call: CallId,
        outcome: Result<(), ProblemError>,
    ) {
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
                #[cfg(feature = "flow")]
                {
                    self.flow.flows_changed();
                    // 应用 flow 的定义已经随卸载删除；此时再清它们的运行数据
                    // （含未结束的 run），不会有新 run 插进这个窗口。
                    self.clear_flows_after_removal(&state.flows);
                }
                rpc::ok(entry.id, json!({ "ok": true }))
            }
            Err(error) => problem_response(entry.id, -32007, error),
        };
        entry.reply.send(rpc::to_line(&stamp_call(response, call)));
    }

    /// 把 uninstall 的 hooks + 删树交给宿主池；应用自带的 flow 定义会随之外
    /// 删除，卸载成功后由 `advance_uninstall_removed` 清它们的运行数据。
    pub(crate) fn submit_uninstall(&mut self, call: CallId, mut entry: pending::PendingEntry) {
        let pending::Command::Uninstall(state) = &mut entry.command else {
            self.pending.insert(call, entry);
            return;
        };
        #[cfg(feature = "flow")]
        {
            state.flows = self.app_flow_ids(&state.id);
        }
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

    /// 应用当前声明的全部 flow id。
    #[cfg(feature = "flow")]
    fn app_flow_ids(&self, app: &str) -> Vec<String> {
        let owners = crate::manage::ops::component::app_flow_owners(&self.config.paths);
        owners
            .into_iter()
            .filter(|(_, owner)| owner.app == app)
            .map(|(flow, _)| flow)
            .collect()
    }

    /// 升级后不再声明的 flow：应用当前声明的减去新 manifest 仍声明的。
    #[cfg(feature = "flow")]
    pub(in crate::daemon) fn stale_app_flows(
        &self,
        app: &str,
        keep: &crate::manage::Manifest,
    ) -> Vec<String> {
        let kept: std::collections::BTreeSet<String> =
            crate::manage::ops::component::manifest_flows(keep)
                .map(|flows| flows.into_iter().map(|(id, _)| id).collect())
                .unwrap_or_default();
        self.app_flow_ids(app)
            .into_iter()
            .filter(|flow| !kept.contains(flow))
            .collect()
    }

    /// flow 定义删除后清它们的运行数据（取消未结束的 run 后删除）。
    /// 清不掉的留在 `skipped` 里并记 warn，可稍后通过清空数据重试。
    #[cfg(feature = "flow")]
    pub(in crate::daemon) fn clear_flows_after_removal(&mut self, flows: &[String]) {
        for flow in flows {
            let report = self.flow.clear_runs(Some(flow), true);
            if !report.skipped.is_empty() {
                warn!(
                    "flow {flow}: 定义删除后仍有运行数据未清空：{}",
                    report.skipped.join(", ")
                );
            }
        }
    }

    /// uninstall 的入口：先停（若在跑），再把 hooks + 删树交给池。
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn begin_uninstall(
        &mut self,
        service: String,
        purge: bool,
        force: bool,
        allow_core: bool,
        call: CallId,
        id: Option<Value>,
        reply: channel::Reply,
        clock: &Clock,
    ) {
        if let Some(entry) = self.host.registry.get(&service) {
            let core_package = entry.kind == crate::kernel::registry::Kind::Core
                && entry.install_dir.as_deref().is_some_and(|dir| {
                    std::path::Path::new(dir).starts_with(&self.config.paths.cores_dir)
                });
            let allowed =
                entry.kind == crate::kernel::registry::Kind::Plugin || (allow_core && core_package);
            if !allowed {
                let error = if allow_core {
                    Problem::Invalid.error(format!("not an installed package: {}", service))
                } else {
                    Problem::NotAPlugin.error(format!("not a plugin: {}", service))
                };
                let response = problem_response(id, -32007, error);
                reply.send(rpc::to_line(&stamp_call(response, call)));
                return;
            }
        }
        let dependents =
            crate::manage::ops::component::standalone_dependents(&self.config.paths, &service);
        if !dependents.is_empty() {
            let response = problem_response(
                id,
                -32007,
                Problem::Conflict.error(format!(
                    "plugin {} is still depended on by composite app(s): {}; uninstall those apps first",
                    service,
                    dependents.join(", ")
                )),
            );
            reply.send(rpc::to_line(&stamp_call(response, call)));
            return;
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
                flows: Vec::new(),
            }),
        };
        if submit_now {
            self.submit_uninstall(call, entry);
        } else {
            self.pending.insert(call, entry);
        }
    }

    /// reload 的入口：扫描在循环上做（不等待进程），停/启由 advance 推进。
    pub(crate) fn begin_reload(&mut self, call: CallId, id: Option<Value>, reply: channel::Reply) {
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
    pub(crate) fn begin_reload_internal(&mut self) {
        let call = CallId::from_raw(u64::MAX);
        if self.pending.contains(call) {
            return;
        }
        let (sender, _receiver) = std::sync::mpsc::channel();
        self.begin_reload(call, None, channel::Reply::plain(sender));
    }

    /// install 的第一段：登记 pending，把 verify 交给宿主池。
    pub(crate) fn begin_install(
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
                crate::daemon::plugins::cleanup_temp_payload(
                    &self.config.paths,
                    std::path::Path::new(&source),
                );
            }
        }
    }

    /// start/stop/restart 的入口：只登记 pending，由 `advance_lifecycles`
    /// 在后续轮次推进。
    pub(crate) fn begin_lifecycle(
        &mut self,
        op: ServiceOp,
        service: String,
        call: CallId,
        id: Option<Value>,
        reply: channel::Reply,
        clock: &Clock,
    ) {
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
}

impl Daemon {
    /// Poll every in-flight install's bridge. Requests are only produced while
    /// the worker is blocked inside its commit transaction.
    pub(crate) fn drain_install_bridges(&mut self, clock: &Clock) {
        let calls: Vec<CallId> = self.install_bridges.keys().copied().collect();
        for call in calls {
            let Some(mut session) = self.install_bridges.remove(&call) else {
                continue;
            };
            while let Ok(request) = session.host.requests.try_recv() {
                let reply = self.handle_bridge_request(&mut session, request, clock);
                let _ = session.host.replies.send(reply);
            }
            self.install_bridges.insert(call, session);
        }
    }

    fn handle_bridge_request(
        &mut self,
        session: &mut InstallBridgeSession,
        request: BridgeRequest,
        clock: &Clock,
    ) -> BridgeReply {
        match request {
            BridgeRequest::Ready { service } => {
                if session.runtime.is_some() {
                    return Err(Problem::Internal.error("post-install runtime requested twice"));
                }
                if service.id != session.id {
                    return Err(Problem::Internal.error(format!(
                        "post-install runtime id {} does not match install {}",
                        service.id, session.id
                    )));
                }
                let runtime = prepare_runtime(&mut self.host, service, clock)?;
                session.runtime = Some(runtime);
                Ok(())
            }
            BridgeRequest::Call {
                capability,
                arguments,
            } => {
                let Some(service) = session
                    .runtime
                    .as_ref()
                    .and_then(|runtime| runtime.new_service.clone())
                else {
                    return Err(Problem::Internal
                        .error("post-install call arrived before the service was ready"));
                };
                install_bridge::call_capability(
                    &mut self.host,
                    &mut self.jobs,
                    &self.blocking,
                    &self.config,
                    &service,
                    &capability,
                    arguments,
                    clock,
                )
            }
            BridgeRequest::Abort => {
                self.cleanup_install_bridge(session, clock);
                Ok(())
            }
        }
    }

    /// Tear down the temporary runtime and put the previous service definition
    /// back. The installer still owns the files and rolls them back after this.
    pub(crate) fn cleanup_install_bridge(
        &mut self,
        session: &mut InstallBridgeSession,
        clock: &Clock,
    ) {
        if let Some(mut runtime) = session.runtime.take() {
            cleanup_runtime(&mut self.host, &mut runtime, clock);
            self.bump_catalog();
        }
    }
}
