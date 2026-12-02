//! `RealSdk`: the `libloading` implementation of [`NativeSdk`] for
//! `direct_force_sdk_csharp.dll` (PLAN §4.2, `docs/sdk-findings.md` §2-3). **Owner: Agent A.**
//!
//! SAFETY NOTE: this module loads vendor code that talks to USB hardware. It is compiled and
//! checked statically (export names) but is **only exercised on the sim rig**. Nothing in the test
//! suite constructs a `RealSdk`.
//!
//! Chores replicated from the SWIG C# layer:
//! * every `char*`-returning export returns whatever the registered string callback returns, so we
//!   register one that copies into a thread-local buffer and hands that back;
//! * three exports return **wide** strings through a separate callback: `GetDeviceName`,
//!   `DeviceNode_friendly_name_get` and `OperationStatus_msg_get` (found on the rig: without that
//!   callback the first `friendly_name` call jumped to address 0). We register it too;
//! * native C++ exceptions are reported through callbacks (otherwise a bad argument crashes the
//!   process), so we register callbacks that record a thread-local "pending error", which every
//!   call wrapper takes after the call returns;
//! * returned `OperationStatus*` / `VrsDevicesVector*` are heap objects we must free.
//!
//! Callbacks never unwind across the FFI boundary (`catch_unwind`).

use std::{
    cell::RefCell,
    ffi::{CStr, CString, c_char, c_void},
    mem::ManuallyDrop,
    panic::{AssertUnwindSafe, catch_unwind},
    path::Path,
};

use libloading::os::windows::{LOAD_WITH_ALTERED_SEARCH_PATH, Library};

use super::ffi::{NativeDevice, NativeSdk, SdkStatus};

pub const SDK_DLL: &str = "direct_force_sdk_csharp.dll";

/// Set once the SDK DLL is loaded. It is never unloaded (see [`RealSdk`]), so from then on its
/// files are in use and a fresh extraction only takes effect after a restart.
static SDK_LOADED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether this process has loaded the SDK DLL.
pub fn sdk_loaded() -> bool {
    SDK_LOADED.load(std::sync::atomic::Ordering::Relaxed)
}

// ---------------------------------------------------------------- thread-local callback state

thread_local! {
    /// Backing store for the string returned by the string callback.
    static STRING_BUF: RefCell<CString> = RefCell::new(CString::default());
    /// Backing store (NUL-terminated UTF-16) for the wide-string callback.
    static WSTRING_BUF: RefCell<Vec<u16>> = RefCell::new(vec![0]);
    /// First exception message reported during the current call.
    static PENDING: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// Copy a native C string (NULL -> empty).
///
/// # Safety
/// `p` is NULL or a valid NUL-terminated string.
unsafe fn lossy(p: *const c_char) -> String {
    if p.is_null() {
        String::new()
    } else {
        unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
    }
}

/// Longest wide string we read (guards against a missing terminator).
const MAX_WIDE: usize = 64 * 1024;

/// Copy a native NUL-terminated UTF-16 string (NULL -> empty).
///
/// # Safety
/// `p` is NULL or a valid NUL-terminated UTF-16 string.
unsafe fn lossy_wide(p: *const u16) -> String {
    if p.is_null() {
        return String::new();
    }
    let mut len = 0;
    // SAFETY: the string is NUL-terminated; MAX_WIDE bounds the scan.
    while len < MAX_WIDE && unsafe { *p.add(len) } != 0 {
        len += 1;
    }
    // SAFETY: `len` units were just read.
    String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(p, len) })
}

fn set_pending(msg: String) {
    PENDING.with(|p| {
        let mut p = p.borrow_mut();
        if p.is_none() {
            *p = Some(msg);
        }
    });
}

/// SWIG string callback: native `const char*` in, a pointer valid until the next call on this
/// thread out. VERIFY on the rig that the native side does not free the returned pointer (the
/// CLR version returns `Marshal.StringToHGlobalAnsi`, which the native side also never frees).
extern "C" fn string_callback(s: *const c_char) -> *const c_char {
    catch_unwind(AssertUnwindSafe(|| {
        let owned = CString::new(unsafe { lossy(s) }.replace('\0', "")).unwrap_or_default();
        STRING_BUF.with(|b| {
            *b.borrow_mut() = owned;
            b.borrow().as_ptr()
        })
    }))
    .unwrap_or(std::ptr::null())
}

/// SWIG wide-string callback: native `const wchar_t*` in, a pointer to our NUL-terminated
/// UTF-16 copy (valid until the next call on this thread) out.
extern "C" fn wstring_callback(s: *const u16) -> *const u16 {
    catch_unwind(AssertUnwindSafe(|| {
        let mut owned: Vec<u16> = unsafe { lossy_wide(s) }.encode_utf16().collect();
        owned.push(0);
        WSTRING_BUF.with(|b| {
            *b.borrow_mut() = owned;
            b.borrow().as_ptr()
        })
    }))
    .unwrap_or(std::ptr::null())
}

extern "C" fn wstring_exception_callback(msg: *const u16) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        set_pending(unsafe { lossy_wide(msg) });
    }));
}

extern "C" fn exception_callback(msg: *const c_char) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        set_pending(unsafe { lossy(msg) });
    }));
}

extern "C" fn argument_exception_callback(msg: *const c_char, param: *const c_char) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        let (msg, param) = unsafe { (lossy(msg), lossy(param)) };
        set_pending(if param.is_empty() {
            msg
        } else {
            format!("{msg} (parameter {param})")
        });
    }));
}

/// Run a native call; a pending exception recorded during it becomes the error.
fn guarded<T>(f: impl FnOnce() -> T) -> Result<T, String> {
    PENDING.with(|p| *p.borrow_mut() = None);
    let out = f();
    match PENDING.with(|p| p.borrow_mut().take()) {
        Some(msg) => Err(msg),
        None => Ok(out),
    }
}

// ------------------------------------------------------------------------------ symbol table

type ExcCb = extern "C" fn(*const c_char);
type ArgExcCb = extern "C" fn(*const c_char, *const c_char);
type Ptr = *mut c_void;

macro_rules! symbols {
    ($( $field:ident : $ty:ty = $name:literal ),+ $(,)?) => {
        /// Every export we call, resolved once at load time.
        struct Api {
            $( $field: $ty, )+
        }

        impl Api {
            /// # Safety
            /// The library must really be the VRS SDK (the signatures are declared by hand).
            unsafe fn resolve(lib: &Library) -> Result<Api, String> {
                Ok(Api {
                    $( $field: {
                        let sym = unsafe { lib.get::<$ty>($name) }
                            .map_err(|e| format!(
                                "the VRS SDK DLL does not export '{}' (SDK version changed?): {e}",
                                $name
                            ))?;
                        *sym
                    }, )+
                })
            }
        }
    };
}

symbols! {
    register_string: unsafe extern "C" fn(extern "C" fn(*const c_char) -> *const c_char)
        = "SWIGRegisterStringCallback_DirectForceSdk",
    register_exceptions: unsafe extern "C" fn(
            ExcCb, ExcCb, ExcCb, ExcCb, ExcCb, ExcCb, ExcCb, ExcCb, ExcCb, ExcCb, ExcCb,
        ) = "SWIGRegisterExceptionCallbacks_DirectForceSdk",
    register_arg_exceptions: unsafe extern "C" fn(ArgExcCb, ArgExcCb, ArgExcCb)
        = "SWIGRegisterExceptionArgumentCallbacks_DirectForceSdk",
    register_wstring: unsafe extern "C" fn(extern "C" fn(*const u16) -> *const u16)
        = "SWIGRegisterWStringCallback_DirectForceSdk",
    register_wstring_exception: unsafe extern "C" fn(extern "C" fn(*const u16))
        = "SWIGRegisterWStringExceptionCallback_DirectForceSdk",

    initialize: unsafe extern "C" fn() -> u32 = "CSharp_Initialize",
    get_devices_list: unsafe extern "C" fn() -> Ptr = "CSharp_GetDevicesList",
    devices_size: unsafe extern "C" fn(Ptr) -> u32 = "CSharp_VrsDevicesVector_size",
    devices_getitem: unsafe extern "C" fn(Ptr, i32) -> Ptr = "CSharp_VrsDevicesVector_getitem",
    delete_devices: unsafe extern "C" fn(Ptr) = "CSharp_delete_VrsDevicesVector",
    node_idx: unsafe extern "C" fn(Ptr) -> u32 = "CSharp_DeviceNode_idx_get",
    // These three return wide strings (wide-string callback), see the module docs.
    node_friendly_name: unsafe extern "C" fn(Ptr) -> *const u16
        = "CSharp_DeviceNode_friendly_name_get",
    device_name: unsafe extern "C" fn(u32) -> *const u16 = "CSharp_GetDeviceName",

    load_settings: unsafe extern "C" fn(u32) -> Ptr = "CSharp_LoadSettingsSync",
    update_settings: unsafe extern "C" fn(u32) -> Ptr = "CSharp_UpdateSettingsSync",
    status_code: unsafe extern "C" fn(Ptr) -> i32 = "CSharp_OperationStatus_code_get",
    status_msg: unsafe extern "C" fn(Ptr) -> *const u16 = "CSharp_OperationStatus_msg_get",
    delete_status: unsafe extern "C" fn(Ptr) = "CSharp_delete_OperationStatus",

    profiles_number: unsafe extern "C" fn(u32) -> i32 = "CSharp_GetProfilesNumber",
    profile_name: unsafe extern "C" fn(u32, u32) -> *const c_char = "CSharp_GetProfileName",
    current_profile: unsafe extern "C" fn(u32) -> i32 = "CSharp_GetCurrentProfile",
    set_current_profile: unsafe extern "C" fn(u32, u32) -> u32 = "CSharp_SetCurrentProfile",

    cal_number: unsafe extern "C" fn(u32) -> i32 = "CSharp_GetCalibrationProfilesNumber",
    cal_name: unsafe extern "C" fn(u32, u32) -> *const c_char
        = "CSharp_GetCalibrationProfileName",
    cal_current: unsafe extern "C" fn(u32) -> i32 = "CSharp_GetCurrentCalibrationProfile",
    cal_set_current: unsafe extern "C" fn(u32, u32) -> u32
        = "CSharp_SetCurrentCalibrationProfile",
}

/// The loaded SDK. Keep it on the single worker thread (never `Sync`).
pub struct RealSdk {
    api: Api,
    // Must outlive `api` (its function pointers point into this module). Deliberately never
    // unloaded: the SDK runs its own device polling threads that would crash if the module
    // vanished under them (e.g. at process exit).
    _lib: ManuallyDrop<Library>,
}

impl RealSdk {
    /// Load `direct_force_sdk_csharp.dll` from `sdk_dir` (the sibling `msvcp140.dll`,
    /// `VCRUNTIME140*.dll` come from the same directory), resolve every export and register the
    /// callbacks. Does **not** call `Initialize()`.
    pub fn load(sdk_dir: &Path) -> Result<RealSdk, String> {
        let dll = std::path::absolute(sdk_dir.join(SDK_DLL))
            .map_err(|e| format!("bad SDK path {}: {e}", crate::core::paths::display(sdk_dir)))?;
        if !dll.is_file() {
            return Err(format!("{} not found", crate::core::paths::display(&dll)));
        }
        // LOAD_WITH_ALTERED_SEARCH_PATH: dependencies are searched next to the DLL, so the
        // extracted VC runtime DLLs resolve. The path must be absolute.
        tracing::info!("VRS SDK: loading {}", dll.display());
        let lib = unsafe { Library::load_with_flags(&dll, LOAD_WITH_ALTERED_SEARCH_PATH) }
            .map_err(|e| format!("cannot load {}: {e}", crate::core::paths::display(&dll)))?;
        // On a resolve error `lib` is dropped (unloaded) again, so only flag it after that.
        let api = unsafe { Api::resolve(&lib) }?;
        SDK_LOADED.store(true, std::sync::atomic::Ordering::Relaxed);
        tracing::info!("VRS SDK: exports resolved; registering callbacks");
        // Callbacks must be in place before the first call that can return a string or throw.
        unsafe {
            (api.register_string)(string_callback);
            (api.register_exceptions)(
                exception_callback,
                exception_callback,
                exception_callback,
                exception_callback,
                exception_callback,
                exception_callback,
                exception_callback,
                exception_callback,
                exception_callback,
                exception_callback,
                exception_callback,
            );
            (api.register_arg_exceptions)(
                argument_exception_callback,
                argument_exception_callback,
                argument_exception_callback,
            );
            (api.register_wstring)(wstring_callback);
            (api.register_wstring_exception)(wstring_exception_callback);
        }
        tracing::info!("VRS SDK: callbacks registered");
        Ok(RealSdk {
            api,
            _lib: ManuallyDrop::new(lib),
        })
    }

    /// Read the string returned by a `char*` export. Must be called right after it returns.
    fn text(p: *const c_char) -> String {
        // SAFETY: `p` is the pointer our string callback returned (thread-local buffer) or NULL.
        unsafe { lossy(p) }
    }

    /// Read the string returned by a `wchar_t*` export. Must be called right after it returns.
    fn wtext(p: *const u16) -> String {
        // SAFETY: `p` is the pointer our wide-string callback returned (thread-local) or NULL.
        unsafe { lossy_wide(p) }
    }

    /// Read code/message of an `OperationStatus*` and free it.
    fn take_status(&self, st: Ptr) -> Result<SdkStatus, String> {
        if st.is_null() {
            return Err("the SDK returned a null OperationStatus".into());
        }
        // SAFETY: `st` is a live heap object we own until `delete_status`.
        let out = guarded(|| unsafe {
            let code = (self.api.status_code)(st);
            let msg = Self::wtext((self.api.status_msg)(st));
            SdkStatus { code, msg }
        });
        unsafe { (self.api.delete_status)(st) };
        out
    }
}

impl NativeSdk for RealSdk {
    fn initialize(&mut self) -> Result<bool, String> {
        guarded(|| unsafe { (self.api.initialize)() != 0 })
    }

    fn devices(&mut self) -> Result<Vec<NativeDevice>, String> {
        let vec = guarded(|| unsafe { (self.api.get_devices_list)() })?;
        if vec.is_null() {
            return Err("GetDevicesList returned null".into());
        }
        // Copy every node out before freeing the vector (getitem returns borrowed pointers).
        let out = guarded(|| unsafe {
            let n = (self.api.devices_size)(vec);
            let mut devices = Vec::new();
            for i in 0..n {
                let node = (self.api.devices_getitem)(vec, i as i32);
                if node.is_null() {
                    continue;
                }
                let idx = (self.api.node_idx)(node);
                let friendly_name = Self::wtext((self.api.node_friendly_name)(node));
                devices.push(NativeDevice { idx, friendly_name });
            }
            devices
        });
        unsafe { (self.api.delete_devices)(vec) };
        out
    }

    fn device_name(&mut self, dev: u32) -> Result<String, String> {
        guarded(|| Self::wtext(unsafe { (self.api.device_name)(dev) }))
    }

    fn load_settings(&mut self, dev: u32) -> Result<SdkStatus, String> {
        let st = guarded(|| unsafe { (self.api.load_settings)(dev) })?;
        self.take_status(st)
    }

    fn update_settings(&mut self, dev: u32) -> Result<SdkStatus, String> {
        let st = guarded(|| unsafe { (self.api.update_settings)(dev) })?;
        self.take_status(st)
    }

    fn profiles_number(&mut self, dev: u32) -> Result<i32, String> {
        guarded(|| unsafe { (self.api.profiles_number)(dev) })
    }

    fn profile_name(&mut self, dev: u32, idx: u32) -> Result<String, String> {
        guarded(|| Self::text(unsafe { (self.api.profile_name)(dev, idx) }))
    }

    fn current_profile(&mut self, dev: u32) -> Result<i32, String> {
        guarded(|| unsafe { (self.api.current_profile)(dev) })
    }

    fn set_current_profile(&mut self, dev: u32, idx: u32) -> Result<bool, String> {
        guarded(|| unsafe { (self.api.set_current_profile)(dev, idx) != 0 })
    }

    fn calibration_profiles_number(&mut self, dev: u32) -> Result<i32, String> {
        guarded(|| unsafe { (self.api.cal_number)(dev) })
    }

    fn calibration_profile_name(&mut self, dev: u32, idx: u32) -> Result<String, String> {
        guarded(|| Self::text(unsafe { (self.api.cal_name)(dev, idx) }))
    }

    fn current_calibration_profile(&mut self, dev: u32) -> Result<i32, String> {
        guarded(|| unsafe { (self.api.cal_current)(dev) })
    }

    fn set_current_calibration_profile(&mut self, dev: u32, idx: u32) -> Result<bool, String> {
        guarded(|| unsafe { (self.api.cal_set_current)(dev, idx) != 0 })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn load_reports_a_missing_dll_without_touching_anything() {
        let dir = tempfile::tempdir().unwrap();
        let err = RealSdk::load(dir.path()).err().unwrap();
        assert!(err.contains(SDK_DLL) && err.contains("not found"), "{err}");
    }

    #[test]
    fn callbacks_record_pending_errors_and_strings() {
        let msg = CString::new("Wrong option ID").unwrap();
        let r = guarded(|| exception_callback(msg.as_ptr()));
        assert_eq!(r, Err("Wrong option ID".to_string()));
        let param = CString::new("idx").unwrap();
        let r = guarded(|| argument_exception_callback(msg.as_ptr(), param.as_ptr()));
        assert_eq!(r, Err("Wrong option ID (parameter idx)".to_string()));
        // First error wins, later ones in the same call are ignored.
        let r = guarded(|| {
            exception_callback(msg.as_ptr());
            exception_callback(param.as_ptr());
        });
        assert_eq!(r, Err("Wrong option ID".to_string()));
        // A clean call has no stale error.
        assert_eq!(guarded(|| 7), Ok(7));

        let s = CString::new("Wheel Base").unwrap();
        let p = string_callback(s.as_ptr());
        assert_eq!(RealSdk::text(p), "Wheel Base");
        assert_eq!(RealSdk::text(string_callback(std::ptr::null())), "");
        assert_eq!(RealSdk::text(std::ptr::null()), "");
    }

    #[test]
    fn wide_string_callback_round_trips_and_handles_null() {
        let text: Vec<u16> = "VRS DirectForce Pro Wheel Base \u{e9}\0"
            .encode_utf16()
            .collect();
        let back = wstring_callback(text.as_ptr());
        assert_eq!(
            RealSdk::wtext(back),
            "VRS DirectForce Pro Wheel Base \u{e9}"
        );
        assert_eq!(RealSdk::wtext(wstring_callback(std::ptr::null())), "");
        assert_eq!(RealSdk::wtext(std::ptr::null()), "");
    }

    #[test]
    fn wide_exception_callback_records_a_pending_error() {
        let msg: Vec<u16> = "Wrong device index\0".encode_utf16().collect();
        let out = guarded(|| wstring_exception_callback(msg.as_ptr()));
        assert_eq!(out, Err("Wrong device index".to_string()));
    }
}
