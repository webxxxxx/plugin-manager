//! Window and webview construction.
//!
//! The main window is the only one with IPC. Plugin windows are deliberately
//! plain webviews: their pages can open links, but cannot create shortcuts,
//! quit the client, or ask the shell to open arbitrary URLs.

use tao::dpi::LogicalSize;
use tao::event_loop::{EventLoopProxy, EventLoopWindowTarget};
use tao::window::{Window, WindowBuilder};
use wry::{NewWindowResponse, PageLoadEvent, WebView, WebViewBuilder};

use super::base::Base;
use super::icon;
use super::ipc::Ipc;
use super::page;
use super::shell::UserEvent;

pub(crate) struct MainWindow {
    pub(crate) window: Window,
    pub(crate) webview: WebView,
}

pub(crate) struct PluginWindow {
    pub(crate) window: Window,
    pub(crate) webview: WebView,
}

pub(crate) fn build_main(
    target: &EventLoopWindowTarget<UserEvent>,
    proxy: &EventLoopProxy<UserEvent>,
    base: &Result<Base, String>,
) -> Result<MainWindow, String> {
    let mut window_builder = WindowBuilder::new()
        .with_title("svcd 服务")
        .with_inner_size(LogicalSize::new(1040.0, 720.0))
        .with_min_inner_size(LogicalSize::new(760.0, 520.0))
        // The shell applies the Windows taskbar identity before the first
        // show; otherwise the button can be grouped under the process icon.
        .with_visible(false);
    if let Some(icon) = icon::window() {
        window_builder = window_builder.with_window_icon(Some(icon));
    }
    let window = window_builder
        .build(target)
        .map_err(|error| format!("cannot create the main window: {error}"))?;
    #[cfg(all(unix, not(target_os = "macos")))]
    super::taskbar::apply_linux(&window, super::taskbar::LINUX_APP_CLASS);
    let ipc = {
        let proxy = proxy.clone();
        move |request: wry::http::Request<String>| {
            if request.body().len() > 64 * 1024 {
                return;
            }
            if let Ok(ipc) = serde_json::from_str::<Ipc>(request.body()) {
                let _ = proxy.send_event(UserEvent::Ipc(ipc));
            }
        }
    };
    let loaded = {
        let proxy = proxy.clone();
        move |event: PageLoadEvent, _url: String| {
            if matches!(event, PageLoadEvent::Finished) {
                let _ = proxy.send_event(UserEvent::PageLoaded);
            }
        }
    };
    let new_window = new_window_handler(proxy.clone());
    let builder = match base {
        Ok(base) => WebViewBuilder::new()
            .with_url(base.page_url())
            .with_ipc_handler(ipc)
            .with_on_page_load_handler(loaded)
            .with_new_window_req_handler(new_window),
        // The shell starts the daemon in the background; the window must be
        // visible before that finishes. A failure here is not an error card:
        // it is the reason the spinner is up.
        Err(error) => WebViewBuilder::new()
            .with_html(page::starting(error))
            .with_ipc_handler(ipc)
            .with_on_page_load_handler(loaded)
            .with_new_window_req_handler(new_window),
    };
    let webview = build_webview(builder, &window)?;
    Ok(MainWindow { window, webview })
}

/// A plugin window has no IPC. It may open links, and every new-window request
/// is routed back to the shell (which loads same-daemon `/plugin-ui/` URLs as
/// windows and sends external URLs to the browser).
pub(crate) fn build_plugin_webview(
    url: &str,
    proxy: EventLoopProxy<UserEvent>,
    window: &Window,
) -> Result<WebView, String> {
    let builder = WebViewBuilder::new()
        .with_url(url)
        .with_new_window_req_handler(new_window_handler(proxy));
    build_webview(builder, window)
}

fn new_window_handler(
    proxy: EventLoopProxy<UserEvent>,
) -> impl Fn(String, wry::NewWindowFeatures) -> NewWindowResponse {
    move |url, _features| {
        let _ = proxy.send_event(UserEvent::NewWindow(url));
        NewWindowResponse::Deny
    }
}

/// Linux wraps the webview in the tao GTK container; Windows/macOS attach it to
/// the native window handle.
pub(crate) fn build_webview(
    builder: WebViewBuilder<'_>,
    window: &Window,
) -> Result<WebView, String> {
    #[cfg(target_os = "linux")]
    {
        use tao::platform::unix::WindowExtUnix;
        use wry::WebViewBuilderExtUnix;
        let vbox = window
            .default_vbox()
            .ok_or("the GTK window has no default vbox")?;
        builder
            .build_gtk(vbox)
            .map_err(|error| format!("cannot create the webview: {error}"))
    }
    #[cfg(not(target_os = "linux"))]
    {
        builder
            .build(window)
            .map_err(|error| format!("cannot create the webview: {error}"))
    }
}
