//! System tray icons: svcd plus one icon per plugin with a tray menu.
//!
//! Right-click opens the menu. Double-click is the default action: for svcd it
//! shows the console; for a plugin it runs `manifest.tray.default`, or
//! `svc ui --plugin <id>` when the manifest omits it.

use std::collections::HashMap;
use std::sync::Arc;

use tao::event_loop::EventLoopProxy;
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{TrayIcon, TrayIconEvent};

use super::plugins::TrayPlugin;
use super::shell::UserEvent;
use crate::platform::config::Config;

const SVCD_ID: &str = "svcd";
const PLUGIN_ID_PREFIX: &str = "plugin:";
const PLUGIN_MENU_PREFIX: &str = "plugin-menu:";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Action {
    Show,
    Quit,
    /// A right-click menu item for a plugin.
    PluginMenu(String),
    /// A plugin tray icon double-click.
    PluginDefault(String),
}

impl Action {
    fn menu_id(self) -> String {
        match self {
            Action::Show => "show".into(),
            Action::Quit => "quit".into(),
            Action::PluginMenu(id) => format!("{PLUGIN_MENU_PREFIX}{id}"),
            Action::PluginDefault(_) => String::new(),
        }
    }

    fn from_menu_id(id: &str) -> Option<Action> {
        match id {
            "show" => Some(Action::Show),
            "quit" => Some(Action::Quit),
            _ => id
                .strip_prefix(PLUGIN_MENU_PREFIX)
                .filter(|plugin| !plugin.is_empty())
                .map(|plugin| Action::PluginMenu(plugin.to_string())),
        }
    }
}

struct PluginTray {
    icon: TrayIcon,
    visible: bool,
}

pub(crate) struct Tray {
    svcd: TrayIcon,
    plugins: HashMap<String, PluginTray>,
    visible: bool,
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
            if plugin.visible && plugin.icon.set_visible(false).is_ok() {
                plugin.visible = false;
            }
        }
    }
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
        let Some(icon) =
            super::assets::tray_icon(config, &plugin.id).or_else(super::icon::plugin_tray)
        else {
            continue;
        };
        let menu = Menu::new();
        let item = MenuItem::with_id(
            Action::PluginMenu(plugin.id.clone()).menu_id(),
            &plugin.name,
            true,
            None,
        );
        if menu.append(&item).is_err() {
            continue;
        }
        match tray_icon::TrayIconBuilder::new()
            .with_id(format!("{PLUGIN_ID_PREFIX}{}", plugin.id))
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false)
            .with_tooltip(&plugin.name)
            .with_icon(icon)
            .build()
        {
            Ok(icon) => {
                icons.insert(
                    plugin.id.clone(),
                    PluginTray {
                        icon,
                        visible: true,
                    },
                );
            }
            Err(error) => eprintln!("svc ui: no tray icon for {}: {error}", plugin.id),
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
            Action::PluginMenu("meow".into()),
        ] {
            assert_eq!(
                Action::from_menu_id(&action.clone().menu_id()),
                Some(action)
            );
        }
        assert_eq!(Action::from_menu_id("unknown"), None);
        assert_eq!(Action::from_menu_id("plugin-menu:"), None);
    }
}
