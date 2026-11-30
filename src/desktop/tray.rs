//! The system tray: open the console, one item per plugin, quit the client.
//!
//! The two svcd items are fixed. Plugin items come from `manifest.tray`; the
//! label is display text and the command is run by [`super::traycmd`]. An item
//! can be hidden after a plugin window closes (close action 2) and shown again
//! when that window is reopened.
//!
//! A failed tray is not fatal: the shell keeps the main window visible on close
//! and the menu items simply do not exist.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use tao::event_loop::EventLoopProxy;
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::TrayIcon;

use super::plugins::TrayPlugin;
use super::shell::UserEvent;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Action {
    Show,
    Quit,
    Plugin(String),
}

impl Action {
    fn id(self) -> String {
        match self {
            Action::Show => "show".into(),
            Action::Quit => "quit".into(),
            Action::Plugin(id) => format!("plugin:{id}"),
        }
    }

    fn from_id(id: &str) -> Option<Action> {
        match id {
            "show" => Some(Action::Show),
            "quit" => Some(Action::Quit),
            _ => id
                .strip_prefix("plugin:")
                .filter(|plugin| !plugin.is_empty())
                .map(|plugin| Action::Plugin(plugin.to_string())),
        }
    }
}

pub(crate) struct Tray {
    icon: TrayIcon,
    menu: Menu,
    items: HashMap<String, MenuItem>,
    shown_plugins: HashSet<String>,
    visible: bool,
}

impl Tray {
    pub(crate) fn is_visible(&self) -> bool {
        self.visible
    }

    pub(crate) fn set_visible(&mut self, visible: bool) {
        if self.visible == visible {
            return;
        }
        if let Err(error) = self.icon.set_visible(visible) {
            eprintln!("svc ui: cannot change tray visibility: {error}");
            return;
        }
        self.visible = visible;
    }

    pub(crate) fn show_plugin(&mut self, id: &str) {
        if self.shown_plugins.contains(id) {
            return;
        }
        if let Some(item) = self.items.get(id) {
            if self.menu.append(item).is_ok() {
                self.shown_plugins.insert(id.to_string());
            }
        }
    }

    pub(crate) fn hide_plugin(&mut self, id: &str) {
        if !self.shown_plugins.remove(id) {
            return;
        }
        if let Some(item) = self.items.get(id) {
            let _ = self.menu.remove(item);
        }
    }
}

pub(crate) fn build(proxy: EventLoopProxy<UserEvent>, plugins: &[TrayPlugin]) -> Option<Tray> {
    let menu = Menu::new();
    let show = MenuItem::with_id(Action::Show.id(), "打开", true, None);
    let quit = MenuItem::with_id(Action::Quit.id(), "退出", true, None);
    menu.append(&show).ok()?;
    menu.append(&PredefinedMenuItem::separator()).ok()?;

    let mut items = HashMap::new();
    for plugin in plugins {
        let item = MenuItem::with_id(
            Action::Plugin(plugin.id.clone()).id(),
            &plugin.name,
            true,
            None,
        );
        menu.append(&item).ok()?;
        items.insert(plugin.id.clone(), item);
    }
    if !plugins.is_empty() {
        menu.append(&PredefinedMenuItem::separator()).ok()?;
    }
    menu.append(&quit).ok()?;

    MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
        if let Some(action) = Action::from_id(&event.id.0) {
            let _ = proxy.send_event(UserEvent::Menu(action));
        }
    })));
    let shown_plugins: HashSet<String> = items.keys().cloned().collect();
    let icon = tray_icon::TrayIconBuilder::new()
        .with_menu(Box::new(menu.clone()))
        .with_tooltip("svcd 服务")
        .with_icon(super::icon::tray())
        .build()
        .map_err(|error| {
            eprintln!("svc ui: no system tray: {error}");
        })
        .ok()?;
    Some(Tray {
        icon,
        menu,
        items,
        shown_plugins,
        visible: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_ids_round_trip() {
        for action in [Action::Show, Action::Quit, Action::Plugin("meow".into())] {
            assert_eq!(Action::from_id(&action.clone().id()), Some(action));
        }
        assert_eq!(Action::from_id("unknown"), None);
        assert_eq!(Action::from_id("plugin:"), None);
    }
}
