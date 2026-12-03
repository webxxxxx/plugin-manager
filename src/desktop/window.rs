//! Window and webview construction.
//!
//! The main window is the only one with IPC. Plugin windows are deliberately
//! plain webviews: their pages can open links, but cannot create shortcuts,
//! quit the client, or ask the shell to open arbitrary URLs.

use tao::dpi::LogicalSize;
use tao::event_loop::{EventLoopProxy, EventLoopWindowTarget};
use tao::window::{Window, WindowBuilder};
use wry::{NewWindowResponse, PageLoadEvent, WebView, WebViewBuilder};

use super::base::{Base, Unavailable};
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

impl PluginWindow {
    /// Take the window off the screen, then tear it down.
    ///
    /// `tao`'s `Window::drop` only posts its destroy message: the native window
    /// stays on screen until the event loop comes back to that message, while
    /// `wry`'s `WebView::drop` tears the page down immediately. Dropping the
    /// window as-is therefore leaves an empty frame behind for as long as the
    /// close path keeps the loop busy, and the plugin stop request on that path
    /// may take seconds. Hiding first runs inline on the event loop thread, so
    /// the frame and its page leave the screen in the same frame; the posted
    /// destroy still finishes the job (#496).
    pub(crate) fn close(self) {
        self.window.set_visible(false);
        drop(self);
    }
}

pub(crate) fn build_main(
    target: &EventLoopWindowTarget<UserEvent>,
    proxy: &EventLoopProxy<UserEvent>,
    base: &Result<Base, Unavailable>,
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
        // visible before that finishes. Nothing listening is the state this
        // card exists for, so only a failure waiting cannot fix is shown.
        Err(unavailable) => WebViewBuilder::new()
            .with_html(page::starting(unavailable.starting_detail()))
            .with_ipc_handler(ipc)
            .with_on_page_load_handler(loaded)
            .with_new_window_req_handler(new_window),
    };
    // The console is an application window, not a browsing surface: the
    // WebView2 menu (back, refresh, save as) over a plugin row is noise. This
    // is the shell's setting, so the browser console keeps its menu, and
    // plugin windows keep theirs because a plugin page may rely on one (#476).
    #[cfg(windows)]
    let webview = {
        use wry::WebViewBuilderExtWindows;
        build_webview(builder.with_default_context_menus(false), &window)?
    };
    #[cfg(not(windows))]
    let webview = build_webview(builder, &window)?;
    Ok(MainWindow { window, webview })
}

/// A plugin window has no command IPC, but it may ask for one thing: after the
/// page changes a state the tray mirrors, it posts `{"type":"tray.state"}` and
/// the shell refreshes that plugin's tray immediately (#453). Everything else
/// is ignored, like links are routed to the browser.
pub(crate) fn build_plugin_webview(
    url: &str,
    id: &str,
    proxy: EventLoopProxy<UserEvent>,
    window: &Window,
) -> Result<WebView, String> {
    let ipc = {
        let proxy = proxy.clone();
        let id = id.to_string();
        move |request: wry::http::Request<String>| {
            if request.body().len() > 4 * 1024 || !wants_tray_refresh(request.body()) {
                return;
            }
            let _ = proxy.send_event(UserEvent::TrayRefresh(id.clone()));
        }
    };
    let builder = WebViewBuilder::new()
        .with_url(url)
        .with_ipc_handler(ipc)
        .with_new_window_req_handler(new_window_handler(proxy));
    build_webview(builder, window)
}

/// The one message a plugin page may send to the shell (#453).
fn wants_tray_refresh(body: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|value| {
            value
                .get("type")
                .and_then(|kind| kind.as_str())
                .map(str::to_string)
        })
        .is_some_and(|kind| kind == "tray.state")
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

#[cfg(test)]
mod tests {
    #[test]
    fn only_the_tray_refresh_message_is_accepted_from_a_plugin_page() {
        assert!(super::wants_tray_refresh(r#"{"type":"tray.state"}"#));
        assert!(!super::wants_tray_refresh(r#"{"type":"other"}"#));
        assert!(!super::wants_tray_refresh(r#"{"type":3}"#));
        assert!(!super::wants_tray_refresh("not json"));
        assert!(!super::wants_tray_refresh(""));
    }
}
