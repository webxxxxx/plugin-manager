//! `svc ui`: the desktop client.
//!
//! The daemon owns services and their HTTP surface; this module is only a
//! client. It never starts, stops or reconfigures `svcd`. A client process owns
//! at most one main window, one tray icon and one window per open plugin, and a
//! second `svc ui` hands its request to the first through [`instance`].
//!
//! The whole module is behind the `gui` feature. The dependency set (wry, tao,
//! tray-icon) is optional for the same reason, so an embedded build does not
//! resolve a WebView at all.

use crate::platform::config::Config;

mod args;
mod base;
mod http;
mod icon;
mod instance;
mod ipc;
mod native;
mod page;
mod paths;
mod shell;
mod shortcut;
mod tray;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_errors_are_reported_as_usage_failures() {
        assert_eq!(EXIT_USAGE, 64);
        assert!(args::parse(&["--nope".to_string()]).is_err());
    }
}
