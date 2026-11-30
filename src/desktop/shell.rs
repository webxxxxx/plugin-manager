//! The wry/tao shell: main window, plugin windows and the tray icon.
//!
//! One process owns one tray and one window per plugin. The main window is the
//! only webview with IPC enabled; a plugin page can therefore open URLs but
//! cannot create shortcuts or quit the client.
//!
//! Closing a window never touches `svcd`. With a tray present the main window
//! hides; "退出" exits this client only. Without a tray (unsupported desktop,
//! failed indicator) closing the last window exits the client instead of
//! leaving an invisible process behind.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy, EventLoopWindowTarget};
use tao::window::{WindowBuilder, WindowId};

use super::base::Base;
use super::bootstrap;
use super::instance::{self, Request as InstanceRequest};
use super::ipc::{Ipc, IpcPlugin};
use super::native;
use super::page;
use super::paths::ClientPaths;
use super::shortcut::{self, Target};
use super::tray;
use super::watch::Watch;
use super::window::{build_main, build_plugin_webview, MainWindow, PluginWindow};

/// How long `--plugin <id>` may wait for the console page before the fallback
/// page is shown with whatever discovery can report. A WebView that never
/// loads would otherwise leave the user with only a tray icon.
const STARTUP_GRACE: Duration = Duration::from_secs(30);

pub(super) enum UserEvent {
    Menu(tray::Action),
    Ipc(Ipc),
    Instance(InstanceRequest),
    PageLoaded,
    NewWindow(String),
    /// The background daemon start finished (or failed).
    BaseReady(Result<Base, String>),
    /// Plugin ids the control channel no longer reports as running.
    InactivePlugins(Vec<String>),
}

struct Shell {
    config: crate::platform::config::Config,
    client: ClientPaths,
    base: Result<Base, String>,
    booting: bool,
    boot_started: bool,
    daemon_page: bool,
    page_ready: bool,
    pending_plugin: Option<String>,
    shortcut_pending: bool,
    deadline: Option<Instant>,
    main: Option<MainWindow>,
    main_visible: bool,
    /// `--plugin <id>` starts with the list visible (so a LAN login modal is
    /// reachable); the list hides once the plugin window opens.
    auto_hide_main: bool,
    plugins: HashMap<String, PluginWindow>,
    window_plugins: HashMap<WindowId, String>,
    tray: Option<tray_icon::TrayIcon>,
    proxy: EventLoopProxy<UserEvent>,
    instance: Option<instance::Guard>,
    watch: Option<Watch>,
}

pub(crate) fn run(
    base: Result<Base, String>,
    config: crate::platform::config::Config,
    client: ClientPaths,
    plugin: Option<String>,
) -> i32 {
    native::hide_console_if_own();
    let request = match &plugin {
        Some(id) => InstanceRequest::Open(id.clone()),
        None => InstanceRequest::Show,
    };
    let lock = match instance::claim(&request, &client.state_dir) {
        instance::Claim::Forwarded => return super::EXIT_OK,
        instance::Claim::Busy(message) => {
            eprintln!("svc ui: {message}");
            return super::EXIT_FAILURE;
        }
        instance::Claim::Owner(lock) => lock,
    };

    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();
    let instance = match instance::start(lock, &client.state_dir, {
        let proxy = proxy.clone();
        move |request| {
            let _ = proxy.send_event(UserEvent::Instance(request));
        }
    }) {
        Ok(instance) => instance,
        Err(error) => {
            // Running without the lock would let the next launch become a
            // second owner; fail closed instead.
            eprintln!("svc ui: cannot start the client instance: {error}");
            return super::EXIT_FAILURE;
        }
    };
    let tray = tray::build(proxy.clone());
    let started_with_plugin = plugin.is_some();
    let booting = base.is_err();
    // Keep the list visible until the plugin window actually opens: in LAN
    // mode its login modal lives in this window, and a hidden modal is
    // unreachable.
    let main = match build_main(&event_loop, &proxy, &base, true) {
        Ok(main) => main,
        Err(error) => {
            eprintln!("svc ui: {error}");
            return super::EXIT_FAILURE;
        }
    };
    // A failed discovery is not a deadline problem: the background start owns
    // the window until it reports back.
    let deadline = if started_with_plugin && !booting {
        Some(Instant::now() + STARTUP_GRACE)
    } else {
        None
    };
    let mut shell = Shell {
        config,
        client,
        base,
        booting,
        boot_started: false,
        daemon_page: !booting,
        page_ready: false,
        pending_plugin: plugin,
        shortcut_pending: false,
        deadline,
        main: Some(main),
        main_visible: true,
        auto_hide_main: started_with_plugin,
        plugins: HashMap::new(),
        window_plugins: HashMap::new(),
        tray,
        proxy,
        instance: Some(instance),
        watch: None,
    };
    if booting {
        shell.begin_boot();
    }

    event_loop.run(move |event, target, control_flow| {
        *control_flow = ControlFlow::Wait;
        if shell.expired() {
            shell.on_deadline();
        }
        match event {
            Event::WindowEvent {
                window_id,
                event: WindowEvent::CloseRequested,
                ..
            } => {
                if shell.main.as_ref().map(|main| main.window.id()) == Some(window_id) {
                    if !shell.close_main() {
                        shell.cleanup();
                        *control_flow = ControlFlow::Exit;
                    }
                } else if shell.remove_plugin_window(window_id)
                    && should_exit(
                        shell.tray.is_some(),
                        shell.plugins.len(),
                        shell.main_visible,
                    )
                {
                    shell.cleanup();
                    *control_flow = ControlFlow::Exit;
                }
            }
            Event::UserEvent(UserEvent::Menu(action)) => match action {
                tray::Action::Quit => {
                    shell.cleanup();
                    *control_flow = ControlFlow::Exit;
                    return;
                }
                tray::Action::Show => shell.show_main(),
                tray::Action::Shortcuts => {
                    shell.show_main();
                    if shell.page_ready && shell.daemon_page {
                        shell.evaluate_main("window.svcdShortcutAll()");
                    } else {
                        shell.shortcut_pending = true;
                    }
                }
            },
            Event::UserEvent(UserEvent::Ipc(ipc)) => shell.ipc(ipc, target),
            Event::UserEvent(UserEvent::Instance(request)) => match request {
                InstanceRequest::Show => shell.show_main(),
                InstanceRequest::Open(id) => shell.open_from_page(&id),
            },
            Event::UserEvent(UserEvent::PageLoaded) => shell.page_loaded(),
            Event::UserEvent(UserEvent::NewWindow(url)) => shell.new_window(&url, target),
            Event::UserEvent(UserEvent::BaseReady(result)) => shell.base_ready(result),
            Event::UserEvent(UserEvent::InactivePlugins(ids)) => shell.inactive_plugins(&ids),
            Event::LoopDestroyed => {
                shell.cleanup();
                return;
            }
            _ => {}
        }
        if !matches!(*control_flow, ControlFlow::Exit) {
            *control_flow = shell.wait_plan();
        }
    })
}

impl Shell {
    fn expired(&self) -> bool {
        self.deadline
            .map(|deadline| Instant::now() >= deadline)
            .unwrap_or(false)
    }

    fn wait_plan(&self) -> ControlFlow {
        match self.deadline {
            Some(deadline) => ControlFlow::WaitUntil(deadline),
            None => ControlFlow::Wait,
        }
    }

    /// Start `svcd` without blocking the event loop. The worker sends exactly
    /// one `BaseReady`; the window stays on the embedded loading page until it
    /// arrives.
    fn begin_boot(&mut self) {
        if self.boot_started {
            return;
        }
        self.booting = true;
        self.boot_started = true;
        let config = self.config.clone();
        let proxy = self.proxy.clone();
        std::thread::spawn(move || {
            let result = bootstrap::start_and_wait(&config);
            if let Err(error) = &result {
                eprintln!("svc ui: cannot start svcd: {error}");
            }
            let _ = proxy.send_event(UserEvent::BaseReady(result));
        });
    }

    fn base_ready(&mut self, result: Result<Base, String>) {
        self.booting = false;
        self.boot_started = false;
        match result {
            Ok(base) => {
                self.base = Ok(base);
                self.daemon_page = true;
                self.page_ready = false;
                self.navigate(&base.page_url());
                if self.pending_plugin.is_some() {
                    self.deadline = Some(Instant::now() + STARTUP_GRACE);
                }
            }
            Err(error) => {
                self.base = Err(error.clone());
                self.daemon_page = false;
                self.page_ready = true;
                let html = page::unreachable(&error, None);
                self.load_html(&html);
                self.show_main();
            }
        }
    }

    fn navigate(&mut self, url: &str) {
        if let Some(main) = &self.main {
            if let Err(error) = main.webview.load_url(url) {
                eprintln!("svc ui: cannot load {url}: {error}");
            }
        }
    }

    fn load_html(&mut self, html: &str) {
        if let Some(main) = &self.main {
            if let Err(error) = main.webview.load_html(html) {
                eprintln!("svc ui: cannot show the fallback page: {error}");
            }
        }
    }

    fn on_deadline(&mut self) {
        self.deadline = None;
        if self.page_ready || self.booting {
            return;
        }
        // A main window whose page never loaded is a dead end: replace the
        // blank view with the retry page and show it.
        if let Some(main) = &self.main {
            let attempted = self.base.as_ref().ok().map(|base| base.page_url());
            let html = page::unreachable("桌面页面在 30 秒内没有加载完成", attempted.as_deref());
            if let Err(error) = main.webview.load_html(&html) {
                eprintln!("svc ui: cannot show the fallback page: {error}");
            }
        }
        self.daemon_page = false;
        self.show_main();
    }

    fn cleanup(&mut self) {
        self.watch = None;
        if let Some(mut instance) = self.instance.take() {
            instance.cleanup();
        }
    }

    fn show_main(&mut self) {
        if let Some(main) = &self.main {
            main.window.set_visible(true);
            main.window.set_focus();
            self.main_visible = true;
        }
    }

    /// Closing the list window keeps the client alive while a tray or another
    /// plugin window can still bring it back. Without either, it is the last
    /// window and the client exits.
    fn close_main(&mut self) -> bool {
        if self.tray.is_some() || !self.plugins.is_empty() {
            if let Some(main) = &self.main {
                main.window.set_visible(false);
            }
            self.main_visible = false;
            true
        } else {
            false
        }
    }

    fn remove_plugin_window(&mut self, window_id: WindowId) -> bool {
        let Some(id) = self.window_plugins.remove(&window_id) else {
            return false;
        };
        self.plugins.remove(&id);
        true
    }

    fn page_loaded(&mut self) {
        self.page_ready = true;
        self.deadline = None;
        if !self.daemon_page {
            // The loading page finished; the console has not. Keep the
            // pending plugin (if any) until `BaseReady` loads the real page.
            if !self.booting {
                self.show_main();
            }
            return;
        }
        if let Some(id) = self.pending_plugin.take() {
            self.open_from_page(&id);
        }
        if self.shortcut_pending {
            self.shortcut_pending = false;
            self.evaluate_main("window.svcdShortcutAll()");
        }
    }

    fn open_from_page(&mut self, id: &str) {
        if self.page_ready && self.daemon_page {
            let id = js_string(id);
            self.evaluate_main(&format!("window.svcdOpenPlugin({id})"));
        } else {
            self.pending_plugin = Some(id.to_string());
            self.deadline
                .get_or_insert_with(|| Instant::now() + STARTUP_GRACE);
        }
    }

    fn ipc(&mut self, ipc: Ipc, target: &EventLoopWindowTarget<UserEvent>) {
        match ipc {
            Ipc::Retry => self.retry(),
            Ipc::Open { id, url, title } => self.open_ipc(&id, &url, title.as_deref(), target),
            Ipc::Shortcut { id, name } => self.shortcut_one(&id, name.as_deref()),
            Ipc::Shortcuts { plugins } => self.shortcuts_many(&plugins),
        }
    }

    fn open_ipc(
        &mut self,
        id: &str,
        url: &str,
        title: Option<&str>,
        target: &EventLoopWindowTarget<UserEvent>,
    ) {
        if !crate::kernel::registry::valid_id(id) || !valid_plugin_url(url) {
            self.open_result(false, "插件窗口地址无效");
            return;
        }
        let Ok(base) = &self.base else {
            self.open_result(false, "svcd 不可达");
            return;
        };
        self.pending_plugin = None;
        self.deadline = None;
        match self.open_plugin(target, Target::new(id, title), &base.url(url)) {
            Ok(()) => self.open_result(true, ""),
            Err(error) => self.open_result(false, &error),
        }
    }

    fn open_result(&mut self, ok: bool, message: &str) {
        let ok = if ok { "true" } else { "false" };
        let message = js_string(message);
        self.evaluate_main(&format!("window.svcdOpenResult({ok}, {message})"));
    }

    fn open_plugin(
        &mut self,
        target: &EventLoopWindowTarget<UserEvent>,
        target_id: Target,
        url: &str,
    ) -> Result<(), String> {
        if let Some(existing) = self.plugins.get(&target_id.id) {
            existing.window.set_visible(true);
            existing.window.set_focus();
            existing
                .webview
                .load_url(url)
                .map_err(|error| format!("cannot reload plugin page: {error}"))?;
            self.hide_main_after_plugin();
            return Ok(());
        }
        let window = WindowBuilder::new()
            .with_title(&target_id.name)
            .with_inner_size(LogicalSize::new(1120.0, 760.0))
            .with_min_inner_size(LogicalSize::new(720.0, 480.0))
            .build(target)
            .map_err(|error| format!("cannot create plugin window: {error}"))?;
        let webview = build_plugin_webview(url, self.proxy.clone(), &window)?;
        let window_id = window.id();
        self.window_plugins.insert(window_id, target_id.id.clone());
        self.plugins
            .insert(target_id.id.clone(), PluginWindow { window, webview });
        self.ensure_watch();
        self.hide_main_after_plugin();
        Ok(())
    }

    /// One state watcher serves every open plugin window.
    fn ensure_watch(&mut self) {
        if self.watch.is_some() {
            return;
        }
        let control = self.config.paths.control_dir().to_path_buf();
        self.watch = Some(Watch::start(self.proxy.clone(), control));
    }

    fn inactive_plugins(&mut self, ids: &[String]) {
        if ids.is_empty() {
            return;
        }
        let closing: Vec<String> = self
            .plugins
            .keys()
            .filter(|id| ids.iter().any(|inactive| inactive == *id))
            .cloned()
            .collect();
        for id in closing {
            self.close_plugin(&id);
        }
    }

    fn close_plugin(&mut self, id: &str) {
        if let Some(window) = self.plugins.remove(id) {
            self.window_plugins.remove(&window.window.id());
            // Dropping the tao window closes it; the WebView goes with it.
        }
    }

    fn hide_main_after_plugin(&mut self) {
        if !self.auto_hide_main {
            return;
        }
        self.auto_hide_main = false;
        if self.tray.is_none() {
            return;
        }
        if let Some(main) = &self.main {
            main.window.set_visible(false);
        }
        self.main_visible = false;
    }

    fn new_window(&mut self, url: &str, target: &EventLoopWindowTarget<UserEvent>) {
        if let Ok(base) = &self.base {
            let prefix = format!("http://{}/plugin-ui/", base.addr);
            if let Some(rest) = url.strip_prefix(&prefix) {
                let id = rest.split('/').next().unwrap_or_default();
                if crate::kernel::registry::valid_id(id) {
                    if let Err(error) = self.open_plugin(target, Target::new(id, None), url) {
                        self.toast(&format!("无法打开插件窗口：{error}"));
                    }
                    return;
                }
            }
        }
        if !(url.starts_with("http://") || url.starts_with("https://")) {
            return;
        }
        if let Err(error) = native::system_open(url) {
            self.toast(&format!("无法打开链接：{error}"));
        }
    }

    fn shortcut_one(&mut self, id: &str, name: Option<&str>) {
        if !crate::kernel::registry::valid_id(id) {
            self.toast("插件 id 无效");
            return;
        }
        let target = Target::new(id, name);
        match shortcut::create(&target, &self.client) {
            Ok(path) => self.shortcut_result(true, &format!("已创建 {}", path.display())),
            Err(error) => self.shortcut_result(false, &error),
        }
    }

    fn shortcuts_many(&mut self, plugins: &[IpcPlugin]) {
        if plugins.is_empty() {
            self.shortcut_result(false, "没有带 UI 的插件");
            return;
        }
        let mut created = 0;
        let mut failures = Vec::new();
        for plugin in plugins {
            if !crate::kernel::registry::valid_id(&plugin.id) {
                failures.push(plugin.id.clone());
                continue;
            }
            let target = Target::new(plugin.id.clone(), plugin.name.as_deref());
            match shortcut::create(&target, &self.client) {
                Ok(_) => created += 1,
                Err(error) => {
                    eprintln!("svc ui: shortcut {}: {error}", plugin.id);
                    failures.push(plugin.id.clone());
                }
            }
        }
        if failures.is_empty() {
            self.shortcut_result(true, &format!("已创建 {created} 个快捷方式"));
        } else {
            self.shortcut_result(
                false,
                &format!(
                    "已创建 {created} 个，{} 个失败：{}",
                    failures.len(),
                    failures.join(", ")
                ),
            );
        }
    }

    fn shortcut_result(&mut self, ok: bool, message: &str) {
        let ok = if ok { "true" } else { "false" };
        let message = js_string(message);
        self.evaluate_main(&format!("window.svcdShortcutResult({ok}, {message})"));
    }

    fn toast(&mut self, message: &str) {
        let message = js_string(message);
        self.evaluate_main(&format!("window.svcdToast({message})"));
    }

    fn evaluate_main(&mut self, script: &str) {
        if let Some(main) = &self.main {
            if let Err(error) = main.webview.evaluate_script(script) {
                eprintln!("svc ui: evaluate_script failed: {error}");
            }
        }
    }

    fn retry(&mut self) {
        if self.booting {
            return;
        }
        match Base::discover(&self.config) {
            Ok(base) => {
                self.base = Ok(base);
                self.daemon_page = true;
                self.page_ready = false;
                self.navigate(&base.page_url());
            }
            Err(error) => {
                self.base = Err(error.clone());
                self.daemon_page = false;
                self.page_ready = false;
                self.load_html(&page::starting(&error));
                self.begin_boot();
            }
        }
    }
}

/// Without a tray, the client exits only when no window (list or plugin) can
/// bring it back. A visible list window keeps the process alive while plugin
/// windows close; a hidden list window does not.
fn should_exit(tray_present: bool, plugin_windows: usize, main_visible: bool) -> bool {
    !tray_present && plugin_windows == 0 && !main_visible
}

/// The page may only ask the shell to load a same-daemon plugin UI URL; it may
/// not hand it a scheme, a host, or `..`.
fn valid_plugin_url(url: &str) -> bool {
    url.starts_with("/plugin-ui/") && !url.contains("..") && !url.contains("://")
}

fn js_string(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "\"\"".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_ipc_open_must_stay_on_the_plugin_ui_path() {
        assert!(valid_plugin_url("/plugin-ui/demo/token/"));
        assert!(!valid_plugin_url("https://example.com/"));
        assert!(!valid_plugin_url("/plugin-ui/../etc/passwd"));
        assert!(!valid_plugin_url("//evil/plugin-ui/demo/"));
    }

    #[test]
    fn js_strings_are_escaped() {
        assert_eq!(js_string("a\nb\"c"), "\"a\\nb\\\"c\"");
    }

    #[test]
    fn without_a_tray_only_the_last_window_exits_the_client() {
        assert!(!should_exit(false, 1, false), "plugin window still open");
        assert!(!should_exit(false, 0, true), "list window still open");
        assert!(should_exit(false, 0, false), "no window left");
        assert!(!should_exit(true, 0, false), "tray keeps the client");
    }
}
