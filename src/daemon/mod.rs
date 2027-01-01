use std::collections::BTreeMap;
use std::sync::mpsc::Receiver;
use std::sync::Arc;
#[cfg(test)]
use std::time::SystemTime;

use serde_json::Value;

#[cfg(not(feature = "http"))]
type Api = ();
use crate::face::console_events::ConsoleHub;
use crate::face::uichannel::EventBus;
use crate::kernel::call::CallId;
use crate::kernel::events::HostEventBus;
use crate::kernel::registry::Registry;
use crate::platform::config::Config;
#[cfg(test)]
use crate::platform::paths::Paths;
#[cfg(feature = "http")]
use crate::server::auth::lan::{Lan, LanStatus};
use crate::supervise::ops::factory::Notifier;
use crate::supervise::ops::host::Supervisor;
use crate::wire::control::channel;
#[cfg(feature = "http")]
use std::sync::Mutex;

pub use bootstrap::run;

pub use shutdown::{shutdown, shutdown_quiet};

/// 装配期交给 HTTP 面与 v4 运行时的流事件接线。
///
/// 没有 `flow` feature 时是空结构：装配点照常传一个，构建里没有流。
/// 两个使用者必须拿同一个 `Arc<Hub>`：worker 写、SSE 读。
#[derive(Default, Clone)]
pub(crate) struct FlowWiring {
    #[cfg(feature = "flow")]
    pub hub: Option<Arc<crate::flow::feed::Hub>>,
}

mod assembly;
mod blocking;
mod bootstrap;
mod bridge;
#[cfg(feature = "http")]
mod console_events;
mod driver;
mod events;
#[cfg(feature = "flow")]
mod editor_descriptors;
#[cfg(feature = "flow")]
mod flow_api;
#[cfg(feature = "flow")]
mod flow_runtime;
#[cfg(feature = "flow")]
mod flow_targets;
#[cfg(feature = "flow")]
mod flow_worker;
mod install_bridge;
mod job_api;
mod jobs;
mod pending;
mod permissions;
mod plugins;
mod shutdown;
mod tools;
mod watchdog;

#[cfg(test)]
mod tests;

/// The daemon's own handle on the HTTP surface: LAN state plus the driver that
/// stops the server loop. Assembly lives here (§5: `daemon.rs` is the
/// composition root); the driver itself lives in `server/http` (#205).
#[cfg(feature = "http")]
pub(crate) struct Api {
    lan: Arc<Mutex<Lan>>,
    /// Stops this host's connection driver on shutdown.
    driver: crate::server::http::entry::ServerHandle,
}

#[cfg(feature = "http")]
impl Api {
    pub(crate) fn set_password(&self, hash: String) -> Result<LanStatus, String> {
        let mut state = self.lan.lock().map_err(|_| "LAN state poisoned")?;
        state.set_password(hash);
        Ok(state.status())
    }

    pub(crate) fn status(&self) -> Result<LanStatus, String> {
        let state = self.lan.lock().map_err(|_| "LAN state poisoned")?;
        Ok(state.status())
    }

    /// Stop the server loop after the supervisor loop returned. On Unix this
    /// drains queued control replies and flushes them before the process exits.
    pub(crate) fn shutdown(&self) {
        self.driver.shutdown();
    }
}

/// Ask the running daemon to shut down. The event loop checks this flag on
/// every wake, so a caller on any thread (the Windows SCM control handler,
/// for example) can stop it without touching daemon state.
#[cfg(windows)]
pub use crate::platform::host::signal::request_shutdown;

struct Daemon {
    /// The one derived runtime configuration: settings file, directory set and
    /// limits. Every directory this process touches comes from here.
    pub(crate) config: Arc<Config>,
    /// The supervision state and its loop-facing interface (L3).
    pub(crate) host: Supervisor,
    pub(crate) rx: Receiver<channel::PendingCall>,
    #[cfg_attr(not(feature = "http"), allow(dead_code))]
    pub(crate) api: Option<Arc<Api>>,
    pub(crate) shutdown: bool,
    /// The next call number to hand out (#343). In-memory only: a restart
    /// starts again at one, and `starting` in `svcd.log` is the boundary.
    pub(crate) next_call: CallId,
    pub(crate) catalog: crate::face::catalog::Catalog,
    /// The one UI event bus built by the composition root. Only the HTTP
    /// surface publishes to it (#326).
    #[cfg(feature = "http")]
    pub(crate) bus: Arc<EventBus>,
    /// 控制台的 host → client 快照总线（#557）。事件循环发布，SSE 面订阅。
    #[cfg_attr(not(feature = "http"), allow(dead_code))]
    pub(crate) console: Arc<ConsoleHub>,
    /// 宿主事件总线：宿主域变化的失效提示，供宿主内部与插件桥订阅。
    pub(crate) host_events: Arc<HostEventBus>,
    /// 插件事件订阅：每个插件进程至多一个，按 pid/since 校验进程身份。
    pub(crate) plugin_event_subs: BTreeMap<String, events::PluginEventSub>,
    /// v4 控制面运行时（#726）：run 注册表、恢复与宿主桥。每个 run 一条线程，
    /// 事件循环只在这里派发它的 provider 请求。
    #[cfg(feature = "flow")]
    pub(crate) flow: flow_runtime::FlowRuntime,
    /// `svcd.*` step calls waiting for a control-channel reply (#636). The
    /// event loop polls the receivers; no worker thread blocks on them.
    #[cfg(feature = "flow")]
    pub(crate) control_waiters: Vec<flow_runtime::ControlWaiter>,
    /// 宿主自己的有界阻塞池（#551）：纯 I/O 命令与异步命令的池阶段。
    pub(crate) blocking: blocking::BoundedPool<blocking::HostTask>,
    /// 异步命令的 pending 表（#554）：池完成结果在这里推进下一段。
    pub(crate) pending: pending::PendingCommands,
    /// 调用作业表（ADR-0070）：所有能力调用先落到这里；job API 提交的作业
    /// 落盘，同步调用只在内存。
    pub(crate) jobs: jobs::CallJobs,
    /// In-flight installs whose post-install capability calls need the event loop.
    pub(crate) install_bridges: BTreeMap<CallId, install_bridge::InstallBridgeSession>,
    /// 事件循环心跳与卡顿看门狗（#551）。
    pub(crate) watchdog: watchdog::Watchdog,
    /// 下一次允许发布控制台快照的 monotonic 毫秒；合并写入、不逐循环重建。
    #[cfg_attr(not(feature = "http"), allow(dead_code))]
    pub(crate) next_console_at: u64,
}

impl Daemon {
    #[cfg(test)]
    fn new(registry: Registry, rx: Receiver<channel::PendingCall>, api: Option<Arc<Api>>) -> Self {
        let config = Arc::new(Config::with_paths(
            crate::platform::settings::Settings::default(),
            None,
            {
                let nanos = SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_nanos();
                let root = crate::platform::test_support::temp_dir().join(format!(
                    "svcd-daemon-unit-{}-{}",
                    std::process::id(),
                    nanos
                ));
                let paths = Paths::under(&root);
                crate::manage::test_support::install_test_trust(&paths.trust_dir);
                paths
            },
        ));
        Self::new_with_raw(
            registry,
            rx,
            api,
            crate::wire::contract::rawhub::RawHub::new(config.limits.clone()),
            config,
            Arc::new(EventBus::new()),
            Arc::new(ConsoleHub::new()),
            Arc::new(HostEventBus::new()),
            Arc::new(crate::platform::host::wake::Wake::new()),
            FlowWiring::default(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn new_with_raw(
        registry: Registry,
        rx: Receiver<channel::PendingCall>,
        api: Option<Arc<Api>>,
        raw_hub: Arc<crate::wire::contract::rawhub::RawHub>,
        config: Arc<Config>,
        bus: Arc<EventBus>,
        console: Arc<ConsoleHub>,
        host_events: Arc<HostEventBus>,
        wake: Arc<crate::platform::host::wake::Wake>,
        flow: FlowWiring,
    ) -> Self {
        #[cfg(not(feature = "flow"))]
        let _ = flow;
        #[cfg(not(feature = "http"))]
        let _ = &bus;
        let notifier: Notifier = {
            #[cfg(feature = "http")]
            let bus = bus.clone();
            Arc::new(move |id: &str, method: &str, params: &Value| {
                #[cfg(feature = "http")]
                bus.publish(id, method, params);
                #[cfg(not(feature = "http"))]
                {
                    let _ = (id, method, params);
                }
            })
        };
        let mut host = Supervisor::new(config.clone(), registry, raw_hub, notifier);
        // 装配期给的是控制面与 HTTP 共用的唤醒闩；v4 运行时也拿同一个，
        // worker 投递宿主请求后能立刻叫醒事件循环。
        host_events.set_wake(wake.clone());
        host.set_wake(wake);
        #[cfg(feature = "flow")]
        let flow_runtime = flow_runtime::FlowRuntime::new(
            &config,
            host.wake.clone(),
            flow.hub.clone().unwrap_or_default(),
        )
        .with_host_events(host_events.clone());
        // 宿主阻塞池：tiny 一条、其余两条 worker，队列上限由池自己钉住；空闲时停在 condvar 上。
        let (completion_tx, completion_rx) =
            std::sync::mpsc::sync_channel(blocking::QUEUE_CAPACITY);
        let workload = config.resources.workload;
        let blocking = blocking::pool(
            config.settings.host_blocking_threads(workload),
            completion_tx,
        );
        let pending = pending::PendingCommands::new(completion_rx);
        let watchdog = watchdog::Watchdog::new(config.settings.watchdog_enabled(workload));
        let jobs = jobs::CallJobs::new(
            config.paths.clone(),
            config.settings.job_ttl(),
            config.settings.job_max_per_owner(),
        )
        .with_result_bytes_per_owner(config.settings.job_result_bytes_per_owner());
        jobs.load();
        Daemon {
            config,
            host,
            rx,
            api,
            shutdown: false,
            next_call: CallId::FIRST,
            catalog: crate::face::catalog::Catalog::new(),
            #[cfg(feature = "http")]
            bus,
            console,
            host_events,
            plugin_event_subs: BTreeMap::new(),
            #[cfg(feature = "flow")]
            flow: flow_runtime,
            #[cfg(feature = "flow")]
            control_waiters: Vec::new(),
            blocking,
            pending,
            jobs,
            install_bridges: BTreeMap::new(),
            watchdog,
            next_console_at: 0,
        }
    }

    /// The one allocation point: one management request, one number. Every
    /// way in (control channel, `/rpc`, the HTTP faces behind them) ends up in
    /// [`Daemon::handle`], so a request cannot be counted twice or missed.
    fn allocate_call(&mut self) -> CallId {
        let call = self.next_call;
        self.next_call = call.next();
        call
    }

    /// 把一个 tool-only 能力 hook 交给宿主的阻塞池（#624）。池满/关闭时用
    /// 归好类的 `Busy` 答复调用方；队列不会越过固定上限。
    ///
    /// 包的 lane 在池前面：它先执行 per-package 上限和 `concurrent: false` 的
    /// 串行排队，任务才会进共享池。lane 的 launcher 持有池 handle，所以完成时
    /// 能直接启动下一个等待者，不必经过 daemon 事件循环。
    pub(super) fn submit_hook(
        &mut self,
        id: &str,
        concurrent: bool,
        task: Box<crate::supervise::ops::slot::HookTask>,
    ) {
        let launcher = blocking::hook_lane_launcher(self.blocking.handle());
        let lane = self.host.hook_lane(id, concurrent, launcher);
        blocking::submit_to_hook_lane(&lane, task);
    }
}
