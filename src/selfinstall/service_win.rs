//! Windows SCM integration for `svcd run --foreground`.
//!
//! The SCM starts the service binary and then waits for it to connect with
//! `StartServiceCtrlDispatcherW`. A console-style daemon never answers, so the
//! start request times out with 1053 (`ERROR_SERVICE_REQUEST_TIMEOUT`) even
//! though the daemon itself is healthy. The same binary therefore probes for
//! SCM ownership first: a console run gets
//! `ERROR_FAILED_SERVICE_CONTROLLER_CONNECT`, which means "not started by the
//! SCM" and falls back to the daemon entry point exactly as before.
//!
//! Once attached, the dispatcher owns the main thread and the daemon runs on a
//! worker thread so `ServiceMain` can report `START_PENDING`, wait until the
//! control channel really answers, and only then report `RUNNING`. A stop
//! request only flips the daemon's shutdown flag; the actual teardown happens
//! on the daemon thread, and `ServiceMain` reports `STOPPED` when it returns.

use std::ffi::c_void;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicPtr, AtomicU32, Ordering};
use std::sync::OnceLock;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    GetLastError, ERROR_FAILED_SERVICE_CONTROLLER_CONNECT, ERROR_SERVICE_SPECIFIC_ERROR,
};
use windows_sys::Win32::System::Services::{
    RegisterServiceCtrlHandlerExW, SetServiceStatus, StartServiceCtrlDispatcherW,
    SERVICE_ACCEPT_SHUTDOWN, SERVICE_ACCEPT_STOP, SERVICE_CONTROL_INTERROGATE,
    SERVICE_CONTROL_SHUTDOWN, SERVICE_CONTROL_STOP, SERVICE_RUNNING, SERVICE_START_PENDING,
    SERVICE_STATUS, SERVICE_STOPPED, SERVICE_STOP_PENDING, SERVICE_TABLE_ENTRYW,
    SERVICE_WIN32_OWN_PROCESS,
};

use crate::selfinstall::SCM_NAME;
use crate::wire::control::channel;

/// The SCM gives a start request 30 seconds; report the same hint and probe for
/// readiness well inside it.
const START_WAIT_HINT_MS: u32 = 30_000;
const READY_TIMEOUT_MS: u64 = 20_000;
/// Leave headroom for the stop request the SCM allows; the daemon's own
/// shutdown budget is 30 seconds.
const STOP_WAIT_HINT_MS: u32 = 30_000;

/// 这个进程是不是 SCM 拉起来的（控制台跑的 `svcd run --foreground` 不是）。
///
/// 重启路由要的是「谁拥有这个进程」，不是「命令行是谁敲的」：服务模式下由
/// helper 通知 SCM 重新 start，控制台模式由 helper 自己拉起新进程。
static SCM_OWNED: AtomicBool = AtomicBool::new(false);

static STATUS_HANDLE: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
/// Last reported state, so `SERVICE_CONTROL_INTERROGATE` can answer without
/// waking the daemon.
static STATE: AtomicU32 = AtomicU32::new(SERVICE_START_PENDING);
/// Exit code of the daemon thread, returned once the dispatcher returns.
static EXIT_CODE: AtomicI32 = AtomicI32::new(1);

/// 安装计划注册的服务名。测试用一个唯一名字跑一次性服务，并通过服务环境传进
/// 来，于是 dispatcher、控制处理和运行期动词（`sc start|stop|query`）指名的
/// 都是 SCM 真正在跑的那个服务。
pub(crate) fn scm_name() -> String {
    std::env::var("SVCD_TEST_SCM_NAME").unwrap_or_else(|_| SCM_NAME.to_string())
}

/// 这个进程是不是由 SCM 启动并托管。
///
/// `run_if_service` 只有在 SCM 接管时才进得了 `service_main`，所以控制台里跑的
/// 同名进程一律答否——它们的生命周期不属于 SCM，重启要自己拉起新进程。
pub(crate) fn scm_owned() -> bool {
    SCM_OWNED.load(Ordering::SeqCst)
}

/// 等 SCM 把服务落到 STOPPED。
///
/// 重启在 Windows 上是「停 → 起」两步：服务还是 STOP_PENDING 时 `sc start` 会被
/// 拒绝（1052/1062）。这里等的是 SCM 真的收尾，而不是 Unix 那种「等 init 自己
/// 把它拉回来」——Windows 上没有人会拉。
pub(crate) fn wait_stopped(timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        let queried = std::process::Command::new("sc")
            .args(["query", &scm_name()])
            .output();
        if let Ok(output) = queried {
            let text = String::from_utf8_lossy(&output.stdout);
            // 查不到这个服务时没有可等的东西：让 `sc start` 去报真正的错误。
            if !output.status.success() || text.contains("STOPPED") {
                return true;
            }
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

static SERVICE_CONF: OnceLock<Option<PathBuf>> = OnceLock::new();
/// The control endpoint the daemon thread will bind. Resolved once, after the
/// explicit `--conf` is loaded, so the readiness probe polls the same directory
/// the daemon uses.
static SERVICE_ENDPOINT: OnceLock<PathBuf> = OnceLock::new();
/// The composition root hands the SCM module the daemon entry point and the
/// shutdown request it may make. The module never reaches up into `daemon`
/// itself (no SCM → compose edge in `dep-lint`).
static DAEMON_RUN: OnceLock<fn(Option<PathBuf>) -> i32> = OnceLock::new();
static DAEMON_SHUTDOWN: OnceLock<fn()> = OnceLock::new();

/// Attach to the SCM and run the daemon there.
///
/// `None` means the process was not started by the SCM (for example
/// `svcd run --foreground` from a console) and the caller should run the
/// daemon directly. `Some(code)` is the service exit code after the SCM has
/// stopped the service.
pub fn run_if_service(
    conf: Option<PathBuf>,
    run_daemon: fn(Option<PathBuf>) -> i32,
    request_shutdown: fn(),
) -> Option<i32> {
    // The SCM thread polls the control endpoint before the daemon thread
    // applies `--conf`. Resolve the endpoint once from the explicit document
    // when it exists, or from the ordinary discovery otherwise; the daemon
    // thread then loads the same file through `Config::bootstrap`.
    let explicit = conf.as_deref().filter(|path| path.is_file());
    let _ = SERVICE_ENDPOINT.set(crate::platform::config::ambient_paths(explicit).config_dir);
    let _ = SERVICE_CONF.set(conf);
    let _ = DAEMON_RUN.set(run_daemon);
    let _ = DAEMON_SHUTDOWN.set(request_shutdown);
    let mut name = wide(&scm_name());
    let table = [
        SERVICE_TABLE_ENTRYW {
            lpServiceName: name.as_mut_ptr(),
            lpServiceProc: Some(service_main),
        },
        SERVICE_TABLE_ENTRYW {
            lpServiceName: null_mut(),
            lpServiceProc: None,
        },
    ];

    // Blocks on the main thread until the last service reports STOPPED.
    // SAFETY: The handle/pointer is produced by the immediately preceding OS call and is valid for this call.
    let attached = unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) };
    if attached != 0 {
        return Some(EXIT_CODE.load(Ordering::SeqCst));
    }
    // SAFETY: The handle/pointer is produced by the immediately preceding OS call and is valid for this call.
    let error = unsafe { GetLastError() };
    if error == ERROR_FAILED_SERVICE_CONTROLLER_CONNECT {
        return None;
    }
    eprintln!(
        "svcd: cannot connect to the service control manager: error {}",
        error
    );
    Some(1)
}

unsafe extern "system" fn service_main(_argc: u32, _argv: *mut windows_sys::core::PWSTR) {
    // 走到这里就是 SCM 在托管这个进程：重启时要让 SCM 重新 start。
    SCM_OWNED.store(true, Ordering::SeqCst);
    let name = wide(&scm_name());
    // SAFETY: `name` is NUL-terminated and lives until the call returns; the
    // handler pointer is a valid `extern "system"` function for the process.
    let handle =
        unsafe { RegisterServiceCtrlHandlerExW(name.as_ptr(), Some(control_handler), null_mut()) };
    if handle.is_null() {
        EXIT_CODE.store(1, Ordering::SeqCst);
        return;
    }
    STATUS_HANDLE.store(handle, Ordering::SeqCst);
    report(SERVICE_START_PENDING, 0, 1, START_WAIT_HINT_MS, 0, 0);

    let daemon = thread::Builder::new()
        .name("svcd-daemon".into())
        .spawn(move || match DAEMON_RUN.get().copied() {
            Some(run) => run(SERVICE_CONF.get().cloned().flatten()),
            None => 1,
        });
    let daemon = match daemon {
        Ok(daemon) => daemon,
        Err(error) => {
            eprintln!("svcd: cannot start the daemon thread: {}", error);
            finish(1);
            return;
        }
    };

    // `sc start` returns once RUNNING is reported, so only claim it after the
    // control channel answers; a daemon that dies during init fails the start
    // instead of looking healthy for an instant.
    if wait_until_ready(&daemon) {
        report(
            SERVICE_RUNNING,
            SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN,
            0,
            0,
            0,
            0,
        );
    }

    let code = daemon.join().unwrap_or(1);
    finish(code);
}

fn finish(code: i32) {
    EXIT_CODE.store(code, Ordering::SeqCst);
    if code == 0 {
        report(SERVICE_STOPPED, 0, 0, 0, 0, 0);
    } else {
        report(
            SERVICE_STOPPED,
            0,
            0,
            0,
            ERROR_SERVICE_SPECIFIC_ERROR,
            code as u32,
        );
    }
}

/// Poll the management channel until the daemon answers. Returns `false` when
/// the daemon thread exited first, `true` when it is reachable or the probe
/// deadline expired (a slow start must not block the SCM forever).
fn wait_until_ready(daemon: &JoinHandle<i32>) -> bool {
    let deadline = Instant::now() + Duration::from_millis(READY_TIMEOUT_MS);
    let endpoint = SERVICE_ENDPOINT
        .get()
        .cloned()
        .unwrap_or_else(|| crate::platform::config::ambient_paths(None).config_dir);
    loop {
        if daemon.is_finished() {
            return false;
        }
        if channel::request(&endpoint, "svcd.ping", serde_json::json!({})).is_ok() {
            return true;
        }
        if Instant::now() >= deadline {
            return true;
        }
        thread::sleep(Duration::from_millis(100));
    }
}

unsafe extern "system" fn control_handler(
    control: u32,
    _event_type: u32,
    _event_data: *mut c_void,
    _context: *mut c_void,
) -> u32 {
    match control {
        SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => {
            // Return to the SCM immediately: the daemon thread performs the
            // bounded shutdown and `ServiceMain` reports STOPPED afterwards.
            report(SERVICE_STOP_PENDING, 0, 1, STOP_WAIT_HINT_MS, 0, 0);
            if let Some(shutdown) = DAEMON_SHUTDOWN.get().copied() {
                shutdown();
            }
        }
        SERVICE_CONTROL_INTERROGATE => {
            let state = STATE.load(Ordering::SeqCst);
            report(state, accepted_controls(state), 0, 0, 0, 0);
        }
        _ => {}
    }
    0
}

fn accepted_controls(state: u32) -> u32 {
    if state == SERVICE_RUNNING {
        SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN
    } else {
        0
    }
}

fn report(
    state: u32,
    controls: u32,
    checkpoint: u32,
    wait_hint: u32,
    win32_exit_code: u32,
    service_exit_code: u32,
) {
    let handle = STATUS_HANDLE.load(Ordering::SeqCst);
    if handle.is_null() {
        return;
    }
    STATE.store(state, Ordering::SeqCst);
    let status = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: state,
        dwControlsAccepted: controls,
        dwWin32ExitCode: win32_exit_code,
        dwServiceSpecificExitCode: service_exit_code,
        dwCheckPoint: checkpoint,
        dwWaitHint: wait_hint,
    };
    // SAFETY: The handle/pointer is produced by the immediately preceding OS call and is valid for this call.
    unsafe { SetServiceStatus(handle, &status) };
}

fn wide(value: &str) -> Vec<u16> {
    OsStr::new(value).encode_wide().chain(Some(0)).collect()
}
