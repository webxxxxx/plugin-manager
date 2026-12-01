//! Per-window taskbar identity for plugin windows.
//!
//! Every plugin UI is created by the same `svc.exe` process. Windows decides
//! grouping by AppUserModelID: without one, all plugin windows fall into one
//! taskbar group that borrows the process icon. Linux decides it by
//! `WM_CLASS`: every window of one `GtkApplication` shares the process class.
//! Each plugin window therefore gets its own identity before it is shown, so
//! the shell treats it as the plugin's own application for grouping, Alt+Tab
//! and pinning.
//!
//! On Windows that identity is the AUMID plus display name, relaunch command
//! and icon. On Linux it is a per-plugin class; the matching `.desktop` entry
//! declares the same value as `StartupWMClass` (see `shortcut::format`). The
//! class is only consulted by X11; Wayland derives the app id from the
//! `GtkApplication`, so a Wayland compositor may still group the windows.

/// The main window's `WM_CLASS`; its `.desktop` entry declares the same value
/// as `StartupWMClass`.
pub(crate) const LINUX_APP_CLASS: &str = "svcd";

/// A plugin window's class. Stable per plugin id, so relaunches keep the same
/// taskbar group and the same `.desktop` match.
pub(crate) fn linux_class(id: &str) -> String {
    format!("svcd-plugin-{id}")
}

/// Give a window its own X11 class before it is shown. Best effort: Wayland
/// derives the app id from the process, so this is an X11 identity and a no-op
/// under a Wayland compositor.
#[cfg(all(unix, not(target_os = "macos")))]
pub(crate) fn apply_linux(window: &tao::window::Window, class: &str) {
    use gtk::glib::object::ObjectType;
    use tao::platform::unix::WindowExtUnix;

    let Ok(class) = std::ffi::CString::new(class) else {
        return;
    };
    let gtk_window = window.gtk_window();
    // SAFETY: `gtk_window` is the live GTK window tao owns for this `Window`;
    // both strings are NUL-terminated and outlive the call; the call only sets
    // X11 metadata before the window is mapped.
    unsafe {
        gtk::ffi::gtk_window_set_wmclass(
            gtk_window.as_ptr() as *mut gtk::ffi::GtkWindow,
            class.as_ptr(),
            class.as_ptr(),
        );
    }
}

#[cfg(windows)]
pub(crate) use imp::{apply_main, apply_plugin};

#[cfg(windows)]
mod imp {
    use std::ffi::c_void;
    use std::path::Path;
    use std::ptr;

    use tao::platform::windows::WindowExtWindows;
    use tao::window::Window;
    use windows_sys::core::GUID;
    use windows_sys::Win32::Foundation::{HWND, RPC_E_CHANGED_MODE};
    use windows_sys::Win32::System::Com::StructuredStorage::{
        PropVariantClear, PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0,
    };
    use windows_sys::Win32::System::Com::{
        CoInitializeEx, CoTaskMemAlloc, CoUninitialize, COINIT_APARTMENTTHREADED,
    };
    use windows_sys::Win32::System::Variant::VT_LPWSTR;
    use windows_sys::Win32::UI::Shell::PropertiesSystem::{
        SHGetPropertyStoreForWindow, PROPERTYKEY,
    };

    /// `System.AppUserModel` property format id.
    const APP_USER_MODEL: GUID = GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3);
    /// `PKEY_AppUserModel_RelaunchCommand`
    const PKEY_RELAUNCH_COMMAND: PROPERTYKEY = PROPERTYKEY {
        fmtid: APP_USER_MODEL,
        pid: 2,
    };
    /// `PKEY_AppUserModel_RelaunchIconResource`
    const PKEY_RELAUNCH_ICON: PROPERTYKEY = PROPERTYKEY {
        fmtid: APP_USER_MODEL,
        pid: 3,
    };
    /// `PKEY_AppUserModel_RelaunchDisplayNameResource`
    const PKEY_DISPLAY_NAME: PROPERTYKEY = PROPERTYKEY {
        fmtid: APP_USER_MODEL,
        pid: 4,
    };
    /// `PKEY_AppUserModel_ID`
    const PKEY_APP_ID: PROPERTYKEY = PROPERTYKEY {
        fmtid: APP_USER_MODEL,
        pid: 5,
    };
    const IID_PROPERTY_STORE: GUID = GUID::from_u128(0x886d8eeb_8cf2_4446_8d02_cdba1dbdcf99);

    /// The shell interface is only used for its first fields; declaring the
    /// unused slots as opaque pointers keeps the vtable offsets honest without
    /// hand-writing every PROPERTYKEY/PROPVARIANT signature.
    #[repr(C)]
    struct PropertyStoreVtbl {
        query_interface: *const c_void,
        add_ref: *const c_void,
        release: unsafe extern "system" fn(*mut c_void) -> u32,
        get_count: *const c_void,
        get_at: *const c_void,
        get_value:
            unsafe extern "system" fn(*mut c_void, *const PROPERTYKEY, *mut PROPVARIANT) -> i32,
        set_value:
            unsafe extern "system" fn(*mut c_void, *const PROPERTYKEY, *const PROPVARIANT) -> i32,
        commit: unsafe extern "system" fn(*mut c_void) -> i32,
    }

    /// Give one plugin window its own Windows application identity. Best-effort:
    /// a failed property write must not stop the UI from opening.
    pub(crate) fn apply_plugin(
        window: &Window,
        id: &str,
        name: &str,
        program: Option<&Path>,
        icon: Option<&Path>,
    ) {
        apply_hwnd(window.hwnd() as HWND, id, name, program, icon);
    }

    /// Give the svcd main window its own identity so the taskbar uses the brand
    /// icon instead of the process default.
    pub(crate) fn apply_main(
        window: &Window,
        name: &str,
        program: Option<&Path>,
        icon: Option<&Path>,
    ) {
        let command = program.map(relaunch_main_command);
        let icon = icon.map(relaunch_icon);
        apply_identity(
            window.hwnd() as HWND,
            "svcd.desktop",
            name,
            command.as_deref(),
            icon.as_deref(),
        );
    }

    fn apply_hwnd(hwnd: HWND, id: &str, name: &str, program: Option<&Path>, icon: Option<&Path>) {
        let app_id = app_id(id);
        let command = program.map(|program| relaunch_command(program, id));
        let icon = icon.map(relaunch_icon);
        apply_identity(hwnd, &app_id, name, command.as_deref(), icon.as_deref());
    }

    fn apply_identity(
        hwnd: HWND,
        app_id: &str,
        name: &str,
        command: Option<&str>,
        icon: Option<&str>,
    ) {
        // SAFETY: `null` means the default COM library; a mismatched threading
        // model is reported (not fatal) and the shell may already have
        // initialized COM for this thread.
        let initialized = unsafe { CoInitializeEx(ptr::null(), COINIT_APARTMENTTHREADED as u32) };
        if initialized < 0 && initialized != RPC_E_CHANGED_MODE {
            return;
        }

        // `hwnd` is the live native window tao created for this webview; the
        // returned store is released below.
        let mut store: *mut c_void = ptr::null_mut();
        // SAFETY: `hwnd` is live and `store` points at a local out-parameter
        // that the shell writes the owned interface into.
        let hr = unsafe { SHGetPropertyStoreForWindow(hwnd, &IID_PROPERTY_STORE, &mut store) };
        if hr >= 0 && !store.is_null() {
            set_string(store, &PKEY_APP_ID, app_id);
            set_string(store, &PKEY_DISPLAY_NAME, name);
            if let Some(command) = command {
                set_string(store, &PKEY_RELAUNCH_COMMAND, command);
            }
            if let Some(icon) = icon {
                set_string(store, &PKEY_RELAUNCH_ICON, icon);
            }
            // SAFETY: `store` is the interface returned above; the vtable is
            // the shell's property-store implementation. Both operations are
            // called once before the interface is released.
            unsafe {
                let vtbl = *(store as *mut *const PropertyStoreVtbl);
                ((*vtbl).commit)(store);
                ((*vtbl).release)(store);
            }
        }

        if initialized >= 0 {
            // SAFETY: this thread owns one successful COM initialization from
            // the `CoInitializeEx` call above.
            unsafe {
                CoUninitialize();
            }
        }
    }

    fn app_id(id: &str) -> String {
        format!("svcd.plugin.{id}")
    }

    fn relaunch_command(program: &Path, id: &str) -> String {
        format!("\"{}\" ui --plugin {id}", program.display())
    }

    fn relaunch_main_command(program: &Path) -> String {
        format!(r#""{}" ui"#, program.display())
    }

    fn relaunch_icon(icon: &Path) -> String {
        format!("{},0", icon.display())
    }

    fn set_string(store: *mut c_void, key: &PROPERTYKEY, value: &str) {
        let Some(mut variant) = prop_variant(value) else {
            return;
        };
        // SAFETY: `store` is live and `variant` is a VT_LPWSTR property value
        // that the store only reads during the call; `PropVariantClear` frees
        // the string once the store has copied it.
        unsafe {
            let vtbl = *(store as *mut *const PropertyStoreVtbl);
            ((*vtbl).set_value)(store, key, &variant);
            PropVariantClear(&mut variant);
        }
    }

    fn prop_variant(value: &str) -> Option<PROPVARIANT> {
        let wide: Vec<u16> = value.encode_utf16().chain(std::iter::once(0)).collect();
        let bytes = wide.len().checked_mul(std::mem::size_of::<u16>())?;
        // SAFETY: the allocation is immediately filled with exactly `bytes`
        // bytes of `wide`; the pointer is handed to `PropVariantClear` after
        // the property store copies it.
        let buffer = unsafe { CoTaskMemAlloc(bytes) } as *mut u16;
        if buffer.is_null() {
            return None;
        }
        // SAFETY: `buffer` points to `bytes` writable bytes; `wide` has
        // `wide.len()` elements, so the copy fits and does not overlap.
        unsafe {
            ptr::copy_nonoverlapping(wide.as_ptr(), buffer, wide.len());
        }
        Some(PROPVARIANT {
            Anonymous: PROPVARIANT_0 {
                Anonymous: PROPVARIANT_0_0 {
                    vt: VT_LPWSTR,
                    wReserved1: 0,
                    wReserved2: 0,
                    wReserved3: 0,
                    Anonymous: PROPVARIANT_0_0_0 { pwszVal: buffer },
                },
            },
        })
    }

    #[cfg(test)]
    fn read_string(hwnd: HWND, key: &PROPERTYKEY) -> Option<String> {
        // SAFETY: as in `apply_hwnd`, the default COM library is initialized
        // for this thread and balanced below.
        let initialized = unsafe { CoInitializeEx(ptr::null(), COINIT_APARTMENTTHREADED as u32) };
        if initialized < 0 && initialized != RPC_E_CHANGED_MODE {
            return None;
        }
        let mut result = None;
        let mut store: *mut c_void = ptr::null_mut();
        // SAFETY: `hwnd` is a live window supplied by the test, and the store
        // is released before this function returns.
        let hr = unsafe { SHGetPropertyStoreForWindow(hwnd, &IID_PROPERTY_STORE, &mut store) };
        if hr >= 0 && !store.is_null() {
            // SAFETY: `store` is the live property store; a zeroed PROPVARIANT
            // is the VT_EMPTY value the shell may fill in.
            let mut value: PROPVARIANT = unsafe { std::mem::zeroed() };
            // SAFETY: `store` is a live property-store interface; its first
            // field is the implementation's vtable pointer.
            let vtbl = unsafe { *(store as *mut *const PropertyStoreVtbl) };
            // SAFETY: `value` points at the local PROPVARIANT the store fills
            // in; the result is cleared once it has been copied out.
            let hr = unsafe { ((*vtbl).get_value)(store, key, &mut value) };
            if hr >= 0 {
                // SAFETY: `value` was filled by `GetValue`; the union tag is
                // read before the matching string arm.
                if unsafe { value.Anonymous.Anonymous.vt } == VT_LPWSTR {
                    // SAFETY: a VT_LPWSTR value owns a NUL-terminated string
                    // valid until `PropVariantClear`.
                    let text = unsafe { value.Anonymous.Anonymous.Anonymous.pwszVal };
                    if !text.is_null() {
                        let mut len = 0usize;
                        // SAFETY: the same NUL-terminated string as above.
                        unsafe {
                            while *text.add(len) != 0 {
                                len += 1;
                            }
                            result = Some(String::from_utf16_lossy(std::slice::from_raw_parts(
                                text, len,
                            )));
                        }
                    }
                }
                // SAFETY: `value` is the PROPVARIANT filled in above and is
                // cleared exactly once.
                unsafe {
                    PropVariantClear(&mut value);
                }
            }
            // SAFETY: `store` came from `SHGetPropertyStoreForWindow` and is
            // released exactly once.
            unsafe {
                ((*vtbl).release)(store);
            }
        }
        if initialized >= 0 {
            // SAFETY: balances the successful initialization above.
            unsafe {
                CoUninitialize();
            }
        }
        result
    }

    #[cfg(test)]
    mod tests {
        use std::path::Path;
        use std::ptr;

        use windows_sys::Win32::Foundation::HWND;
        use windows_sys::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow};

        struct TestWindow(HWND);

        impl TestWindow {
            fn new() -> TestWindow {
                let class: Vec<u16> = "STATIC".encode_utf16().chain(std::iter::once(0)).collect();
                let title: Vec<u16> = "svcd taskbar test"
                    .encode_utf16()
                    .chain(std::iter::once(0))
                    .collect();
                // SAFETY: both strings are NUL-terminated, the built-in STATIC
                // class needs no registered class or instance, and the returned
                // window is destroyed by `Drop`.
                let hwnd = unsafe {
                    CreateWindowExW(
                        0,
                        class.as_ptr(),
                        title.as_ptr(),
                        0,
                        0,
                        0,
                        0,
                        0,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null(),
                    )
                };
                assert!(
                    !hwnd.is_null(),
                    "CreateWindowExW failed: {}",
                    std::io::Error::last_os_error()
                );
                TestWindow(hwnd)
            }
        }

        impl Drop for TestWindow {
            fn drop(&mut self) {
                // SAFETY: the handle is the window created in `new`, destroyed
                // exactly once here.
                unsafe {
                    DestroyWindow(self.0);
                }
            }
        }

        #[test]
        fn a_plugin_gets_a_short_unique_app_user_model_id() {
            assert_eq!(super::app_id("meow"), "svcd.plugin.meow");
            assert_eq!(super::app_id("meow"), super::app_id("meow"));
            assert_ne!(super::app_id("meow"), super::app_id("plugin-store"));
            let longest = super::app_id(&"a".repeat(64));
            assert!(longest.len() <= 128);
            assert!(longest
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_'));
        }

        #[test]
        fn the_relaunch_command_quotes_the_program_and_targets_the_plugin() {
            assert_eq!(
                super::relaunch_command(Path::new(r"C:\Program Files\svcd\svc.exe"), "meow"),
                r#""C:\Program Files\svcd\svc.exe" ui --plugin meow"#
            );
        }

        #[test]
        fn the_relaunch_icon_uses_the_first_icon_in_the_file() {
            assert_eq!(
                super::relaunch_icon(Path::new(r"C:\icons\meow.ico")),
                r"C:\icons\meow.ico,0"
            );
        }

        #[test]
        fn a_plugin_window_carries_its_taskbar_identity_and_relaunch_data() {
            let window = TestWindow::new();
            super::apply_hwnd(
                window.0,
                "meow",
                "Meow",
                Some(Path::new(r"C:\svcd\svc.exe")),
                Some(Path::new(r"C:\icons\meow.ico")),
            );
            assert_eq!(
                super::read_string(window.0, &super::PKEY_APP_ID).as_deref(),
                Some("svcd.plugin.meow")
            );
            assert_eq!(
                super::read_string(window.0, &super::PKEY_DISPLAY_NAME).as_deref(),
                Some("Meow")
            );
            assert_eq!(
                super::read_string(window.0, &super::PKEY_RELAUNCH_COMMAND).as_deref(),
                Some(r#""C:\svcd\svc.exe" ui --plugin meow"#)
            );
            assert_eq!(
                super::read_string(window.0, &super::PKEY_RELAUNCH_ICON).as_deref(),
                Some(r"C:\icons\meow.ico,0")
            );
        }

        #[test]
        fn the_main_relaunch_command_opens_the_console() {
            assert_eq!(
                super::relaunch_main_command(Path::new(r"C:\svcd\svc.exe")),
                r#""C:\svcd\svc.exe" ui"#
            );
        }

        #[test]
        fn the_main_window_has_its_own_identity_and_brand_icon() {
            let window = TestWindow::new();
            super::apply_identity(
                window.0,
                "svcd.desktop",
                "svcd 服务",
                Some(r#""C:\svcd\svc.exe" ui"#),
                Some(r"C:\icons\svcd.ico,0"),
            );
            assert_eq!(
                super::read_string(window.0, &super::PKEY_APP_ID).as_deref(),
                Some("svcd.desktop")
            );
            assert_eq!(
                super::read_string(window.0, &super::PKEY_DISPLAY_NAME).as_deref(),
                Some("svcd 服务")
            );
            assert_eq!(
                super::read_string(window.0, &super::PKEY_RELAUNCH_COMMAND).as_deref(),
                Some(r#""C:\svcd\svc.exe" ui"#)
            );
            assert_eq!(
                super::read_string(window.0, &super::PKEY_RELAUNCH_ICON).as_deref(),
                Some(r"C:\icons\svcd.ico,0")
            );
        }

        #[test]
        fn two_plugin_windows_get_different_taskbar_identities() {
            let first = TestWindow::new();
            let second = TestWindow::new();
            super::apply_hwnd(first.0, "meow", "Meow", None, None);
            super::apply_hwnd(second.0, "plugin-store", "插件商店", None, None);
            assert_eq!(
                super::read_string(first.0, &super::PKEY_APP_ID).as_deref(),
                Some("svcd.plugin.meow")
            );
            assert_eq!(
                super::read_string(second.0, &super::PKEY_APP_ID).as_deref(),
                Some("svcd.plugin.plugin-store")
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plugin_window_gets_its_own_linux_class() {
        assert_eq!(linux_class("meow"), "svcd-plugin-meow");
        assert_ne!(linux_class("meow"), linux_class("plugin-store"));
        assert_eq!(LINUX_APP_CLASS, "svcd");
    }
}
