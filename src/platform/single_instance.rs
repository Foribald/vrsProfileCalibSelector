//! Single instance via named mutex `Local\VrsProfileCalibSelector`. A second launch tells the
//! first to open its settings window, then exits. **Owner: Agent D.**
//!
//! Wiring (Lead, `main`/`app`):
//!
//! ```ignore
//! let Some(guard) = platform::single_instance::acquire()? else { return Ok(()) }; // 2nd launch
//! guard.on_show_request(ui::request_open_settings);
//! ```
//!
//! The first instance owns the mutex and an auto-reset event `Local\VrsProfileCalibSelector.Show`.
//! A second launch opens that event, signals it and returns `None`.

use windows::{
    Win32::{
        Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, WAIT_OBJECT_0},
        System::Threading::{
            CreateEventW, CreateMutexW, EVENT_MODIFY_STATE, OpenEventW, SetEvent,
            WaitForSingleObject,
        },
    },
    core::PCWSTR,
};

pub const MUTEX_NAME: &str = r"Local\VrsProfileCalibSelector";
pub const SHOW_EVENT_NAME: &str = r"Local\VrsProfileCalibSelector.Show";

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Held for the whole process lifetime by the first instance. Dropping it releases the mutex.
pub struct InstanceGuard {
    mutex: HANDLE,
    show_event: HANDLE,
}

// SAFETY: the guard only holds kernel object handles, which may be used from any thread.
unsafe impl Send for InstanceGuard {}

impl InstanceGuard {
    /// Call `callback` on a background thread each time a later launch asks us to show the
    /// settings window. Never returns; the thread ends with the process.
    pub fn on_show_request(&self, callback: impl Fn() + Send + 'static) {
        let event = self.show_event.0 as usize;
        let spawned = std::thread::Builder::new()
            .name("single-instance".into())
            .spawn(move || {
                let event = HANDLE(event as *mut _);
                loop {
                    // SAFETY: the guard (and so the event handle) lives for the whole process.
                    let rc = unsafe { WaitForSingleObject(event, u32::MAX) };
                    if rc == WAIT_OBJECT_0 {
                        callback();
                    } else {
                        break; // handle closed or failed: stop quietly
                    }
                }
            });
        if let Err(e) = spawned {
            tracing::warn!("cannot start the single-instance listener: {e}");
        }
    }
}

impl Drop for InstanceGuard {
    fn drop(&mut self) {
        // SAFETY: the mutex handle was created by `acquire_named` and is closed once. The event
        // handle is deliberately leaked: a listener thread may still be waiting on it.
        unsafe {
            let _ = CloseHandle(self.mutex);
        }
    }
}

/// Become the one running instance. `Ok(None)` means another instance is running: it has been
/// asked to open its settings window and this process should exit.
pub fn acquire() -> anyhow::Result<Option<InstanceGuard>> {
    acquire_named(MUTEX_NAME, SHOW_EVENT_NAME)
}

pub(crate) fn acquire_named(
    mutex_name: &str,
    event_name: &str,
) -> anyhow::Result<Option<InstanceGuard>> {
    let mutex_w = wide(mutex_name);
    let event_w = wide(event_name);
    // SAFETY: names are NUL-terminated and outlive the calls.
    unsafe {
        let mutex = CreateMutexW(None, false, PCWSTR(mutex_w.as_ptr()))?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            // Someone else holds it: wake them up and leave.
            if let Ok(ev) = OpenEventW(EVENT_MODIFY_STATE, false, PCWSTR(event_w.as_ptr())) {
                let _ = SetEvent(ev);
                let _ = CloseHandle(ev);
            }
            let _ = CloseHandle(mutex);
            return Ok(None);
        }
        let show_event = match CreateEventW(None, false, false, PCWSTR(event_w.as_ptr())) {
            Ok(h) => h,
            Err(e) => {
                let _ = CloseHandle(mutex);
                return Err(e.into());
            }
        };
        Ok(Some(InstanceGuard { mutex, show_event }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::mpsc, time::Duration};

    #[test]
    fn second_acquire_fails_and_signals_the_first() {
        let tag = std::process::id();
        let m = format!(r"Local\VrsProfileCalibSelectorTest{tag}");
        let e = format!(r"Local\VrsProfileCalibSelectorTest{tag}.Show");

        let first = acquire_named(&m, &e).unwrap().expect("first instance");
        let (tx, rx) = mpsc::channel();
        first.on_show_request(move || {
            let _ = tx.send(());
        });

        assert!(
            acquire_named(&m, &e).unwrap().is_none(),
            "second is refused"
        );
        rx.recv_timeout(Duration::from_secs(5))
            .expect("first instance was signalled");

        // Two more launches give two more signals.
        assert!(acquire_named(&m, &e).unwrap().is_none());
        rx.recv_timeout(Duration::from_secs(5)).unwrap();

        drop(first);
        // After the first instance is gone a new one can start.
        let again = acquire_named(&m, &e).unwrap();
        assert!(again.is_some());
    }
}
