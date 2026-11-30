//! Resolve the installed files a manifest declares under `icons`.
//!
//! The console fetches icons over HTTP; shortcuts and native window icons need
//! local paths. The installed tree is the same source, so both readers agree on
//! which file wins: png, then ico, then svg for display; Windows shortcuts use
//! the ico, macOS bundles the icns.

use std::path::{Path, PathBuf};

use crate::platform::config::Config;
use crate::platform::locations;

#[derive(Debug, Clone, Default)]
pub(crate) struct PluginIcons {
    pub(crate) png: Option<PathBuf>,
    pub(crate) ico: Option<PathBuf>,
    pub(crate) icns: Option<PathBuf>,
    pub(crate) svg: Option<PathBuf>,
}

impl PluginIcons {
    /// The first browser-renderable icon, matching the console's preference.
    pub(crate) fn display(&self) -> Option<&Path> {
        self.png
            .as_deref()
            .or(self.svg.as_deref())
            .or(self.ico.as_deref())
    }
}

pub(crate) fn for_plugin(config: &Config, id: &str) -> Option<PluginIcons> {
    let directory = locations::dir_of(&config.paths, id);
    let version = crate::manage::current_version_at(&directory)?;
    let version_dir = directory.join(version);
    let manifest = crate::manage::read_manifest(&version_dir).ok()?;
    let icons = manifest.icons.as_ref()?;
    let resolve = |relative: Option<&str>| -> Option<PathBuf> {
        let relative = relative?;
        crate::kernel::layout::check_path(relative).ok()?;
        let path = version_dir.join(relative);
        path.is_file().then_some(path)
    };
    let resolved = PluginIcons {
        png: resolve(icons.png.as_deref()),
        ico: resolve(icons.ico.as_deref()),
        icns: resolve(icons.icns.as_deref()),
        svg: resolve(icons.svg.as_deref()),
    };
    (resolved.display().is_some() || resolved.ico.is_some() || resolved.icns.is_some())
        .then_some(resolved)
}

/// Decode the best raster icon into the RGBA form `tao::window::Icon` takes.
pub(crate) fn window_icon(config: &Config, id: &str) -> Option<tao::window::Icon> {
    let icons = for_plugin(config, id)?;
    if let Some(path) = icons.png.as_deref() {
        if let Some(icon) = decode_png(path) {
            return Some(icon);
        }
    }
    if let Some(path) = icons.ico.as_deref() {
        if let Some(icon) = decode_ico(path) {
            return Some(icon);
        }
    }
    None
}

fn decode_png(path: &Path) -> Option<tao::window::Icon> {
    decode_png_bytes(&std::fs::read(path).ok()?)
}

pub(crate) fn decode_png_bytes(bytes: &[u8]) -> Option<tao::window::Icon> {
    let decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    let mut reader = decoder.read_info().ok()?;
    let mut buffer = vec![0; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buffer).ok()?;
    buffer.truncate(info.buffer_size());
    tao::window::Icon::from_rgba(buffer, info.width, info.height).ok()
}

fn decode_ico(path: &Path) -> Option<tao::window::Icon> {
    let bytes = std::fs::read(path).ok()?;
    let directory = ico::IconDir::read(std::io::Cursor::new(bytes)).ok()?;
    let entry = directory
        .entries()
        .iter()
        .max_by_key(|entry| entry.width() * entry.height())?;
    let image = entry.decode().ok()?;
    tao::window::Icon::from_rgba(image.rgba_data().to_vec(), image.width(), image.height()).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::test_support::TempDir;

    fn install(root: &Path, icons: serde_json::Value) {
        let directory = root.join("data").join("plugins").join("demo");
        let version = directory.join("1.0.0");
        std::fs::create_dir_all(version.join("payload/icons")).expect("icon dir");
        std::fs::write(directory.join("current"), "1.0.0").expect("current");
        std::fs::write(version.join("payload/icons/icon.png"), b"png").expect("png");
        std::fs::write(version.join("payload/icons/icon.ico"), b"ico").expect("ico");
        let manifest = serde_json::json!({
            "schema": 1,
            "id": "demo",
            "name": "demo",
            "version": "1.0.0",
            "desc": "test",
            "platform": crate::platform::target(),
            "protocol": 1,
            "exec": {"path": "payload/bin/run"},
            "files": [],
            "icons": icons
        });
        std::fs::write(
            version.join("manifest.json"),
            serde_json::to_vec(&manifest).expect("manifest"),
        )
        .expect("write manifest");
    }

    fn config(root: &Path) -> Config {
        Config::with_paths(
            crate::platform::settings::Settings::default(),
            None,
            crate::platform::paths::Paths::under(root),
        )
    }

    #[test]
    fn display_prefers_png_then_svg_then_ico() {
        let temp = TempDir::with_prefix("svcd-assets");
        install(
            temp.path(),
            serde_json::json!({"png": "payload/icons/icon.png", "ico": "payload/icons/icon.ico"}),
        );
        let icons = for_plugin(&config(temp.path()), "demo").expect("icons");
        assert!(icons.png.is_some());
        assert!(icons.ico.is_some());
        assert!(icons.display().expect("display").ends_with("icon.png"));
    }

    #[test]
    fn a_png_decodes_to_an_rgba_window_icon() {
        let temp = TempDir::with_prefix("svcd-assets");
        let path = temp.path().join("icon.png");
        let mut bytes = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut bytes, 1, 1);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().expect("png header");
            writer.write_image_data(&[1, 2, 3, 255]).expect("png data");
        }
        std::fs::write(&path, bytes).expect("write png");
        assert!(decode_png(&path).is_some());
    }

    #[test]
    fn a_missing_or_unsafe_declared_path_is_ignored() {
        let temp = TempDir::with_prefix("svcd-assets");
        install(temp.path(), serde_json::json!({"png": "../escape.png"}));
        assert!(for_plugin(&config(temp.path()), "demo").is_none());
    }
}
