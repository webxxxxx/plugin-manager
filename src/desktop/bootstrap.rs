//! Starting `svcd` when the desktop client is the first thing a user opens.
//!
//! `svc ui` used to be useless before the daemon was running: the window could
//! only report a dead port. The client now asks the installed multicall binary
//! to run its normal `start` command and waits for the loopback port to answer.
//! The daemon is still a separate, detached process; this module never owns its
//! lifetime.
//!
//! The start command runs on a worker thread (see `shell`), so the window is
//! already visible while the daemon boots.

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use super::base::Base;
use crate::platform::config::Config;

const START_TIMEOUT: Duration = Duration::from_secs(30);
const COMMAND_TIMEOUT: Duration = Duration::from_secs(20);
/// How often the launcher's exit and the loopback port are re-checked. Both
/// checks are cheap local probes (one `try_wait`, one `connect`), and the
/// daemon is usually up within tens of milliseconds, so a coarse poll was pure
/// added latency on every cold launch (#505).
const POLL_INTERVAL: Duration = Duration::from_millis(25);

/// Make sure a daemon is reachable, starting the installed `svcd` if needed.
///
/// `Base::discover` is tried first so an already running daemon is not sent a
/// redundant `start`. The returned error names the start failure and the last
/// discovery attempt, because either half can be the actionable one.
pub(crate) fn start_and_wait(config: &Config) -> Result<Base, String> {
    match Base::discover(config) {
        Ok(base) => Ok(base),
        Err(_) => {
            let started = run_start();
            match wait_for_base(config, START_TIMEOUT) {
                Ok(base) => Ok(base),
                Err(after) => Err(match started {
                    Ok(()) => format!("svcd did not become reachable: {after}"),
                    Err(start) => format!("{start}; discovery still says: {after}"),
                }),
            }
        }
    }
}

/// Run `svcd start` and wait for the short-lived launcher to exit.
///
/// In user mode the command only spawns the detached daemon and prints its
/// pid; in service mode it hands the start to the init system. Either way it
/// must not inherit this process's console or pipes.
fn run_start() -> Result<(), String> {
    let program = svcd_program()?;
    let mut command = Command::new(&program);
    // Null handles, not pipes: the daemon `svcd start` spawns is detached, and
    // a piped stdout/stderr that it inherits would keep this reader waiting for
    // EOF until the daemon exits.
    command
        .arg("start")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = command
        .spawn()
        .map_err(|error| format!("cannot run {}: {error}", program.display()))?;
    let deadline = Instant::now() + COMMAND_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(POLL_INTERVAL);
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!(
                    "`svcd start` did not finish within {}s",
                    COMMAND_TIMEOUT.as_secs()
                ));
            }
            Err(error) => return Err(format!("cannot wait for `svcd start`: {error}")),
        }
    }
    let status = child
        .wait()
        .map_err(|error| format!("cannot wait for `svcd start`: {error}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!(
            "`svcd start` exited with {status}; see the svcd log for details"
        ))
    }
}

fn wait_for_base(config: &Config, timeout: Duration) -> Result<Base, String> {
    let deadline = Instant::now() + timeout;
    loop {
        let last = match Base::discover(config) {
            Ok(base) => return Ok(base),
            Err(error) => error.to_string(),
        };
        if Instant::now() >= deadline {
            return Err(last);
        }
        std::thread::sleep(POLL_INTERVAL);
    }
}

/// Ask the daemon to stop. Used by close action 3 for the main window; the
/// client exits either way, and the daemon performs its own shutdown.
pub(crate) fn shutdown_daemon() -> Result<(), String> {
    let program = svcd_program()?;
    let mut command = Command::new(&program);
    command
        .arg("shutdown")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
        .spawn()
        .map(|_| ())
        .map_err(|error| format!("cannot run {} shutdown: {error}", program.display()))
}

/// The `svcd` entry next to the running `svc` entry. It is the same multicall
/// binary; the separate name is what selects the daemon command set.
fn svcd_program() -> Result<PathBuf, String> {
    let current = std::env::current_exe()
        .map_err(|error| format!("cannot locate the running executable: {error}"))?;
    let candidate = sibling(&current, "svcd");
    if candidate.is_file() {
        Ok(candidate)
    } else {
        Err(format!(
            "cannot find svcd next to {}; install the full svcd package first",
            current.display()
        ))
    }
}

fn sibling(current: &std::path::Path, name: &str) -> PathBuf {
    current.with_file_name(format!("{name}{}", std::env::consts::EXE_SUFFIX))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_daemon_entry_is_the_sibling_with_the_host_suffix() {
        let current = PathBuf::from("D:/svcd/bin/svc.exe");
        assert_eq!(
            sibling(&current, "svcd"),
            PathBuf::from(format!("D:/svcd/bin/svcd{}", std::env::consts::EXE_SUFFIX))
        );
    }
}
