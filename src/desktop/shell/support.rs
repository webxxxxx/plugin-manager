//! Small helpers shared by the shell's event loop: status reporting and the
//! page-URL guards. Split out of `shell.rs` to keep that file inside its size
//! budget.

use super::super::base::Base;
use super::super::status::{self, Report};

pub(super) fn report_status(channel: &Option<status::Channel>, report: Report) {
    if let Some(channel) = channel {
        channel.send(&report);
    }
}

/// Whether a finished page load belongs to the daemon's console. The shell's
/// own embedded cards go through `load_html`, which reports a load too; those
/// are not the console (#505).
pub(super) fn is_daemon_page(base: &Result<Base, String>, url: &str) -> bool {
    match base {
        Ok(base) => url.starts_with(&format!("http://{}/", base.addr)),
        Err(_) => false,
    }
}

/// The page may only ask the shell to load a same-daemon plugin UI URL; it may
/// not hand it a scheme, a host, or `..`.
pub(super) fn valid_plugin_url(url: &str) -> bool {
    url.starts_with("/plugin-ui/") && !url.contains("..") && !url.contains("://")
}

pub(super) fn js_string(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "\"\"".into())
}
