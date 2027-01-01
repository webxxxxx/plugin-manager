use std::process::Child;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

#[cfg(test)]
use crate::kernel::contract::ProgressToken;
use crate::kernel::contract::{
    CancelToken, Contract, EventSink, Invocation, Reply, ReplySink, Settled,
};
use crate::kernel::failure::{Class, Failure, Rejection, Retry};
use crate::kernel::registry::{Exec, Hook, Lifecycle, Ready, Restart, State};
use crate::platform::host::wake::Wake;
use crate::platform::log::{self, LogWriter};
use crate::platform::paths::Paths;
use crate::supervise::model::supervisor::{self, Action, Event, Machine};
use crate::wire::contract::stdio::{self, Plan, Streams, Target};
use crate::wire::contract::RAW_PROTOCOL;
use crate::wire::message::ipc;
use crate::wire::message::rpc;

use self::action::{ActionEnd, ActionRun};
use self::calls::PendingCalls;
use self::commands::{abandon, apply_core_child_env, command_for};
use self::frames::Frames;
use self::handle::SlotRequest;
use self::port::PortProbe;
use self::started::StartedFlow;
use self::stats::CallStats;
use self::stop::StopFlow;
use self::tree::Descendants;

pub(crate) use self::call_hook::{HookCall, HookTask};
pub(crate) use self::commands::{apply_plugin_child_env, hook_command};
pub(crate) use self::handle::{SlotHandle, SlotWire};

/// Per-plugin in-flight cap from ticket #31. The full spec also describes a
/// 128-slot queue behind this cap; the ticket scopes this tracer bullet to the
/// in-flight cap, so a 65th concurrent call is rejected as busy instead.
#[cfg(test)]
pub(crate) const MAX_IN_FLIGHT: usize = crate::kernel::contract::MAX_IN_FLIGHT;
/// Bounded hand-off from a caller's thread to the slot event loop. A full queue
/// is backpressure ('Busy'), not unbounded memory growth.
pub(crate) const CALL_QUEUE: usize = 256;
/// 默认调用超时；生产装配点用 `default_timeout` / `max_timeout` 覆盖它。
pub(crate) const DEFAULT_CALL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
/// Bounded per-plugin stdout queue. A full queue pauses that plugin's reader
/// instead of growing memory without bound.
pub(crate) const FRAME_QUEUE: usize = 256;
/// Bounded hand-off for `svcd.call` in both directions (#618). A full queue is
/// backpressure the plugin sees as a Busy error, never a growing queue.
pub(crate) const BRIDGE_QUEUE: usize = 64;
/// 宿主发给插件的通知队列上限。队列满时由 daemon 记下待发送的 reset，
/// 不阻塞宿主事件发布方。
pub(crate) const NOTIFICATION_QUEUE: usize = 64;

/// 一条宿主发给插件的 JSON-RPC 通知（事件推送、事件重置等）。
#[derive(Debug)]
pub(crate) struct SlotNotification {
    pub(crate) method: String,
    pub(crate) params: Value,
}

/// One `svcd.call` a plugin sent on its own stdio channel (#618).
///
/// The slot has already checked the caller's token, so `plugin` is the identity
/// the host is willing to act as. The daemon answers through `reply`: a complete
/// JSON-RPC frame the slot writes back on the same pipe.
#[derive(Debug)]
pub(crate) struct BridgeCall {
    pub(crate) plugin: String,
    pub(crate) request: u64,
    pub(crate) service: String,
    pub(crate) capability: String,
    pub(crate) arguments: Value,
    /// 可选的执行预算（ADR-0070）；已校验为正整数。
    pub(crate) timeout_ms: Option<u64>,
    pub(crate) reply: mpsc::SyncSender<String>,
}

/// One supervised service: the pure state machine plus the OS handles and
/// deadlines the machine's actions drive.
type NotifySink = Arc<dyn Fn(&str, &Value) + Send + Sync>;

pub(crate) struct Slot {
    id: String,
    /// The directory set this slot uses for its log, its child environment and
    /// the blob store. Resolved once at the composition root.
    paths: Arc<Paths>,
    /// Where this plugin was installed (`<root>/<id>`), from the definition;
    /// `None` for a core service. Exported as `SVCD_PLUGIN_DIR` (#312).
    plugin_dir: Option<std::path::PathBuf>,
    /// The daemon's own listener, exported to a host-managed core package as
    /// `SVCD_SELF_BIND` so it can refuse a loopback MCP target (ADR-0050).
    self_bind: Option<String>,
    limits: Arc<crate::platform::limits::Limits>,
    pub(crate) machine: Machine,
    exec: Exec,
    lifecycle: Option<Lifecycle>,
    child: Option<Child>,
    stdin: Option<stdio::WriteEnd>,
    frames: Frames,
    wake: Option<Arc<Wake>>,
    /// Who reads this service's stdout/stderr: the supervisor's poll set (Unix
    /// readiness, Windows IOCP), or reader threads when no reactor was installed.
    stdio: Target,
    raw_hub: Option<Arc<crate::wire::contract::rawhub::RawHub>>,
    log: Option<Arc<Mutex<LogWriter>>>,
    pending: PendingCalls,
    /// 调用统计（ADR-0024）：只有本槽的事件循环写，发线时读同一份数据。
    stats: CallStats,
    start_deadline: Option<u64>,
    stop_deadline: Option<u64>,
    kill_deadline: Option<u64>,
    /// The stop action's own state, including the reason it runs for.
    stop: StopFlow,
    /// The start action (`lifecycle.start`) running before the process spawns.
    /// It is a preparation step: the process only starts once it exits.
    prelude: Option<ActionRun>,
    /// The post-ready action (`lifecycle.started`) and its gate state.
    started: StartedFlow,
    /// The `ready: port` probe for the current spawn.
    port: Option<PortProbe>,
    /// The process exited while the stop action was still owed. The exit is
    /// applied once that action ends, so `Stopped` means the cleanup finished.
    exit_awaiting_action: Option<(u32, Option<i32>)>,
    /// A stop request arrived while a stop action was still running; it is
    /// applied when that action ends.
    stop_after_action: bool,
    /// The whole service tree: a job object on Windows, `None` on Unix where
    /// the group plus `descendants` answer for the tree.
    tree: Option<crate::platform::host::process::Tree>,
    /// The descendants a stop has to take with it (#332, ADR-0031).
    descendants: Descendants,
    /// The leader exited but the tree is still alive; the service stays
    /// `Running` until it is gone.
    exit_while_tree_alive: Option<Option<i32>>,
    ping_id: u64,
    /// This slot was rebuilt from a runtime record after a daemon restart, so
    /// there is no `Child` handle: liveness is polled through the process group.
    adopted: bool,
    /// Optional contract used to validate capabilities and inline limits.
    contract: Option<Contract>,
    /// Capabilities answered by a one-shot action instead of the channel (#342).
    capability_hooks: std::collections::BTreeMap<String, Hook>,
    /// 在飞的 hook 调用。有界：每次调用一个进程，无界 fan-out 会把宿主 fork 死。
    /// 这个计数器只作状态读数；上限和串行队列由 [`HookLane`] 执行。
    hook_calls: Arc<std::sync::atomic::AtomicUsize>,
    /// 每个槽一条 lane：`concurrent: false` 的包同一时刻只跑一个 hook 进程，
    /// 其余最多 [`crate::supervise::ops::hook_lane::PARALLEL`] 个。
    hook_lane: Arc<crate::supervise::ops::hook_lane::HookLane>,
    /// Default timeout for a call that does not carry its own.
    call_timeout: std::time::Duration,
    /// Face-side projection of a plugin notification (progress/logging).
    notify_sink: Option<NotifySink>,
    /// The authorization issued to this slot's process at spawn (#618). Only a
    /// plugin slot has one; a core service keeps the bridge closed.
    service_token: Option<String>,
    /// Whether this slot may use the bridge at all (a plugin slot). The token
    /// itself is minted per spawn, in `begin_start`.
    bridge_enabled: bool,
    /// Where an inbound `svcd.call` goes. `None` until the supervisor installs
    /// the bridge, which is also when the slot must refuse the method.
    bridge: Option<mpsc::SyncSender<BridgeCall>>,
    /// Replies from the daemon, written back on the same pipe. Bounded: a full
    /// queue drops the reply and the plugin sees its own timeout.
    bridge_reply_tx: mpsc::SyncSender<String>,
    /// 宿主发给插件的通知（宿主事件推送）；有界，不阻塞 daemon。
    notification_tx: mpsc::SyncSender<SlotNotification>,
    notification_rx: Receiver<SlotNotification>,
    bridge_reply_rx: Receiver<String>,
    /// Requests submitted by callers, drained on the event loop.
    request_tx: mpsc::SyncSender<SlotRequest>,
    request_rx: Receiver<SlotRequest>,
    /// Coarse health snapshot for `SlotHandle::probe`.
    health: Arc<AtomicU8>,
}

impl Drop for Slot {
    fn drop(&mut self) {
        // Dropping the slot means no event loop will ever answer its pending
        // calls. Complete both the in-flight and still-queued ones here instead
        // of dropping the 'FnOnce' sinks and leaving callers waiting forever.
        // 槽销毁后不会再发线，统计无处可去，所以这里不记账（`None`）。
        self.fail_pending("service runtime stopped", None);
        // A hook still running belongs to a slot nobody will drive again.
        self.abort_started();
        while let Ok(request) = self.request_rx.try_recv() {
            (request.done)(Err(Failure::new(
                Class::NotRunning,
                Retry::After(std::time::Duration::from_secs(1)),
                "service runtime stopped",
            )));
        }
    }
}

/// 给一个槽建 hook lane：每条 lane 的 launcher 起一条短命线程，线程里跑一次
/// hook 进程。`set_exec` 在 `concurrent` 变化时用同一个工厂重建。
fn make_hook_lane(
    id: &str,
    concurrent: bool,
    limits: Arc<crate::platform::limits::Limits>,
) -> Arc<crate::supervise::ops::hook_lane::HookLane> {
    let id = id.to_string();
    let parallel = limits.hook_parallel;
    let queue = limits.hook_queue;
    crate::supervise::ops::hook_lane::HookLane::for_policy(
        concurrent,
        parallel,
        queue,
        move |task| {
            let spawned = std::thread::Builder::new()
                .name(format!("svcd-{}-call", id))
                .stack_size(crate::platform::host::threads::io_stack(&limits))
                .spawn(move || task.run());
            if let Err(error) = spawned {
                error!("{}: cannot start a worker for a hook call: {}", id, error);
            }
        },
    )
}

impl Slot {
    pub(crate) fn new(
        id: String,
        exec: Exec,
        lifecycle: Option<Lifecycle>,
        restart: Restart,
        paths: Arc<Paths>,
        limits: Arc<crate::platform::limits::Limits>,
    ) -> Self {
        let (request_tx, request_rx) = mpsc::sync_channel(CALL_QUEUE);
        let (bridge_reply_tx, bridge_reply_rx) = mpsc::sync_channel(BRIDGE_QUEUE);
        let (notification_tx, notification_rx) = mpsc::sync_channel(NOTIFICATION_QUEUE);
        let hook_lane = make_hook_lane(&id, exec.modes.concurrent, limits.clone());
        Slot {
            id,
            plugin_dir: None,
            self_bind: None,
            paths,
            limits,
            machine: Machine::new(restart),
            exec,
            lifecycle,
            child: None,
            stdin: None,
            frames: Frames::new(),
            wake: None,
            stdio: Target::threaded(),
            raw_hub: None,
            log: None,
            pending: PendingCalls::new(),
            stats: CallStats::new(),
            start_deadline: None,
            stop_deadline: None,
            kill_deadline: None,
            stop: StopFlow::new(),
            prelude: None,
            started: StartedFlow::new(),
            port: None,
            exit_awaiting_action: None,
            stop_after_action: false,
            tree: None,
            descendants: Descendants::default(),
            exit_while_tree_alive: None,
            ping_id: 1,
            adopted: false,
            contract: None,
            capability_hooks: Default::default(),
            hook_calls: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            hook_lane,
            call_timeout: DEFAULT_CALL_TIMEOUT,
            notify_sink: None,
            service_token: None,
            bridge_enabled: false,
            bridge: None,
            bridge_reply_tx,
            bridge_reply_rx,
            notification_tx,
            notification_rx,
            request_tx,
            request_rx,
            health: Arc::new(AtomicU8::new(0)),
        }
    }

    pub(crate) fn handle(&self) -> SlotHandle {
        SlotHandle {
            requests: self.request_tx.clone(),
            notifications: self.notification_tx.clone(),
            wake: self.wake.clone(),
            health: self.health.clone(),
        }
    }

    /// Clear this slot's service log. A running slot owns an open writer, so
    /// the truncation goes through it; a stopped slot has no handle and the
    /// files are removed directly.
    pub(crate) fn clear_logs(&mut self) -> std::io::Result<usize> {
        match self.log.as_mut() {
            Some(writer) => match writer.lock() {
                Ok(mut writer) => writer.reset(),
                Err(_) => Ok(0),
            },
            None => {
                log::remove_log_files(&self.paths.logs_dir, &self.id, self.limits.log_rotations)
            }
        }
    }

    pub(crate) fn set_contract(&mut self, contract: Contract) {
        self.contract = Some(contract);
    }

    pub(crate) fn set_call_timeout(&mut self, timeout: std::time::Duration) {
        self.call_timeout = timeout;
    }

    pub(crate) fn set_notifier(&mut self, notify: NotifySink) {
        self.notify_sink = Some(notify);
    }

    pub(crate) fn set_exec(&mut self, exec: Exec) {
        // `concurrent` 是策略，不是进程参数；重装/热更新换了策略就换 lane，
        // 否则旧上限会一直跟到这个 slot 结束。
        let rebuild = self.exec.modes.concurrent != exec.modes.concurrent;
        let lane =
            rebuild.then(|| make_hook_lane(&self.id, exec.modes.concurrent, self.limits.clone()));
        self.exec = exec;
        if let Some(lane) = lane {
            self.hook_lane = lane;
        }
    }

    pub(crate) fn set_lifecycle(&mut self, lifecycle: Option<Lifecycle>) {
        self.lifecycle = lifecycle;
    }

    /// Capability hooks, by capability name. Only a plugin with no protocol
    /// channel has them (the loader rejects the other combinations).
    pub(crate) fn set_capability_hooks(&mut self, hooks: std::collections::BTreeMap<String, Hook>) {
        self.capability_hooks = hooks;
    }

    /// The definition's start action (a preparation step), if any.
    fn start_action(&self) -> Option<&crate::kernel::registry::Hook> {
        self.lifecycle
            .as_ref()
            .and_then(|lifecycle| lifecycle.start.as_ref())
    }

    /// The definition's stop action (cleanup after the process is gone), if any.
    fn stop_action(&self) -> Option<&crate::kernel::registry::Hook> {
        self.lifecycle
            .as_ref()
            .and_then(|lifecycle| lifecycle.stop.as_ref())
    }

    pub(crate) fn set_restart(&mut self, restart: Restart) {
        self.machine.restart = restart;
    }

    pub(crate) fn set_remain_after_exit(&mut self, remain_after_exit: bool) {
        self.machine.remain_after_exit = remain_after_exit;
    }

    /// Reconnect to a *finished* one-shot: the effect is still there, but there
    /// is no process to validate or adopt. The record only restores the
    /// reported state (so an svcd restart does not re-run the work).
    pub(crate) fn adopt_finished(&mut self, since_ms: u64, last_exit: Option<i32>) {
        self.machine.state = State::Running;
        self.machine.pid = None;
        self.machine.since_ms = since_ms;
        self.machine.ready_since_ms = None;
        self.machine.next_at_ms = None;
        self.machine.last_exit = last_exit;
        self.adopted = false;
        info!("{}: restored finished one-shot state (no pid)", self.id);
    }

    /// Reconnect this slot to a process that outlived the previous daemon.
    /// `state` is what the record said: a live `running`/`starting` process is
    /// adopted as Running. A record that was `stopping` is adopted the same way
    /// and the caller then runs a normal stop, so the stop action is not lost.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn adopt(
        &mut self,
        pid: u32,
        state: State,
        since_ms: u64,
        ready_since_ms: Option<u64>,
        failures: u32,
        last_exit: Option<i32>,
        now: u64,
    ) {
        let _ = now;
        self.machine.pid = Some(pid);
        self.machine.failures = failures;
        self.machine.last_exit = last_exit;
        self.machine.ready_since_ms = ready_since_ms;
        self.adopted = true;
        match state {
            State::Running | State::Starting | State::Stopping => {
                self.machine.state = State::Running;
                self.machine.since_ms = since_ms;
                info!("{}: adopted pid {}", self.id, pid);
            }
            _ => {
                self.machine.pid = None;
                self.adopted = false;
                self.machine.state = State::Stopped;
            }
        }
    }

    pub(crate) fn set_protocol(&mut self, protocol: u32) {
        self.frames.set_protocol(protocol);
    }

    /// From the definition, not the location index: both describe the same tree.
    pub(crate) fn set_plugin_dir(&mut self, plugin_dir: Option<std::path::PathBuf>) {
        self.plugin_dir = plugin_dir;
    }

    /// The daemon's own listener, for the core-package loopback guard.
    pub(crate) fn set_self_bind(&mut self, self_bind: Option<String>) {
        self.self_bind = self_bind;
    }

    /// Allow this slot to use the bridge (#618). Only a plugin slot is enabled:
    /// a core service (package or `services.d` definition) is operator code.
    pub(crate) fn enable_bridge(&mut self) {
        self.bridge_enabled = true;
    }

    /// The authorization the current spawn presents on `svcd.call` (#618).
    /// Hooks run as the plugin, so they carry the same token.
    pub(crate) fn service_token(&self) -> Option<&str> {
        self.service_token.as_deref()
    }

    /// Install the daemon's inbound queue and the identity this slot speaks
    /// with. Called once by the factory for every slot it builds.
    pub(crate) fn set_bridge(&mut self, bridge: mpsc::SyncSender<BridgeCall>) {
        self.bridge = Some(bridge);
    }

    /// Whether callers depend on this service's stdio channel staying open.
    /// The rule itself lives in `kernel::peer` so the definition loader, the
    /// manifest check and the runtime cannot drift apart.
    pub(crate) fn is_channel_peer(&self) -> bool {
        crate::kernel::peer::is_channel_peer(self.exec.ready, self.frames.protocol())
    }

    /// Seed the state for a service that was already unhealthy at scan time
    /// (for example a plugin whose compat check failed). No process is attached.
    pub(crate) fn set_initial_state(&mut self, state: State) {
        if state == State::Failed {
            self.machine.state = State::Failed;
            self.machine.pid = None;
            self.adopted = false;
        }
    }

    pub(crate) fn set_protocol_only(&mut self, protocol_only: bool) {
        self.frames.set_protocol_only(protocol_only);
    }

    pub(crate) fn set_wake(&mut self, wake: Arc<Wake>) {
        self.wake = Some(wake);
    }

    /// Adopt the daemon's stdio target. A slot created after the poll set
    /// started gets the poll target; every earlier slot is updated here.
    pub(crate) fn set_stdio(&mut self, stdio: Target) {
        self.stdio = stdio;
    }

    pub(crate) fn set_raw_hub(&mut self, hub: Option<Arc<crate::wire::contract::rawhub::RawHub>>) {
        self.raw_hub = hub;
    }

    pub(crate) fn pump(&mut self, now: u64) {
        self.drain_requests(now);
        self.drain_frames(now);
        self.drain_bridge_replies();
        self.drain_notifications();
        self.check_prelude(now);
        self.check_exit(now);
        self.check_started(now);
        self.check_port_ready(now);
        self.check_stop_action(now);
        self.check_timers(now);
        self.sync_health();
    }
    fn sync_health(&self) {
        let code = match self.machine.health().state() {
            Settled::Live => 1,
            Settled::Ready => 2,
            Settled::Degraded(_) => 3,
            Settled::Stopped => 0,
        };
        self.health.store(code, Ordering::SeqCst);
    }

    pub(crate) fn apply(&mut self, event: Event, now: u64) {
        if self.intercept(event, now) {
            return;
        }
        let actions = self.machine.step(event, now);
        self.run_actions(actions, now);
    }
    fn run_actions(&mut self, actions: Vec<Action>, now: u64) {
        for action in actions {
            match action {
                Action::Spawn => {
                    self.abort_stop_action();
                    self.abort_prelude();
                    self.stop.reset();
                    self.reset_started();
                    self.abort_port();
                    self.fail_pending("service is restarting", Some(now));
                    self.begin_start(now);
                }
                Action::ArmStart => {
                    // A Ready that settled inside `Spawn` (`ready: exec` with a
                    // `started` action) already handed the window to the
                    // action; arming it here would put the 30s cap back on it
                    // (#341).
                    if !self.started.running() {
                        self.start_deadline =
                            Some(now.saturating_add(supervisor::START_TIMEOUT_MS));
                    }
                }
                Action::SignalPolite => self.stop_now(),
                Action::SignalForce => self.signal_force("stop timeout"),
                Action::ArmStop => {
                    self.stop_deadline = Some(now.saturating_add(supervisor::STOP_TIMEOUT_MS));
                }
                Action::ArmKill => {
                    self.kill_deadline = Some(now.saturating_add(supervisor::KILL_TIMEOUT_MS));
                }
                // A service that failed may have created half its resources:
                // run the stop action before the next attempt, like the shell
                // `svcd` worker does (`run_stop` before the retry sleep).
                Action::ArmBackoff { .. } => {
                    self.ensure_stop_action(now);
                }
                // A stable service that just crashed also gets its stop action
                // before the replacement starts.
                Action::Cleanup => {
                    if self.ensure_stop_action(now) {
                        self.stop.defer_cleanup();
                    } else {
                        self.apply(Event::RestartReady, now);
                    }
                }
                // The instance is not coming back: the stop action still owns
                // its cleanup, and `Stopped` waits for it (`check_stop_action`
                // sends StopSettled).
                Action::CleanupThenStop => {
                    if !self.ensure_stop_action(now) {
                        self.apply(Event::StopSettled, now);
                    }
                }
                Action::Publish => {}
                Action::Withdraw => self.fail_pending("service is not available", Some(now)),
                Action::GiveUp => {
                    // The start action is preparation for a process that will
                    // never run; a stop action already cleaning up is allowed
                    // to finish (it is bounded by its own timeout).
                    self.abort_prelude();
                    // No process is left to settle, but the attempt may have
                    // created resources: the stop action cleans them up, like
                    // every other exit path.
                    if self.machine.pid.is_none() && !self.stop.claimed() {
                        self.ensure_stop_action(now);
                    }
                    self.give_up(now);
                }
            }
        }
    }

    fn send_ping(&mut self) {
        let id = self.pending.allocate();
        self.ping_id = id;
        let line = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "svcd.ping",
            "params": {},
        })
        .to_string();
        if let Err(error) = self.write_json_frame(&line, ipc::CONTROL_FRAME_MAX) {
            error!("{}: ready ping {} write failed: {}", self.id, id, error);
        }
    }
    fn check_exit(&mut self, now: u64) {
        if self.adopted {
            let Some(pid) = self.machine.pid else {
                self.adopted = false;
                return;
            };
            if self.tree_alive() {
                return;
            }
            // An adopted process is not our child, so there is no exit status.
            self.note_exit(pid, None, "adopted, group gone");
            self.settle_exit(pid, None, now);
            return;
        }
        if let Some(child) = self.child.as_mut() {
            let status = match child.try_wait() {
                Ok(Some(status)) => status,
                _ => return,
            };
            let pid = self.machine.pid;
            self.child = None;
            if pid.is_some() && self.tree_alive() {
                // The leader is gone but the service tree is not. Keep the
                // service Running and settle the exit once the group is empty.
                self.exit_while_tree_alive = Some(status.code());
                return;
            }
            if let Some(pid) = pid {
                self.note_exit(pid, status.code(), "try_wait");
                self.settle_exit(pid, status.code(), now);
            }
            return;
        }
        let Some(code) = self.exit_while_tree_alive else {
            return;
        };
        if self.tree_alive() {
            return;
        }
        self.exit_while_tree_alive = None;
        if let Some(pid) = self.machine.pid {
            self.note_exit(pid, code, "pending exit");
            self.settle_exit(pid, code, now);
        }
    }

    /// One line per settled exit: the code decides restart vs stop, so the
    /// daemon log must carry it instead of only the resulting state.
    fn note_exit(&self, pid: u32, code: Option<i32>, how: &str) {
        info!(
            "{}: exit pid {} code {:?} while {:?} ({})",
            self.id, pid, code, self.machine.state, how
        );
    }

    fn check_timers(&mut self, now: u64) {
        self.expire_pending(now);
        // The start action has its own deadline; the process window opens once
        // it finishes. The post-ready action owns the window while it runs: its
        // own timeout is the only bound (#341).
        if self.machine.state == State::Starting
            && self.prelude.is_none()
            && !self.started.running()
        {
            if let Some(deadline) = self.start_deadline {
                if now >= deadline {
                    self.start_deadline = None;
                    self.apply(Event::StartTimeout, now);
                }
            }
        }
        if self.machine.state == State::Stopping {
            if let Some(deadline) = self.stop_deadline {
                if now >= deadline {
                    self.stop_deadline = None;
                    self.apply(Event::StopTimeout, now);
                }
            }
            if let Some(deadline) = self.kill_deadline {
                if now >= deadline {
                    self.kill_deadline = None;
                    self.apply(Event::KillTimeout, now);
                }
            }
        }
        if self.machine.state == State::Backoff {
            if let Some(next_at) = self.machine.next_at_ms {
                if now >= next_at {
                    // Wait for the pre-retry stop hook so the next attempt
                    // starts from a clean slate.
                    if self.stop.running() {
                        self.stop.defer_backoff();
                    } else {
                        self.apply(Event::BackoffElapsed, now);
                    }
                }
            }
        }
    }
    fn clear_process(&mut self, now: u64) {
        debug!(
            "{}: clear process (state {:?}, pid {:?})",
            self.id, self.machine.state, self.machine.pid
        );
        self.fail_pending("service exited", Some(now));
        self.stdio.unregister(&self.id);
        if let Some(hub) = &self.raw_hub {
            hub.unregister(&self.id);
        }
        self.child = None;
        self.adopted = false;
        self.stop.clear_cleanup();
        self.stdin = None;
        self.frames.detach();
        self.start_deadline = None;
        self.stop_deadline = None;
        self.kill_deadline = None;
        self.exit_while_tree_alive = None;
        self.exit_awaiting_action = None;
        self.descendants.clear();
    }
}

mod action;
mod call_hook;
mod calls;
mod commands;
mod frames;
mod handle;
mod port;
mod prelude;
mod spawn;
mod started;
mod stats;
mod stop;
mod tree;

#[cfg(test)]
mod tests;
