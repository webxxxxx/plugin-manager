//! The system tray: show the list, create shortcuts, quit the client.
//!
//! A failed tray is not fatal: the shell keeps the main window visible on close
//! and the tray menu items simply do not exist.

use std::sync::Arc;

use tao::event_loop::EventLoopProxy;
use tray_icon::menu::accelerator::Accelerator;
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};

use super::shell::UserEvent;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Action {
    Show,
    Shortcuts,
    Quit,
}

impl Action {
    fn id(self) -> &'static str {
        match self {
            Action::Show => "show",
            Action::Shortcuts => "shortcuts",
            Action::Quit => "quit",
        }
    }

    fn from_id(id: &str) -> Option<Action> {
        match id {
            "show" => Some(Action::Show),
            "shortcuts" => Some(Action::Shortcuts),
            "quit" => Some(Action::Quit),
            _ => None,
        }
    }
}

pub(crate) fn build(proxy: EventLoopProxy<UserEvent>) -> Option<tray_icon::TrayIcon> {
    let menu = Menu::new();
    let no_accelerator: Option<Accelerator> = None;
    let show = MenuItem::with_id(Action::Show.id(), "显示服务列表", true, no_accelerator);
    let shortcuts = MenuItem::with_id(
        Action::Shortcuts.id(),
        "为 UI 插件创建桌面快捷方式",
        true,
        no_accelerator,
    );
    let quit = MenuItem::with_id(
        Action::Quit.id(),
        "退出（不停止服务）",
        true,
        no_accelerator,
    );
    menu.append(&show).ok()?;
    menu.append(&PredefinedMenuItem::separator()).ok()?;
    menu.append(&shortcuts).ok()?;
    menu.append(&PredefinedMenuItem::separator()).ok()?;
    menu.append(&quit).ok()?;
    MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
        if let Some(action) = Action::from_id(&event.id.0) {
            let _ = proxy.send_event(UserEvent::Menu(action));
        }
    })));
    match tray_icon::TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_tooltip("svcd 服务")
        .with_icon(super::icon::tray())
        .build()
    {
        Ok(tray) => Some(tray),
        Err(error) => {
            eprintln!("svc ui: no system tray: {error}");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_ids_round_trip() {
        for action in [Action::Show, Action::Shortcuts, Action::Quit] {
            assert_eq!(Action::from_id(action.id()), Some(action));
        }
        assert_eq!(Action::from_id("unknown"), None);
    }
}
