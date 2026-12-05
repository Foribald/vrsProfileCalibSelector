//! Log native crashes (access violations and the like) before Windows ends the process.
//!
//! A crash inside a vendor DLL does not unwind Rust code, so neither the panic hook nor normal
//! logging sees it. This filter writes the exception code, the faulting module and offset, the
//! thread and the call stack to the log, then lets Windows handle the crash as usual (Windows
//! Error Reporting, Event Viewer "Application Error").
//!
//! Stack frames are written as `module+0xoffset`, plus the function name when symbols are
//! found: the app's own `.pdb` next to the exe (or where it was built), and exported names for
//! Windows and vendor DLLs.

use std::ffi::c_void;

use windows::{
    Win32::{
        Foundation::{EXCEPTION_ACCESS_VIOLATION, HANDLE, HMODULE},
        System::{
            Diagnostics::Debug::{
                CONTEXT, EXCEPTION_POINTERS, EXCEPTION_RECORD, IMAGEHLP_LINEW64, ReadProcessMemory,
                RtlLookupFunctionEntry, RtlVirtualUnwind, SYMBOL_INFOW, SYMOPT_DEFERRED_LOADS,
                SYMOPT_FAIL_CRITICAL_ERRORS, SYMOPT_LOAD_LINES, SYMOPT_NO_PROMPTS, SYMOPT_UNDNAME,
                SetUnhandledExceptionFilter, SymFromAddrW, SymGetLineFromAddrW64, SymInitializeW,
                SymSetOptions, UNW_FLAG_NHANDLER,
            },
            LibraryLoader::{
                GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
                GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, GetModuleFileNameW,
                GetModuleHandleExW,
            },
            Threading::{GetCurrentProcess, GetCurrentThreadId},
        },
    },
    core::PCWSTR,
};

/// `EXCEPTION_CONTINUE_SEARCH`: let the default handling run after we logged.
const CONTINUE_SEARCH: i32 = 0;
/// Enough to see through the vendor DLL / Windows frames into the app's own code.
const MAX_FRAMES: usize = 48;

pub fn install() {
    // SAFETY: registers a process-wide filter function with the right signature.
    unsafe {
        SetUnhandledExceptionFilter(Some(filter));
    }
}

unsafe extern "system" fn filter(info: *const EXCEPTION_POINTERS) -> i32 {
    // Never let anything escape from here.
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: Windows passes valid exception pointers to the filter (or null in tests).
        let (record, context) = unsafe {
            match info.as_ref() {
                Some(i) => (i.ExceptionRecord.as_ref(), i.ContextRecord.as_ref()),
                None => (None, None),
            }
        };
        let (code, address) = match record {
            Some(rec) => (rec.ExceptionCode.0 as u32, rec.ExceptionAddress),
            None => (0, std::ptr::null_mut()),
        };
        let thread = std::thread::current();
        // SAFETY: no preconditions.
        let thread_id = unsafe { GetCurrentThreadId() };
        tracing::error!(
            "native crash: exception {code:#010x}{} at {address:p} in {} on thread '{}' ({thread_id})",
            record.map(access_violation_detail).unwrap_or_default(),
            module_of(address),
            thread.name().unwrap_or("unnamed"),
        );
        // First line logged: the stack walk below reads memory that may be damaged.
        if let Some(context) = context {
            let frames = walk_stack(context);
            let symbols = Symbols::init();
            for (i, &pc) in frames.iter().enumerate() {
                // Past the first frame, `pc` is a return address: look up the call before it.
                let lookup = if i == 0 { pc } else { pc.saturating_sub(1) };
                tracing::error!("  #{i:02} {}", symbols.describe(pc, lookup));
            }
        }
    });
    CONTINUE_SEARCH
}

/// For an access violation: what was being done to which address.
fn access_violation_detail(rec: &EXCEPTION_RECORD) -> String {
    if rec.ExceptionCode != EXCEPTION_ACCESS_VIOLATION || rec.NumberParameters < 2 {
        return String::new();
    }
    let what = match rec.ExceptionInformation[0] {
        0 => "reading",
        1 => "writing",
        8 => "executing",
        _ => "accessing",
    };
    format!(" ({what} {:#x})", rec.ExceptionInformation[1])
}

/// `CONTEXT` must be 16-byte aligned for the Rtl* functions (SSE stores); the `windows` crate
/// declares it with plain `repr(C)`.
#[repr(C, align(16))]
#[derive(Clone, Copy)]
struct AlignedContext(CONTEXT);

/// The return addresses of the crashed thread, starting at the faulting instruction.
#[cfg(target_arch = "x86_64")]
fn walk_stack(start: &CONTEXT) -> Vec<u64> {
    let mut aligned = AlignedContext(*start);
    let context = &mut aligned.0;
    let mut frames = Vec::with_capacity(MAX_FRAMES);
    while frames.len() < MAX_FRAMES && context.Rip != 0 {
        let pc = context.Rip;
        let previous_sp = context.Rsp;
        frames.push(pc);
        let mut image_base = 0u64;
        // SAFETY: looks up unwind data for an address; returns null when there is none.
        let entry = unsafe { RtlLookupFunctionEntry(pc, &mut image_base, None) };
        if entry.is_null() {
            // A leaf function, or a call to an invalid address (e.g. 0): the return address is
            // on top of the stack. Read it in a way that fails instead of faulting again.
            let Some(ret) = read_u64(context.Rsp) else {
                break;
            };
            context.Rip = ret;
            context.Rsp += 8;
        } else {
            let mut handler_data = std::ptr::null_mut();
            let mut establisher_frame = 0u64;
            // SAFETY: `entry` belongs to the module at `image_base` and contains `pc`;
            // `context` is our own copy.
            unsafe {
                RtlVirtualUnwind(
                    UNW_FLAG_NHANDLER,
                    image_base,
                    pc,
                    entry,
                    context,
                    &mut handler_data,
                    &mut establisher_frame,
                    None,
                );
            }
        }
        // The stack only grows towards lower addresses: anything else is a broken walk.
        if context.Rsp <= previous_sp {
            break;
        }
    }
    frames
}

#[cfg(not(target_arch = "x86_64"))]
fn walk_stack(_start: &CONTEXT) -> Vec<u64> {
    Vec::new()
}

/// Read 8 bytes of this process's memory without faulting on a bad address.
#[cfg(target_arch = "x86_64")]
fn read_u64(address: u64) -> Option<u64> {
    let mut value = 0u64;
    let mut read = 0usize;
    // SAFETY: ReadProcessMemory validates the source range and writes at most 8 bytes to
    // `value`.
    unsafe {
        ReadProcessMemory(
            GetCurrentProcess(),
            address as *const c_void,
            (&mut value as *mut u64).cast(),
            8,
            Some(&mut read),
        )
    }
    .ok()
    .filter(|_| read == 8)
    .map(|_| value)
}

/// Function names from DbgHelp.
struct Symbols {
    process: HANDLE,
}

impl Symbols {
    fn init() -> Self {
        // SAFETY: no preconditions.
        let process = unsafe { GetCurrentProcess() };
        // The exe's folder first, so a .pdb copied next to the exe is found.
        let search: Vec<u16> = std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(|dir| dir.as_os_str().to_owned()))
            .map(|dir| dir.encode_wide_nul())
            .unwrap_or_else(|| vec![0]);
        // SAFETY: plain DbgHelp setup for this process; `search` is NUL-terminated. A second
        // initialisation (e.g. by a Rust panic backtrace) fails harmlessly.
        unsafe {
            SymSetOptions(
                SYMOPT_UNDNAME
                    | SYMOPT_DEFERRED_LOADS
                    | SYMOPT_LOAD_LINES
                    | SYMOPT_FAIL_CRITICAL_ERRORS
                    | SYMOPT_NO_PROMPTS,
            );
            let _ = SymInitializeW(process, PCWSTR(search.as_ptr()), true);
        }
        Self { process }
    }

    /// `module+0xoffset function+0xdisp (file:line)`, with whatever parts are known.
    fn describe(&self, pc: u64, lookup: u64) -> String {
        let mut text = module_and_offset(pc);
        if let Some(name) = self.function(lookup) {
            text.push(' ');
            text.push_str(&name);
        }
        if let Some(line) = self.line(lookup) {
            text.push_str(&format!(" ({line})"));
        }
        text
    }

    fn function(&self, address: u64) -> Option<String> {
        const MAX_NAME: usize = 512;
        // SYMBOL_INFOW followed by room for the name, 8-byte aligned.
        let mut buffer =
            vec![0u64; (std::mem::size_of::<SYMBOL_INFOW>() + MAX_NAME * 2).div_ceil(8)];
        let info = buffer.as_mut_ptr().cast::<SYMBOL_INFOW>();
        let mut displacement = 0u64;
        // SAFETY: `info` points to a zeroed buffer large enough for the struct plus MAX_NAME
        // UTF-16 units, as announced in MaxNameLen.
        unsafe {
            (*info).SizeOfStruct = std::mem::size_of::<SYMBOL_INFOW>() as u32;
            (*info).MaxNameLen = MAX_NAME as u32;
            SymFromAddrW(self.process, address, Some(&mut displacement), info).ok()?;
            let len = ((*info).NameLen as usize).min(MAX_NAME);
            let name =
                String::from_utf16_lossy(std::slice::from_raw_parts((*info).Name.as_ptr(), len));
            // Rust names come mangled ("_RNv..."); "{:#}" leaves out the hash suffix.
            Some(format!(
                "{:#}+{displacement:#x}",
                rustc_demangle::demangle(&name)
            ))
        }
    }

    fn line(&self, address: u64) -> Option<String> {
        let mut line = IMAGEHLP_LINEW64 {
            SizeOfStruct: std::mem::size_of::<IMAGEHLP_LINEW64>() as u32,
            ..Default::default()
        };
        let mut displacement = 0u32;
        // SAFETY: `line` is a valid, sized output struct; the returned file name is owned by
        // DbgHelp and read right away.
        unsafe {
            SymGetLineFromAddrW64(self.process, address, &mut displacement, &mut line).ok()?;
            let file = line.FileName.to_string().ok()?;
            Some(format!("{}:{}", short_source_path(&file), line.LineNumber))
        }
    }
}

/// Keep source paths short and free of user folders: from `src\` on for the app's own files,
/// the crate folder for dependencies, else the file name.
fn short_source_path(file: &str) -> &str {
    let lower = file.to_ascii_lowercase();
    for marker in ["\\registry\\src\\", "\\git\\checkouts\\"] {
        if let Some(i) = lower.find(marker) {
            // Skip "<index-name>\" after the marker.
            let rest = &file[i + marker.len()..];
            return rest
                .split_once('\\')
                .map_or(rest, |(_, crate_path)| crate_path);
        }
    }
    if let Some(i) = lower.rfind("\\src\\") {
        return &file[i + 1..];
    }
    file.rsplit(['\\', '/']).next().unwrap_or(file)
}

trait EncodeWideNul {
    fn encode_wide_nul(&self) -> Vec<u16>;
}

impl EncodeWideNul for std::ffi::OsString {
    fn encode_wide_nul(&self) -> Vec<u16> {
        use std::os::windows::ffi::OsStrExt;
        self.encode_wide().chain(std::iter::once(0)).collect()
    }
}

/// The module containing `address` and its base address.
fn module_containing(address: *mut c_void) -> Option<(HMODULE, String)> {
    let mut module = HMODULE::default();
    // SAFETY: with FROM_ADDRESS the "name" argument is an address inside the module;
    // UNCHANGED_REFCOUNT means we must not (and do not) free the handle.
    unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            PCWSTR(address as *const u16),
            &mut module,
        )
    }
    .ok()?;
    let mut buf = [0u16; 512];
    // SAFETY: `buf` is a valid output buffer.
    let len = unsafe { GetModuleFileNameW(Some(module), &mut buf) } as usize;
    Some((module, String::from_utf16_lossy(&buf[..len.min(buf.len())])))
}

/// Full file name of the module that contains `address`, or "unknown module".
fn module_of(address: *mut c_void) -> String {
    module_containing(address).map_or_else(|| "unknown module".into(), |(_, path)| path)
}

/// `ntdll.dll+0x6a12d`: the module's file name and the offset inside it, which stays the same
/// from run to run (unlike the address).
fn module_and_offset(address: u64) -> String {
    match module_containing(address as *mut c_void) {
        Some((module, path)) => {
            let name = path.rsplit('\\').next().unwrap_or(&path);
            format!("{name}+{:#x}", address - module.0 as u64)
        }
        None => format!("{address:#x}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// DbgHelp is single-threaded; tests run in parallel.
    static DBGHELP: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn filter_survives_missing_exception_info_and_lets_windows_continue() {
        // SAFETY: the filter accepts a null pointer.
        assert_eq!(unsafe { filter(std::ptr::null()) }, CONTINUE_SEARCH);
    }

    #[test]
    fn module_of_names_the_module_containing_an_address() {
        let address = module_of as *const () as *mut c_void;
        let name = module_of(address).to_lowercase();
        assert!(name.ends_with(".exe"), "{name}");
        assert_eq!(module_of(std::ptr::null_mut()), "unknown module");
    }

    #[test]
    fn offsets_are_relative_to_the_module() {
        let text = module_and_offset(module_of as *const () as u64).to_lowercase();
        assert!(text.contains(".exe+0x"), "{text}");
        assert_eq!(module_and_offset(0), "0x0");
    }

    #[test]
    fn functions_are_named_from_the_pdb() {
        let _one_at_a_time = DBGHELP.lock().unwrap_or_else(|p| p.into_inner());
        let symbols = Symbols::init();
        let address = module_and_offset as *const () as u64;
        let text = symbols.describe(address, address);
        assert!(text.contains("module_and_offset"), "{text}");
        assert!(text.contains("crash.rs:"), "{text}");
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn the_stack_walk_reaches_the_callers() {
        #[inline(never)]
        fn capture() -> Vec<u64> {
            let mut context = AlignedContext(CONTEXT::default());
            // SAFETY: RtlCaptureContext fills the given (aligned) CONTEXT for this thread.
            unsafe {
                windows::Win32::System::Diagnostics::Debug::RtlCaptureContext(&mut context.0)
            };
            walk_stack(&context.0)
        }
        let frames = capture();
        let _one_at_a_time = DBGHELP.lock().unwrap_or_else(|p| p.into_inner());
        let symbols = Symbols::init();
        let names: Vec<String> = frames
            .iter()
            .map(|&pc| symbols.describe(pc, pc.saturating_sub(1)))
            .collect();
        assert!(
            names
                .iter()
                .any(|n| n.contains("the_stack_walk_reaches_the_callers")),
            "{names:#?}"
        );
    }

    #[test]
    fn access_violations_say_what_was_accessed() {
        let mut rec = EXCEPTION_RECORD {
            ExceptionCode: EXCEPTION_ACCESS_VIOLATION,
            NumberParameters: 2,
            ..Default::default()
        };
        rec.ExceptionInformation[0] = 0;
        rec.ExceptionInformation[1] = 0x18;
        assert_eq!(access_violation_detail(&rec), " (reading 0x18)");
        rec.ExceptionInformation[0] = 8;
        assert_eq!(access_violation_detail(&rec), " (executing 0x18)");
        rec.ExceptionCode.0 = 0xc000_0374_u32 as i32;
        assert_eq!(access_violation_detail(&rec), "");
    }

    #[test]
    fn rust_names_as_dbghelp_returns_them_are_demangled() {
        // A release build's public symbol, as SymFromAddrW returned it (no leading '_').
        let name = "RNvCsdwT9mPAAzCW_23VrsProfileCalibSelector4main";
        assert_eq!(
            format!("{:#}", rustc_demangle::demangle(name)),
            "VrsProfileCalibSelector::main"
        );
    }

    #[test]
    fn source_paths_drop_user_folders() {
        assert_eq!(
            short_source_path(r"C:\dev\app\src\platform\crash.rs"),
            r"src\platform\crash.rs"
        );
        assert_eq!(
            short_source_path(
                r"C:\Users\x\.cargo\registry\src\index.crates.io-1949cf8c6b5b557f\winit-0.30.13\src\a.rs"
            ),
            r"winit-0.30.13\src\a.rs"
        );
        assert_eq!(short_source_path(r"D:\a\_work\1\s\minkernel\x.c"), "x.c");
    }
}
