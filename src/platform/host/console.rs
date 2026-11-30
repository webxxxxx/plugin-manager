//! Console ownership for the Windows multicall binary.
//!
//! Windows creates the console from the PE subsystem before `main` runs. The
//! binary stays console-subsystem so `cmd`/PowerShell wait for CLI commands and
//! their output is complete before the prompt returns. A shortcut launch owns
//! only its own console; `svc ui` frees that console as its first action, before
//! the event loop starts.

#[cfg(windows)]
pub(crate) fn hide_console_if_own() {
    use windows_sys::Win32::System::Console::{FreeConsole, GetConsoleProcessList};

    let mut processes = [0u32; 4];
    // SAFETY: the pointer/count describe this local array; the call writes at
    // most `processes.len()` pids and returns how many it found.
    let count = unsafe { GetConsoleProcessList(processes.as_mut_ptr(), processes.len() as u32) };
    if count == 1 {
        // SAFETY: this process owns the only attached console, so detaching it
        // cannot disturb a terminal that launched a CLI command.
        unsafe {
            FreeConsole();
        }
    }
}

#[cfg(not(windows))]
pub(crate) fn hide_console_if_own() {}
