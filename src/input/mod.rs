//! Controller input and device discovery (PLAN §3.6, §3.7). **Owner: Agent B.**

pub mod discovery;
pub mod hotplug;
pub mod keyboard;
pub mod rawinput;
pub mod signature;
pub mod winmm;

use std::{
    io::{self, Write},
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
    time::Duration,
};

use crossbeam_channel::Sender;

use crate::{
    cli::Cli,
    core::types::{DeviceSignature, DiscoveredDevice, DiscoverySource, EngineEvent},
};

/// Start the input thread: Raw Input (`WM_INPUT`) for controller buttons and keys, event-driven
/// (see [`rawinput`]). Sends `EngineEvent::Input(InputEvent::ButtonDown { .. })` per press.
///
/// The thread exits when the receiving side of `events` is gone (checked on the next press) or
/// when [`stop_input_thread`] is called.
///
/// From then on this process no longer uses WinMM ([`winmm_in_use`]), even before the thread
/// is up or if raw input fails.
pub fn spawn_input_thread(events: Sender<EngineEvent>) -> std::thread::JoinHandle<()> {
    WINMM_OFF.store(true, Ordering::SeqCst);
    rawinput::spawn(events)
}

/// Set by [`spawn_input_thread`]: the app reads controllers through raw input only.
static WINMM_OFF: AtomicBool = AtomicBool::new(false);

/// Ask the thread from [`spawn_input_thread`] to exit; join its handle afterwards.
pub fn stop_input_thread() {
    rawinput::stop();
}

/// The settings window's event loop takes keyboard raw input when it is created; give it back
/// to the input thread (see `rawinput::reclaim_keyboard`).
pub fn reclaim_keyboard() {
    rawinput::reclaim_keyboard();
}

/// Block until some button is pressed on any connected controller (or a keyboard key), until
/// `timeout` passes, or until `cancel` is set (the window's "Cancel").
/// Used by the UI's "Press to bind" and "Press to identify" (B4).
///
/// Buttons already held when the call starts are ignored (they are the baseline). Returns `None`
/// on timeout. Call it from a worker thread, not the UI thread.
pub fn capture_next_button(
    timeout: Duration,
    cancel: &AtomicBool,
) -> Option<(DeviceSignature, u8)> {
    let _active = CaptureGuard::begin();
    // Normally the presses come from the raw-input events (no polling).
    if rawinput::running() {
        return rawinput::capture(timeout, cancel);
    }
    // The app without raw input (failed to start): no WinMM fallback, see `winmm_in_use`.
    if !winmm_in_use() {
        return None;
    }
    // Fallback when the input thread is not running (command-line tools).
    winmm::reload_joysticks();
    capture_any(
        winmm::Win32Joy,
        keyboard::Win32Keys,
        timeout,
        winmm::POLL_INTERVAL,
        &|| cancel.load(Ordering::SeqCst),
    )
}

/// Wait for the first rising edge on any controller button **or** any bindable keyboard key.
/// Everything already held at the start is the baseline. A key press is reported on the
/// keyboard pseudo-device with the virtual-key code as the button.
pub fn capture_any<R: winmm::SlotReader, K: keyboard::KeyReader>(
    joysticks: R,
    mut keys: K,
    timeout: Duration,
    interval: Duration,
    cancelled: &dyn Fn() -> bool,
) -> Option<(DeviceSignature, u8)> {
    let deadline = std::time::Instant::now() + timeout;
    let mut tracker = winmm::Tracker::new(joysticks, 1);
    let mut key_tracker = keyboard::KeyTracker::default();
    let all_keys = keyboard::KeySet::all_bindable();
    tracker.poll();
    key_tracker.poll(&mut keys, &all_keys); // baseline
    loop {
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        std::thread::sleep(interval.min(remaining));
        if let Some(p) = tracker.poll().into_iter().next() {
            return Some((p.signature, p.button));
        }
        if let Some(vk) = key_tracker.poll(&mut keys, &all_keys).into_iter().next() {
            return Some((DeviceSignature::keyboard(), vk));
        }
        if std::time::Instant::now() >= deadline || cancelled() {
            return None;
        }
    }
}

/// Number of [`capture_next_button`] calls in progress.
static CAPTURES_ACTIVE: AtomicUsize = AtomicUsize::new(0);

struct CaptureGuard;

impl CaptureGuard {
    fn begin() -> Self {
        CAPTURES_ACTIVE.fetch_add(1, Ordering::SeqCst);
        CaptureGuard
    }
}

impl Drop for CaptureGuard {
    fn drop(&mut self) {
        CAPTURES_ACTIVE.fetch_sub(1, Ordering::SeqCst);
    }
}

/// True while the settings window is waiting for a button ("Press to bind" / "Identify"). The
/// engine ignores button presses meanwhile, so binding a button does not open the overlay.
pub fn capture_active() -> bool {
    CAPTURES_ACTIVE.load(Ordering::SeqCst) > 0
}

/// All devices from every discovery source, merged and de-duplicated (B2).
pub fn discover_devices() -> Vec<DiscoveredDevice> {
    discovery::discover()
}

/// Signatures of controllers that are connected right now (B5). Used by auto-calibration.
///
/// Cheap (16 WinMM slot reads plus one small registry read per device), so it can be called
/// every 2 s. Two identical devices appear twice. WinMM exposes no serial number, so these
/// signatures never carry one; `signature::matches` accepts that.
pub fn connected_signatures() -> Vec<DeviceSignature> {
    // Kept up to date by the raw-input thread's plug/unplug messages.
    if let Some(list) = rawinput::connected() {
        return list;
    }
    // The app without raw input (failed to start): no WinMM fallback, see `winmm_in_use`.
    if !winmm_in_use() {
        return Vec::new();
    }
    // Controllers only change when one is plugged in or removed, which reloads the joystick list
    // (new generation). Re-read anyway every 30 s as a safety net.
    static CACHE: std::sync::Mutex<Option<(u64, std::time::Instant, Vec<DeviceSignature>)>> =
        std::sync::Mutex::new(None);
    let generation = winmm::joystick_generation();
    let mut cache = CACHE.lock().unwrap_or_else(|p| p.into_inner());
    if let Some((cached_gen, at, list)) = cache.as_ref()
        && *cached_gen == generation
        && at.elapsed() < Duration::from_secs(30)
    {
        return list.clone();
    }
    let list = {
        let _guard = winmm::joystick_lock();
        winmm::connected_signatures_from(&mut winmm::Win32Joy)
    };
    *cache = Some((generation, std::time::Instant::now(), list.clone()));
    list
}

/// Whether this process reads controllers through WinMM: only the command-line tools, which do
/// not start the raw-input thread. The app itself never touches WinMM: its joysticks run on
/// DirectInput, which reads freed memory when called while Windows adds or removes a controller
/// (found on the rig with page heap: `joyGetPosEx` -> DINPUT.DLL, right at plug/unplug), and no
/// lock or timing on our side can rule out a controller being plugged in during a call.
pub fn winmm_in_use() -> bool {
    !WINMM_OFF.load(Ordering::SeqCst)
}

/// A controller was plugged in or removed (seen by the HID discovery): make WinMM see it too, if
/// it is in use ([`winmm_in_use`]). Returns whether the list was reloaded.
pub fn reload_joysticks() -> bool {
    if !winmm_in_use() {
        return false;
    }
    winmm::reload_joysticks();
    true
}

/// Handles `--list-controllers` (devices plus live button numbers).
pub fn handle_cli(cli: &Cli) -> anyhow::Result<bool> {
    if cli.list_controllers {
        list_controllers()?;
        return Ok(true);
    }
    Ok(false)
}

// --------------------------------------------------------------------------- --list-controllers

/// One row of the device table.
#[derive(Debug, Clone, PartialEq, Eq)]
struct TableRow {
    name: String,
    vid: String,
    pid: String,
    buttons: Option<u32>,
    connected: bool,
    sources: Vec<DiscoverySource>,
}

fn source_label(source: DiscoverySource) -> &'static str {
    match source {
        DiscoverySource::Hid => "HID",
        DiscoverySource::Registry => "Registry",
        DiscoverySource::WinMm => "WinMM",
    }
}

fn format_table(rows: &[TableRow]) -> String {
    let header = ["Name", "VID", "PID", "Buttons", "State", "Sources"];
    let cells: Vec<[String; 6]> = rows
        .iter()
        .map(|r| {
            [
                r.name.clone(),
                r.vid.clone(),
                r.pid.clone(),
                r.buttons.map_or_else(|| "-".into(), |b| b.to_string()),
                if r.connected {
                    "connected".into()
                } else {
                    "not connected".into()
                },
                r.sources
                    .iter()
                    .map(|s| source_label(*s))
                    .collect::<Vec<_>>()
                    .join("+"),
            ]
        })
        .collect();
    let mut widths = header.map(str::len);
    for row in &cells {
        for (w, cell) in widths.iter_mut().zip(row) {
            *w = (*w).max(cell.chars().count());
        }
    }
    let line = |row: &[String]| {
        row.iter()
            .zip(widths)
            .map(|(cell, w)| format!("{cell:<w$}"))
            .collect::<Vec<_>>()
            .join("  ")
            .trim_end()
            .to_string()
    };
    let mut out = String::new();
    out.push_str(&line(&header.map(String::from)));
    out.push('\n');
    out.push_str(&line(&widths.map(|w| "-".repeat(w))));
    for row in &cells {
        out.push('\n');
        out.push_str(&line(row));
    }
    out
}

fn table_rows(devices: &[DiscoveredDevice], slots: &[(u32, winmm::SlotCaps)]) -> Vec<TableRow> {
    devices
        .iter()
        .map(|d| {
            let (vid, pid) = (d.signature.vid_u16(), d.signature.pid_u16());
            let buttons = slots
                .iter()
                .filter(|(_, c)| Some(c.vid) == vid && Some(c.pid) == pid)
                .map(|(_, c)| c.num_buttons)
                .max();
            TableRow {
                name: d
                    .signature
                    .name
                    .clone()
                    .unwrap_or_else(|| "(unknown)".into()),
                vid: d.signature.vid.clone(),
                pid: d.signature.pid.clone(),
                buttons,
                connected: d.connected,
                sources: d.sources.clone(),
            }
        })
        .collect()
}

fn list_controllers() -> anyhow::Result<()> {
    let mut out = io::stdout();

    let devices = discover_devices();
    let slots = winmm::scan_slots(&mut winmm::Win32Joy);
    let connected = devices.iter().filter(|d| d.connected).count();

    if devices.is_empty() {
        writeln!(out, "No game controllers found (HID, registry or WinMM).")?;
    } else {
        writeln!(
            out,
            "{} device(s) known, {connected} connected:\n",
            devices.len()
        )?;
        writeln!(out, "{}\n", format_table(&table_rows(&devices, &slots)))?;
    }
    if slots.is_empty() {
        writeln!(
            out,
            "No WinMM joystick is connected right now. Plug one in; it will be picked up automatically."
        )?;
    }
    writeln!(
        out,
        "Press buttons on a controller to see their numbers (Ctrl+C to quit). \
         Buttons already held when a controller appears are ignored."
    )?;
    out.flush()?;

    let mut tracker = winmm::Tracker::new(winmm::Win32Joy, 25);
    loop {
        for p in tracker.poll() {
            let held = winmm::pressed_buttons(p.held)
                .iter()
                .map(u8::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            let written = writeln!(
                out,
                "{} (vid {}, pid {}, slot {}): button {}   [held: {held}]",
                p.signature.name.as_deref().unwrap_or("(unknown)"),
                p.signature.vid,
                p.signature.pid,
                p.slot,
                p.button,
            )
            .and_then(|()| out.flush());
            if written.is_err() {
                // stdout closed (pipe ended): nothing left to report to.
                return Ok(());
            }
        }
        std::thread::sleep(Duration::from_millis(30));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::types::DiscoverySource::{Hid, Registry, WinMm};

    fn device(
        vid: u16,
        pid: u16,
        name: &str,
        connected: bool,
        sources: &[DiscoverySource],
    ) -> DiscoveredDevice {
        DiscoveredDevice {
            signature: DeviceSignature::new(vid, pid).with_name(name),
            connected,
            sources: sources.to_vec(),
        }
    }

    #[test]
    fn table_rows_pick_button_count_from_winmm_slots() {
        let devices = [
            device(0x1FC9, 0x8253, "Ascher F28-SC", true, &[Hid, WinMm]),
            device(0x046D, 0xC294, "Old", false, &[Registry]),
        ];
        let slots = [(
            2,
            winmm::SlotCaps {
                vid: 0x1FC9,
                pid: 0x8253,
                name: "x".into(),
                num_buttons: 24,
            },
        )];
        let rows = table_rows(&devices, &slots);
        assert_eq!(rows[0].buttons, Some(24));
        assert_eq!(rows[1].buttons, None);
    }

    #[test]
    fn table_is_aligned_and_marks_unplugged_devices() {
        let rows = [
            TableRow {
                name: "Ascher F28-SC".into(),
                vid: "1FC9".into(),
                pid: "8253".into(),
                buttons: Some(24),
                connected: true,
                sources: vec![Hid, WinMm],
            },
            TableRow {
                name: "Old".into(),
                vid: "046D".into(),
                pid: "C294".into(),
                buttons: None,
                connected: false,
                sources: vec![Registry],
            },
        ];
        let text = format_table(&rows);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 4);
        assert!(lines[0].starts_with("Name"));
        assert!(lines[2].contains("Ascher F28-SC"));
        assert!(lines[2].contains("HID+WinMM"));
        assert!(lines[2].contains("connected"));
        assert!(lines[3].contains("not connected"));
        assert!(lines[3].contains("-"));
        // VID column starts at the same offset on every row.
        let col = lines[0].find("VID").unwrap();
        assert_eq!(lines[2].find("1FC9"), Some(col));
        assert_eq!(lines[3].find("046D"), Some(col));
    }
}

#[cfg(test)]
mod capture_tests {
    use std::{cell::RefCell, collections::HashSet, rc::Rc};

    use super::*;
    use crate::input::winmm::{SlotCaps, SlotReader};

    /// No joystick connected.
    struct NoJoysticks;

    impl SlotReader for NoJoysticks {
        fn buttons(&mut self, _slot: u32) -> Option<u32> {
            None
        }
        fn caps(&mut self, _slot: u32) -> Option<SlotCaps> {
            None
        }
    }

    /// Keys come down after `after` reads of key 0x78 (one read per poll).
    struct ScriptedKeys {
        down: Rc<RefCell<HashSet<u8>>>,
        reads_of_f9: u32,
        press_after: u32,
        key: u8,
    }

    impl keyboard::KeyReader for ScriptedKeys {
        fn is_down(&mut self, vk: u8) -> bool {
            if vk == 0x78 {
                self.reads_of_f9 += 1;
                if self.reads_of_f9 > self.press_after {
                    self.down.borrow_mut().insert(self.key);
                }
            }
            self.down.borrow().contains(&vk)
        }
    }

    fn keys(press_after: u32, key: u8, already_held: &[u8]) -> ScriptedKeys {
        ScriptedKeys {
            down: Rc::new(RefCell::new(already_held.iter().copied().collect())),
            reads_of_f9: 0,
            press_after,
            key,
        }
    }

    #[test]
    fn a_key_press_is_reported_on_the_keyboard_device() {
        let got = capture_any(
            NoJoysticks,
            keys(2, 0x78, &[]),
            Duration::from_secs(2),
            Duration::from_millis(1),
            &|| false,
        );
        let (device, button) = got.expect("a key press");
        assert!(device.is_keyboard());
        assert_eq!(button, 0x78);
    }

    #[test]
    fn keys_held_at_the_start_do_not_count_and_timeout_gives_none() {
        // F9 is held from the beginning (the baseline) and never goes up and down again.
        let got = capture_any(
            NoJoysticks,
            keys(u32::MAX, 0x78, &[0x78]),
            Duration::from_millis(60),
            Duration::from_millis(5),
            &|| false,
        );
        assert_eq!(got, None);
    }

    #[test]
    fn a_cancelled_capture_returns_at_once() {
        let started = std::time::Instant::now();
        let got = capture_any(
            NoJoysticks,
            keys(u32::MAX, 0x78, &[]),
            Duration::from_secs(10),
            Duration::from_millis(5),
            &|| true,
        );
        assert_eq!(got, None);
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "did not wait for the timeout"
        );
    }

    /// Cost of one device-discovery pass (what the app runs every 2 s). Real hardware access, so
    /// ignored by default: `cargo test --release discovery_pass_cost -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn discovery_pass_cost() {
        let runs: u32 = 20;
        let start = std::time::Instant::now();
        let mut found = 0;
        for _ in 0..runs {
            found = discover_devices().len();
        }
        let per_pass = start.elapsed() / runs;
        println!("discovery pass: {per_pass:?} ({found} devices)");
    }
}
