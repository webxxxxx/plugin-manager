//! Small platform calls the shell needs: hide a shortcut-launched console and
//! open an external URL in the user's browser.

#[cfg(windows)]
pub(crate) fn hide_console_if_own() {
    use windows_sys::Win32::System::Console::{FreeConsole, GetConsoleProcessList};
    let mut processes = [0u32; 4];
    // SAFETY: the pointer and count describe the local array; the call writes
    // at most `processes.len()` pids and returns the number written.
    let count = unsafe { GetConsoleProcessList(processes.as_mut_ptr(), processes.len() as u32) };
    if count == 1 {
        // SAFETY: this process owns the only attached console, so detaching it
        // does not disturb a terminal that launched the shortcut.
        unsafe {
            FreeConsole();
        }
    }
}

#[cfg(not(windows))]
pub(crate) fn hide_console_if_own() {}

/// Is `pid` still alive? The single-instance lock uses this so a live client
/// older than the stale threshold is not replaced by a second tray.
pub(crate) fn process_alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        crate::platform::host::process::alive(pid)
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
        use windows_sys::Win32::System::Threading::{
            GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };
        // SAFETY: OpenProcess returns a handle we own and close below.
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if handle.is_null() {
            return false;
        }
        let mut code: u32 = 0;
        // SAFETY: the handle is valid and `code` points at a live local u32.
        let ok = unsafe { GetExitCodeProcess(handle, &mut code) };
        // SAFETY: the handle came from OpenProcess and is closed once here.
        unsafe {
            CloseHandle(handle);
        }
        ok != 0 && code == STILL_ACTIVE as u32
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = pid;
        false
    }
}

#[cfg(windows)]
pub(crate) fn system_open(url: &str) -> Result<(), String> {
    use std::ptr;
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    fn wide(value: &str) -> Vec<u16> {
        value.encode_utf16().chain(std::iter::once(0)).collect()
    }
    let operation = wide("open");
    let file = wide(url);
    // SAFETY: both strings are NUL-terminated and outlive the call; a null
    // parent/directory/parameter set is explicitly allowed by ShellExecuteW.
    let result = unsafe {
        ShellExecuteW(
            ptr::null_mut(),
            operation.as_ptr(),
            file.as_ptr(),
            ptr::null(),
            ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    if result as isize > 32 {
        Ok(())
    } else {
        Err(format!("ShellExecuteW failed for {url}"))
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn system_open(url: &str) -> Result<(), String> {
    std::process::Command::new("open")
        .arg(url)
        .spawn()
        .map(|_| ())
        .map_err(|error| format!("cannot run open: {error}"))
}

#[cfg(all(unix, not(target_os = "macos")))]
pub(crate) fn system_open(url: &str) -> Result<(), String> {
    std::process::Command::new("xdg-open")
        .arg(url)
        .spawn()
        .map(|_| ())
        .map_err(|error| format!("cannot run xdg-open: {error}"))
}

#[cfg(not(any(windows, unix)))]
pub(crate) fn system_open(_url: &str) -> Result<(), String> {
    Err("opening URLs is not implemented on this target".into())
}
