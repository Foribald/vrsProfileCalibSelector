//! Event-driven controller buttons and keyboard keys through the Windows Raw Input API
//! (`WM_INPUT`).
//!
//! A message-only window registers for raw input from HID joysticks, gamepads and multi-axis
//! controllers and from the keyboard, with `RIDEV_INPUTSINK` (input arrives while a game has
//! focus) and `RIDEV_DEVNOTIFY` (plug / unplug messages). The thread sleeps in `GetMessageW`;
//! Windows wakes it only when a device actually sends a report, a key goes down or up, or a
//! controller is plugged in or removed. Nothing is polled.
//!
//! * Controller reports are decoded with `HidP_GetUsages` on the Button usage page; a button that
//!   is in this report but was not in the previous one is a press (button N = HID usage N, the
//!   same numbering WinMM used). Reports without buttons (other report IDs) are ignored.
//! * Keys: a key-down that is not an auto-repeat is a press; left/right Shift, Ctrl and Alt are
//!   told apart. Only bound keys reach the engine; "Press to bind" sees every bindable key.
//! * The connected controllers are kept up to date from the plug/unplug messages, so wheel
//!   presence for auto calibration costs nothing.
//!
//! The previous state of a device is unknown until its first report, so it counts as "nothing
//! pressed": a button already held when the app starts fires once on the next report.

use std::{
    cell::RefCell,
    collections::{HashMap, hash_map::Entry},
    sync::{
        Mutex, RwLock,
        atomic::{AtomicBool, AtomicIsize, Ordering},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use crossbeam_channel::{RecvTimeoutError, Sender, bounded};
use windows::{
    Win32::{
        Devices::HumanInterfaceDevice::{
            HID_USAGE_GENERIC_GAMEPAD, HID_USAGE_GENERIC_JOYSTICK, HID_USAGE_GENERIC_KEYBOARD,
            HID_USAGE_GENERIC_MULTI_AXIS_CONTROLLER, HID_USAGE_PAGE_BUTTON, HID_USAGE_PAGE_GENERIC,
            HIDP_STATUS_SUCCESS, HidD_GetProductString, HidD_GetSerialNumberString, HidP_GetUsages,
            HidP_Input, HidP_MaxUsageListLength, PHIDP_PREPARSED_DATA,
        },
        Foundation::{CloseHandle, HANDLE, HINSTANCE, HWND, LPARAM, LRESULT, WPARAM},
        Storage::FileSystem::{
            CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE,
            OPEN_EXISTING,
        },
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Input::{
                GetRawInputData, GetRawInputDeviceInfoW, GetRawInputDeviceList,
                GetRegisteredRawInputDevices, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE,
                RAWINPUTDEVICELIST, RAWINPUTHEADER, RID_DEVICE_INFO, RID_INPUT, RIDEV_DEVNOTIFY,
                RIDEV_INPUTSINK, RIDI_DEVICEINFO, RIDI_DEVICENAME, RIDI_PREPARSEDDATA, RIM_TYPEHID,
                RIM_TYPEKEYBOARD, RegisterRawInputDevices,
            },
            WindowsAndMessaging::{
                CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
                HWND_MESSAGE, MSG, PostMessageW, PostQuitMessage, RegisterClassExW,
                WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_CLOSE, WM_DESTROY, WM_INPUT,
                WM_INPUT_DEVICE_CHANGE, WNDCLASSEXW,
            },
        },
    },
    core::{PCWSTR, w},
};

use super::keyboard::{KeySet, is_bindable, watched_keys};
use crate::core::types::{DeviceSignature, EngineEvent, InputEvent};

/// The input window (`0` while the thread is not running).
static WINDOW: AtomicIsize = AtomicIsize::new(0);
/// Connected game controllers (`None` while the thread is not running).
static CONNECTED: RwLock<Option<Vec<DeviceSignature>>> = RwLock::new(None);
/// "Press to bind" listener: every press is also sent here while it is set.
static CAPTURE: Mutex<Option<Sender<(DeviceSignature, u8)>>> = Mutex::new(None);

/// Re-register the input window (see [`reclaim_keyboard`]).
const WM_RECLAIM: u32 = WM_APP + 1;

const GIDC_ARRIVAL: usize = 1;
const GIDC_REMOVAL: usize = 2;
const RI_KEY_BREAK: u16 = 1;
const RI_KEY_E0: u16 = 2;

// ------------------------------------------------------------------------------- public API

/// Whether the raw-input thread is running.
pub fn running() -> bool {
    CONNECTED
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .is_some()
}

/// Game controllers connected right now (`None` while the thread is not running).
pub fn connected() -> Option<Vec<DeviceSignature>> {
    CONNECTED.read().unwrap_or_else(|p| p.into_inner()).clone()
}

/// Start the raw-input thread; it sends `EngineEvent::Input` for presses until [`stop`].
pub fn spawn(events: Sender<EngineEvent>) -> JoinHandle<()> {
    std::thread::Builder::new()
        .name("input".into())
        .spawn(move || {
            if let Err(e) = run(events) {
                tracing::error!("raw input unavailable: {e}");
            }
        })
        .expect("failed to spawn input thread")
}

/// Ask the raw-input thread to exit.
pub fn stop() {
    let hwnd = WINDOW.load(Ordering::SeqCst);
    if hwnd != 0 {
        // SAFETY: posting to a window handle we created; a stale handle only returns an error.
        let _ = unsafe { PostMessageW(Some(HWND(hwnd as *mut _)), WM_CLOSE, WPARAM(0), LPARAM(0)) };
    }
}

/// Take keyboard raw input back for the input thread. Windows keeps one raw-input target per
/// device type and process, and the settings window's event loop (winit) registers its own
/// window for keyboard and mouse when it is created, which silently stops bound keys from
/// reaching us. Call this once that event loop exists. Only the keyboard and controllers are
/// registered again; the mouse stays with the window.
pub fn reclaim_keyboard() {
    let hwnd = WINDOW.load(Ordering::SeqCst);
    if hwnd != 0 {
        // SAFETY: posting to a window handle we created; a stale handle only returns an error.
        let _ =
            unsafe { PostMessageW(Some(HWND(hwnd as *mut _)), WM_RECLAIM, WPARAM(0), LPARAM(0)) };
    }
}

/// The window keyboard raw input goes to in this process (`Some(0)`: the focused window,
/// `None`: keyboard not registered).
fn keyboard_target() -> Option<isize> {
    let size = std::mem::size_of::<RAWINPUTDEVICE>() as u32;
    let mut count = 0u32;
    // SAFETY: count query, then a buffer of `count` entries.
    unsafe { GetRegisteredRawInputDevices(None, &mut count, size) };
    let mut list = vec![RAWINPUTDEVICE::default(); count as usize];
    let got = unsafe { GetRegisteredRawInputDevices(Some(list.as_mut_ptr()), &mut count, size) };
    list.truncate(if got == u32::MAX { 0 } else { got as usize });
    list.iter()
        .find(|d| {
            d.usUsagePage == HID_USAGE_PAGE_GENERIC && d.usUsage == HID_USAGE_GENERIC_KEYBOARD
        })
        .map(|d| d.hwndTarget.0 as isize)
}

/// Controllers (buttons, plug/unplug) and the keyboard (bound keys), to `hwnd`, even while
/// another app has the focus.
fn register_devices(hwnd: HWND) -> Result<(), String> {
    let flags = RIDEV_INPUTSINK | RIDEV_DEVNOTIFY;
    let wanted = [
        (HID_USAGE_GENERIC_JOYSTICK, flags),
        (HID_USAGE_GENERIC_GAMEPAD, flags),
        (HID_USAGE_GENERIC_MULTI_AXIS_CONTROLLER, flags),
        (HID_USAGE_GENERIC_KEYBOARD, RIDEV_INPUTSINK),
    ]
    .map(|(usage, flags)| RAWINPUTDEVICE {
        usUsagePage: HID_USAGE_PAGE_GENERIC,
        usUsage: usage,
        dwFlags: flags,
        hwndTarget: hwnd,
    });
    // SAFETY: valid device array and the size of one element.
    unsafe {
        RegisterRawInputDevices(&wanted, std::mem::size_of::<RAWINPUTDEVICE>() as u32)
            .map_err(|e| format!("RegisterRawInputDevices failed: {e}"))
    }
}

/// Wait for the next press of any controller button or bindable key (needs the thread running).
/// No polling: the presses come from the same raw-input events.
pub fn capture(timeout: Duration, cancel: &AtomicBool) -> Option<(DeviceSignature, u8)> {
    let (tx, rx) = bounded(16);
    *CAPTURE.lock().unwrap_or_else(|p| p.into_inner()) = Some(tx);
    let deadline = Instant::now() + timeout;
    let result = loop {
        if cancel.load(Ordering::SeqCst) {
            break None;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break None;
        }
        // The short wait only bounds how quickly Cancel is noticed.
        match rx.recv_timeout(left.min(Duration::from_millis(100))) {
            Ok(press) => break Some(press),
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => break None,
        }
    };
    *CAPTURE.lock().unwrap_or_else(|p| p.into_inner()) = None;
    result
}

// --------------------------------------------------------------------------- pure helpers

/// Normalise a raw keyboard event to `(virtual key, key up)`: left/right Shift, Ctrl and Alt are
/// told apart (raw input reports the generic codes). `None` for codes we never bind.
pub fn normalize_key(vkey: u16, make_code: u16, flags: u16) -> Option<(u8, bool)> {
    let e0 = flags & RI_KEY_E0 != 0;
    let vk = match vkey {
        0x10 => {
            if make_code == 0x36 {
                0xA1
            } else {
                0xA0
            }
        }
        0x11 => {
            if e0 {
                0xA3
            } else {
                0xA2
            }
        }
        0x12 => {
            if e0 {
                0xA5
            } else {
                0xA4
            }
        }
        v => v,
    };
    let vk = u8::try_from(vk).ok().filter(|v| *v != 0 && *v != 0xFF)?;
    Some((vk, flags & RI_KEY_BREAK != 0))
}

/// Buttons in `now` that were not in `before` (1-based button numbers).
pub fn rising(before: &[u16], now: &[u16]) -> Vec<u8> {
    now.iter()
        .filter(|u| !before.contains(u))
        .filter_map(|u| u8::try_from(*u).ok())
        .filter(|u| *u >= 1)
        .collect()
}

// ----------------------------------------------------------------------------- the thread

struct Device {
    signature: DeviceSignature,
    /// Preparsed HID data (8-byte aligned storage).
    preparsed: Vec<u64>,
    max_usages: u32,
    pressed: Vec<u16>,
}

struct State {
    events: Sender<EngineEvent>,
    /// Game controllers by raw-input device handle.
    devices: HashMap<isize, Device>,
    keys_down: KeySet,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

fn run(events: Sender<EngineEvent>) -> Result<(), String> {
    const CLASS: PCWSTR = w!("VrsProfileCalibSelectorRawInput");
    // SAFETY: standard window-class registration and message-only window creation on this thread.
    let hwnd = unsafe {
        let module = GetModuleHandleW(None).map_err(|e| e.to_string())?;
        let instance = HINSTANCE(module.0);
        let class = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wnd_proc),
            hInstance: instance,
            lpszClassName: CLASS,
            ..Default::default()
        };
        RegisterClassExW(&class);
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            CLASS,
            w!("VRS raw input"),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(instance),
            None,
        )
        .map_err(|e| e.to_string())?
    };
    STATE.with(|s| {
        *s.borrow_mut() = Some(State {
            events,
            devices: HashMap::new(),
            keys_down: KeySet::default(),
        })
    });

    register_devices(hwnd)?;
    WINDOW.store(hwnd.0 as isize, Ordering::SeqCst);
    load_present_devices();
    tracing::info!("raw input: listening for controller buttons and keys (no polling)");

    let mut msg = MSG::default();
    // SAFETY: standard message loop; `msg` is a valid out pointer.
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {
        // SAFETY: `msg` was filled by GetMessageW.
        unsafe {
            DispatchMessageW(&msg);
        }
    }
    WINDOW.store(0, Ordering::SeqCst);
    *CONNECTED.write().unwrap_or_else(|p| p.into_inner()) = None;
    STATE.with(|s| *s.borrow_mut() = None);
    tracing::debug!("input thread exiting");
    Ok(())
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let handled = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match msg {
        WM_INPUT => {
            on_input(lparam);
            false // DefWindowProc must still run for WM_INPUT
        }
        WM_INPUT_DEVICE_CHANGE => {
            on_device_change(wparam.0, HANDLE(lparam.0 as *mut _));
            true
        }
        WM_RECLAIM => {
            let ours = hwnd.0 as isize;
            if keyboard_target() != Some(ours) {
                match register_devices(hwnd) {
                    Ok(()) => tracing::info!(
                        "raw input: keyboard taken back from the settings window (bound keys \
                         work again)"
                    ),
                    Err(e) => tracing::warn!("raw input: taking the keyboard back failed: {e}"),
                }
            }
            true
        }
        WM_CLOSE => {
            // SAFETY: destroying our own window.
            let _ = unsafe { DestroyWindow(hwnd) };
            true
        }
        WM_DESTROY => {
            // SAFETY: no preconditions.
            unsafe { PostQuitMessage(0) };
            true
        }
        _ => false,
    }));
    match handled {
        Ok(true) => LRESULT(0),
        // SAFETY: forwarding the unchanged message.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn with_state(f: impl FnOnce(&mut State)) {
    STATE.with(|s| {
        if let Some(state) = s.borrow_mut().as_mut() {
            f(state);
        }
    });
}

fn on_input(lparam: LPARAM) {
    let raw_handle = HRAWINPUT(lparam.0 as *mut _);
    let header = std::mem::size_of::<RAWINPUTHEADER>() as u32;
    let mut size = 0u32;
    // SAFETY: size query (no buffer).
    unsafe { GetRawInputData(raw_handle, RID_INPUT, None, &mut size, header) };
    if size == 0 {
        return;
    }
    let mut buf = vec![0u64; (size as usize).div_ceil(8)];
    // SAFETY: `buf` holds at least `size` bytes, 8-byte aligned.
    let got = unsafe {
        GetRawInputData(
            raw_handle,
            RID_INPUT,
            Some(buf.as_mut_ptr() as *mut _),
            &mut size,
            header,
        )
    };
    if got == u32::MAX || got < header {
        return;
    }
    // SAFETY: the buffer now holds a RAWINPUT of `got` bytes.
    let raw = unsafe { &*(buf.as_ptr() as *const RAWINPUT) };
    if raw.header.dwType == RIM_TYPEKEYBOARD.0 {
        // SAFETY: the keyboard member is the active one for keyboard input.
        let kb = unsafe { raw.data.keyboard };
        if let Some((vk, up)) = normalize_key(kb.VKey, kb.MakeCode, kb.Flags) {
            with_state(|s| on_key(s, vk, up));
        }
    } else if raw.header.dwType == RIM_TYPEHID.0 {
        let device = raw.header.hDevice;
        // SAFETY: the hid member is active; its reports follow the fixed part in the buffer.
        let (report_size, count, data) = unsafe {
            let hid = &raw.data.hid;
            (
                hid.dwSizeHid as usize,
                hid.dwCount as usize,
                hid.bRawData.as_ptr(),
            )
        };
        let start = data as usize - buf.as_ptr() as usize;
        if report_size == 0 || start + report_size * count > got as usize {
            return;
        }
        // SAFETY: bounds were checked against the bytes GetRawInputData wrote.
        let bytes = unsafe { std::slice::from_raw_parts(data, report_size * count) };
        with_state(|s| {
            for report in bytes.chunks_exact(report_size) {
                on_report(s, device, report);
            }
        });
    }
}

fn on_key(state: &mut State, vk: u8, up: bool) {
    if up {
        state.keys_down.remove(vk);
        return;
    }
    if state.keys_down.contains(vk) {
        return; // auto-repeat
    }
    state.keys_down.insert(vk);
    if is_bindable(vk) {
        let to_engine = watched_keys().contains(vk);
        emit(state, DeviceSignature::keyboard(), vk, to_engine);
    }
}

fn on_report(state: &mut State, handle: HANDLE, report: &[u8]) {
    let mut added = false;
    let device = match state.devices.entry(handle.0 as isize) {
        Entry::Occupied(e) => e.into_mut(),
        Entry::Vacant(v) => match load_device(handle) {
            Some(d) => {
                added = true;
                v.insert(d)
            }
            None => return,
        },
    };
    // A report without the button collection (other report ID) changes nothing.
    let presses = match pressed_buttons(device, report) {
        Some(now) => {
            let presses = rising(&device.pressed, &now);
            device.pressed = now;
            presses
        }
        None => Vec::new(),
    };
    let signature = device.signature.clone();
    if added {
        publish_connected(state);
    }
    for button in presses {
        emit(state, signature.clone(), button, true);
    }
}

fn emit(state: &State, device: DeviceSignature, button: u8, to_engine: bool) {
    if let Some(tx) = CAPTURE.lock().unwrap_or_else(|p| p.into_inner()).as_ref() {
        let _ = tx.try_send((device.clone(), button));
    }
    if to_engine
        && state
            .events
            .send(EngineEvent::Input(InputEvent::ButtonDown {
                device,
                button,
            }))
            .is_err()
    {
        // The engine is gone: stop.
        // SAFETY: no preconditions.
        unsafe { PostQuitMessage(0) };
    }
}

fn on_device_change(what: usize, handle: HANDLE) {
    with_state(|s| {
        let key = handle.0 as isize;
        match what {
            GIDC_ARRIVAL => {
                if let Some(d) = load_device(handle) {
                    tracing::info!(
                        device = ?d.signature.name,
                        vid = %d.signature.vid,
                        pid = %d.signature.pid,
                        "controller connected"
                    );
                    s.devices.insert(key, d);
                }
            }
            GIDC_REMOVAL => {
                if let Some(d) = s.devices.remove(&key) {
                    tracing::info!(device = ?d.signature.name, "controller disconnected");
                }
            }
            _ => return,
        }
        publish_connected(s);
    });
}

fn publish_connected(state: &State) {
    let list: Vec<DeviceSignature> = state
        .devices
        .values()
        .map(|d| d.signature.clone())
        .collect();
    *CONNECTED.write().unwrap_or_else(|p| p.into_inner()) = Some(list);
    // Auto calibration re-checks the wheels now (no-op while the detect thread is not running).
    crate::auto::notify_devices_changed();
}

/// Load every game controller connected at startup.
fn load_present_devices() {
    let mut count = 0u32;
    let entry = std::mem::size_of::<RAWINPUTDEVICELIST>() as u32;
    // SAFETY: count query, then a buffer of `count` entries.
    unsafe { GetRawInputDeviceList(None, &mut count, entry) };
    let mut list = vec![RAWINPUTDEVICELIST::default(); count as usize];
    let got = unsafe { GetRawInputDeviceList(Some(list.as_mut_ptr()), &mut count, entry) };
    if got != u32::MAX {
        list.truncate(got as usize);
    }
    with_state(|s| {
        for item in list.iter().filter(|i| i.dwType == RIM_TYPEHID) {
            if let Some(d) = load_device(item.hDevice) {
                s.devices.insert(item.hDevice.0 as isize, d);
            }
        }
        publish_connected(s);
    });
}

// ------------------------------------------------------------------------------ HID details

/// A game controller (generic desktop joystick / gamepad / multi-axis) with its signature and
/// parsing data; `None` for anything else.
fn load_device(handle: HANDLE) -> Option<Device> {
    let mut info = RID_DEVICE_INFO {
        cbSize: std::mem::size_of::<RID_DEVICE_INFO>() as u32,
        ..Default::default()
    };
    let mut size = info.cbSize;
    // SAFETY: `info` is a correctly sized out buffer.
    let r = unsafe {
        GetRawInputDeviceInfoW(
            Some(handle),
            RIDI_DEVICEINFO,
            Some(&mut info as *mut _ as *mut _),
            &mut size,
        )
    };
    if r == u32::MAX || info.dwType != RIM_TYPEHID {
        return None;
    }
    // SAFETY: the hid member is active for RIM_TYPEHID.
    let hid = unsafe { info.Anonymous.hid };
    let controller = hid.usUsagePage == HID_USAGE_PAGE_GENERIC
        && matches!(
            hid.usUsage,
            HID_USAGE_GENERIC_JOYSTICK
                | HID_USAGE_GENERIC_GAMEPAD
                | HID_USAGE_GENERIC_MULTI_AXIS_CONTROLLER
        );
    if !controller {
        return None;
    }
    let (vid, pid) = (hid.dwVendorId as u16, hid.dwProductId as u16);

    let preparsed = preparsed_data(handle)?;
    // SAFETY: `preparsed` holds the device's preparsed data.
    let max_usages = unsafe {
        HidP_MaxUsageListLength(
            HidP_Input,
            Some(HID_USAGE_PAGE_BUTTON),
            PHIDP_PREPARSED_DATA(preparsed.as_ptr() as isize),
        )
    };
    let (product, serial) = device_path(handle)
        .map(|p| hid_strings(&p))
        .unwrap_or((None, None));
    let name = product
        .or_else(|| super::discovery::oem_name(vid, pid))
        .unwrap_or_else(|| format!("Controller {vid:04X}:{pid:04X}"));
    let mut signature = DeviceSignature::new(vid, pid).with_name(name);
    signature.serial = serial;
    Some(Device {
        signature,
        preparsed,
        max_usages,
        pressed: Vec::new(),
    })
}

fn preparsed_data(handle: HANDLE) -> Option<Vec<u64>> {
    let mut size = 0u32;
    // SAFETY: size query, then an 8-byte aligned buffer of that size.
    unsafe { GetRawInputDeviceInfoW(Some(handle), RIDI_PREPARSEDDATA, None, &mut size) };
    if size == 0 {
        return None;
    }
    let mut buf = vec![0u64; (size as usize).div_ceil(8)];
    let r = unsafe {
        GetRawInputDeviceInfoW(
            Some(handle),
            RIDI_PREPARSEDDATA,
            Some(buf.as_mut_ptr() as *mut _),
            &mut size,
        )
    };
    (r != u32::MAX && r != 0).then_some(buf)
}

/// NUL-terminated device interface path.
fn device_path(handle: HANDLE) -> Option<Vec<u16>> {
    let mut chars = 0u32;
    // SAFETY: size query (in characters), then a buffer of that many characters.
    unsafe { GetRawInputDeviceInfoW(Some(handle), RIDI_DEVICENAME, None, &mut chars) };
    if chars == 0 {
        return None;
    }
    let mut buf = vec![0u16; chars as usize + 1];
    let r = unsafe {
        GetRawInputDeviceInfoW(
            Some(handle),
            RIDI_DEVICENAME,
            Some(buf.as_mut_ptr() as *mut _),
            &mut chars,
        )
    };
    (r != u32::MAX).then_some(buf)
}

/// Product and serial strings of a HID device (opened without access rights, which HidD_*
/// string queries allow even for devices other processes use).
fn hid_strings(path: &[u16]) -> (Option<String>, Option<String>) {
    // SAFETY: `path` is NUL-terminated; zero access rights, shared, existing device.
    let Ok(file) = (unsafe {
        CreateFileW(
            PCWSTR(path.as_ptr()),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
    }) else {
        return (None, None);
    };
    let read = |f: unsafe fn(HANDLE, *mut core::ffi::c_void, u32) -> u8| {
        let mut buf = [0u16; 127];
        // SAFETY: `buf` is a valid buffer of the given size in bytes.
        let ok = unsafe {
            f(
                file,
                buf.as_mut_ptr() as *mut _,
                std::mem::size_of_val(&buf) as u32,
            )
        };
        if ok == 0 {
            return None;
        }
        let len = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
        let s = String::from_utf16_lossy(&buf[..len]).trim().to_string();
        (!s.is_empty()).then_some(s)
    };
    let product = read(HidD_GetProductString);
    let serial = read(HidD_GetSerialNumberString);
    // SAFETY: closing the handle we opened.
    let _ = unsafe { CloseHandle(file) };
    (product, serial)
}

/// Buttons pressed in one input report, or `None` if the report has no button data.
fn pressed_buttons(device: &Device, report: &[u8]) -> Option<Vec<u16>> {
    if device.max_usages == 0 {
        return None;
    }
    let mut usages = vec![0u16; device.max_usages as usize];
    let mut len = usages.len() as u32;
    let mut copy = report.to_vec();
    // SAFETY: buffers are valid and sized; the preparsed data belongs to this device.
    let status = unsafe {
        HidP_GetUsages(
            HidP_Input,
            HID_USAGE_PAGE_BUTTON,
            None,
            usages.as_mut_ptr(),
            &mut len,
            PHIDP_PREPARSED_DATA(device.preparsed.as_ptr() as isize),
            &mut copy,
        )
    };
    if status != HIDP_STATUS_SUCCESS {
        return None;
    }
    usages.truncate(len as usize);
    Some(usages)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modifier_keys_are_told_apart() {
        assert_eq!(
            normalize_key(0x10, 0x2A, 0),
            Some((0xA0, false)),
            "left shift"
        );
        assert_eq!(
            normalize_key(0x10, 0x36, 0),
            Some((0xA1, false)),
            "right shift"
        );
        assert_eq!(
            normalize_key(0x11, 0x1D, 0),
            Some((0xA2, false)),
            "left ctrl"
        );
        assert_eq!(
            normalize_key(0x11, 0x1D, RI_KEY_E0),
            Some((0xA3, false)),
            "right ctrl"
        );
        assert_eq!(
            normalize_key(0x12, 0x38, 0),
            Some((0xA4, false)),
            "left alt"
        );
        assert_eq!(
            normalize_key(0x12, 0x38, RI_KEY_E0),
            Some((0xA5, false)),
            "right alt"
        );
    }

    #[test]
    fn key_up_and_ignored_codes() {
        assert_eq!(normalize_key(0x78, 0x42, RI_KEY_BREAK), Some((0x78, true)));
        assert_eq!(
            normalize_key(0xFF, 0, 0),
            None,
            "fake key from some drivers"
        );
        assert_eq!(normalize_key(0, 0, 0), None);
        assert_eq!(normalize_key(0x1FF, 0, 0), None);
    }

    #[test]
    fn rising_edges_only() {
        assert_eq!(rising(&[], &[1, 7]), [1, 7]);
        assert_eq!(rising(&[1, 7], &[1, 7]), Vec::<u8>::new(), "held");
        assert_eq!(rising(&[1, 7], &[7]), Vec::<u8>::new(), "release");
        assert_eq!(rising(&[7], &[3, 7]), [3]);
        assert_eq!(rising(&[], &[0, 300]), Vec::<u8>::new(), "out of range");
    }

    #[test]
    fn capture_returns_none_on_cancel_and_timeout() {
        let cancel = AtomicBool::new(true);
        assert_eq!(capture(Duration::from_secs(5), &cancel), None);
        let cancel = AtomicBool::new(false);
        let start = Instant::now();
        assert_eq!(capture(Duration::from_millis(150), &cancel), None);
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn the_keyboard_is_taken_back_after_another_window_registers_it() {
        let (tx, _rx) = crossbeam_channel::unbounded();
        let handle = spawn(tx);
        let wait_for = |cond: &dyn Fn() -> bool| {
            let start = Instant::now();
            while !cond() {
                assert!(start.elapsed() < Duration::from_secs(3), "timed out");
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        wait_for(&|| WINDOW.load(Ordering::SeqCst) != 0);
        let ours = WINDOW.load(Ordering::SeqCst);
        assert_eq!(keyboard_target(), Some(ours));

        // What winit does when the settings window's event loop is created (here: target the
        // focused window, as `DeviceEvents::WhenFocused` without a window would).
        let steal = [RAWINPUTDEVICE {
            usUsagePage: HID_USAGE_PAGE_GENERIC,
            usUsage: HID_USAGE_GENERIC_KEYBOARD,
            dwFlags: Default::default(),
            hwndTarget: HWND::default(),
        }];
        unsafe {
            RegisterRawInputDevices(&steal, std::mem::size_of::<RAWINPUTDEVICE>() as u32).unwrap()
        };
        assert_ne!(keyboard_target(), Some(ours), "the keyboard went elsewhere");

        reclaim_keyboard();
        wait_for(&|| keyboard_target() == Some(ours));

        stop();
        handle.join().unwrap();
    }
}
