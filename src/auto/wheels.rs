//! Wheel presence: turns successive "which controllers are connected" polls into debounced
//! connect/disconnect events, including `WheelConnected` once at startup for wheels already
//! plugged in. **Owner: Agent E.**
//!
//! The presence source is injected (`crate::input::connected_signatures` in production, see
//! `auto::spawn_detect_thread`), and so is the "which connected device does this stored
//! signature refer to" function ([`FindFn`], `crate::input::signature::find` in production).
//!
//! Only wheels referenced by an enabled auto-calibration rule produce events (while the master
//! switch is on); `track_all` (used by `--detect-demo`) reports every connected device.

use super::{
    debounce::{Change, Debouncer},
    games::DEBOUNCE_POLLS,
};
use crate::core::{
    settings::Settings,
    types::{DetectEvent, DeviceSignature},
};

/// Same shape as `crate::input::signature::find`.
pub type FindFn =
    for<'a> fn(&DeviceSignature, &'a [DeviceSignature]) -> Option<(&'a DeviceSignature, bool)>;

/// Connected controllers right now.
pub type PresenceSource = Box<dyn FnMut() -> Vec<DeviceSignature> + Send>;

/// The connected devices that need watching, in rule priority order (table order). With
/// `track_all` every connected device is returned in the order given.
pub fn wheels_to_track(
    settings: &Settings,
    connected: &[DeviceSignature],
    find: FindFn,
    track_all: bool,
) -> Vec<DeviceSignature> {
    if track_all {
        return connected.to_vec();
    }
    let ac = &settings.auto_calibration;
    if !ac.enabled {
        return Vec::new();
    }
    let mut out: Vec<DeviceSignature> = Vec::new();
    for rule in ac.rules.iter().filter(|r| r.enabled) {
        if let Some((sig, _ambiguous)) = find(&rule.wheel, connected)
            && !out.contains(sig)
        {
            out.push(sig.clone());
        }
    }
    out
}

/// Debounced wheel connect/disconnect detection over successive polls.
#[derive(Debug)]
pub struct WheelWatcher {
    debouncer: Debouncer<DeviceSignature>,
}

impl Default for WheelWatcher {
    fn default() -> Self {
        Self {
            // Wheels that are already plugged in at startup are reported at once; later
            // changes are debounced like games.
            debouncer: Debouncer::with_trusted_first_poll(DEBOUNCE_POLLS),
        }
    }
}

impl WheelWatcher {
    /// One poll. `Disconnected` events come before `Connected` ones (a rim swap is then seen as
    /// out-then-in), and connects follow rule priority.
    pub fn poll(
        &mut self,
        settings: &Settings,
        connected: &[DeviceSignature],
        find: FindFn,
        track_all: bool,
    ) -> Vec<DetectEvent> {
        let tracked = wheels_to_track(settings, connected, find, track_all);
        self.debouncer
            .update(&tracked)
            .into_iter()
            .map(|c| match c {
                Change::Appeared(sig) => DetectEvent::WheelConnected(sig),
                Change::Disappeared(sig) => DetectEvent::WheelDisconnected(sig),
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::settings::CalibrationRule;

    /// Test double for `input::signature::find`: VID/PID equal, serial equal when both set.
    pub(crate) fn test_find<'a>(
        wanted: &DeviceSignature,
        connected: &'a [DeviceSignature],
    ) -> Option<(&'a DeviceSignature, bool)> {
        let hits: Vec<_> = connected
            .iter()
            .filter(|c| {
                c.vid.eq_ignore_ascii_case(&wanted.vid)
                    && c.pid.eq_ignore_ascii_case(&wanted.pid)
                    && match (&c.serial, &wanted.serial) {
                        (Some(a), Some(b)) => a == b,
                        _ => true,
                    }
            })
            .collect();
        hits.first().map(|h| (*h, hits.len() > 1))
    }

    fn sig(vid: u16, pid: u16) -> DeviceSignature {
        DeviceSignature::new(vid, pid)
    }

    fn settings_with(rules: &[(bool, DeviceSignature)]) -> Settings {
        let mut s = Settings::default();
        s.auto_calibration.enabled = true;
        s.auto_calibration.rules = rules
            .iter()
            .map(|(enabled, wheel)| CalibrationRule {
                enabled: *enabled,
                wheel: wheel.clone(),
                calibration: "C".into(),
            })
            .collect();
        s
    }

    fn poll(w: &mut WheelWatcher, s: &Settings, connected: &[DeviceSignature]) -> Vec<DetectEvent> {
        w.poll(s, connected, test_find, false)
    }

    #[test]
    fn wheel_already_plugged_in_at_startup_is_reported_at_once() {
        let a = sig(0x1FC9, 0x8253);
        let s = settings_with(&[(true, a.clone())]);
        let mut w = WheelWatcher::default();
        assert_eq!(
            poll(&mut w, &s, std::slice::from_ref(&a)),
            vec![DetectEvent::WheelConnected(a.clone())]
        );
        assert!(poll(&mut w, &s, std::slice::from_ref(&a)).is_empty());
    }

    #[test]
    fn later_connect_and_disconnect_are_debounced() {
        let a = sig(0x1FC9, 0x8253);
        let s = settings_with(&[(true, a.clone())]);
        let mut w = WheelWatcher::default();
        assert!(poll(&mut w, &s, &[]).is_empty());
        assert!(poll(&mut w, &s, std::slice::from_ref(&a)).is_empty());
        assert_eq!(
            poll(&mut w, &s, std::slice::from_ref(&a)),
            vec![DetectEvent::WheelConnected(a.clone())]
        );
        assert!(poll(&mut w, &s, &[]).is_empty());
        assert_eq!(
            poll(&mut w, &s, &[]),
            vec![DetectEvent::WheelDisconnected(a)]
        );
    }

    #[test]
    fn unreferenced_and_disabled_wheels_are_ignored() {
        let a = sig(0x1FC9, 0x8253);
        let b = sig(0x044F, 0xB65E);
        let s = settings_with(&[(true, a.clone()), (false, b.clone())]);
        let mut w = WheelWatcher::default();
        let connected = [a.clone(), b, sig(0x0001, 0x0002)];
        assert_eq!(
            poll(&mut w, &s, &connected),
            vec![DetectEvent::WheelConnected(a)]
        );
    }

    #[test]
    fn master_switch_off_reports_nothing() {
        let a = sig(0x1FC9, 0x8253);
        let mut s = settings_with(&[(true, a.clone())]);
        s.auto_calibration.enabled = false;
        let mut w = WheelWatcher::default();
        assert!(poll(&mut w, &s, std::slice::from_ref(&a)).is_empty());
    }

    #[test]
    fn startup_with_two_wheels_reports_in_rule_order() {
        let a = sig(0x1FC9, 0x8253);
        let b = sig(0x044F, 0xB65E);
        // Rule order b, a; connection order a, b.
        let s = settings_with(&[(true, b.clone()), (true, a.clone())]);
        let mut w = WheelWatcher::default();
        assert_eq!(
            poll(&mut w, &s, &[a.clone(), b.clone()]),
            vec![
                DetectEvent::WheelConnected(b),
                DetectEvent::WheelConnected(a)
            ]
        );
    }

    #[test]
    fn rim_swap_reports_disconnect_before_connect() {
        let a = sig(0x1FC9, 0x8253);
        let b = sig(0x044F, 0xB65E);
        let s = settings_with(&[(true, a.clone()), (true, b.clone())]);
        let mut w = WheelWatcher::default();
        poll(&mut w, &s, std::slice::from_ref(&a));
        assert!(poll(&mut w, &s, std::slice::from_ref(&b)).is_empty());
        assert_eq!(
            poll(&mut w, &s, std::slice::from_ref(&b)),
            vec![
                DetectEvent::WheelDisconnected(a),
                DetectEvent::WheelConnected(b)
            ]
        );
    }

    #[test]
    fn event_carries_the_connected_signature_not_the_rule_signature() {
        let rule = sig(0x1FC9, 0x8253);
        let real = sig(0x1FC9, 0x8253).with_name("Ascher F28-SC");
        let s = settings_with(&[(true, rule)]);
        let mut w = WheelWatcher::default();
        assert_eq!(
            poll(&mut w, &s, std::slice::from_ref(&real)),
            vec![DetectEvent::WheelConnected(real)]
        );
    }

    #[test]
    fn track_all_reports_every_device() {
        let a = sig(1, 2);
        let b = sig(3, 4);
        let s = Settings::default();
        let mut w = WheelWatcher::default();
        let ev = w.poll(&s, &[a.clone(), b.clone()], test_find, true);
        assert_eq!(
            ev,
            vec![
                DetectEvent::WheelConnected(a),
                DetectEvent::WheelConnected(b)
            ]
        );
    }
}
