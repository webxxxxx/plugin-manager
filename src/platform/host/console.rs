//! Console attachment for the GUI-subsystem multicall binary.
//!
//! Windows chooses whether to allocate a console from the PE subsystem, not
//! from the arguments. The desktop entry point must be a GUI image so a
//! shortcut launch never flashes a console, but `svc`/`svcd` are also ordinary
//! CLI commands. When those are started from a terminal, attach to the parent
//! console and fill in only the standard handles the parent did not redirect.

#[cfg(windows)]
pub(crate) fn attach_parent_console() {
    use windows_sys::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows_sys::Win32::System::Console::{
        AttachConsole, GetStdHandle, SetStdHandle, ATTACH_PARENT_PROCESS, STD_ERROR_HANDLE,
        STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
    };

    fn missing(handle: windows_sys::Win32::Foundation::HANDLE) -> bool {
        handle.is_null() || handle == INVALID_HANDLE_VALUE
    }

    fn open(name: &[u16]) -> windows_sys::Win32::Foundation::HANDLE {
        // SAFETY: the name is NUL-terminated and the other arguments are the
        // documented defaults; the returned handle stays open for the process
        // lifetime and is installed with SetStdHandle below.
        unsafe {
            CreateFileW(
                name.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null(),
                OPEN_EXISTING,
                0,
                std::ptr::null_mut(),
            )
        }
    }

    // SAFETY: each call only reads the process's standard handle for a
    // documented standard-device constant.
    let stdin = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
    // SAFETY: see the stdin read above.
    let stdout = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) };
    // SAFETY: see the stdin read above.
    let stderr = unsafe { GetStdHandle(STD_ERROR_HANDLE) };
    // Every stream was redirected (pipes from the daemon/tests), or already
    // has a console; attaching would replace handles we must preserve.
    if !missing(stdin) && !missing(stdout) && !missing(stderr) {
        return;
    }
    // SAFETY: ATTACH_PARENT_PROCESS only borrows the already-existing parent
    // console; failure means there is no console to attach to.
    if unsafe { AttachConsole(ATTACH_PARENT_PROCESS) } == 0 {
        return;
    }
    let conin: Vec<u16> = "CONIN$\0".encode_utf16().collect();
    let conout: Vec<u16> = "CONOUT$\0".encode_utf16().collect();
    if missing(stdin) {
        let handle = open(&conin);
        if !missing(handle) {
            // SAFETY: `handle` came from CreateFileW and stays open for the
            // process lifetime; installing it cannot free another handle.
            unsafe { SetStdHandle(STD_INPUT_HANDLE, handle) };
        }
    }
    if missing(stdout) {
        let handle = open(&conout);
        if !missing(handle) {
            // SAFETY: `handle` came from CreateFileW and stays open for the
            // process lifetime; installing it cannot free another handle.
            unsafe { SetStdHandle(STD_OUTPUT_HANDLE, handle) };
        }
    }
    if missing(stderr) {
        let handle = open(&conout);
        if !missing(handle) {
            // SAFETY: `handle` came from CreateFileW and stays open for the
            // process lifetime; installing it cannot free another handle.
            unsafe { SetStdHandle(STD_ERROR_HANDLE, handle) };
        }
    }
}

#[cfg(not(windows))]
pub(crate) fn attach_parent_console() {}
