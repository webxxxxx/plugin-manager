//! The tray icon.
//!
//! `src/assets/tray.rgba` is 32×32 rows of non-premultiplied RGBA (4096
//! bytes), generated from the console favicon's colours: blue rounded tile,
//! white orbit, green status dot. Keeping raw bytes avoids an image decoder in
//! the desktop dependency tree.

const SIZE: u32 = 32;
const RGBA: &[u8] = include_bytes!("../assets/tray.rgba");

pub(crate) fn tray() -> tray_icon::Icon {
    debug_assert_eq!(RGBA.len(), (SIZE * SIZE * 4) as usize);
    tray_icon::Icon::from_rgba(RGBA.to_vec(), SIZE, SIZE).expect("tray.rgba is 32x32 RGBA")
}
