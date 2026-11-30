//! PC keyboard keys as buttons.
//!
//! A key is a "button" of the built-in pseudo-device [`DeviceSignature::keyboard`]: the button
//! number is the Windows virtual-key code (1..=254). That way bindings, matching, "Press to bind"
//! and the engine work for keys exactly as for controller buttons.
//!
//! Keys are read with `GetAsyncKeyState`, which works while a game has focus and does **not**
//! swallow the key: the game still receives it. Only keys that are actually bound are polled
//! (see [`set_watched_keys`]); every key is polled only while the settings window waits for a
//! key to bind. Key codes are never logged.
//!
//! Limits: `GetAsyncKeyState` sees nothing while the foreground window runs elevated and this
//! app does not, and a bound key also works (and reaches) every other program. Function keys and
//! the numeric keypad make good choices.

use std::sync::atomic::{AtomicU64, Ordering};

/// Keys that cannot be bound: the generic Shift/Ctrl/Alt (their left/right variants can be), and
/// the mouse buttons (clicking "Press to bind" must not bind the click).
pub fn is_bindable(vk: u8) -> bool {
    (0x08..=0xFE).contains(&vk) && !matches!(vk, 0x10..=0x12)
}

// --------------------------------------------------------------------------- key sets

/// A set of virtual-key codes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct KeySet([u64; 4]);

impl KeySet {
    pub fn from_keys(keys: impl IntoIterator<Item = u8>) -> Self {
        let mut set = Self::default();
        for k in keys {
            set.insert(k);
        }
        set
    }

    /// Every key that can be bound.
    pub fn all_bindable() -> Self {
        Self::from_keys((0..=255u8).filter(|k| is_bindable(*k)))
    }

    pub fn insert(&mut self, vk: u8) {
        self.0[usize::from(vk / 64)] |= 1 << (vk % 64);
    }

    pub fn remove(&mut self, vk: u8) {
        self.0[usize::from(vk / 64)] &= !(1 << (vk % 64));
    }

    pub fn contains(&self, vk: u8) -> bool {
        self.0[usize::from(vk / 64)] & (1 << (vk % 64)) != 0
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.0.iter().all(|w| *w == 0)
    }
}

/// The keys the input thread polls, shared with the engine (which knows the bindings).
static WATCHED: [AtomicU64; 4] = [
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
];

/// Tell the input thread which keys to poll. Called by the engine whenever bindings change.
/// Unbindable codes are dropped.
pub fn set_watched_keys(keys: &[u8]) {
    let set = KeySet::from_keys(keys.iter().copied().filter(|k| is_bindable(*k)));
    for (slot, word) in WATCHED.iter().zip(set.0) {
        slot.store(word, Ordering::SeqCst);
    }
}

pub fn watched_keys() -> KeySet {
    KeySet([
        WATCHED[0].load(Ordering::SeqCst),
        WATCHED[1].load(Ordering::SeqCst),
        WATCHED[2].load(Ordering::SeqCst),
        WATCHED[3].load(Ordering::SeqCst),
    ])
}

// --------------------------------------------------------------------------- reading and edges

/// Access to the keyboard state. The real implementation is [`Win32Keys`].
pub trait KeyReader {
    fn is_down(&mut self, vk: u8) -> bool;
}

/// `GetAsyncKeyState`: works without focus.
pub struct Win32Keys;

impl KeyReader for Win32Keys {
    fn is_down(&mut self, vk: u8) -> bool {
        use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
        // SAFETY: plain query with a valid virtual-key code; no pointers involved.
        let state = unsafe { GetAsyncKeyState(i32::from(vk)) };
        // The high bit means "currently down".
        state < 0
    }
}

/// Turns key states into rising edges.
///
/// * A key that was not watched before (or at the very first poll) only records its current
///   state: a key that is already held never fires.
/// * Keys outside the watch set are not read at all.
#[derive(Debug, Default)]
pub struct KeyTracker {
    known: KeySet,
    down: KeySet,
}

impl KeyTracker {
    /// Read the watched keys; returns the virtual-key codes that went from up to down.
    pub fn poll<R: KeyReader>(&mut self, reader: &mut R, watch: &KeySet) -> Vec<u8> {
        let mut presses = Vec::new();
        for vk in 0..=255u8 {
            if !watch.contains(vk) {
                self.known.remove(vk);
                self.down.remove(vk);
                continue;
            }
            let is_down = reader.is_down(vk);
            if !self.known.contains(vk) {
                self.known.insert(vk); // baseline only
            } else if is_down && !self.down.contains(vk) {
                presses.push(vk);
            }
            if is_down {
                self.down.insert(vk);
            } else {
                self.down.remove(vk);
            }
        }
        presses
    }
}

// --------------------------------------------------------------------------- names

/// A readable name for a virtual-key code: `F9`, `Num 5`, `Space`, `A`, ...
pub fn key_name(vk: u8) -> String {
    let fixed = match vk {
        0x08 => "Backspace",
        0x09 => "Tab",
        0x0D => "Enter",
        0x13 => "Pause",
        0x14 => "Caps Lock",
        0x1B => "Esc",
        0x20 => "Space",
        0x21 => "Page Up",
        0x22 => "Page Down",
        0x23 => "End",
        0x24 => "Home",
        0x25 => "Left",
        0x26 => "Up",
        0x27 => "Right",
        0x28 => "Down",
        0x2C => "Print Screen",
        0x2D => "Insert",
        0x2E => "Delete",
        0x5B => "Left Win",
        0x5C => "Right Win",
        0x5D => "Menu",
        0x6A => "Num *",
        0x6B => "Num +",
        0x6D => "Num -",
        0x6E => "Num .",
        0x6F => "Num /",
        0x90 => "Num Lock",
        0x91 => "Scroll Lock",
        0xA0 => "Left Shift",
        0xA1 => "Right Shift",
        0xA2 => "Left Ctrl",
        0xA3 => "Right Ctrl",
        0xA4 => "Left Alt",
        0xA5 => "Right Alt",
        0xBA => ";",
        0xBB => "=",
        0xBC => ",",
        0xBD => "-",
        0xBE => ".",
        0xBF => "/",
        0xC0 => "`",
        0xDB => "[",
        0xDC => "\\",
        0xDD => "]",
        0xDE => "'",
        _ => "",
    };
    if !fixed.is_empty() {
        return fixed.to_string();
    }
    match vk {
        0x30..=0x39 | 0x41..=0x5A => char::from(vk).to_string(),
        0x60..=0x69 => format!("Num {}", vk - 0x60),
        0x70..=0x87 => format!("F{}", vk - 0x70 + 1),
        _ => format!("Key 0x{vk:02X}"),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[derive(Default)]
    struct Fake {
        down: HashSet<u8>,
        reads: Vec<u8>,
    }

    impl KeyReader for Fake {
        fn is_down(&mut self, vk: u8) -> bool {
            self.reads.push(vk);
            self.down.contains(&vk)
        }
    }

    const F9: u8 = 0x78;
    const F10: u8 = 0x79;

    fn watch(keys: &[u8]) -> KeySet {
        KeySet::from_keys(keys.iter().copied())
    }

    #[test]
    fn rising_edge_fires_once_and_again_after_release() {
        let (mut t, mut f, w) = (KeyTracker::default(), Fake::default(), watch(&[F9]));
        assert!(t.poll(&mut f, &w).is_empty(), "baseline");
        f.down.insert(F9);
        assert_eq!(t.poll(&mut f, &w), [F9]);
        assert!(t.poll(&mut f, &w).is_empty(), "held keys do not repeat");
        f.down.remove(&F9);
        assert!(t.poll(&mut f, &w).is_empty());
        f.down.insert(F9);
        assert_eq!(t.poll(&mut f, &w), [F9]);
    }

    #[test]
    fn a_key_already_held_at_the_first_poll_never_fires() {
        let (mut t, mut f, w) = (KeyTracker::default(), Fake::default(), watch(&[F9]));
        f.down.insert(F9);
        assert!(t.poll(&mut f, &w).is_empty());
        assert!(t.poll(&mut f, &w).is_empty());
        f.down.remove(&F9);
        t.poll(&mut f, &w);
        f.down.insert(F9);
        assert_eq!(t.poll(&mut f, &w), [F9]);
    }

    #[test]
    fn a_newly_watched_held_key_is_a_baseline_not_a_press() {
        let (mut t, mut f) = (KeyTracker::default(), Fake::default());
        t.poll(&mut f, &watch(&[F9]));
        f.down.insert(F10);
        assert!(
            t.poll(&mut f, &watch(&[F9, F10])).is_empty(),
            "F10 was already down when it became watched"
        );
        f.down.remove(&F10);
        t.poll(&mut f, &watch(&[F9, F10]));
        f.down.insert(F10);
        assert_eq!(t.poll(&mut f, &watch(&[F9, F10])), [F10]);
    }

    #[test]
    fn unwatched_keys_are_never_read() {
        let (mut t, mut f) = (KeyTracker::default(), Fake::default());
        f.down.extend([F9, F10]);
        t.poll(&mut f, &watch(&[F9]));
        t.poll(&mut f, &watch(&[F9]));
        assert!(f.reads.iter().all(|k| *k == F9), "{:?}", f.reads);
        // Nothing watched at all: nothing read.
        let mut f = Fake::default();
        t.poll(&mut f, &KeySet::default());
        assert!(f.reads.is_empty());
    }

    #[test]
    fn dropping_a_key_from_the_watch_set_resets_its_baseline() {
        let (mut t, mut f) = (KeyTracker::default(), Fake::default());
        t.poll(&mut f, &watch(&[F9]));
        t.poll(&mut f, &watch(&[]));
        f.down.insert(F9);
        assert!(t.poll(&mut f, &watch(&[F9])).is_empty(), "fresh baseline");
    }

    #[test]
    fn multiple_keys_in_one_poll() {
        let (mut t, mut f, w) = (KeyTracker::default(), Fake::default(), watch(&[F9, F10]));
        t.poll(&mut f, &w);
        f.down.extend([F9, F10]);
        assert_eq!(t.poll(&mut f, &w), [F9, F10]);
    }

    #[test]
    fn bindable_keys_exclude_mouse_and_generic_modifiers() {
        for vk in [0x01, 0x02, 0x04, 0x05, 0x06, 0x10, 0x11, 0x12, 0x00, 0xFF] {
            assert!(!is_bindable(vk), "{vk:#x}");
        }
        for vk in [0x08, 0x0D, 0x20, F9, 0x60, 0xA0, 0xA2, 0xA4, 0xBA, 0xFE] {
            assert!(is_bindable(vk), "{vk:#x}");
        }
        let all = KeySet::all_bindable();
        assert!(all.contains(F9) && !all.contains(0x01) && !all.contains(0x11));
    }

    #[test]
    fn key_set_basics() {
        let mut s = KeySet::default();
        assert!(s.is_empty());
        for k in [0u8, 63, 64, 127, 128, 255] {
            s.insert(k);
            assert!(s.contains(k), "{k}");
        }
        s.remove(64);
        assert!(!s.contains(64) && s.contains(63) && s.contains(127));
        assert!(!s.is_empty());
    }

    #[test]
    fn watched_keys_are_shared_and_unbindable_ones_dropped() {
        set_watched_keys(&[F9, 0x01, 0x11, 0xA0]);
        let w = watched_keys();
        assert!(w.contains(F9) && w.contains(0xA0));
        assert!(!w.contains(0x01) && !w.contains(0x11));
        set_watched_keys(&[]);
        assert!(watched_keys().is_empty());
    }

    #[test]
    fn key_names() {
        assert_eq!(key_name(F9), "F9");
        assert_eq!(key_name(0x70), "F1");
        assert_eq!(key_name(0x87), "F24");
        assert_eq!(key_name(0x41), "A");
        assert_eq!(key_name(0x35), "5");
        assert_eq!(key_name(0x65), "Num 5");
        assert_eq!(key_name(0x20), "Space");
        assert_eq!(key_name(0xA2), "Left Ctrl");
        assert_eq!(key_name(0xBA), ";");
        assert_eq!(key_name(0xE9), "Key 0xE9");
    }
}
