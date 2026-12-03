//! Daemon startup and the one-shot status report, kept out of the main shell
//! file so the window/tray event loop stays readable.

use std::time::Instant;

use super::super::base::Base;
use super::super::bootstrap;
use super::super::page;
use super::super::status::Report;
use super::{Shell, UserEvent, STARTUP_GRACE};

impl Shell {
    pub(super) fn finish_status(&mut self, report: Report) {
        if let Some(channel) = self.status.take() {
            channel.send(&report);
        }
    }

    pub(super) fn fail_status(&mut self, message: &str) {
        self.finish_status(Report::Error {
            message: message.to_string(),
        });
        // A hidden `--plugin` launch must not leave an invisible process when
        // the plugin cannot open; show the console so the error is reachable.
        if self.plugins.is_empty() && !self.main_visible {
            self.show_main();
        }
    }

    /// Start `svcd` without blocking the event loop. The worker sends exactly
    /// one `BaseReady`; the window stays on the embedded loading page until it
    /// arrives.
    pub(super) fn begin_boot(&mut self) {
        if self.boot_started {
            return;
        }
        self.booting = true;
        self.boot_started = true;
        spawn_boot(&self.config, self.proxy.clone());
    }

    pub(super) fn base_ready(&mut self, result: Result<Base, String>) {
        self.booting = false;
        self.boot_started = false;
        match result {
            Ok(base) => {
                self.base = Ok(base);
                self.daemon_page = true;
                self.page_ready = false;
                if self.pending_plugin.is_some() {
                    // `--plugin`: resolve and open the window; the console page
                    // is not on the path (#506).
                    self.deadline = Some(Instant::now() + STARTUP_GRACE);
                    self.open_pending();
                }
                // A plugin launch that was asked for its main window (tray
                // "显示", a second `svc ui`) still gets the console page.
                if self.wants_main {
                    self.ensure_main_page();
                }
                self.refresh_tray_state(None);
            }
            Err(error) => {
                self.base = Err(error.clone());
                self.daemon_page = false;
                self.page_ready = true;
                self.fail_status(&error);
                let html = page::unreachable(&error, None);
                self.load_html(&html);
                self.show_main();
            }
        }
    }

    pub(super) fn navigate(&mut self, url: &str) {
        // The main window has the console from here on; a plugin launch that
        // never navigates stays blank until something asks for it (#506).
        self.console_loaded = true;
        self.page_ready = false;
        if let Some(main) = &self.main {
            if let Err(error) = main.webview.load_url(url) {
                eprintln!("svc ui: cannot load {url}: {error}");
            }
        }
    }

    pub(super) fn load_html(&mut self, html: &str) {
        if let Some(main) = &self.main {
            if let Err(error) = main.webview.load_html(html) {
                eprintln!("svc ui: cannot show the fallback page: {error}");
            }
        }
    }
}

/// Start the daemon on its own thread. Kept apart from [`Shell::begin_boot`] so
/// `shell::run` can start it *before* building the first WebView: creating a
/// cold WebView takes longer than starting `svcd`, and the two do not depend on
/// each other (#505).
pub(super) fn spawn_boot(
    config: &crate::platform::config::Config,
    proxy: tao::event_loop::EventLoopProxy<UserEvent>,
) {
    let config = config.clone();
    std::thread::spawn(move || {
        let result = bootstrap::start_and_wait(&config);
        if let Err(error) = &result {
            eprintln!("svc ui: cannot start svcd: {error}");
        }
        let _ = proxy.send_event(UserEvent::BaseReady(result));
    });
}
