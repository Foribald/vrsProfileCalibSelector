//! Log native crashes (access violations and the like) before Windows ends the process.
//!
//! A crash inside a vendor DLL does not unwind Rust code, so neither the panic hook nor normal
//! logging sees it. This filter writes one log line with the exception code, the address and the
//! module (DLL) it happened in, then lets Windows handle the crash as usual (Windows Error
//! Reporting, Event Viewer "Application Error").

use windows::{
    Win32::{
        Foundation::HMODULE,
        System::{
            Diagnostics::Debug::{EXCEPTION_POINTERS, SetUnhandledExceptionFilter},
            LibraryLoader::{
                GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
                GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, GetModuleFileNameW,
                GetModuleHandleExW,
            },
        },
    },
    core::PCWSTR,
};

/// `EXCEPTION_CONTINUE_SEARCH`: let the default handling run after we logged.
const CONTINUE_SEARCH: i32 = 0;

pub fn install() {
    // SAFETY: registers a process-wide filter function with the right signature.
    unsafe {
        SetUnhandledExceptionFilter(Some(filter));
    }
}

unsafe extern "system" fn filter(info: *const EXCEPTION_POINTERS) -> i32 {
    // Never let anything escape from here.
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: Windows passes valid exception pointers to the filter.
        let (code, address) = unsafe {
            match info.as_ref().and_then(|i| i.ExceptionRecord.as_ref()) {
                Some(rec) => (rec.ExceptionCode.0 as u32, rec.ExceptionAddress),
                None => (0, std::ptr::null_mut()),
            }
        };
        tracing::error!(
            "native crash: exception {code:#010x} at {address:p} in {}",
            module_of(address)
        );
    });
    CONTINUE_SEARCH
}

/// File name of the module that contains `address`, or "unknown".
fn module_of(address: *mut core::ffi::c_void) -> String {
    let mut module = HMODULE::default();
    // SAFETY: with FROM_ADDRESS the "name" argument is an address inside the module;
    // UNCHANGED_REFCOUNT means we must not (and do not) free the handle.
    let found = unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            PCWSTR(address as *const u16),
            &mut module,
        )
    };
    if found.is_err() {
        return "unknown module".into();
    }
    let mut buf = [0u16; 512];
    // SAFETY: `buf` is a valid output buffer.
    let len = unsafe { GetModuleFileNameW(Some(module), &mut buf) } as usize;
    String::from_utf16_lossy(&buf[..len.min(buf.len())])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filter_survives_missing_exception_info_and_lets_windows_continue() {
        // SAFETY: the filter accepts a null pointer.
        assert_eq!(unsafe { filter(std::ptr::null()) }, CONTINUE_SEARCH);
    }

    #[test]
    fn module_of_names_the_module_containing_an_address() {
        let address = module_of as *const () as *mut core::ffi::c_void;
        let name = module_of(address).to_lowercase();
        assert!(name.ends_with(".exe"), "{name}");
        assert_eq!(module_of(std::ptr::null_mut()), "unknown module");
    }
}
