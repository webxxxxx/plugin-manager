//! `svcd` host commands: start/stop/restart/status and the user-mode wrappers.
//!
//! The command projection lives at L5. Starting and stopping the daemon is
//! assembly work, so those two calls go through [`Host`], which the composition
//! root implements. Everything else (config discovery, service-manager
//! commands, the detached helper) is a downward call this layer may make.

use std::path::Path;

use crate::platform::config::Config;
use crate::platform::paths;

/// The assembly callbacks the CLI cannot own: only the composition root may
/// stop the daemon process it assembled.
pub(crate) trait Host {
    fn shutdown(&self) -> i32;
    fn shutdown_quiet(&self);
    /// `svcd user run`: the foreground loop lives in the composition root.
    fn run(&self, args: &[String]) -> i32;
}

pub(crate) fn start() -> i32 {
    if paths::user_mode() {
        match Config::bootstrap_or_report("svcd") {
            Some(config) => user_start(&config),
            None => 1,
        }
    } else {
        crate::selfinstall::service_start()
    }
}

/// 停 daemon：有注册就问 init 系统，没有注册就问 daemon 自己。
///
/// 「没有注册」包括用户模式安装、`--no-service` / `--manual` 安装，以及注册
/// 被人手工删掉的安装。这三种情况下 daemon 都可能还在跑，而控制通道是唯一
/// 能停掉它的地方——和 `svcd status` 对无人监督安装的口径一致（#899）。
pub(crate) fn stop(host: &dyn Host) -> i32 {
    match stop_route(paths::user_mode(), crate::selfinstall::service_registered()) {
        Route::Daemon => host.shutdown(),
        Route::Service => crate::selfinstall::service_stop(),
    }
}

/// `svcd stop` 走哪条路。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Route {
    /// 问 daemon：控制通道。
    Daemon,
    /// 问 init 系统。
    Service,
}

fn stop_route(user_mode: bool, registered: bool) -> Route {
    if user_mode || !registered {
        Route::Daemon
    } else {
        Route::Service
    }
}

pub(crate) fn status() -> i32 {
    if paths::user_mode() {
        match Config::bootstrap_or_report("svcd") {
            Some(config) => user_status(&config),
            None => 1,
        }
    } else {
        match crate::selfinstall::service_status() {
            crate::selfinstall::ServiceStatus::Managed(code) => code,
            crate::selfinstall::ServiceStatus::Unmanaged(unmanaged) => unmanaged_status(&unmanaged),
        }
    }
}

/// `svcd status` where no init system can be asked (`--manual`, BusyBox).
///
/// The command used to run `systemctl is-active svcd` on every Unix host, so
/// the manual install on OpenWrt answered with `systemctl: No such file or
/// directory` (#286). Nothing supervises the daemon there, so the control
/// channel answers instead — and a configuration that was not found is
/// `unknown`, never `stopped`: the default paths would otherwise report the
/// wrong tree.
fn unmanaged_status(unmanaged: &crate::selfinstall::Unmanaged) -> i32 {
    println!("mode:     service");
    match unmanaged.supervisor {
        crate::selfinstall::Supervisor::Busybox => {
            println!("manager:  busybox /etc/inittab (::respawn:)")
        }
        _ => println!("manager:  none (installed with --manual)"),
    }
    println!("launcher: {}", unmanaged.launcher.display());
    let Some(config) = Config::bootstrap_or_report("svcd") else {
        println!("state:    unknown (the configuration is invalid)");
        return 1;
    };
    // Discovery always names a path, even when no document exists there; the
    // paths would then be defaults, and pinging them would report the wrong
    // tree as `stopped`.
    let Some(document) = found_conf(&config) else {
        println!("state:    unknown (no svcd.conf found; set SVCD_CONFIG_DIR)");
        return 1;
    };
    println!("config:   {}", document.display());
    if control_answers(&config) {
        println!("state:    running");
        0
    } else {
        println!("state:    stopped");
        1
    }
}

/// The `svcd.conf` this process actually read, or `None` when discovery only
/// named a path that does not exist.
fn found_conf(config: &Config) -> Option<&Path> {
    config
        .settings_path
        .as_deref()
        .filter(|path| path.is_file())
}

fn control_answers(config: &Config) -> bool {
    crate::wire::control::channel::request(
        config.paths.control_dir(),
        "svcd.ping",
        serde_json::json!({}),
    )
    .is_ok()
}

pub(crate) fn user(host: &dyn Host, args: &[String]) -> i32 {
    match args.first().map(String::as_str) {
        Some("start") => match Config::bootstrap_or_report("svcd") {
            Some(config) => user_start(&config),
            None => 1,
        },
        Some("status") => match Config::bootstrap_or_report("svcd") {
            Some(config) => user_status(&config),
            None => 1,
        },
        Some("stop") => host.shutdown(),
        Some("install") => user_install(),
        Some("run") => {
            std::env::set_var("SVCD_USER", "1");
            host.run(&args[1..])
        }
        _ => {
            user_usage();
            64
        }
    }
}

fn user_usage() {
    eprintln!("usage: svcd user start");
    eprintln!("       svcd user stop");
    eprintln!("       svcd user status");
    eprintln!("       svcd user install");
    eprintln!("       svcd user run --foreground [--conf|--config <file>]");
}

fn user_running(config: &Config) -> bool {
    crate::wire::control::channel::request(
        config.paths.control_dir(),
        "svc.list",
        serde_json::json!({}),
    )
    .is_ok()
}

fn user_start(config: &Config) -> i32 {
    if !paths::user_mode() {
        eprintln!(
            "svcd: user mode is only available to non-root users; set SVCD_USER=1 to force it"
        );
        return 1;
    }
    if user_running(config) {
        println!("svcd user daemon is already running");
        return 0;
    }
    let config_dir = &config.paths.config_dir;
    let logs = &config.paths.logs_dir;
    if let Err(error) = std::fs::create_dir_all(config_dir) {
        eprintln!("svcd: create {}: {}", config_dir.display(), error);
        return 1;
    }
    if let Err(error) = std::fs::create_dir_all(logs) {
        eprintln!("svcd: create {}: {}", logs.display(), error);
        return 1;
    }
    match start_and_wait(config) {
        Ok((pid, addr)) => {
            println!("svcd user daemon started (pid {pid})");
            println!("config: {}", config_dir.display());
            println!(
                "logs:   {}",
                config.paths.logs_dir.join("svcd.log").display()
            );
            println!("http:   http://{addr}");
            0
        }
        Err(reason) => {
            eprintln!("svcd: start user daemon: {reason}");
            eprintln!(
                "svcd: see {}",
                config.paths.logs_dir.join("svcd.log").display()
            );
            1
        }
    }
}

/// 起一个后台 daemon 并等它真能应答：`start` 与重启 helper 共用（#863）。
fn start_and_wait(config: &Config) -> Result<(u32, std::net::SocketAddr), String> {
    // 上一实例留下的 http.port 可能指向别的 daemon；等就绪时会被连上，先删掉。
    let _ = std::fs::remove_file(config.paths.run_dir.join("http.port"));
    let mut child = spawn_foreground_daemon(config)?;
    let pid = child.id();
    let addr = wait_until_reachable(config, &mut child)?;
    Ok((pid, addr))
}

/// 启动就绪：等 daemon 真能通过 HTTP 应答，而不是只看它有没有把进程拉起来。
///
/// 端口绑不上时 daemon 会自己退出（#862），只印一个 pid 就让操作员以为起来了，
/// 实际控制台永远打不开。这里等到能连上 `http.port` 里的地址，或者等到子进程
/// 退出/超时，把失败原因交给 `start` 打印。
fn wait_until_reachable(
    config: &Config,
    child: &mut std::process::Child,
) -> Result<std::net::SocketAddr, String> {
    use std::net::{SocketAddr, TcpStream};
    use std::time::{Duration, Instant};

    let port_file = config.paths.run_dir.join("http.port");
    let bind = config
        .settings
        .bind
        .map(|bind| bind.to_string())
        .unwrap_or_else(|| "默认 8787".into());
    // 绑端口重试 60 秒（`assembly::BIND_ATTEMPTS`），这里留出余量。
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        // 先看子进程还在不在：端口文件可能是上一个 daemon 的，先连它会把
        // 「新 daemon 已退出」报成启动成功（#863）。
        if let Ok(Some(status)) = child.try_wait() {
            return Err(format!(
                "daemon 在启动阶段退出（{status}）；HTTP 端口 {bind} 没绑上，见日志"
            ));
        }
        if let Ok(text) = std::fs::read_to_string(&port_file) {
            if let Ok(addr) = text.trim().parse::<SocketAddr>() {
                if TcpStream::connect_timeout(&addr, Duration::from_millis(200)).is_ok() {
                    return Ok(addr);
                }
            }
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "daemon 在 90 秒内没有通过 HTTP 应答（端口 {bind}，{} 里的地址连不上）",
                port_file.display()
            ));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Spawn `svcd run --foreground` detached, with stdout/stderr appended to
/// `svcd.log` (or discarded when the master log switch is off). Shared by
/// `svcd user start`, `svcd restart` and the restart helper so all three start
/// the daemon identically.
fn spawn_foreground_daemon(config: &Config) -> Result<std::process::Child, String> {
    // The daemon outlives its starter; it must not inherit the starter's pipes.
    crate::platform::host::process::detach_stdio();
    let log_path = config.paths.logs_dir.join("svcd.log");
    let (stdout, stderr) = if config.limits.log_enabled {
        let stdout = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
            .map_err(|error| format!("open {}: {}", log_path.display(), error))?;
        let stderr = stdout
            .try_clone()
            .map_err(|error| format!("clone log handle: {}", error))?;
        (
            std::process::Stdio::from(stdout),
            std::process::Stdio::from(stderr),
        )
    } else {
        (std::process::Stdio::null(), std::process::Stdio::null())
    };
    let executable =
        std::env::current_exe().map_err(|error| format!("current executable: {}", error))?;
    let mut command = std::process::Command::new(&executable);
    command
        .args(["run", "--foreground"])
        .env("SVCD_USER", "1")
        .stdin(std::process::Stdio::null())
        .stdout(stdout)
        .stderr(stderr);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: The handle/pointer is produced by the immediately preceding OS call and is valid for this call.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command.spawn().map_err(|error| format!("spawn: {}", error))
}

/// Restart the daemon.
///
/// The route is the one every restart point shares (#317): a user daemon is
/// stopped here and started again by the detached helper; a service daemon is
/// handed to its init system, which owns its lifetime; a host with neither gets
/// the command to run by hand on stderr, with a failed exit code.
pub(crate) fn restart(host: &dyn Host) -> i32 {
    if paths::user_mode() {
        let Some(config) = Config::bootstrap_or_report("svcd") else {
            return 1;
        };
        if user_running(&config) {
            if host.shutdown() != 0 {
                eprintln!("svcd: the running daemon did not accept the shutdown request");
                return 1;
            }
            for _ in 0..200 {
                if !user_running(&config) {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
        }
    }
    // Start the replacement from the detached helper rather than from this
    // process: the helper runs with null stdio, so the daemon it starts cannot
    // inherit whatever pipes the caller of `svcd restart` holds.
    let restarted = crate::selfinstall::restart_now(None);
    if let Some(helper) = restarted.helper {
        println!("svcd restarting (helper pid {})", helper);
        return 0;
    }
    eprintln!(
        "svcd: {}",
        restarted
            .hint
            .unwrap_or_else(crate::selfinstall::manual_hint)
    );
    1
}

/// Wait for the old daemon to release the control channel, then start a new one.
/// This is the detached half of a settings save.
pub(crate) fn restart_helper(host: &dyn Host, args: &[String]) -> i32 {
    let Some(_pid) = args.first().and_then(|value| value.parse::<u32>().ok()) else {
        eprintln!("svcd: restart-helper expects a pid");
        return 64;
    };
    // Grace period: the save that spawned this helper still has an HTTP reply
    // in flight, and that response must reach the browser before the daemon
    // closes the listener.
    std::thread::sleep(std::time::Duration::from_millis(200));
    // Liveness is "does the control channel answer", not "does the pid exist":
    // process liveness has no portable Windows implementation, and the control
    // channel is exactly the resource the replacement must be able to rebind.
    let paths = crate::platform::config::ambient_paths(None);
    let control = paths.control_dir();
    let ping = |control: &Path| {
        crate::wire::control::channel::request(control, "svcd.ping", serde_json::json!({})).is_ok()
    };
    for _ in 0..40 {
        if !ping(control) {
            break;
        }
        host.shutdown_quiet();
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    for _ in 0..200 {
        if !ping(control) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    // The ping fails as soon as the channel is gone; give the OS a moment to
    // release the socket/pipe name before the replacement binds it.
    std::thread::sleep(std::time::Duration::from_millis(100));
    let Some(config) = Config::bootstrap_or_report("svcd") else {
        return 1;
    };
    match start_and_wait(&config) {
        Ok((pid, addr)) => {
            println!("svcd restarted (pid {pid})");
            println!("http:   http://{addr}");
            0
        }
        Err(reason) => {
            eprintln!("svcd: restart helper: {reason}");
            1
        }
    }
}

/// The detached half of a settings save in *service* mode (#306).
///
/// The init system owns this daemon, so the helper cannot start a replacement
/// the way the user-mode helper does. It asks the daemon to stop and gives the
/// supervisor the first chance to bring it back — procd, an inittab
/// `::respawn:` line and launchd all do. Only when nothing came back does it
/// start the service itself, which is what a systemd unit with
/// `Restart=on-failure` needs: a clean exit stays stopped there.
///
/// Windows 上没有人会「自己把它拉回来」：helper 等 SCM 把服务落到 STOPPED，再
/// 用 `sc start` 点名要它起来；`sc start` 在服务还是 STOP_PENDING 时会被拒。
pub(crate) fn service_restart_helper(host: &dyn Host) -> i32 {
    // The save that spawned this helper still has an HTTP reply in flight, and
    // that response ("正在重启…") must reach the browser first.
    std::thread::sleep(std::time::Duration::from_millis(300));
    let paths = crate::platform::config::ambient_paths(None);
    let control = paths.control_dir();
    let ping = |control: &Path| {
        crate::wire::control::channel::request(control, "svcd.ping", serde_json::json!({})).is_ok()
    };
    for _ in 0..40 {
        if !ping(control) {
            break;
        }
        host.shutdown_quiet();
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    for _ in 0..400 {
        if !ping(control) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    // A respawning supervisor needs a moment; starting a second instance while
    // it is bringing one up would race it for the control socket.
    #[cfg(not(windows))]
    for _ in 0..150 {
        if ping(control) {
            return 0;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    // Windows 没有「谁自己把它拉回来」这回事，等的是 SCM 收尾；白等 15 秒的
    // respawn 窗口只会让控制台多转十几秒。
    #[cfg(windows)]
    let _ = crate::selfinstall::service_win::wait_stopped(std::time::Duration::from_secs(20));
    // Nobody brought it back: ask the service manager, and wait for the daemon
    // to answer again before reporting success.
    crate::selfinstall::service_start();
    for _ in 0..100 {
        if ping(control) {
            return 0;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    eprintln!(
        "svcd: the service did not come back after a restart; start it with the service manager"
    );
    1
}

fn user_status(config: &Config) -> i32 {
    println!("mode:   user");
    println!("config: {}", config.paths.config_dir.display());
    println!("data:   {}", config.paths.data_dir.display());
    println!("logs:   {}", config.paths.logs_dir.display());
    if user_running(config) {
        println!("state:  running");
        0
    } else {
        println!("state:  stopped");
        1
    }
}

fn user_install() -> i32 {
    crate::selfinstall::self_install(&[])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::paths::Paths;
    use crate::platform::settings::Settings;

    fn config_with(document: Option<std::path::PathBuf>) -> Config {
        let root = crate::platform::test_support::temp_dir().join(format!(
            "svcd-status-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        Config::with_paths(Settings::default(), document, Paths::under(&root))
    }

    /// #286: discovery names a default path even when no document is there.
    /// Reporting `stopped` from those paths would point at the wrong tree.
    #[test]
    fn a_discovered_path_without_a_document_is_not_a_found_configuration() {
        let missing = crate::platform::test_support::temp_dir().join("svcd-status-absent.conf");
        let _ = std::fs::remove_file(&missing);
        assert!(found_conf(&config_with(Some(missing))).is_none());
        assert!(found_conf(&config_with(None)).is_none());
    }

    #[test]
    fn an_existing_document_is_the_found_configuration() {
        let document = crate::platform::test_support::temp_dir().join(format!(
            "svcd-status-{}-{}.conf",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::write(&document, "bind = 127.0.0.1:0\n").expect("write conf");
        let config = config_with(Some(document.clone()));
        assert_eq!(found_conf(&config), Some(document.as_path()));
    }

    /// #899：`stop` 走 init 系统还是走控制通道，只看「谁在管这个安装」，
    /// 与命令是谁敲的无关。旧形状只看当前进程的权限，于是管理员在没有注册
    /// 的机器只会拿到 SCM 的 1060，普通用户反而能停。
    #[test]
    fn the_stop_route_follows_the_registration_not_the_caller() {
        assert_eq!(stop_route(false, true), Route::Service);
        assert_eq!(stop_route(false, false), Route::Daemon);
        assert_eq!(stop_route(true, true), Route::Daemon);
        assert_eq!(stop_route(true, false), Route::Daemon);
    }
}
