//! 生命周期推进：reload 与状态机：从 `driver.rs` 拆出。

use super::*;

impl Daemon {
    /// 状态类命令每轮推进一步：只查状态机，不 sleep。
    pub(crate) fn advance_lifecycles(&mut self, clock: &Clock) {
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

    pub(crate) fn advance_reload_state(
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
                #[cfg(feature = "flow")]
                self.host
                    .set_definition_origins(std::mem::take(&mut state.origins));
                state.added = added;
                state.updated = updated;
                state.starts = state
                    .added
                    .iter()
                    .filter(|id| {
                        self.host
                            .registry
                            .get(id)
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
}
