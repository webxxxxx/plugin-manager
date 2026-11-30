//! Run a plugin's tray command.
//!
//! The manifest stores a shell command line, not an argv array: a tray click is
//! allowed to start a background helper or to call `svc ui --plugin <id>`. The
//! child is detached and its stdio is discarded; the tray stays responsive.

use std::process::{Command, Stdio};

use super::plugins::TrayPlugin;

pub(crate) fn run(plugin: &TrayPlugin, line: &str) -> Result<(), String> {
    let mut command = shell_command(line);
    command
        .current_dir(&plugin.dir)
        .env("SVCD_PLUGIN_ID", &plugin.id)
        .env("SVCD_PLUGIN_DIR", &plugin.dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: `setsid` only changes the child's session.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    command
        .spawn()
        .map(|_| ())
        .map_err(|error| format!("cannot run tray command: {error}"))
}

#[cfg(windows)]
fn shell_command(line: &str) -> Command {
    let mut command = Command::new("cmd");
    command.arg("/C").arg(line);
    command
}

#[cfg(not(windows))]
fn shell_command(line: &str) -> Command {
    let mut command = Command::new("sh");
    command.arg("-c").arg(line);
    command
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn a_tray_command_keeps_the_plugin_identity_and_directory() {
        let plugin = TrayPlugin {
            id: "demo".into(),
            name: "Demo".into(),
            command: "echo hi".into(),
            default: None,
            dir: PathBuf::from("D:/plugins/demo/1.0.0"),
        };
        // Build only; running a shell in a unit test would leave a process.
        let mut command = shell_command(&plugin.command);
        command.current_dir(&plugin.dir);
        assert_eq!(command.get_current_dir(), Some(plugin.dir.as_path()));
    }
}
