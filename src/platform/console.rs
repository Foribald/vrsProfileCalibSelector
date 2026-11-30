//! The release exe uses the Windows GUI subsystem (no console window at autostart). For CLI
//! flags we attach to the parent shell's console, or allocate a new one, so output is visible.

use windows::Win32::{
    Foundation::{HANDLE, INVALID_HANDLE_VALUE},
    System::Console::{
        ATTACH_PARENT_PROCESS, AllocConsole, AttachConsole, GetStdHandle, STD_ERROR_HANDLE,
        STD_HANDLE, STD_OUTPUT_HANDLE, SetStdHandle,
    },
};

/// Make `println!`/`eprintln!` visible. Safe to call more than once. Output already redirected
/// to a file or pipe (`> out.txt`) is left alone.
pub fn attach() {
    // SAFETY: plain Win32 console calls with valid arguments.
    unsafe {
        if AttachConsole(ATTACH_PARENT_PROCESS).is_err() && AllocConsole().is_err() {
            return; // already has a console
        }
        for which in [STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
            if !std_handle_usable(which) {
                redirect_to_console(which);
            }
        }
    }
}

unsafe fn std_handle_usable(which: STD_HANDLE) -> bool {
    // SAFETY: GetStdHandle has no preconditions.
    match unsafe { GetStdHandle(which) } {
        Ok(h) => !h.is_invalid() && h != HANDLE::default() && h != INVALID_HANDLE_VALUE,
        Err(_) => false,
    }
}

unsafe fn redirect_to_console(which: STD_HANDLE) {
    use std::{fs::OpenOptions, os::windows::io::IntoRawHandle};
    if let Ok(file) = OpenOptions::new().write(true).open("CONOUT$") {
        // The handle is intentionally leaked: it must stay open for the process lifetime.
        let raw = HANDLE(file.into_raw_handle());
        // SAFETY: `raw` is a valid, open console handle.
        let _ = unsafe { SetStdHandle(which, raw) };
    }
}
