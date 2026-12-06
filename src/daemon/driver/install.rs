//! 安装/卸载/启动的状态机推进：从 `driver.rs` 拆出。

use super::*;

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
        let response = match (outcome, state.commit.as_ref()) {
            (Ok(service), Some(commit)) => {
                let id = service.id.as_str().to_string();
                match self.finish_install(
                    call,
                    &id,
                    &commit.version,
                    commit.signature_verified,
                    service,
                    commit.still_running,
                    commit.was_running,
                    true,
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
                rpc::ok(entry.id, json!({ "ok": true }))
            }
            Err(error) => problem_response(entry.id, -32007, error),
        };
        entry.reply.send(rpc::to_line(&stamp_call(response, call)));
    }

    /// 把 uninstall 的 hooks + 删树交给宿主池。
    pub(crate) fn submit_uninstall(&mut self, call: CallId, mut entry: pending::PendingEntry) {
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
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn begin_uninstall(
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
                        #[cfg(feature = "flow")]
                        origins: plan.origins,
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

    #[cfg(feature = "flow")]
    pub(crate) fn begin_flow_upsert(
        &mut self,
        definition: Value,
        precondition: crate::supervise::ops::flow_admin::Precondition,
        call: CallId,
        id: Option<Value>,
        reply: channel::Reply,
    ) {
        let prepared = match crate::supervise::ops::flow_admin::prepare_upsert(
            &self.host,
            &definition,
            &precondition,
        ) {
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
    pub(crate) fn begin_flow_delete(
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

    /// start/stop/restart 的入口：flow 仍同步（它们不等待 slot），其余登记
    /// pending，由 `advance_lifecycles` 在后续轮次推进。
    pub(crate) fn begin_lifecycle(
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
}
