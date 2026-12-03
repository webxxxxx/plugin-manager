//! Opening plugin windows: the one path both entry points share.
//!
//! A shortcut launch resolves the plugin's UI URL directly from the daemon
//! ([`plugin_open`], #506); the console hands the URL over IPC. Both end in
//! [`Shell::open_plugin`], so window creation, the tray icon, the state watcher
//! and the "plugin window is ready" report cannot drift between them.

use std::time::Instant;

use tao::dpi::LogicalSize;
use tao::event_loop::EventLoopWindowTarget;
use tao::window::WindowBuilder;

use super::super::foreground;
use super::super::plugin_open::{self, Open as PluginOpen};
use super::super::shortcut::Target;
use super::super::status::Report;
use super::super::window::{build_plugin_webview, PluginWindow};
use super::support::{js_string, valid_plugin_url};
use super::{Shell, UserEvent, STARTUP_GRACE};

impl Shell {
    pub(super) fn open_from_page(&mut self, id: &str) {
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
    pub(super) fn open_by_id(&mut self, id: &str) {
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
    pub(super) fn open_pending(&mut self) {
        if self.base.is_ok() {
            if let Some(id) = self.pending_plugin.take() {
                self.open_by_id(&id);
            }
        }
    }

    pub(super) fn plugin_ready(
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
    pub(super) fn ensure_main_page(&mut self) {
        if self.console_loaded {
            return;
        }
        if let Ok(base) = &self.base {
            let url = base.page_url();
            self.navigate(&url);
        }
    }

    pub(super) fn open_ipc(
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

    pub(super) fn open_plugin(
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
        let icon = super::super::assets::window_icon(&self.config, &target_id.id)
            .or_else(super::super::icon::plugin_window);
        if let Some(icon) = icon {
            builder = builder.with_window_icon(Some(icon));
        }
        let window = builder
            .build(target)
            .map_err(|error| format!("cannot create plugin window: {error}"))?;
        #[cfg(windows)]
        {
            let program = super::super::relaunch::svc_entry().ok();
            let icon = super::super::assets::shortcut_icon(
                &self.config,
                &target_id.id,
                &self.client.state_dir,
            )
            .or_else(|| super::super::icon::plugin_shortcut(&self.client.state_dir));
            super::super::taskbar::apply_plugin(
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
            super::super::taskbar::apply_linux(
                &window,
                &super::super::taskbar::linux_class(&target_id.id),
            );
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
}
