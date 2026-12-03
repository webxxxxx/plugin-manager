//! Window close policy and tray commands.

use std::path::Path;
use std::time::{Duration, Instant};

use super::super::plugins::{self, Checked, DefaultAction, Delivery};
use super::super::{tray, traycmd};
use super::event::TrayEffect;
use super::{js_string, Shell, UserEvent};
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
    /// Remove the svcd tray entry but stay alive for the plugin windows that
    /// are still open (#504).
    HideTrayAndKeepClient,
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

/// `quit` ends svcd as well, but only once the client has no surface left; the
/// main window may have closed while a plugin window kept the client alive
/// (#504).
fn quit_on_last_close(action: CloseAction) -> bool {
    action == CloseAction::Quit
}

/// The close policy the console last saved.
///
/// Saving a setting restarts the daemon, not this client, so a value read once
/// at startup would keep the old behavior until the user logs out (#481). The
/// document is small; re-reading it at close time is what makes the setting
/// take effect on the next window close.
fn close_action_at(path: Option<&Path>, startup: CloseAction) -> CloseAction {
    path.and_then(|path| crate::platform::settings::load(Some(path)).ok())
        .and_then(|(settings, _)| settings.close_action)
        .unwrap_or(startup)
}

/// What closing the main window does.
///
/// A plugin window is its own surface with its own process behind it: closing
/// the main window must not take it down. `quit` therefore degrades to `hide`
/// while one is open — the svcd tray entry goes, the client stays for the
/// plugin window, and the daemon is not stopped (#504). The client still exits
/// once the last window closes, and that last close is where `quit` stops the
/// daemon (see [`Shell::stop_daemon_on_exit`]).
fn main_close(action: CloseAction, plugin_windows: usize) -> MainClose {
    if plugin_windows > 0 {
        return match action {
            CloseAction::Tray => MainClose::KeepClient,
            CloseAction::Hide | CloseAction::Quit => MainClose::HideTrayAndKeepClient,
        };
    }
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

    /// The close policy in force right now: the file may have changed since
    /// this client started (#481).
    fn current_close_action(&self) -> CloseAction {
        close_action_at(self.config.settings_path.as_deref(), self.close_action)
    }

    /// Apply `close_action` to the main window. Returns whether the client
    /// should stay alive; a false result exits the event loop.
    pub(super) fn close_main(&mut self) -> bool {
        let action = self.current_close_action();
        let has_surface = self.tray_any_visible() || !self.plugins.is_empty();
        if !has_surface {
            if action == CloseAction::Quit {
                self.stop_daemon();
            }
            return false;
        }
        if let Some(main) = &self.main {
            main.window.set_visible(false);
        }
        self.main_visible = false;
        match main_close(action, self.plugins.len()) {
            MainClose::KeepClient => true,
            MainClose::HideTrayAndKeepClient => {
                if let Some(tray) = &mut self.tray {
                    tray.set_visible(false);
                }
                true
            }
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
        match plugin_close(self.current_close_action()) {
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

    /// Make sure a plugin whose window is opening has its tray icon. The
    /// startup scan cannot know about a plugin installed (or given a tray
    /// entry) afterwards, and a second client only forwards its open request
    /// to this process (#452).
    pub(super) fn ensure_plugin_tray(&mut self, id: &str) {
        let Some(plugin) = plugins::tray_plugin(&self.config, id) else {
            return;
        };
        let Some(tray) = &mut self.tray else {
            return;
        };
        tray.ensure_plugin(&plugin, &self.config);
        match self
            .tray_plugins
            .iter_mut()
            .find(|existing| existing.id == id)
        {
            Some(existing) => *existing = plugin,
            None => self.tray_plugins.push(plugin),
        }
    }

    pub(super) fn run_tray_item(&mut self, id: &str, index: usize) {
        let Some((item, dir)) = self
            .tray_plugins
            .iter()
            .find(|plugin| plugin.id == id)
            .and_then(|plugin| {
                plugin
                    .items
                    .get(index)
                    .cloned()
                    .map(|item| (item, plugin.dir.clone()))
            })
        else {
            return;
        };
        // A native check item toggles itself before the event reaches us; put
        // the group back on its remembered pick first, then settle the new pick
        // only if the action succeeds.
        if let Some(tray) = &mut self.tray {
            tray.sync_checks(id);
        }
        // A slow daemon must not let repeated clicks pile up workers (#459).
        // Open and command are client-local and finish synchronously.
        if matches!(item.delivery, Delivery::Call { .. } | Delivery::Stop) {
            if self
                .tray
                .as_ref()
                .is_some_and(|tray| tray.action_pending(id))
            {
                return;
            }
            if let Some(tray) = &mut self.tray {
                tray.begin_action(id);
            }
        }
        let selected = item.group.clone().map(|group| Checked {
            group,
            item: item.id.clone(),
        });
        let effect = match &item.delivery {
            Delivery::Stop => TrayEffect::Stop,
            // A grouped call changes a mode the plugin's own page renders;
            // reloading it keeps the two surfaces in step.
            Delivery::Call { .. } if item.group.is_some() => TrayEffect::Reload,
            _ => TrayEffect::None,
        };
        match &item.delivery {
            Delivery::Open => {
                self.open_from_page(id);
                self.tray_result(id, selected.as_ref(), TrayEffect::None, Ok(()));
            }
            Delivery::Command(line) => {
                let result = traycmd::run(&dir, id, line);
                self.tray_result(id, selected.as_ref(), TrayEffect::None, result);
            }
            Delivery::Call { .. } | Delivery::Stop => {
                let requests = traycmd::plan(id, &item.delivery);
                let control = self.config.paths.control_dir().to_path_buf();
                let proxy = self.proxy.clone();
                let plugin_id = id.to_string();
                traycmd::dispatch(control, requests, move |result| {
                    let _ = proxy.send_event(UserEvent::TrayResult {
                        plugin: plugin_id,
                        selected,
                        effect,
                        result,
                    });
                });
            }
        }
    }

    pub(super) fn run_tray_default(&mut self, id: &str) {
        let Some((default, dir)) = self
            .tray_plugins
            .iter()
            .find(|plugin| plugin.id == id)
            .map(|plugin| (plugin.default.clone(), plugin.dir.clone()))
        else {
            return;
        };
        match default {
            DefaultAction::Open => self.open_from_page(id),
            DefaultAction::Item(index) => self.run_tray_item(id, index),
            DefaultAction::Command(line) => {
                if let Err(error) = traycmd::run(&dir, id, &line) {
                    self.toast(&error);
                }
            }
        }
    }

    /// A background tray action finished: apply the radio selection on success
    /// and report the failure otherwise. A successful `stop` closes the
    /// plugin's window and hides its tray icon; a grouped call reloads the
    /// plugin page so it renders the mode the tray just picked (#449, #452).
    pub(super) fn tray_result(
        &mut self,
        plugin: &str,
        selected: Option<&Checked>,
        effect: TrayEffect,
        result: Result<(), String>,
    ) -> bool {
        if let Some(tray) = &mut self.tray {
            tray.end_action(plugin);
        }
        match result {
            Ok(()) => {
                if let Some(checked) = selected {
                    if let Some(tray) = &mut self.tray {
                        tray.set_checked(plugin, checked);
                    }
                }
                match effect {
                    TrayEffect::Stop => {
                        if let Some(tray) = &mut self.tray {
                            tray.hide_plugin(plugin);
                        }
                        self.close_plugin(plugin);
                        return self.exit_now();
                    }
                    TrayEffect::Reload => self.reload_plugin_window(plugin),
                    TrayEffect::None => {}
                }
                self.refresh_tray_state(Some(plugin));
            }
            Err(error) => {
                eprintln!("svc ui: tray {plugin}: {error}");
                if effect == TrayEffect::Stop {
                    // The user asked to quit this surface. A daemon that cannot
                    // confirm the stop (it may already be down) must not leave
                    // the icon and window behind with no quit path (#454).
                    if let Some(tray) = &mut self.tray {
                        tray.hide_plugin(plugin);
                    }
                    self.close_plugin(plugin);
                } else {
                    self.toast(&error);
                }
            }
        }
        self.exit_now()
    }

    /// Whether the client has nothing left to show; the event loop exits on
    /// true, the same rule a user window close uses.
    fn exit_now(&self) -> bool {
        should_exit(
            self.tray_any_visible(),
            self.plugins.len(),
            self.main_visible,
        )
    }

    /// The client is exiting because its last surface closed. `quit` promised
    /// to end svcd too; that promise lands here when the main window went first
    /// and a plugin window kept the client alive for a while (#504).
    pub(super) fn stop_daemon_on_exit(&self) {
        if quit_on_last_close(self.current_close_action()) {
            self.stop_daemon();
        }
    }

    fn reload_plugin_window(&mut self, plugin: &str) {
        let Some(window) = self.plugins.get(plugin) else {
            return;
        };
        if let Err(error) = window.webview.reload() {
            eprintln!("svc ui: cannot reload {plugin}: {error}");
        }
    }

    /// Read the live tray selection from every plugin that declares
    /// `tray.state`; `only` narrows it to one plugin. One request per plugin at
    /// a time: a slow plugin is skipped, not queued (#450).
    pub(super) fn refresh_tray_state(&mut self, only: Option<&str>) {
        let Some(tray) = self.tray.as_mut() else {
            return;
        };
        let control = self.config.paths.control_dir().to_path_buf();
        let targets: Vec<(String, String)> = self
            .tray_plugins
            .iter()
            .filter(|plugin| only.is_none_or(|id| id == plugin.id))
            .filter(|plugin| !tray.state_pending(&plugin.id))
            .filter_map(|plugin| {
                plugin
                    .state
                    .as_ref()
                    .map(|capability| (plugin.id.clone(), capability.clone()))
            })
            .collect();
        for (plugin, capability) in targets {
            tray.begin_state(&plugin);
            let request = traycmd::Request::call(
                &plugin,
                &capability,
                serde_json::json!({}),
                traycmd::CALL_TIMEOUT,
            );
            let proxy = self.proxy.clone();
            traycmd::fetch_state(control.clone(), request, move |checked| {
                let _ = proxy.send_event(UserEvent::TrayState { plugin, checked });
            });
        }
    }

    /// A plugin answered the `tray.state` read: apply it and free its slot.
    pub(super) fn tray_state(&mut self, plugin: &str, checked: &[Checked]) {
        if let Some(tray) = &mut self.tray {
            tray.end_state(plugin);
            tray.apply_state(plugin, checked);
        }
    }

    /// Show a short message in the main page when it exists; a tray-only client
    /// has no visible surface, so callers also log.
    pub(super) fn toast(&mut self, message: &str) {
        let message = js_string(message);
        self.evaluate_main(&format!("window.svcdToast({message})"));
    }
}

/// Whether nothing is left to keep the client alive.
pub(super) fn should_exit(tray_present: bool, plugin_windows: usize, main_visible: bool) -> bool {
    !tray_present && plugin_windows == 0 && !main_visible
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
    fn a_saved_close_action_applies_to_the_next_close() {
        use crate::platform::test_support::TempDir;
        let temp = TempDir::with_prefix("svcd-close-action");
        let path = temp.path().join("svcd.conf");
        std::fs::write(&path, "close_action = tray\n").expect("write");
        assert_eq!(
            close_action_at(Some(&path), CloseAction::Quit),
            CloseAction::Tray
        );
        // The console writes the same file while this client keeps running.
        std::fs::write(&path, "close_action = hide\n").expect("write");
        assert_eq!(
            close_action_at(Some(&path), CloseAction::Tray),
            CloseAction::Hide
        );
    }

    #[test]
    fn a_missing_or_broken_document_keeps_the_startup_value() {
        use crate::platform::test_support::TempDir;
        let temp = TempDir::with_prefix("svcd-close-action");
        assert_eq!(close_action_at(None, CloseAction::Hide), CloseAction::Hide);
        let absent = temp.path().join("absent.conf");
        assert_eq!(
            close_action_at(Some(&absent), CloseAction::Hide),
            CloseAction::Hide
        );
        let broken = temp.path().join("broken.conf");
        std::fs::write(&broken, "close_action = nope\n").expect("write");
        assert_eq!(
            close_action_at(Some(&broken), CloseAction::Hide),
            CloseAction::Hide
        );
    }

    #[test]
    fn close_actions_map_to_the_three_documented_effects() {
        assert_eq!(plugin_close(CloseAction::Tray), PluginClose::Keep);
        assert_eq!(plugin_close(CloseAction::Hide), PluginClose::HideTray);
        assert_eq!(
            plugin_close(CloseAction::Quit),
            PluginClose::HideTrayAndStop
        );
        assert_eq!(main_close(CloseAction::Tray, 0), MainClose::KeepClient);
        assert_eq!(main_close(CloseAction::Hide, 0), MainClose::ExitClient);
        assert_eq!(
            main_close(CloseAction::Quit, 0),
            MainClose::ExitClientAndStopDaemon
        );
    }

    #[test]
    fn only_quit_ends_the_daemon_when_the_last_window_closes() {
        assert!(quit_on_last_close(CloseAction::Quit));
        assert!(!quit_on_last_close(CloseAction::Hide));
        assert!(!quit_on_last_close(CloseAction::Tray));
    }

    /// #504: closing the main window while a plugin window is open must not
    /// exit the client (which drops every window it owns) nor stop the daemon
    /// (which stops the plugin behind that window).
    #[test]
    fn a_main_window_close_leaves_open_plugin_windows_alone() {
        assert_eq!(main_close(CloseAction::Tray, 1), MainClose::KeepClient);
        assert_eq!(
            main_close(CloseAction::Hide, 1),
            MainClose::HideTrayAndKeepClient
        );
        assert_eq!(
            main_close(CloseAction::Quit, 1),
            MainClose::HideTrayAndKeepClient
        );
        assert_eq!(
            main_close(CloseAction::Quit, 2),
            MainClose::HideTrayAndKeepClient
        );
    }
}
