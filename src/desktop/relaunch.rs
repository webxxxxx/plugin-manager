//! Detach the GUI client from the terminal that launched it.
//!
//! `svc ui` is a desktop application, not a foreground server: the shell should
//! get its prompt back as soon as the window request has been handed to a new
//! process. The child does the slow work (single-instance arbitration, daemon
//! start, plugin start) while the parent returns.
//!
//! `SVCD_UI_CHILD=1` marks the child so it does not detach again.
//! `SVCD_UI_FOREGROUND=1` keeps the old blocking behaviour for debugging.

use std::path::PathBuf;
use std::process::{Command, Stdio};

pub(crate) const CHILD_ENV: &str = "SVCD_UI_CHILD";
const FOREGROUND_ENV: &str = "SVCD_UI_FOREGROUND";

pub(crate) fn attached() -> bool {
    attached_from(
        std::env::var_os(CHILD_ENV).is_some(),
        std::env::var_os(FOREGROUND_ENV).is_some(),
    )
}

fn attached_from(child: bool, foreground: bool) -> bool {
    child || foreground
}

/// Spawn `svc ui <raw...>` as a detached process and wait for its startup
/// report. The child keeps running; only this launcher returns.
pub(crate) fn detach(
    raw: &[String],
    state_dir: &std::path::Path,
) -> Result<super::status::Report, String> {
    let channel = super::status::Channel::create(state_dir)?;
    let program = svc_entry()?;
    let mut command = Command::new(&program);
    command
        .arg("ui")
        .args(raw)
        .env(CHILD_ENV, "1")
        .env(super::status::ENV, channel.path())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: `setsid` only changes this child's session; it allocates
        // nothing and cannot invalidate the address space.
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
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        command.creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS);
    }
    command
        .spawn()
        .map_err(|error| format!("cannot start the desktop client: {error}"))?;
    channel.wait(super::status::wait_timeout())
}

pub(crate) fn svc_entry() -> Result<PathBuf, String> {
    let current = std::env::current_exe()
        .map_err(|error| format!("cannot locate the running executable: {error}"))?;
    let candidate = current.with_file_name(format!("svc{}", std::env::consts::EXE_SUFFIX));
    if candidate.is_file() {
        return Ok(candidate);
    }
    if current
        .file_stem()
        .and_then(|stem| stem.to_str())
        .is_some_and(|stem| stem == "svc")
    {
        return Ok(current);
    }
    Err(format!(
        "cannot find the svc entry next to {}; install the full svcd package first",
        current.display()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_child_and_foreground_modes_stay_attached() {
        assert!(
            attached_from(true, false),
            "the child must not detach again"
        );
        assert!(
            attached_from(false, true),
            "foreground debugging stays attached"
        );
        assert!(!attached_from(false, false), "the first launch detaches");
    }
}
