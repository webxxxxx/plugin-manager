//! Brand icons for the tray, windows and shortcuts.
//!
//! All four forms are rendered from `src/assets/console/favicon.svg`: the tray
//! keeps 32x32 RGBA, while windows/shortcuts use png/ico/icns. A window or
//! shortcut without a plugin icon therefore gets the svcd mark instead of the
//! Windows generic application icon.

use std::path::{Path, PathBuf};

const SIZE: u32 = 32;
const RGBA: &[u8] = include_bytes!("../assets/tray.rgba");
const PNG: &[u8] = include_bytes!("../assets/default.png");

const PLUGIN_PNG: &[u8] = include_bytes!("../assets/plugin-default.png");
#[cfg(windows)]
const PLUGIN_ICO: &[u8] = include_bytes!("../assets/plugin-default.ico");
#[cfg(target_os = "macos")]
const PLUGIN_ICNS: &[u8] = include_bytes!("../assets/plugin-default.icns");

pub(crate) fn tray() -> tray_icon::Icon {
    debug_assert_eq!(RGBA.len(), (SIZE * SIZE * 4) as usize);
    tray_icon::Icon::from_rgba(RGBA.to_vec(), SIZE, SIZE).expect("tray.rgba is 32x32 RGBA")
}

/// The main window and the tray mark: the svcd favicon.
pub(crate) fn window() -> Option<tao::window::Icon> {
    super::assets::decode_png_bytes(PNG)
}

/// A plugin window without a manifest icon: `/assets/console/default.svg`.
pub(crate) fn plugin_window() -> Option<tao::window::Icon> {
    super::assets::decode_png_bytes(PLUGIN_PNG)
}

/// The fallback tray icon for a plugin without a usable manifest icon.
pub(crate) fn plugin_tray() -> Option<tray_icon::Icon> {
    let (rgba, width, height) = super::assets::decode_png_rgba(PLUGIN_PNG)?;
    tray_icon::Icon::from_rgba(rgba, width, height).ok()
}

/// Write the host's default **plugin** shortcut icon into the private state
/// directory and return its path. Windows wants `.ico`, macOS `.icns`, Linux
/// `.png`.
pub(crate) fn plugin_shortcut(state_dir: &Path) -> Option<PathBuf> {
    #[cfg(windows)]
    let (name, bytes) = ("svcd-plugin.ico", PLUGIN_ICO);
    #[cfg(target_os = "macos")]
    let (name, bytes) = ("svcd-plugin.icns", PLUGIN_ICNS);
    #[cfg(all(unix, not(target_os = "macos")))]
    let (name, bytes) = ("svcd-plugin.png", PLUGIN_PNG);
    #[cfg(not(any(windows, unix)))]
    {
        let _ = state_dir;
        return None;
    }
    if super::paths::create_private_dir(state_dir).is_err() {
        return None;
    }
    let path = state_dir.join(name);
    if super::paths::replace_file(&path, bytes).is_err() {
        return None;
    }
    Some(path)
}

#[cfg(test)]
mod tests {
    use crate::platform::test_support::TempDir;

    #[test]
    fn the_embedded_window_icon_decodes() {
        assert!(super::window().is_some());
    }

    #[test]
    fn a_plugin_shortcut_icon_is_written_into_the_private_state_directory() {
        let temp = TempDir::with_prefix("svcd-icon");
        let path = super::plugin_shortcut(temp.path()).expect("icon");
        assert!(path.is_file());
    }

    #[test]
    fn the_plugin_default_window_icon_decodes() {
        assert!(super::plugin_window().is_some());
    }
}
