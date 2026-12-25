use std::collections::BTreeMap;
use std::fs;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::kernel::contract::Launchers;
use crate::kernel::failure::{Problem, ProblemError};
use crate::kernel::projection::{anchored_mono_ms, anchored_secs, anchored_secs_opt, Status};
use crate::kernel::registry::{Registry, Service, State, RESERVED_ID};
use crate::platform::clock::{Clock, Now};
use crate::platform::config::Config;
use crate::platform::host::wake::Wake;
use crate::platform::log;
use crate::supervise::check::stop_reason::StopReason;
use crate::supervise::model::runtime::{self, Record};
use crate::supervise::ops::factory::{Notifier, SlotFactory};
use crate::supervise::ops::slot::Slot;
use crate::supervise::ops::stats_log::StatsLog;
use crate::wire::contract::reactor::Reactor;

/// The supervisor loop's bounded wait when it has no earlier deadline. With a
/// reactor this is the plugin poll's timeout, so an idle daemon wakes once per
/// tick.
pub(crate) const POLL_WAIT: Duration = Duration::from_millis(50);

/// The supervisor: the registry, every live slot, the runtime records and the
/// timers that drive them. The composition root only assembles it; the
/// supervision decisions live here and in the sibling ops files.
pub(crate) struct Supervisor {
    pub(crate) config: Arc<Config>,
    pub(crate) registry: Registry,
    pub(crate) slots: BTreeMap<String, Slot>,
    pub(crate) launchers: Arc<Launchers>,
    /// Last record written per service: state, pid, failures. Only a change
    /// here triggers a disk write.
    pub(crate) persisted: BTreeMap<String, (State, Option<u32>, u32)>,
    /// Boot identity captured once; every runtime record carries it.
    boot_id: Option<String>,
    /// Cheap fingerprint of `services.d`; a change triggers a reconcile.
    pub(crate) definitions_fingerprint: Vec<(String, u64, u64)>,
    /// periodic rescan 只登记请求，由 daemon 的 pending 表执行。
    pub(crate) rescan_requested: bool,
    pub(crate) next_rescan_ms: u64,
    pub(crate) rescan_interval_ms: u64,
    /// Temp-file retention and the supervisor's own cleanup cadence.
    temp_retention: Duration,
    pub(crate) temp_cleanup_interval_ms: u64,
    pub(crate) next_temp_cleanup_ms: u64,
    pub(crate) wake: Arc<Wake>,
    /// Who reads plugin stdio; the factory copies it into every new slot.
    stdio: crate::wire::contract::stdio::Target,
    /// Set whenever the registry projection changed; compose drains it.
    pub(crate) catalog_dirty: bool,
    pub(crate) reactor: Option<Arc<Reactor>>,
    /// One place that turns a definition into a slot.
    pub(crate) factory: SlotFactory,
    /// 调用统计的定时发线（ADR-0024）：`stats_interval_secs = 0` 时 sink 为空，
    /// 既不建文件也不占定时器。
    pub(crate) stats: StatsLog,
    /// Inbound `svcd.call` requests (#618). Slots push, the daemon drains.
    bridge_rx: std::sync::mpsc::Receiver<crate::supervise::ops::slot::BridgeCall>,
    /// 每个工具型包一条并发 lane（#624）：数在飞的 hook 进程，并持有
    /// `concurrent: false` 的串行队列。daemon 的 `tools/call` 和 flow 引擎共用它，
    /// 所以同一个包不管从哪个面调用都只有一个上限。
    hook_lanes: std::collections::HashMap<String, Arc<crate::supervise::ops::hook_lane::HookLane>>,
    /// 复合应用包的组件运行时（#952）。
    pub(crate) components: crate::supervise::ops::component::ComponentRuntime,
    /// 通知总线的发布入口；组件实例要把通知同时投递给它的每个 `<app>:<dep>` 作用域。
    pub(crate) notifier: Notifier,
}

impl Supervisor {
    pub(crate) fn new(
        config: Arc<Config>,
        mut registry: Registry,
        raw_hub: Arc<crate::wire::contract::rawhub::RawHub>,
        notifier: Notifier,
    ) -> Self {
        registry.configure_builtins(&config);
        let wake = Arc::new(Wake::new());
        let (bridge_tx, bridge_rx) =
            std::sync::mpsc::sync_channel(crate::supervise::ops::slot::BRIDGE_QUEUE);
        let factory = SlotFactory::new(
            config.clone(),
            wake.clone(),
            raw_hub,
            notifier.clone(),
            bridge_tx.clone(),
        );
        let mut slots = BTreeMap::new();
        for service in registry.managed_values() {
            if let Some(slot) = factory.build(service) {
                slots.insert(service.id.clone(), slot);
            }
        }
        let rescan_interval_ms = config.settings.rescan_interval_ms();
        let temp_retention = config.settings.temp_retention();
        let temp_cleanup_interval_ms = config.settings.temp_cleanup_interval().as_millis() as u64;
        let definitions_fingerprint =
            crate::supervise::ops::rescan::definitions_fingerprint(&config.paths);
        // 发线要在组合根派生完 `limits` 之后打开：轮转阈值与份数都从那里来，
        // 统计不新增尺寸键（ADR-0024）。
        let stats = StatsLog::open(
            &config.paths,
            &config.limits,
            config.settings.stats_interval_secs(),
            log::clock(),
        );
        let mut launchers = Launchers::default();
        launchers.register(
            "builtin",
            Box::new(
                crate::supervise::ops::builtin_adapter::BuiltinLauncher::new(Some(
                    config.paths.clone(),
                )),
            ),
        );
        let mut supervisor = Supervisor {
            config,
            registry,
            slots,
            launchers: Arc::new(launchers),
            persisted: BTreeMap::new(),
            boot_id: crate::platform::host::process::boot_id(),
            definitions_fingerprint,
            rescan_requested: false,
            rescan_interval_ms,
            next_rescan_ms: rescan_interval_ms,
            temp_retention,
            temp_cleanup_interval_ms,
            next_temp_cleanup_ms: 0,
            wake,
            stdio: crate::wire::contract::stdio::Target::threaded(),
            bridge_rx,
            hook_lanes: std::collections::HashMap::new(),
            catalog_dirty: false,
            reactor: None,
            factory,
            stats,
            components: crate::supervise::ops::component::ComponentRuntime::default(),
            notifier,
        };
        supervisor.load_components_initial();
        supervisor
    }

    /// 包离开注册表时丢掉它的 lane。在飞调用持有 `Arc`，正常完成；之后重装会用
    /// 新的 `concurrent` 策略重新建 lane。
    pub(crate) fn drop_hook_lane(&mut self, id: &str) {
        self.hook_lanes.remove(id);
    }

    /// 一个工具型包的并发 lane，首次使用时创建。
    ///
    /// launcher 在创建时捕获：两个调用方（daemon 的 `tools/call` 和 flow 引擎）
    /// 都把任务交给同一个宿主阻塞池，所以先到者建好，后来者复用。
    pub(crate) fn hook_lane(
        &mut self,
        id: &str,
        concurrent: bool,
        launch: impl Fn(crate::supervise::ops::slot::HookTask) + Send + Sync + 'static,
    ) -> Arc<crate::supervise::ops::hook_lane::HookLane> {
        if let Some(lane) = self.hook_lanes.get(id) {
            return lane.clone();
        }
        let parallel = self.config.limits.hook_parallel;
        let queue = self.config.limits.hook_queue;
        let lane = crate::supervise::ops::hook_lane::HookLane::for_policy(
            concurrent, parallel, queue, launch,
        );
        self.hook_lanes.insert(id.to_string(), lane.clone());
        lane
    }

    pub(crate) fn service(&self, id: &str) -> Option<&Service> {
        self.registry.get(id)
    }

    /// Take one inbound `svcd.call` a slot queued for the daemon (#618).
    pub(crate) fn next_bridge_call(&mut self) -> Option<crate::supervise::ops::slot::BridgeCall> {
        self.bridge_rx.try_recv().ok()
    }

    /// 给运行中的插件排一条宿主通知。没有槽、未运行或通知队列满时返回
    /// false；调用方负责在队列恢复后发 reset。
    pub(crate) fn notify_plugin(
        &mut self,
        id: &str,
        method: &str,
        params: serde_json::Value,
    ) -> bool {
        let Some(slot) = self.slots.get(id) else {
            return false;
        };
        if slot.machine.state != crate::kernel::registry::State::Running {
            return false;
        }
        slot.handle().notify(method, params)
    }

    pub(crate) fn is_running(&self, id: &str) -> bool {
        if let Some(slot) = self.slots.get(id) {
            return !matches!(slot.machine.state, State::Stopped | State::Failed);
        }
        self.components.app_instances.contains_key(id) && self.component_app_running(id)
    }

    /// Clear one plugin's log files: the service log (through the live writer
    /// when the plugin is running) plus the hooks log, which has no persistent
    /// writer because it exists only for the duration of one hook run.
    pub(crate) fn clear_logs(&mut self, id: &str) -> std::io::Result<usize> {
        if self.components.app_instances.contains_key(id) {
            return self.clear_component_logs(id);
        }
        let rotations = self.config.limits.log_rotations;
        let logs_dir = self.config.paths.logs_dir.clone();
        let mut removed = match self.slots.get_mut(id) {
            Some(slot) => slot.clear_logs()?,
            None => log::remove_log_files(&logs_dir, id, rotations)?,
        };
        removed += log::remove_log_files(&logs_dir, &format!("{}-hooks", id), rotations)?;
        if removed > 0 {
            // The audit line belongs to the plugin's own (freshly recreated) log,
            // not the daemon log: whoever reads `<id>.log` sees who cleared it.
            log::append_plugin_line(
                &logs_dir,
                id,
                &self.config.limits,
                log::Level::Info,
                &format!("logs cleared: {} ({} files)", id, removed),
            )?;
        }
        Ok(removed)
    }

    /// Replace one definition and, when it is not running, its slot. The caller
    /// (compose) decides whether to stop the service first.
    pub(crate) fn install(&mut self, service: Service, running: bool) -> Result<(), ProblemError> {
        if let Err(error) = service.carrier() {
            return Err(Problem::Internal.error(format!("plugin {}: {}", service.id, error)));
        }
        // The registry decides id collisions (and names both display names);
        // it must run before the slot table is touched so a rejected install
        // leaves the running service alone.
        self.registry
            .insert_or_replace(service.clone())
            .map_err(|detail| Problem::Conflict.error(detail))?;
        // 重装可能改 `concurrent`；旧 lane 的策略不能活得比声明它的包更久。
        // 在飞调用持有 Arc，正常完成；之后的调用用新 lane。
        self.hook_lanes.remove(&service.id);
        if !running {
            self.slots.remove(&service.id);
            if let Some(slot) = self.factory.build(&service) {
                self.slots.insert(service.id.clone(), slot);
            }
        }
        Ok(())
    }

    /// Whether the tool catalog changed since the last check. Compose owns the
    /// cache; the supervisor only reports that its projection moved.
    pub(crate) fn take_catalog_dirty(&mut self) -> bool {
        std::mem::take(&mut self.catalog_dirty)
    }

    pub(crate) fn forget(&mut self, id: &str) {
        self.slots.remove(id);
        self.hook_lanes.remove(id);
        self.registry.remove(id);
        self.persisted.remove(id);
        runtime::remove(id, &self.config.paths);
    }

    /// Probe a recorded pid once: the model takes a `runtime::ProcessStamp` and
    /// never touches the OS.
    pub(crate) fn process_probe(pid: u32) -> runtime::ProcessStamp {
        if crate::platform::host::process::alive(pid) {
            runtime::ProcessStamp::Alive {
                starttime: crate::platform::host::process::start_time(pid),
            }
        } else {
            runtime::ProcessStamp::Gone
        }
    }

    /// The adoption-side guard: a record with no `since` stays "never
    /// happened" (`0`) instead of being anchored to this daemon's boot. One
    /// helper so both adoption branches agree.
    pub(crate) fn adopted_since(now: Now, record: &Record) -> u64 {
        anchored_mono_ms(now, record.since).unwrap_or(0)
    }

    /// Reconnect to processes that survived a previous daemon. A record is only
    /// trusted when its boot id matches, the pid is alive and the pid's start
    /// time still matches (a reused pid fails this check). On Windows the job
    /// objects kill the tree with the daemon, so there is nothing to adopt.
    pub(crate) fn adopt_runtime(&mut self, now: Now) {
        let boot = self
            .boot_id
            .clone()
            .or_else(crate::platform::host::process::boot_id);
        for id in self.slots.keys().cloned().collect::<Vec<_>>() {
            let Some(record) = runtime::load(&id, &self.config.paths) else {
                continue;
            };
            if !runtime::same_boot(&record, boot.as_deref()) {
                info!("{}: discarding runtime record from another boot", id);
                runtime::remove(&id, &self.config.paths);
                continue;
            }
            let Some(pid) = record.pid else {
                // A finished one-shot has no pid but its effect survives: keep
                // reporting running instead of re-running the work on restart.
                // This works on every platform because no process is involved.
                let keep = record.state == State::Running
                    && self
                        .slots
                        .get(&id)
                        .map(|slot| slot.machine.remain_after_exit)
                        .unwrap_or(false);
                if keep {
                    let since = Self::adopted_since(now, &record);
                    let last_exit = record.last_exit;
                    let failures = record.failures;
                    if let Some(slot) = self.slots.get_mut(&id) {
                        slot.adopt_finished(since, last_exit);
                    }
                    self.persisted
                        .insert(id.clone(), (State::Running, None, failures));
                } else {
                    runtime::remove(&id, &self.config.paths);
                }
                continue;
            };
            // Windows has no process to adopt: the job object took the tree
            // down with the daemon. Records are only cleaned up there.
            if cfg!(windows) {
                runtime::remove(&id, &self.config.paths);
                continue;
            }
            match runtime::pid_state(&record, Self::process_probe(pid)) {
                runtime::PidState::Gone => {
                    runtime::remove(&id, &self.config.paths);
                    continue;
                }
                runtime::PidState::Reused { expected, actual } => {
                    warn!(
                        "{}: pid {} was reused (starttime {} != {}); not adopting",
                        id, pid, actual, expected
                    );
                    runtime::remove(&id, &self.config.paths);
                    continue;
                }
                runtime::PidState::Same | runtime::PidState::Unknown => {}
            }
            let since = Self::adopted_since(now, &record);
            let ready = anchored_mono_ms(now, record.ready_since);
            let failures = record.failures;
            let last_exit = record.last_exit;
            let state = record.state;
            let was_stopping = state == State::Stopping;
            if let Some(slot) = self.slots.get_mut(&id) {
                slot.adopt(pid, state, since, ready, failures, last_exit, now.mono_ms);
                if was_stopping {
                    // Finish the interrupted stop the same way a live stop
                    // does: stop action first, then signals and the kill
                    // window. Otherwise the service's cleanup would be lost.
                    // The record does not say who asked, so the action sees the
                    // plain `stop` reason rather than a guessed one.
                    slot.request_stop(now.mono_ms, StopReason::Stop);
                }
                let adopted = slot.machine.state;
                let adopted_pid = slot.machine.pid;
                self.persisted
                    .insert(id.clone(), (adopted, adopted_pid, failures));
            }
        }
    }

    /// Remove runtime records that no longer have a definition. `reload` and
    /// the daemon's own removal paths clean records for services they know
    /// about; a definition deleted while the daemon was down leaves an orphan
    /// that nothing else would ever visit.
    pub(crate) fn sweep_runtime_records(&mut self) {
        let directory = self.config.paths.run_dir.clone();
        let Ok(entries) = fs::read_dir(&directory) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            let Some(id) = name.strip_suffix(".json") else {
                continue;
            };
            if self.registry.get(id).is_none() && !self.components.instances.contains_key(id) {
                // A definition deleted while the daemon was down: take its
                // process group down too (validated by pid + starttime), then
                // forget the record.
                if let Some(record) = runtime::load(id, &self.config.paths) {
                    if let Some(pid) = record.pid {
                        let state = runtime::pid_state(&record, Self::process_probe(pid));
                        if matches!(state, runtime::PidState::Same | runtime::PidState::Unknown) {
                            crate::platform::host::process::terminate_tree(pid);
                        }
                    }
                }
                runtime::remove(id, &self.config.paths);
                self.persisted.remove(id);
                warn!("dropped orphan runtime record {}", id);
            }
        }
    }

    /// Write the runtime record of every service whose (state, pid, failures)
    /// tuple changed since the last write. Stopped/failed services with no pid
    /// need no record: there is nothing to reconnect.
    pub(crate) fn persist_states(&mut self, now: Now) {
        let boot = self.boot_id.clone();
        for id in self.slots.keys().cloned().collect::<Vec<_>>() {
            // Read the same facet the status projection reads, and anchor it
            // with the kernel's one guarded conversion. A `since_ms` of 0 means
            // "never started", so it must stay absent on disk too.
            let live = self.slots[&id].machine.live();
            let (state, pid, failures) = (live.state, live.pid, live.failures);
            if self.persisted.get(&id) == Some(&(state, pid, failures)) {
                continue;
            }
            if pid.is_none() && matches!(state, State::Stopped | State::Failed) {
                runtime::remove(&id, &self.config.paths);
                self.persisted.remove(&id);
                continue;
            }
            let record = Record {
                boot: boot.clone(),
                state,
                pid,
                starttime: pid.and_then(crate::platform::host::process::start_time),
                since: anchored_secs(now, live.since_ms),
                ready_since: anchored_secs_opt(now, live.ready_since_ms),
                failures,
                last_exit: live.last_exit,
            };
            match runtime::save(&id, &record, &self.config.paths) {
                Ok(()) => {
                    self.persisted.insert(id, (state, pid, failures));
                }
                Err(error) => error!("{}: cannot persist state: {}", id, error),
            }
        }
    }

    pub(crate) fn set_wake(&mut self, wake: Arc<Wake>) {
        self.wake = wake.clone();
        self.factory.set_wake(wake.clone());
        for slot in self.slots.values_mut() {
            slot.set_wake(wake.clone());
        }
    }

    pub(crate) fn set_reactor(&mut self, reactor: Option<Arc<Reactor>>) {
        // The supervisor loop polls plugin stdio itself. Attaching the poll's
        // self-pipe to the shared wake latch means a management request or a
        // queued raw frame interrupts that poll instead of waiting it out.
        if let Some(reactor) = &reactor {
            // Synchronous waits on this thread (an install hook, a status
            // hook) get an explicit poll closure from hook_pump.
            self.wake.set_interrupt(reactor.interrupt_handle());
        }
        self.reactor = reactor.clone();
        self.stdio = match reactor {
            Some(reactor) => crate::wire::contract::stdio::Target::polled(reactor),
            None => crate::wire::contract::stdio::Target::threaded(),
        };
        self.factory.set_stdio(self.stdio.clone());
        for slot in self.slots.values_mut() {
            slot.set_stdio(self.stdio.clone());
        }
    }

    pub(crate) fn set_raw_hub(&mut self, raw_hub: Arc<crate::wire::contract::rawhub::RawHub>) {
        self.factory.set_raw_hub(raw_hub.clone());
        for slot in self.slots.values_mut() {
            slot.set_raw_hub(Some(raw_hub.clone()));
        }
    }

    pub(crate) fn start_enabled(&mut self, clock: &Clock) {
        let started = Instant::now();
        let mut eligible = Vec::new();
        for id in self.slots.keys().cloned().collect::<Vec<_>>() {
            let enabled = self
                .registry
                .get(&id)
                .map(|service| service.enabled)
                .unwrap_or(false);
            if !enabled {
                continue;
            }
            // A reload must not resurrect services the operator stopped or
            // bring a Failed service back behind their back.
            if self.slots[&id].machine.state != State::Stopped {
                continue;
            }
            let missing = self.registry.missing_dependencies(&id);
            if missing.is_empty() {
                eligible.push(id);
            } else {
                eprintln!(
                    "svcd: warning: skipping {}: missing dependencies: {}",
                    id,
                    missing.join(", ")
                );
            }
        }
        if eligible.is_empty() {
            self.start_components(clock);
            log::note_slow("start_enabled", started);
            return;
        }
        let layers = match self.registry.start_layers(&eligible) {
            Ok(layers) => layers,
            Err(error) => {
                error!("start enabled: {}", error);
                self.start_components(clock);
                log::note_slow("start_enabled", started);
                return;
            }
        };
        for layer in layers {
            let deadline = self.start_deadline(clock, layer.iter().map(String::as_str));
            if let Err(error) = self.start_layer(&layer, deadline, clock) {
                error!("start enabled: {}", error);
            }
        }
        self.start_components(clock);
        log::note_slow("start_enabled", started);
    }

    /// One non-blocking supervisor pass: plugin stdio, the state machines and
    /// the periodic timers. Everything reads the same `now` snapshot, so a pass
    /// cannot mix two clock reads. The clock is only needed because a due rescan
    /// reconciles by blocking on start / stop.
    pub(crate) fn tick(&mut self, now: Now) {
        let started = Instant::now();
        self.maybe_refresh_components(now.mono_ms);
        self.pump(now);
        self.cleanup_retiring_components();
        log::note_slow("pump", started);
        if self.rescan_interval_ms > 0 && now.mono_ms >= self.next_rescan_ms {
            self.next_rescan_ms = now.mono_ms.saturating_add(self.rescan_interval_ms);
            let started = Instant::now();
            self.rescan_if_changed();
            log::note_slow("rescan", started);
        }
        if self.temp_cleanup_interval_ms > 0 && now.mono_ms >= self.next_temp_cleanup_ms {
            self.next_temp_cleanup_ms = now.mono_ms.saturating_add(self.temp_cleanup_interval_ms);
            let started = Instant::now();
            match crate::platform::storage::cleanup(&self.config.paths, self.temp_retention) {
                Ok(0) => {}
                Ok(removed) => {
                    info!("temp cleanup removed {} file(s)", removed)
                }
                Err(error) => warn!("temp cleanup failed: {}", error),
            }
            log::note_slow("temp cleanup", started);
        }
        self.flush_stats(now);
    }

    /// 到期就把每个槽的累计指标写成一行 `stats.log`（ADR-0024）。一个服务一行，
    /// 写失败按日志汇的惯例静默丢弃；`stats_interval_secs = 0` 时不会走到这里。
    fn flush_stats(&mut self, now: Now) {
        if !self.stats.due(now.mono_ms) {
            return;
        }
        let started = Instant::now();
        let mut lines = Vec::with_capacity(self.slots.len());
        for slot in self.slots.values_mut() {
            lines.push(slot.stats_line(now.mono_ms));
        }
        for line in lines {
            self.stats.write(&line);
        }
        log::note_slow("stats", started);
    }

    /// How long the loop may wait before the next timer is due, capped by the
    /// poll tick so shutdown and the reactor are serviced even with no timers.
    pub(crate) fn next_wait(&self, now: Now) -> Duration {
        let mut wait = POLL_WAIT;
        for (interval, next) in [
            (self.rescan_interval_ms, self.next_rescan_ms),
            (self.temp_cleanup_interval_ms, self.next_temp_cleanup_ms),
        ] {
            if interval > 0 {
                wait = wait.min(Duration::from_millis(next.saturating_sub(now.mono_ms)));
            }
        }
        if let Some(stats_wait) = self.stats.next_wait(now.mono_ms) {
            wait = wait.min(stats_wait);
        }
        wait
    }

    /// Bounded wait for the next event. With a reactor this wait *is* the
    /// plugin poll: the supervisor loop owns plugin stdio, and the shared wake
    /// latch writes to the poll's self-pipe so a management request returns at
    /// once. Without one (no reactor was installed) the condvar latch is the
    /// wake source.
    pub(crate) fn wait_for_work(&self, timeout: Duration) {
        if let Some(reactor) = &self.reactor {
            reactor.poll_once(timeout);
            return;
        }
        self.wake.wait_timeout(timeout);
    }

    pub(crate) fn statuses(&self, now: Now) -> Vec<Status> {
        self.registry
            .values()
            .filter(|service| !crate::kernel::registry::is_reserved_id(&service.id))
            // A tool-only package has no supervised slot and no service state to
            // show, so it is not a row here: `svc list`, `/api/v1/services` and
            // the console snapshot all project this one list (#624). It stays
            // reachable for `svc.status` / `plugin.where` / uninstall / upgrade
            // and is still a callable target.
            .filter(|service| !service.is_tool_only())
            .map(|service| self.status_for(service, now))
            .collect()
    }

    /// 已安装的工具型包，作为 [`statuses`] 旁边的第二份清单。
    ///
    /// 它们没有服务状态，但控制台仍要把它们显示为已安装，并允许操作员开关。
    /// 把它们挡在 `statuses` 外，`svc list` 才仍是服务列表；这个方法给“列包”
    /// 的出口用。
    pub(crate) fn packages(&self, now: Now) -> Vec<Status> {
        self.registry
            .values()
            .filter(|service| {
                service.kind == crate::kernel::registry::Kind::Plugin
                    && service.is_tool_only()
                    && !crate::kernel::registry::is_reserved_id(&service.id)
            })
            .map(|service| self.status_for(service, now))
            .collect()
    }

    pub(crate) fn status_for_id(&self, id: &str, now: Now) -> Option<Status> {
        self.registry
            .get(id)
            .map(|service| self.status_for(service, now))
    }

    /// Liveness is a projection, not a second predicate: ask the same
    /// `Status::live` the list/status faces read, so "is this tool callable"
    /// and "what does status say" cannot drift apart (#230).
    pub(crate) fn is_live(&self, id: &str, now: Now) -> bool {
        self.status_for_id(id, now)
            .map(|status| status.summary.state == State::Running)
            .unwrap_or(false)
    }

    pub(crate) fn status_for(&self, service: &Service, now: Now) -> Status {
        if service.id == RESERVED_ID {
            return Status::builtin(service);
        }
        if crate::supervise::ops::component::is_component_app(service) {
            return self.component_app_status(service, now);
        }
        match self.slots.get(&service.id) {
            Some(slot) => Status::live(service, &slot.machine.live(), now),
            None => Status::of(service),
        }
    }

    pub(crate) fn pump(&mut self, now: Now) {
        // Plugin stdio belongs to this loop: one non-blocking pass before every
        // pump keeps plugin pipes moving inside a synchronous start/stop wait.
        // The reader-thread target needs no equivalent — its threads deliver
        // into the slot channels on their own.
        self.stdio.pump();
        let ids: Vec<String> = self.slots.keys().cloned().collect();
        let mut changed = false;
        for id in ids {
            let mut slot = self.slots.remove(&id).expect("slot");
            let before = slot.machine.state;
            slot.pump(now.mono_ms);
            if slot.machine.state != before {
                changed = true;
            }
            self.slots.insert(id, slot);
        }
        if changed {
            self.catalog_dirty = true;
        }
        self.persist_states(now);
    }
}
