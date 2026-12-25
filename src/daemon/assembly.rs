#[cfg(feature = "http")]
use std::fs;
#[cfg(feature = "http")]
use std::net::{SocketAddr, TcpListener};
#[cfg(feature = "http")]
use std::sync::Arc;
#[cfg(feature = "http")]
use std::sync::Mutex;
#[cfg(feature = "http")]
use std::time::Duration;

#[cfg(feature = "http")]
use crate::face::console_events::ConsoleHub;
#[cfg(feature = "http")]
use crate::face::fallback::respond;
#[cfg(feature = "http")]
use crate::face::prebody::PreBodyFaces;
#[cfg(feature = "http")]
use crate::face::uichannel::EventBus;
#[cfg(feature = "http")]
use crate::platform::config::Config;
#[cfg(feature = "http")]
#[cfg(feature = "http")]
use crate::server::auth::lan::Lan;

#[cfg(feature = "http")]
use super::Api;

#[cfg(feature = "http")]
pub(super) fn default_bind() -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], 8787))
}

#[cfg(feature = "http")]
pub(super) fn resolve_bind(env: Option<&str>, configured: Option<SocketAddr>) -> SocketAddr {
    env.and_then(|value| value.parse::<SocketAddr>().ok())
        .or(configured)
        .unwrap_or_else(default_bind)
}

/// 绑定时重试的轮数与间隔（#862 / #863）：强杀进程后系统还留着该端口的
/// TIME_WAIT 连接，Windows 上 Rust std 的 bind 带着 SO_EXCLUSIVEADDRUSE，连
/// TIME_WAIT 也会报 `WSAEADDRINUSE`。实机证据是重启后约一分钟端口才空出来，
/// 所以重试窗口按 60 秒给（120 次 × 500ms）。
#[cfg(feature = "http")]
const BIND_ATTEMPTS: u32 = 120;
#[cfg(feature = "http")]
const BIND_PAUSE: Duration = Duration::from_millis(500);

#[cfg(feature = "http")]
fn bind_with_retry(bind: SocketAddr) -> std::io::Result<TcpListener> {
    bind_until(bind, bind_attempts(), BIND_PAUSE)
}

/// 重试轮数：生产固定 [`BIND_ATTEMPTS`]（60 秒窗口）。
///
/// 测试钩子只在 debug 构建里编译，release 二进制不会带着这个环境变量入口
/// （与 `platform::test_fault` 的 `#[cfg(debug_assertions)]` 一致，#916）。
#[cfg(feature = "http")]
fn bind_attempts() -> u32 {
    #[cfg(debug_assertions)]
    if let Some(attempts) = std::env::var("SVCD_TEST_BIND_ATTEMPTS")
        .ok()
        .and_then(|value| value.parse::<u32>().ok())
        .filter(|attempts| *attempts > 0)
    {
        return attempts;
    }
    BIND_ATTEMPTS
}

/// 重试到成功或轮数用完；只看最后一次的错误，第一次失败记一条 warn。
#[cfg(feature = "http")]
fn bind_until(bind: SocketAddr, attempts: u32, pause: Duration) -> std::io::Result<TcpListener> {
    let mut last = None;
    for attempt in 1..=attempts {
        match TcpListener::bind(bind) {
            Ok(listener) => {
                if attempt > 1 {
                    info!("HTTP 端口 {bind} 第 {attempt} 次尝试绑上");
                }
                return Ok(listener);
            }
            Err(error) => {
                if attempt == 1 {
                    warn!("HTTP 端口 {bind} 暂不可用（{error}），重试中…");
                }
                last = Some(error);
                if attempt < attempts {
                    std::thread::sleep(pause);
                }
            }
        }
    }
    Err(last.unwrap_or_else(|| std::io::Error::other("bind 重试没有被执行")))
}

/// Compose the HTTP surface and start this host's connection driver.
///
/// `control` is the bound control channel; a poll-loop host consumes its
/// listener, a thread-per-connection host ignores it (the channel already
/// started its accept thread). Which driver runs is decided in
/// `server::http::entry`, not here.
#[cfg(feature = "http")]
pub(super) fn spawn_http(
    config: Arc<Config>,
    raw_hub: Arc<crate::wire::contract::rawhub::RawHub>,
    control: crate::wire::control::channel::ControlBinding,
    bus: Arc<EventBus>,
    console: Arc<ConsoleHub>,
    host_events: Arc<crate::kernel::events::HostEventBus>,
    flow: crate::daemon::FlowWiring,
    budget: crate::server::http::budget::StreamBudget,
) -> std::io::Result<Arc<Api>> {
    let configured = config.settings.bind;
    let requested = resolve_bind(std::env::var("SVCD_BIND").ok().as_deref(), configured);
    let password_hash = config.settings.auth_passwd.clone();
    // 没有 flow feature 时 `flow` 只是装配点照常传进来的空结构。
    #[cfg(not(feature = "flow"))]
    let _ = flow;

    // A LAN bind without a password would expose an unauthenticated API. Keep
    // the daemon reachable on loopback so the operator can still run
    // `svc lan passwd`, then restart to pick up the requested bind.
    let mut bind = requested;
    if !requested.ip().is_loopback() && password_hash.is_none() {
        warn!(
            "bind {} requires auth_passwd; falling back to 127.0.0.1:{}",
            requested,
            requested.port()
        );
        bind = SocketAddr::from(([127, 0, 0, 1], requested.port()));
    }
    let require_auth = !bind.ip().is_loopback();
    let mut state = Lan::new(bind, requested, require_auth, password_hash);
    // 绑不上就不再启动 daemon：以前这里只警告然后继续跑，结果是「进程在、
    // IPC 活、HTTP 死」，`svcd status` 还报 running，控制台却打不开（#862）。
    let listener = bind_with_retry(bind)?;
    state.bind = listener.local_addr()?;
    let port_file = config.paths.run_dir.join("http.port");
    if let Err(error) = fs::write(&port_file, format!("127.0.0.1:{}", state.bind.port())) {
        error!("cannot write {}: {}", port_file.display(), error);
    }
    info!(
        "HTTP API on {} (auth required: {})",
        state.bind, require_auth
    );

    if let Some(root) = config.settings.static_root.as_deref() {
        if root.is_dir() {
            info!("static site: {} at /static/", root.display());
        } else {
            warn!(
                "static_root {} is not a directory; /static/ will answer 404 until it exists",
                root.display()
            );
        }
    }

    let lan = Arc::new(Mutex::new(state));
    let fallback_config = config.clone();
    #[allow(unused_mut)]
    let mut api_face = crate::face::api::ApiFace::new(
        config.clone(),
        lan.clone(),
        console.clone(),
        host_events.clone(),
    );
    #[cfg(feature = "flow")]
    if let Some(hub) = flow.hub {
        api_face = api_face.with_flow_hub(hub);
    }
    let face: Arc<dyn crate::server::http::Face> = Arc::new(api_face);
    let routes: Arc<dyn crate::server::http::hooks::PreBodyRoutes> = Arc::new(PreBodyFaces {
        config: config.clone(),
        bus: bus.clone(),
    });
    let fallback: crate::server::http::hooks::FallbackHandler =
        Arc::new(move |request, lan| respond(&fallback_config, request, lan));

    // One CPU budget for this process: the kernel cap is installed once here,
    // and the governor is what both drivers consult when they refuse a new
    // connection. A budget of 0 installs neither.
    let cores = config
        .resources
        .profile
        .cpus
        .filter(|cores| *cores > 0)
        .unwrap_or_else(|| std::thread::available_parallelism().map_or(1, |n| n.get()));
    let governor =
        crate::server::http::governor::CpuGovernor::new(config.limits.cpu_budget_percent, cores);
    if let Some(governor) = &governor {
        let mode = match crate::platform::host::cpu::install_hard_cap(
            governor.target_percent(),
            governor.cores(),
        ) {
            Ok(installed) => installed,
            Err(why) => format!("admission shedding only ({why})"),
        };
        info!(
            "cpu: budget {}% of {} cores, {}",
            governor.target_percent(),
            governor.cores(),
            mode
        );
        governor.start();
    }

    let driver = crate::server::http::entry::start(crate::server::http::entry::StartInput {
        config,
        lan: lan.clone(),
        raw_hub,
        listener: Some(listener),
        face,
        routes,
        fallback,
        control,
        budget,
        install_bus_wake: Some(Arc::new(move |wake| {
            bus.set_wake(wake.clone());
            console.set_wake(wake);
        })),
        governor,
    })?;
    Ok(Arc::new(Api { lan, driver }))
}

#[cfg(all(test, feature = "http"))]
mod http_assembly_tests {
    use super::{bind_until, default_bind, resolve_bind};
    use std::net::TcpListener;
    use std::time::Duration;

    #[test]
    fn bind_precedence_is_env_then_config_then_default() {
        let a: std::net::SocketAddr = "127.0.0.1:1234".parse().expect("addr");
        let b: std::net::SocketAddr = "0.0.0.0:5678".parse().expect("addr");
        assert_eq!(resolve_bind(Some("127.0.0.1:1234"), Some(b)), a);
        assert_eq!(resolve_bind(Some("not-an-addr"), Some(b)), b);
        assert_eq!(resolve_bind(None, Some(b)), b);
        assert_eq!(resolve_bind(None, None), default_bind());
    }

    /// 强杀后的 TIME_WAIT 窗口里第一次 bind 会失败，端口一空出来就要绑上（#862）。
    #[test]
    fn a_port_freed_during_the_retry_is_taken() {
        let holder = TcpListener::bind("127.0.0.1:0").expect("holder");
        let addr = holder.local_addr().expect("addr");
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            drop(holder);
        });
        let listener = bind_until(addr, 40, Duration::from_millis(25)).expect("retry wins");
        assert_eq!(listener.local_addr().expect("addr"), addr);
    }

    /// 端口一直被别的进程占着：重试完把最后一次的 bind 错误交上去，让上层
    /// 拒绝启动半残 daemon。
    #[test]
    fn a_port_held_forever_fails_with_the_bind_error() {
        let holder = TcpListener::bind("127.0.0.1:0").expect("holder");
        let addr = holder.local_addr().expect("addr");
        let error = bind_until(addr, 3, Duration::from_millis(10)).expect_err("busy");
        assert_eq!(error.kind(), std::io::ErrorKind::AddrInUse, "{error}");
        drop(holder);
    }
}
