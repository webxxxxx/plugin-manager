//! Daemon self-restart (#263).
//!
//! The daemon cannot rebind its control socket or HTTP port while it is still
//! running, so it spawns a detached `svcd restart-helper <pid>` and then shuts
//! itself down. The helper waits for that pid to exit and starts
//! `svcd run --foreground` with the inherited environment, which is how a
//! user-mode daemon comes back on the same config/data/log tree.

use std::process::{Command, Stdio};

/// Spawn the detached `restart-helper` and return its pid. The caller still has
/// to stop the daemon; the helper waits for exactly that.
///
/// The path is always explicit: an upgrade calls this with the freshly
/// installed binary, because this process may be the image that was just
/// renamed aside on Windows.
pub(crate) fn spawn_helper_from(executable: &std::path::Path) -> std::io::Result<u32> {
    spawn_detached(
        executable,
        &["restart-helper", &std::process::id().to_string()],
    )
}

/// Spawn the helper that restarts a *service* daemon (#306).
///
/// It cannot start a replacement itself: the init system owns this process, so
/// the helper asks this daemon to stop and lets the supervisor bring it back.
/// The caller passes the binary to run: an upgrade hands it the freshly
/// installed file, everything else the running one.
pub(crate) fn spawn_service_helper_from(executable: &std::path::Path) -> std::io::Result<u32> {
    // Windows 的 SCM 在停止服务时会清理这个进程所在的作业对象：helper 只有
    // breakaway 出来才活得到 `sc start`。作业不允许 breakaway 时 CreateProcess
    // 直接失败，调用方退回手动提示，不会留下一个停着的服务。
    #[cfg(windows)]
    {
        spawn_detached_with(executable, &["service-restart-helper"], true)
    }
    #[cfg(not(windows))]
    {
        spawn_detached_with(executable, &["service-restart-helper"], false)
    }
}

fn spawn_detached(executable: &std::path::Path, args: &[&str]) -> std::io::Result<u32> {
    spawn_detached_with(executable, args, false)
}

fn spawn_detached_with(
    executable: &std::path::Path,
    args: &[&str],
    breakaway: bool,
) -> std::io::Result<u32> {
    // The helper and the daemon it starts must not hold this process's stdio.
    crate::platform::host::process::detach_stdio();
    let mut command = Command::new(executable);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    detach(&mut command, breakaway);
    command.spawn().map(|child| child.id())
}

#[cfg(unix)]
fn detach(command: &mut Command, _breakaway: bool) {
    use std::os::unix::process::CommandExt;
    // SAFETY: The handle/pointer is produced by the immediately preceding OS call and is valid for this call.
    unsafe {
        command.pre_exec(|| {
            // A new session detaches the helper from this daemon's process
            // group, so a service manager stopping the group does not kill the
            // process that is about to start the replacement.
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

#[cfg(windows)]
fn detach(command: &mut Command, breakaway: bool) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
    let mut flags = CREATE_NO_WINDOW | DETACHED_PROCESS;
    if breakaway {
        flags |= CREATE_BREAKAWAY_FROM_JOB;
    }
    command.creation_flags(flags);
}
