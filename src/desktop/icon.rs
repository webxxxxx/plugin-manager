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
#[cfg(windows)]
const ICO: &[u8] = include_bytes!("../assets/default.ico");
#[cfg(target_os = "macos")]
const ICNS: &[u8] = include_bytes!("../assets/default.icns");

pub(crate) fn tray() -> tray_icon::Icon {
    debug_assert_eq!(RGBA.len(), (SIZE * SIZE * 4) as usize);
    tray_icon::Icon::from_rgba(RGBA.to_vec(), SIZE, SIZE).expect("tray.rgba is 32x32 RGBA")
}

/// The main window, and any plugin window without a usable manifest icon.
pub(crate) fn window() -> Option<tao::window::Icon> {
    super::assets::decode_png_bytes(PNG)
}

/// Write the host's default shortcut icon into the private state directory and
/// return its path. Windows wants `.ico`, macOS `.icns`, Linux `.png`.
pub(crate) fn shortcut(state_dir: &Path) -> Option<PathBuf> {
    #[cfg(windows)]
    let (name, bytes) = ("svcd.ico", ICO);
    #[cfg(target_os = "macos")]
    let (name, bytes) = ("svcd.icns", ICNS);
    #[cfg(all(unix, not(target_os = "macos")))]
    let (name, bytes) = ("svcd.png", PNG);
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
    fn a_shortcut_icon_is_written_into_the_private_state_directory() {
        let temp = TempDir::with_prefix("svcd-icon");
        let path = super::shortcut(temp.path()).expect("icon");
        assert!(path.is_file());
    }
}
