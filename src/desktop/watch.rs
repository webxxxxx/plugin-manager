//! Watch plugin state so a stopped plugin does not leave its window behind.
//!
//! The daemon owns the service lifecycle; the desktop client owns the window.
//! After `svc stop <id>` (or the console's stop action) the plugin process is
//! gone, but its WebView would keep showing the last page. One small worker
//! polls the local control channel and reports the ids that are no longer up;
//! the shell closes exactly those windows.
//!
//! The control channel is used instead of the HTTP API so the check works in
//! LAN mode without a password or a WebView session cookie.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tao::event_loop::EventLoopProxy;

use super::shell::UserEvent;
use crate::wire::control::channel;

const INTERVAL: Duration = Duration::from_secs(1);
/// How many one-second polls between `tray.state` refreshes (#450). Slow on
/// purpose: the tray is a UI surface, not a monitoring channel.
const TRAY_REFRESH_POLLS: u32 = 30;

pub(crate) struct Watch {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Watch {
    pub(crate) fn start(proxy: EventLoopProxy<UserEvent>, control_dir: PathBuf) -> Watch {
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let thread = thread::spawn(move || {
            let mut polls: u32 = 0;
            while !thread_stop.load(Ordering::Relaxed) {
                thread::sleep(INTERVAL);
                if thread_stop.load(Ordering::Relaxed) {
                    break;
                }
                let inactive = inactive_plugins(&control_dir);
                if proxy
                    .send_event(UserEvent::InactivePlugins(inactive))
                    .is_err()
                {
                    break;
                }
                polls = polls.wrapping_add(1);
                if polls % TRAY_REFRESH_POLLS == 0 && proxy.send_event(UserEvent::TrayTick).is_err()
                {
                    break;
                }
            }
        });
        Watch {
            stop,
            thread: Some(thread),
        }
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn inactive_plugins(control_dir: &std::path::Path) -> Vec<String> {
    // Bound the poll: a wedged daemon must not also wedge the client's quit
    // path, which joins this thread.
    match channel::request_within(
        control_dir,
        "svc.list",
        json!({}),
        Instant::now() + Duration::from_secs(2),
        || false,
    ) {
        Ok(response) => response
            .result
            .as_ref()
            .map(inactive_from_list)
            .unwrap_or_default(),
        // A daemon that is restarting answers nothing for a moment. Do not
        // treat that as "every plugin stopped": closing windows on a transient
        // control-channel error would make a daemon restart look like data loss.
        Err(_) => Vec::new(),
    }
}

/// Plugin ids whose state is anything except running or starting.
///
/// `stopping` is included deliberately: `svc stop` has already been accepted,
/// and the window is stale the moment its page can no longer reach the plugin.
/// Core services are filtered out by the shell (it only holds plugin windows),
/// so this function stays a pure projection of the list response.
pub(crate) fn inactive_from_list(result: &Value) -> Vec<String> {
    result
        .get("services")
        .and_then(Value::as_array)
        .map(|services| {
            services
                .iter()
                .filter_map(|service| {
                    let summary = service.get("summary")?;
                    let id = summary.get("id").and_then(Value::as_str)?;
                    let state = summary.get("state").and_then(Value::as_str)?;
                    if matches!(state, "running" | "starting") {
                        None
                    } else {
                        Some(id.to_string())
                    }
                })
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_plugins_that_are_not_up_are_reported() {
        let list = json!({
            "services": [
                {"summary": {"id": "running", "state": "running"}},
                {"summary": {"id": "starting", "state": "starting"}},
                {"summary": {"id": "stopped", "state": "stopped"}},
                {"summary": {"id": "failed", "state": "failed"}},
                {"summary": {"id": "stopping", "state": "stopping"}}
            ]
        });
        assert_eq!(
            inactive_from_list(&list),
            vec!["stopped", "failed", "stopping"]
        );
    }

    #[test]
    fn a_malformed_list_closes_nothing() {
        for value in [json!({}), json!({"services": "nope"}), json!(null)] {
            assert!(inactive_from_list(&value).is_empty());
        }
    }
}
