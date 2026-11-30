//! Window close policy and tray commands.

use std::time::{Duration, Instant};

use super::super::tray;
use super::super::traycmd;
use super::Shell;
use crate::platform::settings::CloseAction;
use crate::wire::control::channel;

/// A plugin stop is sent synchronously while the last window closes, so it must
/// not inherit the daemon's full service-stop budget. The request is already on
/// the control channel when this expires; the daemon continues the stop even
/// after the client exits.
const STOP_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PluginClose {
    /// Window only; the tray entry (if any) stays.
    Keep,
    /// Window and tray entry; no tray entry means the same as `Keep`.
    HideTray,
    /// Window, tray entry and the plugin process.
    HideTrayAndStop,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MainClose {
    KeepClient,
    ExitClient,
    ExitClientAndStopDaemon,
}

fn plugin_close(action: CloseAction) -> PluginClose {
    match action {
        CloseAction::Tray => PluginClose::Keep,
        CloseAction::Hide => PluginClose::HideTray,
        CloseAction::Quit => PluginClose::HideTrayAndStop,
    }
}

fn svcd_quit_keeps_client(plugin_windows: usize, plugin_tray: bool) -> bool {
    plugin_windows > 0 || plugin_tray
}

fn main_close(action: CloseAction) -> MainClose {
    match action {
        CloseAction::Tray => MainClose::KeepClient,
        CloseAction::Hide => MainClose::ExitClient,
        CloseAction::Quit => MainClose::ExitClientAndStopDaemon,
    }
}

impl Shell {
    /// Any tray icon can bring a window back, including a plugin icon shown by
    /// a `--plugin` launch where the svcd icon stays hidden.
    pub(super) fn tray_any_visible(&self) -> bool {
        self.tray
            .as_ref()
            .is_some_and(|tray| tray.is_visible() || tray.has_visible_plugin())
    }

    /// Tray "退出" removes only the svcd surface: hide the main window and the
    /// svcd icon, but leave plugin windows and plugin tray icons alone. Returns
    /// whether the client must stay alive for those plugin surfaces.
    pub(super) fn quit_svcd(&mut self) -> bool {
        if let Some(main) = &self.main {
            main.window.set_visible(false);
        }
        self.main_visible = false;
        if let Some(tray) = &mut self.tray {
            tray.set_visible(false);
        }
        let plugin_tray = self
            .tray
            .as_ref()
            .is_some_and(tray::Tray::has_visible_plugin);
        svcd_quit_keeps_client(self.plugins.len(), plugin_tray)
    }

    /// Apply `close_action` to the main window. Returns whether the client
    /// should stay alive; a false result exits the event loop.
    pub(super) fn close_main(&mut self) -> bool {
        let has_surface = self.tray_any_visible() || !self.plugins.is_empty();
        if !has_surface {
            if self.close_action == CloseAction::Quit {
                self.stop_daemon();
            }
            return false;
        }
        if let Some(main) = &self.main {
            main.window.set_visible(false);
        }
        self.main_visible = false;
        match main_close(self.close_action) {
            MainClose::KeepClient => true,
            MainClose::ExitClient => {
                if let Some(tray) = &mut self.tray {
                    tray.set_visible(false);
                }
                false
            }
            MainClose::ExitClientAndStopDaemon => {
                if let Some(tray) = &mut self.tray {
                    tray.set_visible(false);
                }
                self.stop_daemon();
                false
            }
        }
    }

    /// The close-button half of the plugin window policy. `Quit` also stops
    /// the plugin process; `Hide` only removes its tray item.
    pub(super) fn closed_plugin(&mut self, id: &str) {
        match plugin_close(self.close_action) {
            PluginClose::Keep => {}
            PluginClose::HideTray => {
                if let Some(tray) = &mut self.tray {
                    tray.hide_plugin(id);
                }
            }
            PluginClose::HideTrayAndStop => {
                if let Some(tray) = &mut self.tray {
                    tray.hide_plugin(id);
                }
                self.stop_plugin(id);
            }
        }
    }

    fn stop_plugin(&self, id: &str) {
        let control = self.config.paths.control_dir();
        // Synchronous on purpose. The close handler may immediately exit the
        // client when this was the last plugin surface; a detached thread would
        // be terminated before it could write `svc.stop`, leaving the plugin
        // process running. The bound only covers a wedged daemon: once the
        // request is written, the daemon owns the stop.
        match channel::request_within(
            control,
            "svc.stop",
            serde_json::json!({ "id": id }),
            Instant::now() + STOP_TIMEOUT,
            || false,
        ) {
            Ok(response) if response.error.is_none() => {}
            Ok(response) => {
                let message = response
                    .error
                    .map(|error| error.message)
                    .unwrap_or_default();
                eprintln!("svc ui: cannot stop {id}: {message}");
            }
            Err(error) => eprintln!("svc ui: cannot stop {id}: {error}"),
        }
    }

    fn stop_daemon(&self) {
        if let Err(error) = super::super::bootstrap::shutdown_daemon() {
            eprintln!("svc ui: cannot stop svcd: {error}");
        }
    }

    pub(super) fn run_tray_command(&mut self, id: &str) {
        let Some(plugin) = self.tray_plugins.iter().find(|plugin| plugin.id == id) else {
            return;
        };
        if let Err(error) = traycmd::run(plugin, &plugin.command) {
            self.toast(&error);
        }
    }

    pub(super) fn run_tray_default(&mut self, id: &str) {
        let Some(plugin) = self.tray_plugins.iter().find(|plugin| plugin.id == id) else {
            return;
        };
        let command = plugin.default_command();
        if let Err(error) = traycmd::run(plugin, &command) {
            self.toast(&error);
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn svcd_quit_leaves_plugin_surfaces_alone() {
        use super::svcd_quit_keeps_client;
        assert!(!svcd_quit_keeps_client(0, false));
        assert!(svcd_quit_keeps_client(1, false));
        assert!(svcd_quit_keeps_client(0, true));
    }

    use super::*;

    #[test]
    fn close_actions_map_to_the_three_documented_effects() {
        assert_eq!(plugin_close(CloseAction::Tray), PluginClose::Keep);
        assert_eq!(plugin_close(CloseAction::Hide), PluginClose::HideTray);
        assert_eq!(
            plugin_close(CloseAction::Quit),
            PluginClose::HideTrayAndStop
        );
        assert_eq!(main_close(CloseAction::Tray), MainClose::KeepClient);
        assert_eq!(main_close(CloseAction::Hide), MainClose::ExitClient);
        assert_eq!(
            main_close(CloseAction::Quit),
            MainClose::ExitClientAndStopDaemon
        );
    }
}
