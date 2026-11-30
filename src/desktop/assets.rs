//! Resolve the installed files a manifest declares under `icons`.
//!
//! The console fetches icons over HTTP; shortcuts and native window icons need
//! local paths. The installed tree is the same source, so both readers agree on
//! which file wins: png, then ico, then svg for display; Windows shortcuts use
//! the ico, macOS bundles the icns.

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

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
    if let Some(path) = icons.svg.as_deref() {
        let raster = render_svg(path, 256)?;
        return tao::window::Icon::from_rgba(raster.data, raster.width, raster.height).ok();
    }
    None
}

/// The tray icon for one plugin, rendered from the same manifest icon sources
/// as the window/shortcut. A missing or unreadable icon is the caller's cue to
/// use the plugin-default mark.
pub(crate) fn tray_icon(config: &Config, id: &str) -> Option<tray_icon::Icon> {
    let icons = for_plugin(config, id)?;
    let raster = if let Some(path) = icons.png.as_deref() {
        png_raster(path)
    } else if let Some(path) = icons.ico.as_deref() {
        ico_raster(path)
    } else if let Some(path) = icons.svg.as_deref() {
        render_svg(path, 32)
    } else {
        None
    }?;
    tray_icon::Icon::from_rgba(raster.data, raster.width, raster.height).ok()
}

/// The shortcut icon for this host, rendered/cached when the manifest only
/// carries an SVG (or a PNG on a host that wants ICO/ICNS).
pub(crate) fn shortcut_icon(config: &Config, id: &str, state_dir: &Path) -> Option<PathBuf> {
    let icons = for_plugin(config, id)?;
    #[cfg(windows)]
    {
        if let Some(path) = icons.ico.as_deref() {
            return Some(path.to_path_buf());
        }
        let source = icons.png.as_deref().or(icons.svg.as_deref())?;
        let raster = raster(source, 256)?;
        write_cache_bytes(state_dir, id, "ico", &ico_container(&raster))
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(path) = icons.icns.as_deref() {
            return Some(path.to_path_buf());
        }
        let source = icons.png.as_deref().or(icons.svg.as_deref())?;
        let raster = raster(source, 256)?;
        write_cache_bytes(state_dir, id, "icns", &icns_container(&raster))
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        return icons.display().map(Path::to_path_buf);
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = (icons, state_dir);
        None
    }
}

fn write_cache_bytes(state_dir: &Path, id: &str, extension: &str, bytes: &[u8]) -> Option<PathBuf> {
    let dir = state_dir.join("icons");
    super::paths::create_private_dir(&dir).ok()?;
    let path = dir.join(format!("{id}.{extension}"));
    super::paths::replace_file(&path, bytes).ok()?;
    Some(path)
}

/// Enumerating every system font is not something to repeat for every tray
/// icon; the database is immutable after startup.
static FONTS: OnceLock<Arc<resvg::usvg::fontdb::Database>> = OnceLock::new();

struct Raster {
    data: Vec<u8>,
    width: u32,
    height: u32,
}

fn raster(path: &Path, size: u32) -> Option<Raster> {
    if path.extension().and_then(|ext| ext.to_str()) == Some("svg") {
        render_svg(path, size)
    } else {
        png_raster(path)
    }
}

fn ico_raster(path: &Path) -> Option<Raster> {
    let bytes = std::fs::read(path).ok()?;
    let directory = ico::IconDir::read(std::io::Cursor::new(bytes)).ok()?;
    let entry = directory
        .entries()
        .iter()
        .max_by_key(|entry| entry.width() * entry.height())?;
    let image = entry.decode().ok()?;
    Some(Raster {
        data: image.rgba_data().to_vec(),
        width: image.width(),
        height: image.height(),
    })
}

fn png_raster(path: &Path) -> Option<Raster> {
    let bytes = std::fs::read(path).ok()?;
    decode_png_raster(&bytes)
}

fn decode_png_raster(bytes: &[u8]) -> Option<Raster> {
    let decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    let mut reader = decoder.read_info().ok()?;
    let mut buffer = vec![0; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buffer).ok()?;
    buffer.truncate(info.buffer_size());
    Some(Raster {
        data: buffer,
        width: info.width,
        height: info.height,
    })
}

fn render_svg(path: &Path, size: u32) -> Option<Raster> {
    let bytes = std::fs::read(path).ok()?;
    let fonts = FONTS.get_or_init(|| {
        let mut database = resvg::usvg::fontdb::Database::new();
        database.load_system_fonts();
        Arc::new(database)
    });
    let options = resvg::usvg::Options {
        fontdb: Arc::clone(fonts),
        ..resvg::usvg::Options::default()
    };
    let tree = resvg::usvg::Tree::from_data(&bytes, &options).ok()?;
    let source = tree.size();
    let scale = (size as f32 / source.width()).min(size as f32 / source.height());
    let x = (size as f32 - source.width() * scale) / 2.0;
    let y = (size as f32 - source.height() * scale) / 2.0;
    let mut pixmap = resvg::tiny_skia::Pixmap::new(size, size)?;
    let transform = resvg::tiny_skia::Transform::from_scale(scale, scale).post_translate(x, y);
    resvg::render(&tree, transform, &mut pixmap.as_mut());
    Some(Raster {
        data: pixmap.data().to_vec(),
        width: size,
        height: size,
    })
}

fn ico_container(raster: &Raster) -> Vec<u8> {
    let png = encode_png(raster);
    let width = u8::try_from(raster.width).unwrap_or(0);
    let height = u8::try_from(raster.height).unwrap_or(0);
    let mut out = Vec::with_capacity(6 + 16 + png.len());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.push(if raster.width == 256 { 0 } else { width });
    out.push(if raster.height == 256 { 0 } else { height });
    out.push(0);
    out.push(0);
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(&(png.len() as u32).to_le_bytes());
    out.extend_from_slice(&22u32.to_le_bytes());
    out.extend_from_slice(&png);
    out
}

fn encode_png(raster: &Raster) -> Vec<u8> {
    let mut bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut bytes, raster.width, raster.height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        if let Ok(mut writer) = encoder.write_header() {
            let _ = writer.write_image_data(&raster.data);
        }
    }
    bytes
}

#[cfg(target_os = "macos")]
fn icns_container(raster: &Raster) -> Vec<u8> {
    let png = encode_png(raster);
    let kind = match raster.width {
        16 => b"icp4",
        32 => b"icp5",
        64 => b"icp6",
        128 => b"ic07",
        512 => b"ic09",
        1024 => b"ic10",
        _ => b"ic08",
    };
    let mut chunk = Vec::with_capacity(8 + png.len());
    chunk.extend_from_slice(kind);
    chunk.extend_from_slice(&((8 + png.len()) as u32).to_be_bytes());
    chunk.extend_from_slice(&png);
    let mut out = Vec::with_capacity(8 + chunk.len());
    out.extend_from_slice(b"icns");
    out.extend_from_slice(&((8 + chunk.len()) as u32).to_be_bytes());
    out.extend_from_slice(&chunk);
    out
}

fn decode_png(path: &Path) -> Option<tao::window::Icon> {
    decode_png_bytes(&std::fs::read(path).ok()?)
}

pub(crate) fn decode_png_bytes(bytes: &[u8]) -> Option<tao::window::Icon> {
    let raster = decode_png_raster(bytes)?;
    tao::window::Icon::from_rgba(raster.data, raster.width, raster.height).ok()
}

pub(crate) fn decode_png_rgba(bytes: &[u8]) -> Option<(Vec<u8>, u32, u32)> {
    let raster = decode_png_raster(bytes)?;
    Some((raster.data, raster.width, raster.height))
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
        std::fs::write(
            version.join("payload/icons/icon.svg"),
            br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><rect width="10" height="10" fill="#1c78c9"/></svg>"##,
        )
        .expect("svg");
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
    fn an_svg_icon_is_rendered_for_the_window_and_shortcut() {
        let temp = TempDir::with_prefix("svcd-assets");
        install(
            temp.path(),
            serde_json::json!({"svg": "payload/icons/icon.svg"}),
        );
        let config = config(temp.path());
        assert!(window_icon(&config, "demo").is_some());
        let state = TempDir::with_prefix("svcd-assets-state");
        let shortcut = shortcut_icon(&config, "demo", state.path()).expect("shortcut icon");
        assert!(shortcut.is_file());
        #[cfg(windows)]
        assert_eq!(shortcut.extension().and_then(|e| e.to_str()), Some("ico"));
    }

    #[test]
    fn a_missing_or_unsafe_declared_path_is_ignored() {
        let temp = TempDir::with_prefix("svcd-assets");
        install(temp.path(), serde_json::json!({"png": "../escape.png"}));
        assert!(for_plugin(&config(temp.path()), "demo").is_none());
    }
}
