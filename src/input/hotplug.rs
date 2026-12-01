//! Event-driven controller hot-plug: Windows tells us when a HID device (controller, wheel,
//! button box, ...) is plugged in or removed, instead of us polling for it.
//!
//! The callback runs on a Windows thread-pool thread and only sends `()` on a channel; whoever
//! listens debounces and does the actual work (refresh the device list, reload WinMM).

use std::ffi::c_void;

use crossbeam_channel::Sender;
use windows::Win32::Devices::{
    DeviceAndDriverInstallation::{
        CM_NOTIFY_ACTION, CM_NOTIFY_ACTION_DEVICEINTERFACEARRIVAL,
        CM_NOTIFY_ACTION_DEVICEINTERFACEREMOVAL, CM_NOTIFY_EVENT_DATA, CM_NOTIFY_FILTER,
        CM_NOTIFY_FILTER_0, CM_NOTIFY_FILTER_0_0, CM_NOTIFY_FILTER_TYPE_DEVICEINTERFACE,
        CM_Register_Notification, CM_Unregister_Notification, CR_SUCCESS, HCMNOTIFICATION,
    },
    HumanInterfaceDevice::GUID_DEVINTERFACE_HID,
};

/// Where manual rescan requests go (the discovery thread's channel, while it runs).
static RESCAN: std::sync::Mutex<Option<Sender<()>>> = std::sync::Mutex::new(None);

/// Register (or clear) the channel that receives manual rescan requests.
pub fn set_rescan_channel(channel: Option<Sender<()>>) {
    *RESCAN.lock().unwrap_or_else(|p| p.into_inner()) = channel;
}

/// Ask for an immediate device scan (the Devices tab's "Rescan"). Returns `false` when no
/// discovery is running (e.g. the UI demo).
pub fn request_rescan() -> bool {
    RESCAN
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .as_ref()
        .is_some_and(|tx| tx.try_send(()).is_ok())
}

/// Keeps the registration alive; dropping it unregisters (and waits for running callbacks).
pub struct HotplugWatcher {
    handle: HCMNOTIFICATION,
    /// Owned `Box<Sender<()>>` passed to Windows as the callback context.
    context: *mut Sender<()>,
}

// SAFETY: the handle and the boxed sender may be used and freed from any thread; the callback
// only reads the sender, and unregistering waits for callbacks to finish before we free it.
unsafe impl Send for HotplugWatcher {}

impl HotplugWatcher {
    /// Send `()` on `changed` whenever a HID device interface arrives or is removed.
    pub fn start(changed: Sender<()>) -> Result<Self, String> {
        let context = Box::into_raw(Box::new(changed));
        let filter = CM_NOTIFY_FILTER {
            cbSize: std::mem::size_of::<CM_NOTIFY_FILTER>() as u32,
            Flags: 0,
            FilterType: CM_NOTIFY_FILTER_TYPE_DEVICEINTERFACE,
            Reserved: 0,
            u: CM_NOTIFY_FILTER_0 {
                DeviceInterface: CM_NOTIFY_FILTER_0_0 {
                    ClassGuid: GUID_DEVINTERFACE_HID,
                },
            },
        };
        let mut handle = HCMNOTIFICATION::default();
        // SAFETY: `filter` is a valid, initialised filter; `context` stays alive until Drop
        // unregisters; `callback` has the required signature.
        let rc = unsafe {
            CM_Register_Notification(
                &filter,
                Some(context as *const c_void),
                Some(callback),
                &mut handle,
            )
        };
        if rc != CR_SUCCESS {
            // SAFETY: not registered, so Windows holds no reference to `context`.
            drop(unsafe { Box::from_raw(context) });
            return Err(format!("CM_Register_Notification failed ({})", rc.0));
        }
        tracing::info!("watching for controllers being plugged in or removed");
        Ok(Self { handle, context })
    }
}

impl Drop for HotplugWatcher {
    fn drop(&mut self) {
        // SAFETY: `handle` came from a successful registration; unregistering waits for
        // callbacks in flight, after which nothing references `context` any more.
        unsafe {
            let _ = CM_Unregister_Notification(self.handle);
            drop(Box::from_raw(self.context));
        }
    }
}

unsafe extern "system" fn callback(
    _notify: HCMNOTIFICATION,
    context: *const c_void,
    action: CM_NOTIFY_ACTION,
    _data: *const CM_NOTIFY_EVENT_DATA,
    _size: u32,
) -> u32 {
    if action == CM_NOTIFY_ACTION_DEVICEINTERFACEARRIVAL
        || action == CM_NOTIFY_ACTION_DEVICEINTERFACEREMOVAL
    {
        // SAFETY: `context` is the `Sender` we registered and is alive while registered.
        if let Some(changed) = unsafe { (context as *const Sender<()>).as_ref() } {
            let _ = changed.try_send(());
        }
    }
    0 // ERROR_SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registers_and_unregisters_cleanly() {
        let (tx, _rx) = crossbeam_channel::unbounded();
        let watcher = HotplugWatcher::start(tx).expect("registration works on Windows 8+");
        drop(watcher);
    }

    #[test]
    fn callback_forwards_arrivals_and_removals_only() {
        let (tx, rx) = crossbeam_channel::unbounded();
        let context = &tx as *const Sender<()> as *const c_void;
        let call = |action| unsafe {
            callback(
                HCMNOTIFICATION::default(),
                context,
                action,
                std::ptr::null(),
                0,
            )
        };
        assert_eq!(call(CM_NOTIFY_ACTION_DEVICEINTERFACEARRIVAL), 0);
        assert_eq!(call(CM_NOTIFY_ACTION_DEVICEINTERFACEREMOVAL), 0);
        assert_eq!(call(CM_NOTIFY_ACTION(2)), 0); // query-remove: ignored
        assert_eq!(rx.try_iter().count(), 2);
    }

    #[test]
    fn rescan_requests_reach_the_registered_channel_only() {
        set_rescan_channel(None);
        assert!(!request_rescan(), "nobody listening");
        let (tx, rx) = crossbeam_channel::unbounded();
        set_rescan_channel(Some(tx));
        assert!(request_rescan());
        assert_eq!(rx.try_iter().count(), 1);
        set_rescan_channel(None);
        assert!(!request_rescan());
    }
}
