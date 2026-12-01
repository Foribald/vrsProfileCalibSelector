//! WinMM joystick polling (`joyGetDevCapsW` / `joyGetPosEx`). **Owner: Agent B.**
//!
//! WinMM works without window focus, so buttons work while a game has focus. Slots 0..16 are
//! scanned. All hardware access sits behind the [`SlotReader`] trait, so the edge, connect and
//! reconnect logic in [`Tracker`] is unit-tested with a fake reader.
//!
//! Real names come from `HKCU\System\CurrentControlSet\Control\MediaProperties\
//! PrivateProperties\Joystick\OEM\VID_xxxx&PID_xxxx` -> `OEMName` (see
//! [`super::discovery::oem_name`]); WinMM itself only reports a generic driver name.

use std::{
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use crossbeam_channel::Sender;
use windows::Win32::Media::Multimedia::{
    JOY_RETURNBUTTONS, JOYCAPSW, JOYINFOEX, joyGetDevCapsW, joyGetPosEx,
};

use super::discovery;
use super::keyboard::{KeyTracker, Win32Keys, watched_keys};
use crate::core::types::{DeviceSignature, EngineEvent, InputEvent};

/// Number of WinMM joystick slots (`joyGetNumDevs()` is 16 on current Windows).
pub const SLOT_COUNT: u32 = 16;

/// Input poll period (PLAN §4.1).
pub const POLL_INTERVAL: Duration = Duration::from_millis(20);

/// Empty slots are re-scanned every this many polls (about 5 s). Slots that already hold a
/// device are read on every poll. A controller plugged in triggers a reload, after which the
/// input thread starts with a full scan, so this is only a safety net.
const RESCAN_EVERY: u32 = 250;

/// Set by [`request_stop`]; makes the input thread exit.
static STOP: AtomicBool = AtomicBool::new(false);

// --------------------------------------------------------------------------- hot-plug

/// WinMM builds its joystick list once per process: a controller plugged in after the app
/// started stays invisible until `joyConfigChanged(0)` asks it to reload (found on the rig).
/// Reads and reloads are serialised by this lock, and every reload bumps the generation so the
/// input thread restarts from a fresh baseline (slots may be renumbered).
static JOY_LOCK: Mutex<()> = Mutex::new(());
static JOY_GENERATION: AtomicU64 = AtomicU64::new(0);

#[link(name = "winmm")]
unsafe extern "system" {
    fn joyConfigChanged(flags: u32) -> u32;
}

/// Make WinMM reload its joystick list (call when a controller was plugged in or removed).
pub fn reload_joysticks() {
    let _guard = JOY_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    // SAFETY: plain call with the only documented flag value (0).
    let rc = unsafe { joyConfigChanged(0) };
    JOY_GENERATION.fetch_add(1, Ordering::SeqCst);
    tracing::info!(rc, "joystick list reloaded");
}

/// Bumped by every [`reload_joysticks`].
pub fn joystick_generation() -> u64 {
    JOY_GENERATION.load(Ordering::SeqCst)
}

/// Hold while reading WinMM so a reload never runs in the middle of a read.
pub fn joystick_lock() -> std::sync::MutexGuard<'static, ()> {
    JOY_LOCK.lock().unwrap_or_else(|p| p.into_inner())
}

// --------------------------------------------------------------------------- reader trait

/// What `joyGetDevCapsW` tells us about a connected controller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlotCaps {
    pub vid: u16,
    pub pid: u16,
    /// OEM name from the registry, else the WinMM driver name.
    pub name: String,
    pub num_buttons: u32,
}

impl SlotCaps {
    pub fn signature(&self) -> DeviceSignature {
        let sig = DeviceSignature::new(self.vid, self.pid);
        if self.name.trim().is_empty() {
            sig
        } else {
            sig.with_name(self.name.trim())
        }
    }
}

/// Access to the joystick slots. The real implementation is [`Win32Joy`].
pub trait SlotReader {
    /// Pressed-button bitmask (bit 0 = button 1) if a device is connected in `slot`, else `None`.
    fn buttons(&mut self, slot: u32) -> Option<u32>;
    /// Capabilities of the device in `slot`, if any.
    fn caps(&mut self, slot: u32) -> Option<SlotCaps>;
}

/// 1-based numbers of the set bits in a button mask.
pub fn pressed_buttons(mask: u32) -> Vec<u8> {
    (0..32u8)
        .filter(|bit| mask & (1u32 << bit) != 0)
        .map(|bit| bit + 1)
        .collect()
}

/// Every connected slot with its capabilities.
pub fn scan_slots<R: SlotReader>(reader: &mut R) -> Vec<(u32, SlotCaps)> {
    (0..SLOT_COUNT)
        .filter_map(|slot| {
            reader.buttons(slot)?;
            Some((slot, reader.caps(slot)?))
        })
        .collect()
}

/// Signatures of every connected controller (WinMM view). Twin devices appear twice.
pub fn connected_signatures_from<R: SlotReader>(reader: &mut R) -> Vec<DeviceSignature> {
    scan_slots(reader)
        .into_iter()
        .map(|(_, caps)| caps.signature())
        .collect()
}

// --------------------------------------------------------------------------- edge tracker

/// A rising edge on one button.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Press {
    pub slot: u32,
    pub signature: DeviceSignature,
    /// 1-based button number.
    pub button: u8,
    /// All buttons held right after this edge (bitmask, bit 0 = button 1).
    pub held: u32,
}

#[derive(Debug)]
struct SlotState {
    signature: DeviceSignature,
    prev: u32,
}

/// Turns raw slot readings into rising-edge [`Press`]es.
///
/// * A device seen for the first time (startup, hot-plug, reconnect) only records its current
///   mask as baseline: buttons already held never fire.
/// * When a slot stops answering, its state is dropped; the next appearance is a fresh baseline.
/// * Every connected slot is read on every [`Tracker::poll`]; empty slots are re-scanned every
///   `rescan_every` polls (the first poll always scans).
pub struct Tracker<R> {
    reader: R,
    slots: Vec<Option<SlotState>>,
    polls: u32,
    rescan_every: u32,
}

impl<R: SlotReader> Tracker<R> {
    pub fn new(reader: R, rescan_every: u32) -> Self {
        Self {
            reader,
            slots: (0..SLOT_COUNT).map(|_| None).collect(),
            polls: 0,
            rescan_every: rescan_every.max(1),
        }
    }

    /// Read all slots once and return the rising edges since the previous poll.
    pub fn poll(&mut self) -> Vec<Press> {
        let scan_empty = self.polls.is_multiple_of(self.rescan_every);
        self.polls = self.polls.wrapping_add(1);
        let mut presses = Vec::new();

        for slot in 0..SLOT_COUNT {
            let idx = slot as usize;
            match self.slots[idx].as_mut() {
                Some(state) => match self.reader.buttons(slot) {
                    Some(mask) => {
                        let rising = mask & !state.prev;
                        state.prev = mask;
                        for bit in 0..32u8 {
                            if rising & (1u32 << bit) != 0 {
                                presses.push(Press {
                                    slot,
                                    signature: state.signature.clone(),
                                    button: bit + 1,
                                    held: mask,
                                });
                            }
                        }
                    }
                    None => {
                        tracing::info!(slot, device = ?state.signature.name, "controller disconnected");
                        self.slots[idx] = None;
                    }
                },
                None if scan_empty => {
                    if let Some(mask) = self.reader.buttons(slot)
                        && let Some(caps) = self.reader.caps(slot)
                    {
                        let signature = caps.signature();
                        tracing::info!(
                            slot,
                            device = ?signature.name,
                            vid = %signature.vid,
                            pid = %signature.pid,
                            buttons = caps.num_buttons,
                            "controller connected"
                        );
                        // Baseline only: whatever is held right now must not fire.
                        self.slots[idx] = Some(SlotState {
                            signature,
                            prev: mask,
                        });
                    }
                }
                None => {}
            }
        }
        presses
    }
}

// --------------------------------------------------------------------------- real reader

/// WinMM-backed [`SlotReader`].
#[derive(Debug, Default, Clone, Copy)]
pub struct Win32Joy;

impl SlotReader for Win32Joy {
    fn buttons(&mut self, slot: u32) -> Option<u32> {
        let mut info = JOYINFOEX {
            dwSize: std::mem::size_of::<JOYINFOEX>() as u32,
            dwFlags: JOY_RETURNBUTTONS as u32,
            ..Default::default()
        };
        // SAFETY: `info` is a properly sized, initialised JOYINFOEX that lives for the call.
        let status = unsafe { joyGetPosEx(slot, &mut info) };
        (status == 0).then_some(info.dwButtons)
    }

    fn caps(&mut self, slot: u32) -> Option<SlotCaps> {
        let mut caps = JOYCAPSW::default();
        // SAFETY: `caps` is a valid JOYCAPSW and the size passed is its exact size.
        let status = unsafe {
            joyGetDevCapsW(
                slot as usize,
                &mut caps,
                std::mem::size_of::<JOYCAPSW>() as u32,
            )
        };
        if status != 0 {
            return None;
        }
        // JOYCAPSW is `packed`: copy the array out instead of borrowing the field.
        let pname = caps.szPname;
        let end = pname.iter().position(|&c| c == 0).unwrap_or(pname.len());
        let driver = String::from_utf16_lossy(&pname[..end]);
        let (vid, pid, num_buttons) = (caps.wMid, caps.wPid, caps.wNumButtons);
        let name = discovery::oem_name(vid, pid).unwrap_or_else(|| driver.trim().to_string());
        Some(SlotCaps {
            vid,
            pid,
            name,
            num_buttons,
        })
    }
}

// --------------------------------------------------------------------------- thread + capture

/// Ask the input thread started by [`spawn_input_thread`] to exit.
pub fn request_stop() {
    STOP.store(true, Ordering::SeqCst);
}

/// Forward presses to the engine. Returns `false` once the receiver is gone.
fn forward(presses: Vec<Press>, events: &Sender<EngineEvent>) -> bool {
    for p in presses {
        let ev = EngineEvent::Input(InputEvent::ButtonDown {
            device: p.signature,
            button: p.button,
        });
        if events.send(ev).is_err() {
            return false;
        }
    }
    true
}

/// Forward key presses (as button presses of the keyboard pseudo-device) to the engine.
/// Returns `false` once the receiver is gone.
fn forward_keys(keys: Vec<u8>, events: &Sender<EngineEvent>) -> bool {
    for vk in keys {
        let ev = EngineEvent::Input(InputEvent::ButtonDown {
            device: DeviceSignature::keyboard(),
            button: vk,
        });
        if events.send(ev).is_err() {
            return false;
        }
    }
    true
}

pub fn spawn_input_thread(events: Sender<EngineEvent>) -> std::thread::JoinHandle<()> {
    STOP.store(false, Ordering::SeqCst);
    std::thread::Builder::new()
        .name("input".into())
        .spawn(move || {
            let mut tracker = Tracker::new(Win32Joy, RESCAN_EVERY);
            let mut generation = joystick_generation();
            let mut key_tracker = KeyTracker::default();
            let mut next = Instant::now();
            while !STOP.load(Ordering::SeqCst) {
                // After a reload, slots may hold other devices: start over from a fresh
                // baseline (held buttons never fire).
                if joystick_generation() != generation {
                    generation = joystick_generation();
                    tracker = Tracker::new(Win32Joy, RESCAN_EVERY);
                }
                let presses = {
                    let _guard = joystick_lock();
                    tracker.poll()
                };
                if !forward(presses, &events) {
                    break;
                }
                // Only the keys that are bound are read (see `keyboard::set_watched_keys`).
                let keys = key_tracker.poll(&mut Win32Keys, &watched_keys());
                if !forward_keys(keys, &events) {
                    break;
                }
                // Fixed-rate schedule so a slow poll does not stretch the period.
                next += POLL_INTERVAL;
                let now = Instant::now();
                if next > now {
                    std::thread::sleep(next - now);
                } else {
                    next = now;
                }
            }
            tracing::debug!("input thread exiting");
        })
        .expect("failed to spawn input thread")
}

/// Wait for the first rising edge on any slot, or until `timeout`. The state of every slot at the
/// start (and of any device that appears meanwhile) is the baseline, so buttons that are already
/// held do not count.
/// Joystick-only capture; the app uses `input::capture_any`, which also watches keys.
#[cfg(test)]
pub fn capture_with<R: SlotReader>(
    reader: R,
    timeout: Duration,
    interval: Duration,
) -> Option<(DeviceSignature, u8)> {
    let deadline = Instant::now() + timeout;
    let mut tracker = Tracker::new(reader, 1);
    tracker.poll(); // baseline
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        std::thread::sleep(interval.min(remaining));
        if let Some(p) = tracker.poll().into_iter().next() {
            return Some((p.signature, p.button));
        }
        if Instant::now() >= deadline {
            return None;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        collections::HashMap,
        sync::{Arc, Mutex},
    };

    use super::*;

    #[derive(Default)]
    struct FakeState {
        devices: HashMap<u32, (SlotCaps, u32)>,
    }

    #[derive(Clone, Default)]
    struct Fake(Arc<Mutex<FakeState>>);

    impl Fake {
        fn plug(&self, slot: u32, vid: u16, pid: u16, name: &str, mask: u32) {
            let caps = SlotCaps {
                vid,
                pid,
                name: name.into(),
                num_buttons: 32,
            };
            self.0.lock().unwrap().devices.insert(slot, (caps, mask));
        }
        fn unplug(&self, slot: u32) {
            self.0.lock().unwrap().devices.remove(&slot);
        }
        fn set(&self, slot: u32, mask: u32) {
            self.0.lock().unwrap().devices.get_mut(&slot).unwrap().1 = mask;
        }
    }

    impl SlotReader for Fake {
        fn buttons(&mut self, slot: u32) -> Option<u32> {
            self.0.lock().unwrap().devices.get(&slot).map(|d| d.1)
        }
        fn caps(&mut self, slot: u32) -> Option<SlotCaps> {
            self.0
                .lock()
                .unwrap()
                .devices
                .get(&slot)
                .map(|d| d.0.clone())
        }
    }

    fn buttons_of(presses: &[Press]) -> Vec<u8> {
        presses.iter().map(|p| p.button).collect()
    }

    #[test]
    fn pressed_buttons_are_one_based() {
        assert_eq!(pressed_buttons(0), Vec::<u8>::new());
        assert_eq!(pressed_buttons(0b1), vec![1]);
        assert_eq!(pressed_buttons(0b1010_0001), vec![1, 6, 8]);
        assert_eq!(pressed_buttons(1 << 31), vec![32]);
        assert_eq!(pressed_buttons(u32::MAX).len(), 32);
    }

    #[test]
    fn slot_caps_signature_uses_upper_hex_and_name() {
        let caps = SlotCaps {
            vid: 0x1fc9,
            pid: 0x8253,
            name: "  Ascher F28-SC ".into(),
            num_buttons: 20,
        };
        let sig = caps.signature();
        assert_eq!(sig.vid, "1FC9");
        assert_eq!(sig.pid, "8253");
        assert_eq!(sig.name.as_deref(), Some("Ascher F28-SC"));
        assert_eq!(sig.serial, None);

        let nameless = SlotCaps {
            name: "  ".into(),
            ..caps
        };
        assert_eq!(nameless.signature().name, None);
    }

    #[test]
    fn rising_edge_fires_once_not_while_held() {
        let fake = Fake::default();
        fake.plug(0, 1, 2, "Pad", 0);
        let mut t = Tracker::new(fake.clone(), 1);
        assert!(t.poll().is_empty());

        fake.set(0, 1 << 6); // button 7 down
        let p = t.poll();
        assert_eq!(buttons_of(&p), vec![7]);
        assert_eq!(p[0].slot, 0);
        assert_eq!(p[0].signature.vid, "0001");
        assert_eq!(p[0].held, 1 << 6);

        // Still held for many polls: nothing.
        for _ in 0..10 {
            assert!(t.poll().is_empty());
        }

        // Release: falling edge does not fire.
        fake.set(0, 0);
        assert!(t.poll().is_empty());

        // Press again: fires again.
        fake.set(0, 1 << 6);
        assert_eq!(buttons_of(&t.poll()), vec![7]);
    }

    #[test]
    fn simultaneous_buttons_fire_in_ascending_order() {
        let fake = Fake::default();
        fake.plug(0, 1, 2, "Pad", 0);
        let mut t = Tracker::new(fake.clone(), 1);
        t.poll();
        fake.set(0, 0b1000_0101);
        assert_eq!(buttons_of(&t.poll()), vec![1, 3, 8]);
    }

    #[test]
    fn additional_button_while_another_is_held_fires_only_the_new_one() {
        let fake = Fake::default();
        fake.plug(0, 1, 2, "Pad", 0);
        let mut t = Tracker::new(fake.clone(), 1);
        t.poll();
        fake.set(0, 0b01);
        assert_eq!(buttons_of(&t.poll()), vec![1]);
        fake.set(0, 0b11);
        let p = t.poll();
        assert_eq!(buttons_of(&p), vec![2]);
        assert_eq!(p[0].held, 0b11);
    }

    #[test]
    fn buttons_held_at_startup_never_fire() {
        let fake = Fake::default();
        fake.plug(0, 1, 2, "Pad", 0b101); // buttons 1 and 3 held when we start
        let mut t = Tracker::new(fake.clone(), 1);
        assert!(t.poll().is_empty());
        assert!(t.poll().is_empty());

        // Releasing and pressing again does fire.
        fake.set(0, 0);
        assert!(t.poll().is_empty());
        fake.set(0, 0b100);
        assert_eq!(buttons_of(&t.poll()), vec![3]);
    }

    #[test]
    fn hot_plugged_device_with_held_button_does_not_fire() {
        let fake = Fake::default();
        let mut t = Tracker::new(fake.clone(), 1);
        assert!(t.poll().is_empty());

        fake.plug(3, 1, 2, "Pad", 1 << 4);
        assert!(t.poll().is_empty());
        assert!(t.poll().is_empty());

        fake.set(3, (1 << 4) | (1 << 5));
        assert_eq!(buttons_of(&t.poll()), vec![6]);
    }

    #[test]
    fn reconnect_re_baselines_held_buttons() {
        let fake = Fake::default();
        fake.plug(0, 1, 2, "Pad", 0);
        let mut t = Tracker::new(fake.clone(), 1);
        t.poll();
        fake.set(0, 1);
        assert_eq!(buttons_of(&t.poll()), vec![1]);

        fake.unplug(0);
        assert!(t.poll().is_empty());
        assert!(t.poll().is_empty());

        // Back with button 1 held: no fire (baseline), but a new button does.
        fake.plug(0, 1, 2, "Pad", 1);
        assert!(t.poll().is_empty());
        assert!(t.poll().is_empty());
        fake.set(0, 0b11);
        assert_eq!(buttons_of(&t.poll()), vec![2]);
    }

    #[test]
    fn reconnect_in_a_different_slot_works() {
        let fake = Fake::default();
        fake.plug(0, 1, 2, "Pad", 0);
        let mut t = Tracker::new(fake.clone(), 1);
        t.poll();
        fake.unplug(0);
        t.poll();
        fake.plug(5, 1, 2, "Pad", 0);
        t.poll();
        fake.set(5, 1 << 1);
        let p = t.poll();
        assert_eq!(buttons_of(&p), vec![2]);
        assert_eq!(p[0].slot, 5);
    }

    #[test]
    fn two_devices_are_tracked_independently() {
        let fake = Fake::default();
        fake.plug(0, 0x1FC9, 0x8253, "Rim", 0);
        fake.plug(1, 0x046D, 0xC294, "Wheel", 0);
        let mut t = Tracker::new(fake.clone(), 1);
        t.poll();

        fake.set(1, 1 << 2);
        let p = t.poll();
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].signature.vid, "046D");
        assert_eq!(p[0].button, 3);

        fake.set(0, 1 << 2);
        let p = t.poll();
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].signature.vid, "1FC9");

        // Both pressing at once in the same poll: one event each, slot order.
        fake.set(0, 0b11 << 2);
        fake.set(1, 0b11 << 2);
        let p = t.poll();
        assert_eq!(p.len(), 2);
        assert_eq!((p[0].slot, p[0].button), (0, 4));
        assert_eq!((p[1].slot, p[1].button), (1, 4));
    }

    #[test]
    fn two_identical_devices_are_distinct_slots() {
        let fake = Fake::default();
        fake.plug(0, 0x1FC9, 0x8253, "Rim", 0);
        fake.plug(1, 0x1FC9, 0x8253, "Rim", 0);
        let mut t = Tracker::new(fake.clone(), 1);
        t.poll();
        fake.set(0, 1);
        fake.set(1, 1);
        let p = t.poll();
        assert_eq!(p.len(), 2);
        assert_eq!(p[0].signature, p[1].signature);
        assert_eq!((p[0].slot, p[1].slot), (0, 1));
        // Releasing one does not disturb the other.
        fake.set(0, 0);
        assert!(t.poll().is_empty());
        fake.set(0, 1);
        let p = t.poll();
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].slot, 0);
    }

    #[test]
    fn unplug_of_one_device_keeps_the_other_running() {
        let fake = Fake::default();
        fake.plug(0, 1, 1, "A", 0);
        fake.plug(1, 2, 2, "B", 0);
        let mut t = Tracker::new(fake.clone(), 1);
        t.poll();
        fake.unplug(0);
        fake.set(1, 1);
        let p = t.poll();
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].slot, 1);
    }

    #[test]
    fn empty_slots_are_only_rescanned_periodically() {
        let fake = Fake::default();
        let mut t = Tracker::new(fake.clone(), 5);
        t.poll(); // poll 0 scans
        fake.plug(2, 1, 2, "Pad", 0);
        // polls 1..=4 do not scan: the device is not noticed yet.
        for _ in 0..4 {
            t.poll();
        }
        fake.set(2, 1);
        // poll 5 scans and baselines the (already pressed) device: still no fire.
        assert!(t.poll().is_empty());
        // Now it is tracked and a new press is seen immediately.
        fake.set(2, 0);
        assert!(t.poll().is_empty());
        fake.set(2, 1);
        assert_eq!(buttons_of(&t.poll()), vec![1]);
    }

    #[test]
    fn connected_slot_without_caps_is_retried_later() {
        struct Flaky {
            caps_ok: bool,
        }
        impl SlotReader for Flaky {
            fn buttons(&mut self, slot: u32) -> Option<u32> {
                (slot == 0).then_some(0)
            }
            fn caps(&mut self, _: u32) -> Option<SlotCaps> {
                self.caps_ok.then(|| SlotCaps {
                    vid: 1,
                    pid: 2,
                    name: "x".into(),
                    num_buttons: 8,
                })
            }
        }
        let mut t = Tracker::new(Flaky { caps_ok: false }, 1);
        assert!(t.poll().is_empty());
        assert!(t.slots[0].is_none());
        t.reader.caps_ok = true;
        t.poll();
        assert!(t.slots[0].is_some());
    }

    #[test]
    fn scan_and_connected_signatures() {
        let fake = Fake::default();
        fake.plug(0, 0x1FC9, 0x8253, "Rim", 0);
        fake.plug(4, 0x1FC9, 0x8253, "Rim", 0);
        let mut f = fake.clone();
        let slots = scan_slots(&mut f);
        assert_eq!(slots.iter().map(|s| s.0).collect::<Vec<_>>(), vec![0, 4]);
        let sigs = connected_signatures_from(&mut f);
        assert_eq!(sigs.len(), 2);
        assert_eq!(sigs[0], sigs[1]);
        assert!(connected_signatures_from(&mut Fake::default()).is_empty());
    }

    #[test]
    fn forward_sends_input_events_and_detects_closed_channel() {
        let (tx, rx) = crossbeam_channel::unbounded();
        let press = Press {
            slot: 0,
            signature: DeviceSignature::new(1, 2),
            button: 7,
            held: 1 << 6,
        };
        assert!(forward(vec![press.clone()], &tx));
        match rx.try_recv().unwrap() {
            EngineEvent::Input(InputEvent::ButtonDown { device, button }) => {
                assert_eq!(device, press.signature);
                assert_eq!(button, 7);
            }
            other => panic!("unexpected event {other:?}"),
        }
        drop(rx);
        assert!(!forward(vec![press], &tx));
    }

    // ---- capture

    #[test]
    fn capture_times_out_with_none() {
        let fake = Fake::default();
        fake.plug(0, 1, 2, "Pad", 0);
        let started = Instant::now();
        let r = capture_with(fake, Duration::from_millis(80), Duration::from_millis(5));
        assert!(r.is_none());
        let took = started.elapsed();
        assert!(took >= Duration::from_millis(80));
        assert!(took < Duration::from_secs(2));
    }

    #[test]
    fn capture_with_zero_timeout_returns_immediately() {
        let fake = Fake::default();
        fake.plug(0, 1, 2, "Pad", 0);
        assert!(capture_with(fake, Duration::ZERO, Duration::from_millis(5)).is_none());
    }

    #[test]
    fn capture_with_no_devices_times_out() {
        let r = capture_with(
            Fake::default(),
            Duration::from_millis(40),
            Duration::from_millis(5),
        );
        assert!(r.is_none());
    }

    #[test]
    fn capture_returns_first_new_press_and_ignores_held_buttons() {
        let fake = Fake::default();
        fake.plug(0, 0x1FC9, 0x8253, "Rim", 1 << 0); // button 1 held during capture
        fake.plug(1, 0x046D, 0xC294, "Wheel", 0);
        let presser = fake.clone();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(60));
            presser.set(1, 1 << 2); // button 3 on the second device
        });
        let r = capture_with(fake, Duration::from_secs(5), Duration::from_millis(5));
        t.join().unwrap();
        let (sig, button) = r.expect("a press should be captured");
        assert_eq!(sig.vid, "046D");
        assert_eq!(sig.pid, "C294");
        assert_eq!(button, 3);
    }

    #[test]
    fn capture_ignores_device_that_appears_with_held_button() {
        let fake = Fake::default();
        let plugger = fake.clone();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            plugger.plug(0, 1, 2, "Pad", 1 << 5);
        });
        let r = capture_with(fake, Duration::from_millis(200), Duration::from_millis(5));
        t.join().unwrap();
        assert!(r.is_none());
    }

    #[test]
    fn reloading_the_joystick_list_bumps_the_generation() {
        let before = joystick_generation();
        reload_joysticks(); // real winmm call; harmless without controllers
        assert!(joystick_generation() > before);
        // The lock is free again afterwards.
        drop(joystick_lock());
    }
}
