//! The system tray: show the list, create shortcuts, quit the client.
//!
//! A failed tray is not fatal: the shell keeps the main window visible on close
//! and the tray menu items simply do not exist.

use std::sync::Arc;

use tao::event_loop::EventLoopProxy;
use tray_icon::menu::accelerator::Accelerator;
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};

use super::shell::UserEvent;

pub(crate) fn build(proxy: EventLoopProxy<UserEvent>) -> Option<tray_icon::TrayIcon> {
    let menu = Menu::new();
    let no_accelerator: Option<Accelerator> = None;
    let show = MenuItem::with_id("show", "显示服务列表", true, no_accelerator);
    let shortcuts = MenuItem::with_id(
        "shortcuts",
        "为 UI 插件创建桌面快捷方式",
        true,
        no_accelerator,
    );
    let quit = MenuItem::with_id("quit", "退出（不停止服务）", true, no_accelerator);
    menu.append(&show).ok()?;
    menu.append(&PredefinedMenuItem::separator()).ok()?;
    menu.append(&shortcuts).ok()?;
    menu.append(&PredefinedMenuItem::separator()).ok()?;
    menu.append(&quit).ok()?;
    MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
        let _ = proxy.send_event(UserEvent::Menu(event.id.0.clone()));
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
