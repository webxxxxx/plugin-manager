//! `svc ui`: the desktop client.
//!
//! The daemon owns services and their HTTP surface; this module is only a
//! client. It may *start* `svcd` when the user opens the desktop entry, but it
//! never owns, stops or reconfigures the daemon: the started process is a
//! separate detached process. A client process owns at most one main window,
//! one svcd tray icon plus one tray icon per plugin with `manifest.tray`, and
//! one window per open plugin; a second `svc ui` hands its request to the
//! first through [`instance`].
//!
//! The whole module is behind the `gui` feature. The dependency set (wry, tao,
//! tray-icon) is optional for the same reason, so an embedded build does not
//! resolve a WebView at all.

use crate::platform::config::Config;

mod args;
mod assets;
mod base;
mod bootstrap;
mod capture;
mod download;
mod foreground;
mod http;
mod icon;
mod instance;
mod ipc;
mod native;
mod page;
mod paths;
mod plugin_open;
mod plugins;
mod relaunch;
mod shell;
mod shortcut;
mod status;
#[cfg(any(windows, unix))]
mod taskbar;
mod tray;
mod traycmd;
mod watch;
mod window;

// Mirrors `cli::client`; `desktop` cannot depend back on `cli` because `cli`
// already calls `desktop` (dep-lint keeps the graph acyclic).
pub(crate) const EXIT_OK: i32 = 0;
pub(crate) const EXIT_FAILURE: i32 = 1;
pub(crate) const EXIT_DAEMON_UNREACHABLE: i32 = 2;
/// `svc ui` waited for its child's startup report and did not get one.
pub(crate) const EXIT_TIMEOUT: i32 = 3;
pub(crate) const EXIT_USAGE: i32 = 64;

pub(crate) fn run(config: &Config, raw: &[String]) -> i32 {
    let action = match args::parse(raw) {
        Ok(action) => action,
        Err(message) => {
            eprintln!("{message}");
            return EXIT_USAGE;
        }
    };
    let client = paths::ClientPaths::resolve();
    // `svc ui` is a desktop application: the child owns the tray, the
    // single-instance lock and the slow daemon/plugin startup, while this
    // parent waits for one startup report and returns.
    if matches!(&action, args::Action::Open { .. }) && !relaunch::attached() {
        // A shortcut starts a console-subsystem image; hide that console before
        // the short-lived parent exits so the handoff does not flash a window.
        native::hide_console_if_own();
        return match relaunch::detach(raw, &client.state_dir) {
            Ok(report) => {
                if report.exit_code() == EXIT_OK {
                    println!("svc ui: {}", report.message());
                } else {
                    eprintln!("svc ui: {}", report.message());
                }
                report.exit_code()
            }
            Err(error) => {
                eprintln!("svc ui: {error}");
                if error.contains("timed out") {
                    EXIT_TIMEOUT
                } else {
                    EXIT_FAILURE
                }
            }
        };
    }
    let status = status::Channel::from_env();
    if status.is_some() {
        // These are launcher handoff variables, not part of the client's
        // environment: a tray command that starts `svc ui` must detach and wait
        // for its own report, not inherit this process's.
        std::env::remove_var(status::ENV);
        std::env::remove_var(relaunch::CHILD_ENV);
    }
    match action {
        args::Action::Help => {
            println!("{}", args::USAGE);
            EXIT_OK
        }
        args::Action::Open { plugin } => shell::run(
            base::Base::discover(config),
            config.clone(),
            client,
            plugin,
            status,
        ),
        args::Action::Shortcut(action) => shortcut::run(config, action, &client),
    }
}
