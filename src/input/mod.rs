//! Controller input and device discovery (PLAN §3.6, §3.7). **Owner: Agent B.**

pub mod discovery;
pub mod signature;
pub mod winmm;

use std::{
    io::{self, Write},
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};

use crossbeam_channel::Sender;

use crate::{
    cli::Cli,
    core::types::{DeviceSignature, DiscoveredDevice, DiscoverySource, EngineEvent},
};

/// Start the input thread: polls every WinMM joystick every 20 ms and sends
/// `EngineEvent::Input(InputEvent::ButtonDown { .. })` for rising edges only.
/// A button already held when a device appears (startup, reconnect) must not fire.
///
/// The thread exits when the receiving side of `events` is gone (checked on the next press) or
/// when [`stop_input_thread`] is called.
pub fn spawn_input_thread(events: Sender<EngineEvent>) -> std::thread::JoinHandle<()> {
    winmm::spawn_input_thread(events)
}

/// Ask the thread from [`spawn_input_thread`] to exit; join its handle afterwards.
pub fn stop_input_thread() {
    winmm::request_stop();
}

/// Block until some button is pressed on any connected controller, or `timeout` passes.
/// Used by the UI's "Press to bind" and "Press to identify" (B4).
///
/// Buttons already held when the call starts are ignored (they are the baseline). Returns `None`
/// on timeout. Call it from a worker thread, not the UI thread.
pub fn capture_next_button(timeout: Duration) -> Option<(DeviceSignature, u8)> {
    let _active = CaptureGuard::begin();
    winmm::capture_with(winmm::Win32Joy, timeout, winmm::POLL_INTERVAL)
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
    winmm::connected_signatures_from(&mut winmm::Win32Joy)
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
