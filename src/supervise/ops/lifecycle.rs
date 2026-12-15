use std::fs;
use std::thread;
use std::time::{Duration, Instant};

use crate::kernel::failure::{Problem, ProblemError};
use crate::kernel::projection::Status;
use crate::kernel::registry::{Kind, Registry, Service, State, RESERVED_ID};
use crate::kernel::schema::{MAX_PROTOCOL, MAX_SCHEMA};
use crate::platform::clock::Clock;
use crate::platform::compat;
use crate::platform::log;
use crate::supervise::check::start;
use crate::supervise::check::stop_reason::StopReason;
use crate::supervise::model::supervisor::{self, Event};
use crate::supervise::ops::host::Supervisor;

/// 一次异步 start 的进度：按依赖层推进，层内等 settled。
pub(crate) struct StartPlan {
    pub(crate) id: String,
    pub(crate) layers: Vec<Vec<String>>,
    pub(crate) next: usize,
    pub(crate) deadline: u64,
    pub(crate) pending: Vec<String>,
}

/// 一次异步 stop 的进度。
pub(crate) struct StopPlan {
    pub(crate) id: String,
    pub(crate) deadline: u64,
    pub(crate) done: bool,
    /// 复合应用条目要一起停的组件实例槽。
    pub(crate) component_ids: Vec<String>,
}

impl Supervisor {
    pub(crate) fn start_service(
        &mut self,
        id: &str,
        clock: &Clock,
    ) -> Result<Status, ProblemError> {
        let mut plan = self.start_service_begin(id, clock)?;
        loop {
            if let Some(status) = self.start_service_advance(&mut plan, clock)? {
                return Ok(status);
            }
            thread::sleep(Duration::from_millis(20));
        }
    }

    /// 异步 start 的起点：检查与状态机事件在这里，等待交给 advance。
    /// 这样事件循环把等待放进 pending 表，不再自带 20 ms 轮询。
    pub(crate) fn start_service_begin(
        &mut self,
        id: &str,
        clock: &Clock,
    ) -> Result<StartPlan, ProblemError> {
        if self.registry.get(id).is_none() {
            return Err(ProblemError::new(
                Problem::UnknownService,
                format!("unknown service: {}", id),
            ));
        }
        if id == RESERVED_ID {
            return Ok(StartPlan {
                id: id.to_string(),
                layers: Vec::new(),
                next: 0,
                deadline: 0,
                pending: Vec::new(),
            });
        }
        if let Some(plan) = self.component_start_plan(id, clock)? {
            return Ok(plan);
        }
        // A tool-only package is callable but has no supervised slot: there is
        // nothing to start, so the refusal names that fact instead of pretending
        // the id is unknown (#624).
        if self
            .registry
            .get(id)
            .is_some_and(|service| service.is_tool_only())
        {
            return Err(Problem::NotAService.error(format!(
                "{id} is a tool-only package: it has no service to start; call its capabilities directly"
            )));
        }
        // A restricted package must never start on a host it does not support,
        // even if the marker changed after it was installed.
        if let Some(service) = self.registry.get(id) {
            let devices = service
                .compat
                .as_ref()
                .map(|spec| spec.devices.clone())
                .unwrap_or_default();
            if let Some(reason) = compat::verdict_reason(compat::evaluate(
                crate::platform::target(),
                &devices,
                &compat::detect(&self.config.paths, MAX_SCHEMA, MAX_PROTOCOL),
            )) {
                return Err(Problem::Internal.error(format!("{}: {}", id, reason)));
            }
        }
        if let Some(service) = self.registry.get(id) {
            let exec = service.exec.clone();
            let lifecycle = service.lifecycle.clone();
            let restart = service.restart;
            let remain_after_exit = service.remain_after_exit;
            if let Some(slot) = self.slots.get_mut(id) {
                if let Some(exec) = exec {
                    slot.set_exec(exec);
                }
                slot.set_lifecycle(lifecycle);
                slot.set_restart(restart);
                slot.set_remain_after_exit(remain_after_exit);
            }
        }

        // A finished one-shot is `Running` with no pid. An explicit start must
        // run it again, while a dependency in the same state stays satisfied
        // (start_layer skips Running services).
        let now = clock.now();
        if let Some(slot) = self.slots.get_mut(id) {
            if slot.machine.state == State::Running
                && slot.machine.pid.is_none()
                && slot.machine.remain_after_exit
            {
                slot.apply(Event::Start, now.mono_ms);
            }
        }

        let layers = self.registry.start_layers(&[id.to_string()])?;
        for dependency in layers
            .iter()
            .flatten()
            .filter(|service_id| service_id.as_str() != id)
        {
            match self.slots.get(dependency).map(|slot| slot.machine.state) {
                Some(State::Failed) => {
                    return Err(ProblemError::new(
                        Problem::Internal,
                        format!("dependency {} is failed", dependency),
                    ));
                }
                Some(State::Backoff) => {
                    return Err(ProblemError::new(
                        Problem::Internal,
                        format!("dependency {} is backing off", dependency),
                    ));
                }
                Some(State::Stopping) => {
                    return Err(ProblemError::new(
                        Problem::Internal,
                        format!("dependency {} is stopping", dependency),
                    ));
                }
                _ => {}
            }
        }
        let mut plan = StartPlan {
            id: id.to_string(),
            layers,
            next: 0,
            deadline: 0,
            pending: Vec::new(),
        };
        self.start_plan_next(&mut plan, clock)?;
        Ok(plan)
    }

    pub(crate) fn start_plan_next(
        &mut self,
        plan: &mut StartPlan,
        clock: &Clock,
    ) -> Result<(), ProblemError> {
        if plan.next >= plan.layers.len() {
            return Ok(());
        }
        let layer = plan.layers[plan.next].clone();
        let deadline = self.start_deadline(clock, layer.iter().map(String::as_str));
        let pending = self.start_layer_begin(&layer, clock)?;
        plan.deadline = deadline;
        plan.pending = pending;
        plan.next += 1;
        Ok(())
    }

    /// 推进一次；返回 `Some(status)` 表示全部层 settled，`None` 表示还要等。
    pub(crate) fn start_service_advance(
        &mut self,
        plan: &mut StartPlan,
        clock: &Clock,
    ) -> Result<Option<Status>, ProblemError> {
        loop {
            if !self.start_layer_advance(&plan.pending, plan.deadline, clock)? {
                return Ok(None);
            }
            if plan.next >= plan.layers.len() {
                let status = self.status_for_id(&plan.id, clock.now()).ok_or_else(|| {
                    ProblemError::new(
                        Problem::UnknownService,
                        format!("unknown service: {}", plan.id),
                    )
                })?;
                return Ok(Some(status));
            }
            self.start_plan_next(plan, clock)?;
        }
    }

    pub(crate) fn start_layer(
        &mut self,
        ids: &[String],
        deadline: u64,
        clock: &Clock,
    ) -> Result<(), ProblemError> {
        let pending = self.start_layer_begin(ids, clock)?;
        while !self.start_layer_advance(&pending, deadline, clock)? {
            thread::sleep(Duration::from_millis(20));
        }
        Ok(())
    }

    /// 下发 Start 事件并返回本层真正要等的 id（已在 Running 的被跳过）。
    fn start_layer_begin(
        &mut self,
        ids: &[String],
        clock: &Clock,
    ) -> Result<Vec<String>, ProblemError> {
        let pending: Vec<String> = ids
            .iter()
            .filter(|id| self.slots.contains_key(*id))
            .filter(|id| self.slots[*id].machine.state != State::Running)
            .cloned()
            .collect();
        for id in &pending {
            if self.slots[id].machine.state == State::Stopping {
                return Err(ProblemError::new(
                    Problem::Internal,
                    format!("service {} is stopping", id),
                ));
            }
            if self.slots[id].machine.state == State::Starting {
                info!(
                    "{}: start requested while already Starting; no new spawn for this call",
                    id
                );
            }
            let now = clock.now().mono_ms;
            self.slots
                .get_mut(id)
                .expect("slot")
                .apply(Event::Start, now);
        }
        Ok(pending)
    }

    /// 一次 pump + 本层 settled 判定；`false` 表示还在等。
    fn start_layer_advance(
        &mut self,
        pending: &[String],
        deadline: u64,
        clock: &Clock,
    ) -> Result<bool, ProblemError> {
        self.pump(clock.now());
        let mut all_settled = true;
        for id in pending {
            // A post-ready or preparation action failed: report the reason
            // now instead of waiting out the whole window.
            if let Some(failure) = self
                .slots
                .get_mut(id)
                .and_then(|slot| slot.take_start_failure())
            {
                error!("{}: the start failed: {}", id, failure.reason);
                let problem = if failure.timeout {
                    Problem::Timeout
                } else {
                    Problem::Internal
                };
                return Err(ProblemError::new(
                    problem,
                    format!("service {} failed to start: {}", id, failure.reason),
                ));
            }
            let slot = &self.slots[id];
            let state = slot.machine.state;
            match start::start_step(state, slot.is_channel_peer()) {
                start::Step::Settled => {}
                start::Step::Finished => {
                    info!("{}: exited cleanly during start; the start is complete", id);
                }
                start::Step::Waiting => all_settled = false,
                start::Step::Failed => {
                    return Err(ProblemError::new(
                        Problem::Internal,
                        format!("service {} failed to start", id),
                    ));
                }
                start::Step::ChannelLost => {
                    let code = slot
                        .machine
                        .last_exit
                        .map(|code| code.to_string())
                        .unwrap_or_else(|| "unknown".into());
                    error!(
                        "{}: exited during start (exit code {}); the start failed",
                        id, code
                    );
                    return Err(ProblemError::new(
                        Problem::Internal,
                        format!("service {} exited during start (exit code {})", id, code),
                    ));
                }
            }
        }
        if all_settled {
            return Ok(true);
        }
        if clock.now().mono_ms >= deadline {
            for id in pending {
                error!(
                    "{}: start timed out waiting for ready ({})",
                    id,
                    self.slots[id].handshake_snapshot()
                );
            }
            return Err(ProblemError::new(
                Problem::Timeout,
                format!("start timed out: {}", pending.join(", ")),
            ));
        }
        Ok(false)
    }

    pub(crate) fn set_enabled(
        &mut self,
        id: &str,
        enabled: bool,
        clock: &Clock,
    ) -> Result<Status, ProblemError> {
        if self.registry.get(id).is_none() {
            return Err(ProblemError::new(
                Problem::UnknownService,
                format!("unknown service: {}", id),
            ));
        }
        if id == RESERVED_ID {
            return Err(ProblemError::new(
                Problem::Conflict,
                "the built-in svc service cannot be enabled or disabled",
            ));
        }
        let kind = self
            .registry
            .get(id)
            .map(|service| service.kind)
            .ok_or_else(|| {
                ProblemError::new(Problem::UnknownService, format!("unknown service: {}", id))
            })?;
        let (marker, create) = match kind {
            Kind::Plugin => (
                crate::kernel::layout::plugin_dir(&self.config.paths, id).join("enabled"),
                enabled,
            ),
            Kind::Core => (
                self.config
                    .paths
                    .services_dir
                    .join(format!("{}.disabled", id)),
                !enabled,
            ),
        };
        if create {
            if let Some(parent) = marker.parent() {
                fs::create_dir_all(parent).map_err(|error| {
                    ProblemError::new(
                        Problem::Internal,
                        format!("cannot create {}: {}", parent.display(), error),
                    )
                })?;
            }
            fs::write(&marker, b"").map_err(|error| {
                ProblemError::new(
                    Problem::Internal,
                    format!("cannot write {}: {}", marker.display(), error),
                )
            })?;
        } else if marker.exists() {
            fs::remove_file(&marker).map_err(|error| {
                ProblemError::new(
                    Problem::Internal,
                    format!("cannot remove {}: {}", marker.display(), error),
                )
            })?;
        }
        if let Some(service) = self.registry.get_mut(id) {
            service.enabled = enabled;
        }
        // `disable` changes the boot flag only. The crash-restart policy is a
        // separate service property and must not be turned off behind the
        // operator's back.
        self.status_for_id(id, clock.now()).ok_or_else(|| {
            ProblemError::new(Problem::UnknownService, format!("unknown service: {}", id))
        })
    }

    /// The window a start request gets: the start actions, then the process
    /// windows they precede.
    pub(super) fn start_deadline<'a>(
        &self,
        clock: &Clock,
        ids: impl Iterator<Item = &'a str>,
    ) -> u64 {
        clock
            .now()
            .mono_ms
            .saturating_add(supervisor::START_TIMEOUT_MS)
            .saturating_add(self.start_action_budget(ids))
    }

    /// How long the start actions of these services may take before their
    /// process windows even open.
    pub(super) fn start_action_budget<'a>(&self, ids: impl Iterator<Item = &'a str>) -> u64 {
        ids.map(|id| {
            start_action_budget(self.registry.get(id).into_iter())
                .max(self.component_start_budget(id))
        })
        .max()
        .unwrap_or(0)
    }

    /// How long the stop action of this service may take after its process is
    /// gone.
    pub(crate) fn stop_action_budget(&self, id: &str) -> u64 {
        stop_action_budget(self.registry.get(id)).max(self.component_stop_budget(id))
    }

    /// 异步 stop 的起点：请求停止并算出窗口；等待交给 advance。
    pub(crate) fn stop_service_begin(
        &mut self,
        id: &str,
        clock: &Clock,
    ) -> Result<StopPlan, ProblemError> {
        if self.registry.get(id).is_none() {
            return Err(ProblemError::new(
                Problem::UnknownService,
                format!("unknown service: {}", id),
            ));
        }
        if id == RESERVED_ID {
            return Ok(StopPlan {
                id: id.to_string(),
                deadline: 0,
                done: true,
                component_ids: Vec::new(),
            });
        }
        if let Some(plan) = self.component_stop_plan(id, clock) {
            return Ok(plan);
        }
        // Same refusal as start: a tool-only package never had a process to
        // stop, and reporting `UnknownService` would misname a loaded package.
        if self
            .registry
            .get(id)
            .is_some_and(|service| service.is_tool_only())
        {
            return Err(Problem::NotAService.error(format!(
                "{id} is a tool-only package: it has no service to stop"
            )));
        }
        let Some(state) = self.slots.get(id).map(|slot| slot.machine.state) else {
            return Err(ProblemError::new(
                Problem::UnknownService,
                format!("unknown service: {}", id),
            ));
        };

        let now = clock.now();
        self.slots
            .get_mut(id)
            .expect("slot")
            .request_stop(now.mono_ms, StopReason::Stop);
        let done = matches!(state, State::Stopped | State::Failed);
        let deadline = if done {
            0
        } else {
            now.mono_ms
                .saturating_add(supervisor::STOP_TIMEOUT_MS)
                .saturating_add(supervisor::KILL_TIMEOUT_MS)
                .saturating_add(self.stop_action_budget(id))
                .saturating_add(1_000)
        };
        Ok(StopPlan {
            id: id.to_string(),
            deadline,
            done,
            component_ids: Vec::new(),
        })
    }

    /// 推进一次 stop；`None` 表示还在等，`Some(status)` 表示已停止。
    pub(crate) fn stop_service_advance(
        &mut self,
        plan: &mut StopPlan,
        clock: &Clock,
    ) -> Result<Option<Status>, ProblemError> {
        if !plan.done {
            self.pump(clock.now());
            if !plan.component_ids.is_empty() {
                if self.component_stop_settled(&plan.component_ids) {
                    plan.done = true;
                } else if clock.now().mono_ms >= plan.deadline {
                    return Err(ProblemError::new(
                        Problem::Timeout,
                        format!("stop timed out: {}", plan.id),
                    ));
                } else {
                    return Ok(None);
                }
            } else {
                match self.slots[&plan.id].machine.state {
                    State::Stopped => plan.done = true,
                    State::Failed => {
                        return Err(ProblemError::new(
                            Problem::Internal,
                            format!("service {} did not stop", plan.id),
                        ))
                    }
                    _ => {}
                }
                if !plan.done {
                    if clock.now().mono_ms >= plan.deadline {
                        return Err(ProblemError::new(
                            Problem::Timeout,
                            format!("stop timed out: {}", plan.id),
                        ));
                    }
                    return Ok(None);
                }
            }
        }
        let status = self.status_for_id(&plan.id, clock.now()).ok_or_else(|| {
            ProblemError::new(
                Problem::UnknownService,
                format!("unknown service: {}", plan.id),
            )
        })?;
        Ok(Some(status))
    }

    pub(crate) fn stop_service(&mut self, id: &str, clock: &Clock) -> Result<Status, ProblemError> {
        let mut plan = self.stop_service_begin(id, clock)?;
        loop {
            if let Some(status) = self.stop_service_advance(&mut plan, clock)? {
                return Ok(status);
            }
            thread::sleep(Duration::from_millis(20));
        }
    }

    pub(crate) fn stop_all(&mut self, clock: &Clock) {
        let started = Instant::now();
        let ids: Vec<String> = self.slots.keys().cloned().collect();
        let (layers, forced) = shutdown_layers(&self.registry, ids);
        if forced {
            for slot in self.slots.values_mut() {
                if !matches!(slot.machine.state, State::Stopped | State::Failed) {
                    slot.signal_force("the dependency graph is inconsistent at shutdown");
                }
            }
        }
        let global_deadline = clock
            .now()
            .mono_ms
            .saturating_add(supervisor::SHUTDOWN_BUDGET_MS);
        'layers: for layer in layers.into_iter().rev() {
            let active: Vec<String> = layer
                .into_iter()
                .filter(|id| {
                    self.slots
                        .get(id)
                        .map(|slot| {
                            matches!(
                                slot.machine.state,
                                State::Starting | State::Running | State::Stopping | State::Backoff
                            )
                        })
                        .unwrap_or(false)
                })
                .collect();
            if active.is_empty() {
                continue;
            }
            for id in &active {
                let now = clock.now().mono_ms;
                self.slots
                    .get_mut(id)
                    .expect("slot")
                    .request_stop(now, StopReason::Shutdown);
            }
            let deadline = clock
                .now()
                .mono_ms
                .saturating_add(supervisor::STOP_TIMEOUT_MS)
                .saturating_add(supervisor::KILL_TIMEOUT_MS)
                .saturating_add(
                    active
                        .iter()
                        .map(|id| self.stop_action_budget(id))
                        .max()
                        .unwrap_or(0),
                )
                .min(global_deadline);
            loop {
                self.pump(clock.now());
                if active.iter().all(|id| {
                    matches!(self.slots[id].machine.state, State::Stopped | State::Failed)
                }) {
                    break;
                }
                if clock.now().mono_ms >= deadline {
                    if clock.now().mono_ms >= global_deadline {
                        for slot in self.slots.values_mut() {
                            if !matches!(slot.machine.state, State::Stopped | State::Failed) {
                                slot.signal_force("daemon shutdown past its global budget");
                            }
                        }
                        break 'layers;
                    }
                    for id in &active {
                        if !matches!(self.slots[id].machine.state, State::Stopped | State::Failed) {
                            if let Some(slot) = self.slots.get_mut(id) {
                                slot.signal_force("daemon shutdown per-layer timeout");
                            }
                        }
                    }
                    break;
                }
                thread::sleep(Duration::from_millis(20));
            }
        }
        log::note_slow("stop_all", started);
    }
}
/// Shutdown order for every live slot. A cycle cannot survive the registry
/// door, but if one is ever there, logging it and forcing everything down in
/// one layer beats the old silent `unwrap_or_else(|_| vec![ids])`.
fn shutdown_layers(registry: &Registry, ids: Vec<String>) -> (Vec<Vec<String>>, bool) {
    let (known, component): (Vec<String>, Vec<String>) =
        ids.into_iter().partition(|id| registry.get(id).is_some());
    let (mut layers, forced) = if known.is_empty() {
        (Vec::new(), false)
    } else {
        match registry.start_layers(&known) {
            Ok(layers) => (layers, false),
            Err(error) => {
                warn!("shutdown: {}; stopping every service in one layer", error);
                (vec![known], true)
            }
        }
    };
    if !component.is_empty() {
        layers.push(component);
    }
    (layers, forced)
}

/// The longest combined start + started action budget among these services, or
/// zero when none declares one. The process window only opens once a start
/// action finishes, and the started action runs inside the same request, so a
/// start request has to budget for both.
fn start_action_budget<'a>(services: impl Iterator<Item = &'a Service>) -> u64 {
    services
        .filter_map(|service| service.lifecycle.as_ref())
        .map(|lifecycle| {
            // Both run inside one start request: `start` before the process
            // exists, `started` after it is ready.
            lifecycle.start.as_ref().map(|a| a.timeout_ms).unwrap_or(0)
                + lifecycle
                    .started
                    .as_ref()
                    .map(|a| a.timeout_ms)
                    .unwrap_or(0)
        })
        .max()
        .unwrap_or(0)
}

/// The stop action's timeout, or zero when the service declares none. The
/// service is stopped only after that action ends.
fn stop_action_budget(service: Option<&Service>) -> u64 {
    service
        .and_then(|service| service.lifecycle.as_ref())
        .and_then(|lifecycle| lifecycle.stop.as_ref())
        .map(|action| action.timeout_ms)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kernel::registry::{
        contract_for, Carrier, Exec, Hook, Lifecycle, Ready, Restart, Service,
    };

    fn action(timeout_ms: u64) -> Hook {
        Hook {
            path: "/bin/true".into(),
            args: Vec::new(),
            env: Default::default(),
            timeout_ms,
            interpreter: None,
        }
    }

    #[test]
    fn the_start_budget_is_the_longest_start_action() {
        let mut one = slot_backed("one", &[]);
        one.lifecycle = Some(Lifecycle {
            start: Some(action(30_000)),
            started: None,
            stop: None,
            status: None,
        });
        let mut two = slot_backed("two", &[]);
        two.lifecycle = Some(Lifecycle {
            start: Some(action(45_000)),
            started: None,
            stop: None,
            status: None,
        });
        let three = slot_backed("three", &[]);
        assert_eq!(
            start_action_budget([&one, &two, &three].into_iter()),
            45_000
        );
        assert_eq!(start_action_budget([&three].into_iter()), 0);
    }

    #[test]
    fn the_stop_budget_is_the_stop_action_timeout() {
        let mut service = slot_backed("demo", &[]);
        assert_eq!(stop_action_budget(Some(&service)), 0);
        service.lifecycle = Some(Lifecycle {
            start: None,
            started: None,
            stop: Some(action(10_000)),
            status: None,
        });
        assert_eq!(stop_action_budget(Some(&service)), 10_000);
        assert_eq!(stop_action_budget(None), 0);
    }

    fn slot_backed(id: &str, deps: &[&str]) -> Service {
        let limits = crate::platform::limits::test_default();
        let mut service = Service::builtin_svc(&limits);
        service.id = id.into();
        service.contract = contract_for(
            id,
            &service.version,
            service.contract.surface().to_vec(),
            Carrier::Slot,
            &limits,
        );
        service.impl_ref = None;
        service.exec = Some(Exec {
            modes: Default::default(),
            path: "/bin/true".into(),
            args: Vec::new(),
            env: Default::default(),
            ready: Ready::Exec,
            interpreter: None,
        });
        service.deps = deps.iter().map(|dep| dep.to_string()).collect();
        service.restart = Restart::OnFailure;
        service
    }

    #[test]
    fn a_dependency_cycle_is_reported_instead_of_silently_collapsing_to_one_layer() {
        let mut registry = Registry::new();
        registry.insert(slot_backed("a", &["b"])).expect("a");
        registry.insert(slot_backed("b", &["a"])).expect("b");

        let (layers, forced) = shutdown_layers(&registry, vec!["a".into(), "b".into()]);

        assert!(forced, "the cycle must be reported");
        assert_eq!(
            layers,
            vec![vec!["a".to_string(), "b".to_string()]],
            "every service still gets a stop pass"
        );
    }
}
