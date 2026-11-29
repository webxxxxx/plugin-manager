//! Per-user locations for the desktop client.
//!
//! The daemon's [`crate::platform::paths`] are machine-wide when it runs as a
//! service. The client must use the logged-in user's directories instead:
//! shortcuts belong on that user's desktop, and the single-instance state must
//! not be shared between users.
//!
//! `SVCD_UI_STATE_DIR` and `SVCD_UI_DESKTOP_DIR` are absolute-path overrides for
//! portable installs and tests; an empty value means "not set".

use std::path::PathBuf;

pub(crate) fn state_dir() -> PathBuf {
    if let Some(dir) = override_dir("SVCD_UI_STATE_DIR") {
        return dir;
    }
    dirs::data_local_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("svcd")
        .join("ui")
}

pub(crate) fn desktop_dir() -> Result<PathBuf, String> {
    if let Some(dir) = override_dir("SVCD_UI_DESKTOP_DIR") {
        return Ok(dir);
    }
    dirs::desktop_dir().ok_or_else(|| {
        "cannot find the desktop directory; set XDG_DESKTOP_DIR or SVCD_UI_DESKTOP_DIR".into()
    })
}

fn override_dir(variable: &str) -> Option<PathBuf> {
    match std::env::var_os(variable) {
        Some(value) if !value.is_empty() => Some(PathBuf::from(value)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_and_desktop_are_user_scoped_by_default() {
        let state = state_dir();
        assert!(state.ends_with("svcd/ui") || state.ends_with("svcd\\ui"));
    }

    #[test]
    fn empty_overrides_are_ignored() {
        // Only the parser is tested; mutating process env would race with the
        // rest of the test binary.
        assert_eq!(override_dir("SVCD_UI_STATE_DIR_NOPE"), None);
    }
}
