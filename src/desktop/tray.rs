//! System tray icons: svcd plus one icon per plugin with a tray menu.
//!
//! Right-click opens the menu. Double-click is the default action: for svcd it
//! shows the console; for a plugin it runs the item named by `tray.default`, or
//! `svc ui --plugin <id>` for the legacy single-command entry (#449).
//!
//! Grouped items are native check items. The client keeps the selection and
//! unchecks the group's siblings itself: a native check item toggles on click
//! and knows nothing about radio groups.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use tao::event_loop::EventLoopProxy;
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{TrayIcon, TrayIconEvent};

use super::plugins::{Checked, Delivery, Selection, TrayPlugin};
use super::shell::UserEvent;
use crate::platform::config::Config;

const SVCD_ID: &str = "svcd";
const PLUGIN_ID_PREFIX: &str = "plugin:";
const PLUGIN_MENU_PREFIX: &str = "plugin-menu:";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Action {
    Show,
    Quit,
    /// A right-click menu item for a plugin: plugin id and item index.
    PluginItem(String, usize),
    /// A plugin tray icon double-click.
    PluginDefault(String),
}

impl Action {
    fn menu_id(self) -> String {
        match self {
            Action::Show => "show".into(),
            Action::Quit => "quit".into(),
            Action::PluginItem(id, index) => format!("{PLUGIN_MENU_PREFIX}{id}:{index}"),
            Action::PluginDefault(_) => String::new(),
        }
    }

    fn from_menu_id(id: &str) -> Option<Action> {
        match id {
            "show" => Some(Action::Show),
            "quit" => Some(Action::Quit),
            _ => {
                let rest = id.strip_prefix(PLUGIN_MENU_PREFIX)?;
                let (plugin, index) = rest.rsplit_once(':')?;
                if plugin.is_empty() {
                    return None;
                }
                Some(Action::PluginItem(plugin.to_string(), index.parse().ok()?))
            }
        }
    }
}

/// One native check item plus the group it belongs to.
struct CheckedItem {
    group: String,
    item: String,
    handle: CheckMenuItem,
}

impl PluginTray {
    /// Push the remembered selection onto the native items.
    fn sync(&self) {
        for entry in &self.checks {
            entry
                .handle
                .set_checked(self.selection.is_checked(&entry.group, &entry.item));
        }
    }
}

/// Plugins with a request in flight; a second request for the same plugin is
/// skipped instead of piling up a worker (#450, #459).
#[derive(Default)]
struct Busy(HashSet<String>);

impl Busy {
    fn pending(&self, plugin: &str) -> bool {
        self.0.contains(plugin)
    }

    fn begin(&mut self, plugin: &str) {
        self.0.insert(plugin.to_string());
    }

    fn end(&mut self, plugin: &str) {
        self.0.remove(plugin);
    }
}

struct PluginTray {
    icon: TrayIcon,
    visible: bool,
    /// Which item each radio group currently has checked.
    selection: Selection,
    checks: Vec<CheckedItem>,
    /// What the icon was built from; a reinstalled manifest with other items
    /// must rebuild the menu instead of keeping the stale one (#459).
    signature: String,
}

pub(crate) struct Tray {
    svcd: TrayIcon,
    plugins: HashMap<String, PluginTray>,
    visible: bool,
    /// A `tray.state` read is in flight; the timer skips the plugin (#450).
    state_busy: Busy,
    /// A tray action is in flight; a repeated click is ignored (#459).
    action_busy: Busy,
}

fn signature(plugin: &TrayPlugin) -> String {
    format!("{:?}", plugin.items)
}

impl Tray {
    pub(crate) fn is_visible(&self) -> bool {
        self.visible
    }

    /// A plugin tray icon that can bring a window back, independent of the
    /// svcd icon (which a `--plugin` launch keeps hidden).
    pub(crate) fn has_visible_plugin(&self) -> bool {
        self.plugins.values().any(|plugin| plugin.visible)
    }

    pub(crate) fn set_visible(&mut self, visible: bool) {
        if self.visible == visible {
            return;
        }
        if let Err(error) = self.svcd.set_visible(visible) {
            eprintln!("svc ui: cannot change tray visibility: {error}");
            return;
        }
        self.visible = visible;
    }

    pub(crate) fn show_plugin(&mut self, id: &str) {
        if let Some(plugin) = self.plugins.get_mut(id) {
            if !plugin.visible && plugin.icon.set_visible(true).is_ok() {
                plugin.visible = true;
            }
        }
    }

    pub(crate) fn hide_plugin(&mut self, id: &str) {
        if let Some(plugin) = self.plugins.get_mut(id) {
            // No `visible` shortcut: the flag and Explorer's icon can fall out
            // of step, and a close that promises "remove the tray entry" must
            // try the removal even then (#481).
            match plugin.icon.set_visible(false) {
                Ok(()) => plugin.visible = false,
                Err(error) => eprintln!("svc ui: cannot hide {id}'s tray icon: {error}"),
            }
        }
    }

    /// Build the icon for a plugin whose window opened after the client's
    /// startup scan, or bring it back after a tray "退出" hid it (#452).
    pub(crate) fn ensure_plugin(&mut self, plugin: &TrayPlugin, config: &Config) -> bool {
        let current = signature(plugin);
        if let Some(existing) = self.plugins.get_mut(&plugin.id) {
            if existing.signature == current {
                if existing.visible {
                    return false;
                }
                if existing.icon.set_visible(true).is_ok() {
                    existing.visible = true;
                    return true;
                }
                return false;
            }
        }
        // The manifest changed (or this is the first icon): build the new menu
        // and replace the old icon wholesale, so it never disagrees with the
        // stored item list.
        let Some((icon, selection, checks)) = build_plugin(plugin, config) else {
            return false;
        };
        self.plugins.insert(
            plugin.id.clone(),
            PluginTray {
                icon,
                visible: true,
                selection,
                checks,
                signature: current,
            },
        );
        true
    }

    /// Select `item` in its radio group: its siblings are unchecked, so exactly
    /// one item of the group stays checked (#449).
    pub(crate) fn set_checked(&mut self, plugin: &str, checked: &Checked) {
        let Some(tray) = self.plugins.get_mut(plugin) else {
            return;
        };
        tray.selection.select(&checked.group, &checked.item);
        for entry in &tray.checks {
            if entry.group == checked.group {
                entry.handle.set_checked(entry.item == checked.item);
            }
        }
    }

    /// Whether a `tray.state` read for this plugin is still in flight.
    pub(crate) fn state_pending(&self, plugin: &str) -> bool {
        self.state_busy.pending(plugin)
    }

    pub(crate) fn begin_state(&mut self, plugin: &str) {
        self.state_busy.begin(plugin);
    }

    pub(crate) fn end_state(&mut self, plugin: &str) {
        self.state_busy.end(plugin);
    }

    /// Whether a tray action for this plugin is already running (#459).
    pub(crate) fn action_pending(&self, plugin: &str) -> bool {
        self.action_busy.pending(plugin)
    }

    pub(crate) fn begin_action(&mut self, plugin: &str) {
        self.action_busy.begin(plugin);
    }

    pub(crate) fn end_action(&mut self, plugin: &str) {
        self.action_busy.end(plugin);
    }

    /// Push the remembered selection back onto the native items. A click is
    /// processed after the native check item toggled itself, so the desktop
    /// client re-asserts the group's real state (and restores it when the
    /// action fails).
    pub(crate) fn sync_checks(&mut self, plugin: &str) {
        if let Some(tray) = self.plugins.get(plugin) {
            tray.sync();
        }
    }

    /// Apply a plugin-reported selection (#450): only groups and items that
    /// exist in this menu are taken, and every other group keeps its state.
    pub(crate) fn apply_state(&mut self, plugin: &str, checked: &[Checked]) {
        let Some(tray) = self.plugins.get_mut(plugin) else {
            return;
        };
        let mut touched = false;
        for checked in checked {
            if tray
                .checks
                .iter()
                .any(|entry| entry.group == checked.group && entry.item == checked.item)
            {
                tray.selection.select(&checked.group, &checked.item);
                touched = true;
            }
        }
        if !touched {
            return;
        }
        tray.sync();
    }
}

/// Build one plugin's icon and menu. Split out of [`build`] so a plugin that
/// appears after startup can get its icon when its window opens (#452).
fn build_plugin(
    plugin: &TrayPlugin,
    config: &Config,
) -> Option<(TrayIcon, Selection, Vec<CheckedItem>)> {
    let icon = super::assets::tray_icon(config, &plugin.id).or_else(super::icon::plugin_tray)?;
    let menu = Menu::new();
    let mut selection = Selection::default();
    selection.seed(&plugin.items);
    let mut checks = Vec::new();
    let mut previous_stop = false;
    for (index, item) in plugin.items.iter().enumerate() {
        let stop = matches!(&item.delivery, Delivery::Stop);
        if stop && index > 0 && !previous_stop {
            let _ = menu.append(&PredefinedMenuItem::separator());
        }
        previous_stop = stop;
        let id = Action::PluginItem(plugin.id.clone(), index).menu_id();
        match &item.group {
            Some(group) => {
                let entry = CheckMenuItem::with_id(
                    id,
                    &item.label,
                    true,
                    selection.is_checked(group, &item.id),
                    None,
                );
                if menu.append(&entry).is_err() {
                    continue;
                }
                checks.push(CheckedItem {
                    group: group.clone(),
                    item: item.id.clone(),
                    handle: entry,
                });
            }
            None => {
                let entry = MenuItem::with_id(id, &item.label, true, None);
                if menu.append(&entry).is_err() {
                    continue;
                }
            }
        }
    }
    let icon = tray_icon::TrayIconBuilder::new()
        .with_id(format!("{PLUGIN_ID_PREFIX}{}", plugin.id))
        .with_menu(Box::new(menu))
        .with_menu_on_left_click(false)
        .with_tooltip(&plugin.name)
        .with_icon(icon)
        .build()
        .map_err(|error| eprintln!("svc ui: no tray icon for {}: {error}", plugin.id))
        .ok()?;
    Some((icon, selection, checks))
}

pub(crate) fn build(
    proxy: EventLoopProxy<UserEvent>,
    plugins: &[TrayPlugin],
    config: &Config,
) -> Option<Tray> {
    let menu = Menu::new();
    let show = MenuItem::with_id(Action::Show.menu_id(), "打开", true, None);
    let quit = MenuItem::with_id(Action::Quit.menu_id(), "退出", true, None);
    menu.append(&show).ok()?;
    menu.append(&PredefinedMenuItem::separator()).ok()?;
    menu.append(&quit).ok()?;

    let svcd = tray_icon::TrayIconBuilder::new()
        .with_id(SVCD_ID)
        .with_menu(Box::new(menu))
        .with_menu_on_left_click(false)
        .with_tooltip("svcd 服务")
        .with_icon(super::icon::tray())
        .build()
        .map_err(|error| {
            eprintln!("svc ui: no system tray: {error}");
        })
        .ok()?;

    let mut icons = HashMap::new();
    for plugin in plugins {
        if let Some((icon, selection, checks)) = build_plugin(plugin, config) {
            icons.insert(
                plugin.id.clone(),
                PluginTray {
                    icon,
                    visible: true,
                    selection,
                    checks,
                    signature: signature(plugin),
                },
            );
        }
    }

    let menu_proxy = proxy.clone();
    MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
        if let Some(action) = Action::from_menu_id(&event.id.0) {
            let _ = menu_proxy.send_event(UserEvent::Menu(action));
        }
    })));
    let events = proxy;
    TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
        let TrayIconEvent::DoubleClick { id, .. } = event else {
            return;
        };
        let key = id.0;
        if key == SVCD_ID {
            let _ = events.send_event(UserEvent::Menu(Action::Show));
        } else if let Some(plugin) = key.strip_prefix(PLUGIN_ID_PREFIX) {
            if !plugin.is_empty() {
                let _ =
                    events.send_event(UserEvent::Menu(Action::PluginDefault(plugin.to_string())));
            }
        }
    }));
    Some(Tray {
        svcd,
        plugins: icons,
        visible: true,
        state_busy: Busy::default(),
        action_busy: Busy::default(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_ids_round_trip() {
        for action in [
            Action::Show,
            Action::Quit,
            Action::PluginItem("meow".into(), 0),
            Action::PluginItem("meow".into(), 12),
        ] {
            assert_eq!(
                Action::from_menu_id(&action.clone().menu_id()),
                Some(action)
            );
        }
        assert_eq!(Action::from_menu_id("unknown"), None);
        assert_eq!(Action::from_menu_id("plugin-menu:"), None);
        assert_eq!(Action::from_menu_id("plugin-menu:meow"), None);
        assert_eq!(Action::from_menu_id("plugin-menu:meow:x"), None);
        assert_eq!(Action::from_menu_id("plugin-menu::0"), None);
    }
}

#[cfg(test)]
mod busy_tests {
    use super::Busy;

    #[test]
    fn a_second_request_is_skipped_while_one_is_in_flight() {
        let mut busy = Busy::default();
        assert!(!busy.pending("meow"));
        busy.begin("meow");
        assert!(busy.pending("meow"));
        busy.end("meow");
        assert!(!busy.pending("meow"));
    }
}
