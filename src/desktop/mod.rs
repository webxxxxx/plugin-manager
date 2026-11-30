//! `svc ui`: the desktop client.
//!
//! The daemon owns services and their HTTP surface; this module is only a
//! client. It may *start* `svcd` when the user opens the desktop entry, but it
//! never owns, stops or reconfigures the daemon: the started process is a
//! separate detached process. A client process owns at most one main window,
//! one tray icon and one window per open plugin, and a second `svc ui` hands
//! its request to the first through [`instance`].
//!
//! The whole module is behind the `gui` feature. The dependency set (wry, tao,
//! tray-icon) is optional for the same reason, so an embedded build does not
//! resolve a WebView at all.

use crate::platform::config::Config;

mod args;
mod base;
mod bootstrap;
mod http;
mod icon;
mod instance;
mod ipc;
mod native;
mod page;
mod paths;
mod relaunch;
mod shell;
mod shortcut;
mod tray;
mod watch;
mod window;

// Mirrors `cli::client`; `desktop` cannot depend back on `cli` because `cli`
// already calls `desktop` (dep-lint keeps the graph acyclic).
pub(crate) const EXIT_OK: i32 = 0;
pub(crate) const EXIT_FAILURE: i32 = 1;
pub(crate) const EXIT_DAEMON_UNREACHABLE: i32 = 2;
pub(crate) const EXIT_USAGE: i32 = 64;

pub(crate) fn run(config: &Config, raw: &[String]) -> i32 {
    let action = match args::parse(raw) {
        Ok(action) => action,
        Err(message) => {
            eprintln!("{message}");
            return EXIT_USAGE;
        }
    };
    // `svc ui` is a desktop application: return the prompt as soon as the
    // window request is handed to a detached child. The child owns the tray,
    // the single-instance lock and the slow daemon/plugin startup.
    if matches!(&action, args::Action::Open { .. }) && !relaunch::attached() {
        // A shortcut starts a console-subsystem image; hide that console before
        // the short-lived parent exits so the handoff does not flash a window.
        native::hide_console_if_own();
        return match relaunch::detach(raw) {
            Ok(()) => EXIT_OK,
            Err(error) => {
                eprintln!("svc ui: {error}");
                EXIT_FAILURE
            }
        };
    }
    let client = paths::ClientPaths::resolve();
    match action {
        args::Action::Help => {
            println!("{}", args::USAGE);
            EXIT_OK
        }
        args::Action::Open { plugin } => {
            shell::run(base::Base::discover(config), config.clone(), client, plugin)
        }
        args::Action::Shortcut(action) => shortcut::run(config, action, &client),
    }
}
