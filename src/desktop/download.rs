//! 桌面壳的下载保存策略。
//!
//! wry 默认的下载处理器会直接把文件写进系统“下载”目录并标记为已处理，WebView2
//! 因此不显示任何保存界面；用户点导出只看到文件悄悄落盘。这里改成在下载开始时
//! 弹出系统“另存为”对话框，确认后写到用户选择的位置，取消则放弃这次下载。

use std::path::PathBuf;

/// 下载开始时的处理器。`path` 是宿主给出的默认保存路径（WebView2 会按
/// `Content-Disposition` 或 `<a download>` 的文件名填好），对话框以它为初值。
pub(crate) fn save_as(owner: Option<isize>) -> impl FnMut(String, &mut PathBuf) -> bool + 'static {
    move |_url, path| save_dialog(owner, path)
}

#[cfg(windows)]
fn save_dialog(owner: Option<isize>, path: &mut PathBuf) -> bool {
    use std::ffi::OsString;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};

    use windows_sys::Win32::UI::Controls::Dialogs::{
        GetSaveFileNameW, OFN_EXPLORER, OFN_NOCHANGEDIR, OFN_OVERWRITEPROMPT, OFN_PATHMUSTEXIST,
        OPENFILENAMEW,
    };

    let mut file: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let filter: Vec<u16> = "所有文件 (*.*)\0*.*\0\0"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let title: Vec<u16> = "另存为".encode_utf16().chain(std::iter::once(0)).collect();
    let mut dialog: OPENFILENAMEW = unsafe { std::mem::zeroed() };
    dialog.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
    dialog.hwndOwner = owner.map_or(std::ptr::null_mut(), |hwnd| hwnd as *mut _);
    dialog.lpstrFilter = filter.as_ptr();
    dialog.lpstrFile = file.as_mut_ptr();
    dialog.nMaxFile = file.len() as u32;
    dialog.lpstrTitle = title.as_ptr();
    dialog.Flags = OFN_EXPLORER | OFN_OVERWRITEPROMPT | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR;
    let accepted = unsafe { GetSaveFileNameW(&mut dialog) } != 0;
    if !accepted {
        return false;
    }
    let len = file.iter().position(|unit| *unit == 0).unwrap_or(0);
    *path = PathBuf::from(OsString::from_wide(&file[..len]));
    true
}

#[cfg(not(windows))]
fn save_dialog(_owner: Option<isize>, _path: &mut PathBuf) -> bool {
    true
}
