//! The wry/tao shell: main window, plugin windows and the tray icon.
//!
//! One process owns the svcd tray plus one tray icon per plugin with a tray
//! menu, and one window per plugin. The main window is the only webview with
//! IPC enabled; a plugin page can therefore open URLs but cannot create
//! shortcuts or quit the client. `svc ui --plugin <id>` keeps both the main
//! window and the svcd tray hidden until the plugin window opens.
//!
//! Closing a window never touches `svcd`. With a tray present the main window
//! hides; "退出" exits this client only. Without a tray (unsupported desktop,
//! failed indicator) closing the last window exits the client instead of
//! leaving an invisible process behind.

use std::collections::{BTreeSet, HashMap};
use std::time::{Duration, Instant};

use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy, EventLoopWindowTarget};
use tao::window::{WindowBuilder, WindowId};

use super::base::{Base, Unavailable};
use super::foreground;
use super::instance::{self, Request as InstanceRequest};
use super::ipc::{Ipc, IpcPlugin};
use super::native;
use super::page;
use super::paths::ClientPaths;
use super::plugin_open::{self, Open as PluginOpen};
use super::plugins::{self, TrayPlugin};
use super::shortcut::{self, Target};
use super::status::{self, Report};
use super::tray;
use super::watch::Watch;
use super::window::{build_main, build_plugin_webview, InitialPage, MainWindow, PluginWindow};
use crate::platform::settings::CloseAction;

mod boot;
mod close;
mod event;

use self::close::should_exit;

/// How long `--plugin <id>` may wait for the console page before the fallback
/// page is shown with whatever discovery can report. A WebView that never
/// loads would otherwise leave the user with only a tray icon.
const STARTUP_GRACE: Duration = Duration::from_secs(30);

pub(super) use event::UserEvent;

struct Shell {
    config: crate::platform::config::Config,
    client: ClientPaths,
    base: Result<Base, String>,
    booting: bool,
    boot_started: bool,
    daemon_page: bool,
    page_ready: bool,
    /// The main webview has been navigated to the console. A `--plugin` launch
    /// starts blank, and a cold start begins on the loading card, so the console
    /// is loaded on first demand or as soon as the daemon is up (#506).
    console_loaded: bool,
    /// Plugin ids whose direct resolution is running on a worker thread.
    resolving: BTreeSet<String>,
    pending_plugin: Option<String>,
    /// `--plugin` has not produced its window yet; readiness is reported when
    /// that window opens, not when the list page loads.
    waiting_for_plugin: bool,
    deadline: Option<Instant>,
    main: Option<MainWindow>,
    main_visible: bool,
    /// The main window is (or was asked to be) on screen, so it needs the
    /// console page even when the launch itself only wanted a plugin window.
    wants_main: bool,
    /// `--plugin <id>` starts with the main window hidden and only opens it
    /// when the plugin path fails or a second `svc ui` asks for it.
    auto_hide_main: bool,
    plugins: HashMap<String, PluginWindow>,
    window_plugins: HashMap<WindowId, String>,
    tray: Option<tray::Tray>,
    tray_plugins: Vec<TrayPlugin>,
    close_action: CloseAction,
    proxy: EventLoopProxy<UserEvent>,
    instance: Option<instance::Guard>,
    watch: Option<Watch>,
    status: Option<status::Channel>,
}

pub(crate) fn run(
    base: Result<Base, Unavailable>,
    config: crate::platform::config::Config,
    client: ClientPaths,
    plugin: Option<String>,
    status: Option<status::Channel>,
) -> i32 {
    native::hide_console_if_own();
    let request = match &plugin {
        Some(id) => InstanceRequest::Open(id.clone()),
        None => InstanceRequest::Show,
    };
    let lock = match instance::claim(&request, &client.state_dir) {
        instance::Claim::Forwarded => {
            report_status(&status, Report::Forwarded);
            return super::EXIT_OK;
        }
        instance::Claim::Busy(message) => {
            report_status(
                &status,
                Report::Error {
                    message: message.clone(),
                },
            );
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
            report_status(
                &status,
                Report::Error {
                    message: format!("cannot start the client instance: {error}"),
                },
            );
            eprintln!("svc ui: cannot start the client instance: {error}");
            return super::EXIT_FAILURE;
        }
    };
    let close_action = config.settings.close_action.unwrap_or(CloseAction::Tray);
    let tray_plugins = plugins::startup_plugins(&config, plugin.as_deref());
    let mut tray = tray::build(proxy.clone(), &tray_plugins, &config);
    let started_with_plugin = plugin.is_some();
    if started_with_plugin {
        // The svcd icon belongs to `svc ui`; a plugin launch only exposes the
        // plugin's own tray icons (if any).
        if let Some(tray) = &mut tray {
            tray.set_visible(false);
        }
    }
    let booting = base.is_err();
    if booting {
        // Start the daemon before the first WebView exists. A cold WebView
        // creation is the slower half, so the daemon is already up by the time
        // the shell can use it (#505).
        boot::spawn_boot(&config, proxy.clone());
    }
    let main_visible = !started_with_plugin;
    // A plugin launch opens its own window; the console would only make that
    // window wait for a page nobody sees (#506).
    let initial = if started_with_plugin {
        InitialPage::Blank
    } else {
        InitialPage::Console
    };
    let main = match build_main(&event_loop, &proxy, &base, initial) {
        Ok(main) => main,
        Err(error) => {
            report_status(
                &status,
                Report::Error {
                    message: error.clone(),
                },
            );
            eprintln!("svc ui: {error}");
            return super::EXIT_FAILURE;
        }
    };
    // Past the window the shell only needs the text: the card above already
    // decided what a launch may present (#502).
    let base = base.map_err(|unavailable| unavailable.to_string());
    #[cfg(windows)]
    {
        let program = super::relaunch::svc_entry().ok();
        let icon = super::assets::app_shortcut(&client.state_dir);
        super::taskbar::apply_main(
            &main.window,
            "svcd 服务",
            program.as_deref(),
            icon.as_deref(),
        );
    }
    if main_visible {
        main.window.set_visible(true);
    }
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
        boot_started: booting,
        daemon_page: !booting,
        page_ready: false,
        console_loaded: !booting && !started_with_plugin,
        resolving: BTreeSet::new(),
        pending_plugin: plugin,
        waiting_for_plugin: started_with_plugin,
        deadline,
        main: Some(main),
        main_visible,
        wants_main: main_visible,
        auto_hide_main: started_with_plugin,
        plugins: HashMap::new(),
        window_plugins: HashMap::new(),
        tray,
        tray_plugins,
        close_action,
        proxy,
        instance: Some(instance),
        watch: None,
        status,
    };
    // With a daemon already up, a `--plugin` launch resolves now; while it boots
    // the id waits for `BaseReady` (#506).
    shell.open_pending();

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
                } else if let Some(id) = shell.remove_plugin_window(window_id) {
                    shell.closed_plugin(&id);
                    if should_exit(
                        shell.tray_any_visible(),
                        shell.plugins.len(),
                        shell.main_visible,
                    ) {
                        shell.stop_daemon_on_exit();
                        shell.cleanup();
                        *control_flow = ControlFlow::Exit;
                    }
                }
            }
            Event::UserEvent(UserEvent::Menu(action)) => match action {
                tray::Action::Quit => {
                    if !shell.quit_svcd() {
                        shell.cleanup();
                        *control_flow = ControlFlow::Exit;
                    }
                }
                tray::Action::Show => shell.bring_main_to_front(),
                tray::Action::PluginItem(id, index) => shell.run_tray_item(&id, index),
                tray::Action::PluginDefault(id) => shell.run_tray_default(&id),
            },
            Event::UserEvent(UserEvent::Ipc(ipc)) => shell.ipc(ipc, target),
            Event::UserEvent(UserEvent::Instance(request)) => match request {
                InstanceRequest::Show => shell.bring_main_to_front(),
                InstanceRequest::Open(id) => shell.open_by_id(&id),
            },
            Event::UserEvent(UserEvent::PageLoaded(url)) => shell.page_loaded(&url),
            Event::UserEvent(UserEvent::NewWindow(url)) => shell.new_window(&url, target),
            Event::UserEvent(UserEvent::BaseReady(result)) => shell.base_ready(result),
            Event::UserEvent(UserEvent::PluginReady { id, result }) => {
                shell.plugin_ready(&id, result, target)
            }
            Event::UserEvent(UserEvent::InactivePlugins(ids)) => shell.inactive_plugins(&ids),
            Event::UserEvent(UserEvent::TrayResult {
                plugin,
                selected,
                effect,
                result,
            }) => {
                if shell.tray_result(&plugin, selected.as_ref(), effect, result) {
                    *control_flow = ControlFlow::Exit;
                }
            }
            Event::UserEvent(UserEvent::TrayState { plugin, checked }) => {
                shell.tray_state(&plugin, &checked)
            }
            Event::UserEvent(UserEvent::TrayTick) => shell.refresh_tray_state(None),
            Event::UserEvent(UserEvent::TrayRefresh(id)) => shell.refresh_tray_state(Some(&id)),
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

fn report_status(channel: &Option<status::Channel>, report: Report) {
    if let Some(channel) = channel {
        channel.send(&report);
    }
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

    fn on_deadline(&mut self) {
        self.deadline = None;
        if self.booting {
            return;
        }
        if self.waiting_for_plugin {
            self.waiting_for_plugin = false;
            self.fail_status("插件窗口在 30 秒内没有打开");
            return;
        }
        if self.page_ready {
            return;
        }
        // A main window whose page never loaded is a dead end: replace the
        // blank view with the retry page and show it.
        self.fail_status("桌面页面在 30 秒内没有加载完成");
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
        self.reveal_main(false);
    }

    /// A tray double-click or a second shortcut launch must also pull a
    /// minimized window out of the taskbar: `set_focus` ignores minimized
    /// windows, so a plain reveal would look like nothing happened.
    fn bring_main_to_front(&mut self) {
        self.reveal_main(true);
    }

    fn reveal_main(&mut self, restore_minimized: bool) {
        self.auto_hide_main = false;
        self.wants_main = true;
        self.ensure_main_page();
        if let Some(tray) = &mut self.tray {
            tray.set_visible(true);
        }
        if let Some(main) = &self.main {
            if restore_minimized {
                foreground::bring_to_front(&main.window);
            } else {
                main.window.set_visible(true);
                main.window.set_focus();
            }
            self.main_visible = true;
        }
    }

    fn remove_plugin_window(&mut self, window_id: WindowId) -> Option<String> {
        let id = self.window_plugins.remove(&window_id)?;
        self.close_plugin(&id);
        Some(id)
    }

    fn page_loaded(&mut self, url: &str) {
        // `load_html` also reports a finished load. The embedded cards are not
        // the console: a daemon that came up before the card finished loading
        // used to make the card's load look like "the console is ready", so the
        // plugin was opened against a page with no `window.svcdOpenPlugin`
        // (#505). Only the daemon's own origin counts.
        if !is_daemon_page(&self.base, url) {
            return;
        }
        self.page_ready = true;
        self.deadline = None;
        if let Some(id) = self.pending_plugin.take() {
            self.open_from_page(&id);
        }
        if !self.waiting_for_plugin {
            self.finish_status(Report::Ready);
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

    /// Open a plugin by id without the console page (#506). The daemon API work
    /// runs on a worker thread; the event loop only receives the answer.
    fn open_by_id(&mut self, id: &str) {
        if !crate::kernel::registry::valid_id(id) {
            self.fail_status("插件 id 无效");
            return;
        }
        let Ok(base) = &self.base else {
            // The daemon is still booting; `BaseReady` picks this up.
            self.pending_plugin = Some(id.to_string());
            return;
        };
        if !self.resolving.insert(id.to_string()) {
            return;
        }
        let base = *base;
        let proxy = self.proxy.clone();
        let id = id.to_string();
        std::thread::spawn(move || {
            let result = plugin_open::resolve(&base, &id);
            let _ = proxy.send_event(UserEvent::PluginReady { id, result });
        });
    }

    /// A `--plugin` launch opens as soon as a daemon is known.
    fn open_pending(&mut self) {
        if self.base.is_ok() {
            if let Some(id) = self.pending_plugin.take() {
                self.open_by_id(&id);
            }
        }
    }

    fn plugin_ready(
        &mut self,
        id: &str,
        result: PluginOpen,
        target: &EventLoopWindowTarget<UserEvent>,
    ) {
        self.resolving.remove(id);
        match result {
            PluginOpen::Ready { url, title } => {
                if self.base.is_err() {
                    self.fail_status("svcd 不可达");
                    return;
                }
                self.ensure_plugin_tray(id);
                self.pending_plugin = None;
                self.deadline = None;
                if let Err(error) = self.open_plugin(target, Target::new(id, Some(&title)), &url) {
                    self.fail_status(&error);
                }
            }
            PluginOpen::Fallback(reason) => self.fallback_to_console(id, &reason),
        }
    }

    /// The console owns login and the error messages, so anything the direct
    /// path cannot decide lands there (#506).
    fn fallback_to_console(&mut self, id: &str, reason: &str) {
        eprintln!("svc ui: opening {id} in the console: {reason}");
        self.ensure_main_page();
        self.open_from_page(id);
    }

    /// Load the console the first time a path needs it. A `--plugin` launch never
    /// shows the main window, so its page costs nothing until then (#506).
    fn ensure_main_page(&mut self) {
        if self.console_loaded {
            return;
        }
        if let Ok(base) = &self.base {
            let url = base.page_url();
            self.navigate(&url);
        }
    }

    fn ipc(&mut self, ipc: Ipc, target: &EventLoopWindowTarget<UserEvent>) {
        match ipc {
            Ipc::Retry => self.retry(),
            Ipc::Open { id, url, title } => self.open_ipc(&id, &url, title.as_deref(), target),
            Ipc::Shortcut { id, name } => self.shortcut_one(&id, name.as_deref()),
            Ipc::ShortcutRemove { id } => self.shortcut_remove(&id),
            Ipc::Shortcuts { plugins } => self.shortcuts_many(&plugins),
            Ipc::OpenFailed { message } => self.fail_status(&message),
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
            self.fail_status("插件窗口地址无效");
            self.open_result(false, "插件窗口地址无效");
            return;
        }
        self.ensure_plugin_tray(id);
        let Ok(base) = &self.base else {
            self.fail_status("svcd 不可达");
            self.open_result(false, "svcd 不可达");
            return;
        };
        self.pending_plugin = None;
        self.deadline = None;
        match self.open_plugin(target, Target::new(id, title), &base.url(url)) {
            Ok(()) => self.open_result(true, ""),
            Err(error) => {
                self.fail_status(&error);
                self.open_result(false, &error);
            }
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
            foreground::bring_to_front(&existing.window);
            existing
                .webview
                .load_url(url)
                .map_err(|error| format!("cannot reload plugin page: {error}"))?;
            if let Some(tray) = &mut self.tray {
                tray.show_plugin(&target_id.id);
            }
            self.hide_main_after_plugin();
            if self.waiting_for_plugin {
                self.waiting_for_plugin = false;
                self.finish_status(Report::Ready);
            }
            return Ok(());
        }
        let mut builder = WindowBuilder::new()
            .with_title(&target_id.name)
            .with_inner_size(LogicalSize::new(1120.0, 760.0))
            .with_min_inner_size(LogicalSize::new(720.0, 480.0));
        #[cfg(any(windows, all(unix, not(target_os = "macos"))))]
        {
            // The taskbar identity must be in place before the window is first
            // shown; otherwise the shell may already have grouped it with the
            // previous plugin window.
            builder = builder.with_visible(false);
        }
        let icon = super::assets::window_icon(&self.config, &target_id.id)
            .or_else(super::icon::plugin_window);
        if let Some(icon) = icon {
            builder = builder.with_window_icon(Some(icon));
        }
        let window = builder
            .build(target)
            .map_err(|error| format!("cannot create plugin window: {error}"))?;
        #[cfg(windows)]
        {
            let program = super::relaunch::svc_entry().ok();
            let icon =
                super::assets::shortcut_icon(&self.config, &target_id.id, &self.client.state_dir)
                    .or_else(|| super::icon::plugin_shortcut(&self.client.state_dir));
            super::taskbar::apply_plugin(
                &window,
                &target_id.id,
                &target_id.name,
                program.as_deref(),
                icon.as_deref(),
            );
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            // The class, not the webview, decides which taskbar group (and
            // which `.desktop` icon) this window gets.
            super::taskbar::apply_linux(&window, &super::taskbar::linux_class(&target_id.id));
        }
        let webview = build_plugin_webview(url, &target_id.id, self.proxy.clone(), &window)?;
        foreground::bring_to_front(&window);
        let window_id = window.id();
        self.window_plugins.insert(window_id, target_id.id.clone());
        self.plugins
            .insert(target_id.id.clone(), PluginWindow { window, webview });
        if let Some(tray) = &mut self.tray {
            tray.show_plugin(&target_id.id);
        }
        self.ensure_watch();
        self.hide_main_after_plugin();
        if self.waiting_for_plugin {
            self.waiting_for_plugin = false;
            self.finish_status(Report::Ready);
        }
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
            if let Some(tray) = &mut self.tray {
                tray.hide_plugin(&id);
            }
            self.close_plugin(&id);
        }
    }

    /// Every teardown of a plugin window comes through here — the user's close
    /// button, a stopped plugin, a failed tray action — so the frame leaves the
    /// screen in the same frame as its page (#496).
    fn close_plugin(&mut self, id: &str) {
        let Some(window) = self.plugins.remove(id) else {
            return;
        };
        self.window_plugins.remove(&window.window.id());
        window.close();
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
        let icon = shortcut::icon_for(&self.config, id, &self.client.state_dir);
        match shortcut::create(&target, &self.client, icon.as_deref()) {
            Ok(path) => self.shortcut_result(true, &format!("已创建 {}", path.display())),
            Err(error) => self.shortcut_result(false, &error),
        }
    }

    /// The console deleted a plugin. There may be no shortcut, and that is not
    /// an error; a failure to delete a recorded one only deserves a log line,
    /// because the delete itself already succeeded.
    fn shortcut_remove(&mut self, id: &str) {
        if !crate::kernel::registry::valid_id(id) {
            return;
        }
        if let Err(error) = shortcut::remove_record(&self.client, id) {
            eprintln!("svc ui: shortcut remove {id}: {error}");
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
            let icon = shortcut::icon_for(&self.config, &plugin.id, &self.client.state_dir);
            match shortcut::create(&target, &self.client, icon.as_deref()) {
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
            Err(unavailable) => {
                let card = page::starting(unavailable.starting_detail());
                self.base = Err(unavailable.to_string());
                self.daemon_page = false;
                self.page_ready = false;
                self.load_html(&card);
                self.begin_boot();
            }
        }
    }
}

/// Whether a finished page load belongs to the daemon's console. The shell's
/// own embedded cards go through `load_html`, which reports a load too; those
/// are not the console (#505).
fn is_daemon_page(base: &Result<Base, String>, url: &str) -> bool {
    match base {
        Ok(base) => url.starts_with(&format!("http://{}/", base.addr)),
        Err(_) => false,
    }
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
    fn only_the_daemons_console_counts_as_a_loaded_page() {
        let base = Ok(Base {
            addr: "127.0.0.1:8787".parse().expect("addr"),
        });
        assert!(is_daemon_page(&base, "http://127.0.0.1:8787/"));
        assert!(is_daemon_page(&base, "http://127.0.0.1:8787/login"));
        assert!(!is_daemon_page(&base, "about:blank"), "the starting card");
        assert!(
            !is_daemon_page(&base, "http://127.0.0.1:8788/"),
            "another daemon"
        );
        assert!(!is_daemon_page(
            &Err("down".into()),
            "http://127.0.0.1:8787/"
        ));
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
