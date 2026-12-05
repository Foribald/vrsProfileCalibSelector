//! Pure, egui-free helpers for the settings UI: list reordering, name/id generation, device
//! matching, import diff, validation display and the save debouncer. Everything here is unit
//! tested; the widgets in `tabs` only call into it.

use std::time::{Duration, Instant};

use crate::core::{
    settings::{CalibrationRule, KnownDevice, Settings, SettingsError},
    types::{Calibration, DeviceSignature, DiscoveredDevice, DiscoverySource},
};

// ------------------------------------------------------------------------------ list helpers

/// Move `v[from]` to position `to` (clamped). No-op for an out-of-range `from`.
#[cfg(test)]
pub fn move_item<T>(v: &mut Vec<T>, from: usize, to: usize) {
    if from >= v.len() {
        return;
    }
    let to = to.min(v.len() - 1);
    let item = v.remove(from);
    v.insert(to, item);
}

/// Move up one place. `false` if it was already first (or out of range).
pub fn move_up<T>(v: &mut [T], i: usize) -> bool {
    if i == 0 || i >= v.len() {
        return false;
    }
    v.swap(i, i - 1);
    true
}

/// Move down one place. `false` if it was already last (or out of range).
pub fn move_down<T>(v: &mut [T], i: usize) -> bool {
    if i + 1 >= v.len() {
        return false;
    }
    v.swap(i, i + 1);
    true
}

/// One line of a "tick + reorder" table (Profiles and Calibrations tabs).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListRow {
    pub name: String,
    pub ticked: bool,
    /// Ticked, but no longer available on the device / in the calibrations table.
    pub missing: bool,
    /// Position inside the ordered list, for ticked rows.
    pub list_index: Option<usize>,
}

/// Rows to show: first the ordered, ticked entries (including ones that vanished from the
/// device, flagged `missing`), then every other available name, unticked.
pub fn list_rows(list: &[String], available: &[String]) -> Vec<ListRow> {
    let mut rows: Vec<ListRow> = list
        .iter()
        .enumerate()
        .map(|(i, name)| ListRow {
            name: name.clone(),
            ticked: true,
            missing: !available.contains(name),
            list_index: Some(i),
        })
        .collect();
    for name in available {
        if !list.contains(name) {
            rows.push(ListRow {
                name: name.clone(),
                ticked: false,
                missing: false,
                list_index: None,
            });
        }
    }
    rows
}

/// Tick (append at the end) or untick (remove) `name`. Ticking twice never duplicates.
pub fn set_ticked(list: &mut Vec<String>, name: &str, on: bool) {
    if on {
        if !list.iter().any(|n| n == name) {
            list.push(name.to_string());
        }
    } else {
        list.retain(|n| n != name);
    }
}

/// `base`, or `base 2`, `base 3`, ... until it is not in `existing`.
pub fn unique_name<'a>(base: &str, existing: impl IntoIterator<Item = &'a str> + Clone) -> String {
    let taken = |candidate: &str| existing.clone().into_iter().any(|e| e == candidate);
    if !taken(base) {
        return base.to_string();
    }
    (2..)
        .map(|n| format!("{base} {n}"))
        .find(|c| !taken(c))
        .expect("infinite range")
}

/// A lower-case id for a custom game: letters/digits, other runs become `-`; unique among
/// `existing`.
pub fn game_id(name: &str, existing: &[&str]) -> String {
    let mut slug = String::new();
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c.to_ascii_lowercase());
        } else if !slug.ends_with('-') && !slug.is_empty() {
            slug.push('-');
        }
    }
    let slug = slug.trim_end_matches('-').to_string();
    let base = if slug.is_empty() {
        "game".to_string()
    } else {
        format!("custom-{slug}")
    };
    unique_name(&base, existing.iter().copied())
}

/// Split `"a.exe, b.exe;c.exe"` into trimmed, non-empty names.
pub fn parse_exe_list(text: &str) -> Vec<String> {
    text.split([',', ';', '\n'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

// ------------------------------------------------------------------------------ calibrations

/// Make the calibrations mirror the calibration profiles on the wheel base: each profile is a
/// calibration of the same name (the Calibrations tab lists the device's profiles directly), and
/// a calibration whose profile was deleted on the wheel base goes too, so it is no longer
/// offered (e.g. in the Auto Calibration rules; a rule still naming it says so). Returns whether
/// anything changed.
pub fn sync_calibrations(settings: &mut Settings, on_device: &[String]) -> bool {
    let before = settings.calibrations.len();
    settings
        .calibrations
        .retain(|c| on_device.contains(&c.calibration_profile));
    let mut added = settings.calibrations.len() != before;
    for name in on_device {
        if !settings.calibrations.iter().any(|c| &c.name == name) {
            settings.calibrations.push(crate::core::types::Calibration {
                name: name.clone(),
                calibration_profile: name.clone(),
            });
            added = true;
        }
    }
    added
}

pub fn calibration_names(settings: &Settings) -> Vec<String> {
    settings
        .calibrations
        .iter()
        .map(|c| c.name.clone())
        .collect()
}

// ------------------------------------------------------------------------------ devices

/// Do two signatures refer to the same physical device? VID/PID (case-insensitive) must match;
/// serials must match when both sides have one; without serials the names must match.
pub fn same_device(a: &DeviceSignature, b: &DeviceSignature) -> bool {
    if !a.vid.eq_ignore_ascii_case(&b.vid) || !a.pid.eq_ignore_ascii_case(&b.pid) {
        return false;
    }
    match (&a.serial, &b.serial) {
        (Some(x), Some(y)) => x == y,
        _ => match (&a.name, &b.name) {
            (Some(x), Some(y)) => x == y,
            _ => true,
        },
    }
}

pub fn find_known(settings: &Settings, sig: &DeviceSignature) -> Option<usize> {
    settings
        .devices
        .iter()
        .position(|d| same_device(&d.signature, sig))
}

pub fn is_visible(settings: &Settings, sig: &DeviceSignature) -> bool {
    // The keyboard is always available and needs no ticking.
    sig.is_keyboard() || find_known(settings, sig).is_some_and(|i| settings.devices[i].visible)
}

/// Show/hide a device in the pickers. Unknown devices are added to `settings.devices`.
pub fn set_device_visible(settings: &mut Settings, sig: &DeviceSignature, visible: bool) {
    match find_known(settings, sig) {
        Some(i) => settings.devices[i].visible = visible,
        None => settings.devices.push(KnownDevice {
            signature: sig.clone(),
            visible,
        }),
    }
}

/// Signatures of the devices ticked "show", in settings order.
pub fn visible_signatures(settings: &Settings) -> Vec<DeviceSignature> {
    settings
        .devices
        .iter()
        .filter(|d| d.visible)
        .map(|d| d.signature.clone())
        .collect()
}

/// What the Buttons tab can bind: the keyboard (always) and the devices ticked "show".
pub fn binding_devices(settings: &Settings) -> Vec<DeviceSignature> {
    let mut devices = vec![DeviceSignature::keyboard()];
    devices.extend(visible_signatures(settings));
    devices
}

/// `Ascher F28-SC (1FC9:8253)` plus the serial if there is one.
/// Most bindings the rail lists before `+N`.
const RAIL_BINDINGS: usize = 3;

/// What the rail shows for the buttons bound to `action`: a short text and the full list (one
/// per line) for its tooltip. One binding: `BTN 7` / `F9`; several: `B7 · B9 · F9`, at most three
/// then `+N`; none: `Unbound`.
pub fn binding_summary(
    bindings: &[crate::core::settings::Binding],
    action: crate::core::settings::BindingAction,
) -> (String, String) {
    use crate::input::keyboard::key_name;
    let bound: Vec<_> = bindings.iter().filter(|b| b.action == action).collect();
    if bound.is_empty() {
        return ("Unbound".into(), "No button bound".into());
    }
    let full = bound
        .iter()
        .map(|b| {
            if b.device.is_keyboard() {
                format!("Key {}", key_name(b.button))
            } else {
                format!("BTN {} on {}", b.button, device_label(&b.device))
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    let mut short: Vec<String> = Vec::new();
    for b in &bound {
        let item = match (b.device.is_keyboard(), bound.len()) {
            (true, _) => key_name(b.button),
            (false, 1) => format!("BTN {}", b.button),
            (false, _) => format!("B{}", b.button),
        };
        if !short.contains(&item) {
            short.push(item);
        }
    }
    let extra = short.len().saturating_sub(RAIL_BINDINGS);
    short.truncate(RAIL_BINDINGS);
    let mut text = short.join(" \u{00B7} ");
    if extra > 0 {
        text.push_str(&format!(" +{extra}"));
    }
    (text, full)
}

pub fn device_label(sig: &DeviceSignature) -> String {
    if sig.is_keyboard() {
        return "Keyboard".to_string();
    }
    let id = format!("{}:{}", sig.vid.to_uppercase(), sig.pid.to_uppercase());
    let base = match sig.name.as_deref().filter(|n| !n.trim().is_empty()) {
        Some(name) => format!("{name} ({id})"),
        None => id,
    };
    match &sig.serial {
        Some(s) if !s.is_empty() => format!("{base} #{s}"),
        _ => base,
    }
}

/// Does the name look like the VRS wheel base (PLAN §3.6 asks to label it "VRS")?
pub fn is_vrs_device(sig: &DeviceSignature) -> bool {
    sig.name.as_deref().is_some_and(|n| {
        let n = n.to_lowercase();
        n.contains("vrs") || n.contains("directforce") || n.contains("wheel base")
    })
}

/// Indices of discovered devices that cannot be told apart from another one: same VID/PID,
/// no serial on either side and the same name. The UI warns about them (PLAN §3.6).
pub fn ambiguous_devices(devices: &[DiscoveredDevice]) -> Vec<usize> {
    (0..devices.len())
        .filter(|&i| {
            let a = &devices[i].signature;
            a.serial.is_none()
                && devices.iter().enumerate().any(|(j, d)| {
                    j != i && d.signature.serial.is_none() && same_device(a, &d.signature)
                })
        })
        .collect()
}

// ------------------------------------------------------------------------------ device table

/// One row of the Devices tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceRow {
    pub signature: DeviceSignature,
    pub connected: bool,
    pub sources: Vec<DiscoverySource>,
    /// Remembered in `settings.devices` but not found by discovery right now.
    pub saved_only: bool,
}

/// Discovered devices first (engine order), then devices that only exist in the settings.
pub fn merged_devices(discovered: &[DiscoveredDevice], settings: &Settings) -> Vec<DeviceRow> {
    let mut rows: Vec<DeviceRow> = discovered
        .iter()
        .map(|d| DeviceRow {
            signature: d.signature.clone(),
            connected: d.connected,
            sources: d.sources.clone(),
            saved_only: false,
        })
        .collect();
    for known in &settings.devices {
        if !discovered
            .iter()
            .any(|d| same_device(&d.signature, &known.signature))
        {
            rows.push(DeviceRow {
                signature: known.signature.clone(),
                connected: false,
                sources: Vec::new(),
                saved_only: true,
            });
        }
    }
    rows
}

// ------------------------------------------------------------------------------ validation

/// Hard problems from [`Settings::validate`], one string each. Empty when the settings are OK.
pub fn validation_problems(settings: &Settings) -> Vec<String> {
    match settings.validate() {
        Ok(()) => Vec::new(),
        Err(SettingsError::Invalid(p)) => p,
        Err(other) => vec![other.to_string()],
    }
}

/// Soft warnings (the settings are usable, but something probably is not what the user wants).
/// `device_profiles` is `None` while the wheel base has not reported profiles; then profile
/// names cannot be checked.
#[cfg(test)]
pub fn soft_warnings(settings: &Settings, device_profiles: Option<&[String]>) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(profiles) = device_profiles {
        for n in &settings.profile_list {
            if !profiles.contains(n) {
                out.push(format!(
                    "Profile '{n}' is in the list but not on the wheel base"
                ));
            }
        }
        for r in &settings.auto_profile.rules {
            if !r.profile.is_empty() && !profiles.contains(&r.profile) {
                out.push(format!(
                    "Auto-profile rule uses profile '{}' which is not on the wheel base",
                    r.profile
                ));
            }
        }
    }
    let cals = calibration_names(settings);
    for n in &settings.calibration_list {
        if !cals.contains(n) {
            out.push(format!(
                "Calibration '{n}' is in the list but does not exist"
            ));
        }
    }
    for r in &settings.auto_calibration.rules {
        if !cals.contains(&r.calibration) {
            out.push(format!(
                "Auto-calibration rule uses calibration '{}' which does not exist",
                r.calibration
            ));
        }
    }
    out
}

// ------------------------------------------------------------------------------ import diff

/// How one table of settings changes when `new` replaces `old`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SectionDiff {
    pub label: &'static str,
    pub old: usize,
    pub new: usize,
    pub added: usize,
    pub removed: usize,
    /// Same key, different content (only for tables that have a key).
    pub modified: usize,
    /// Same entries, different order.
    pub reordered: bool,
}

impl SectionDiff {
    pub fn changed(&self) -> bool {
        self.added > 0 || self.removed > 0 || self.modified > 0 || self.reordered
    }

    /// `Bindings: 2 -> 3 (1 added)`.
    pub fn describe(&self) -> String {
        let mut parts = Vec::new();
        if self.added > 0 {
            parts.push(format!("{} added", self.added));
        }
        if self.removed > 0 {
            parts.push(format!("{} removed", self.removed));
        }
        if self.modified > 0 {
            parts.push(format!("{} modified", self.modified));
        }
        if self.reordered {
            parts.push("reordered".to_string());
        }
        let detail = if parts.is_empty() {
            "unchanged".to_string()
        } else {
            parts.join(", ")
        };
        format!("{}: {} -> {} ({detail})", self.label, self.old, self.new)
    }
}

/// Summary of what an import would change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsDiff {
    pub general_changed: bool,
    pub overlay_changed: bool,
    pub auto_profile_enabled_changed: bool,
    pub auto_calibration_enabled_changed: bool,
    pub sections: Vec<SectionDiff>,
}

impl SettingsDiff {
    pub fn is_empty(&self) -> bool {
        !self.general_changed
            && !self.overlay_changed
            && !self.auto_profile_enabled_changed
            && !self.auto_calibration_enabled_changed
            && self.sections.iter().all(|s| !s.changed())
    }

    #[cfg(test)]
    pub fn section(&self, label: &str) -> Option<&SectionDiff> {
        self.sections.iter().find(|s| s.label == label)
    }

    /// Human-readable lines for the confirmation dialog.
    pub fn lines(&self) -> Vec<String> {
        let mut out = Vec::new();
        if self.general_changed {
            out.push("General settings: changed".to_string());
        }
        if self.overlay_changed {
            out.push("Overlay settings: changed".to_string());
        }
        if self.auto_profile_enabled_changed {
            out.push("Auto profile switch: changed".to_string());
        }
        if self.auto_calibration_enabled_changed {
            out.push("Auto calibration switch: changed".to_string());
        }
        out.extend(self.sections.iter().map(SectionDiff::describe));
        out
    }
}

fn diff_items<T: PartialEq>(label: &'static str, old: &[T], new: &[T]) -> SectionDiff {
    let added = new.iter().filter(|n| !old.contains(n)).count();
    let removed = old.iter().filter(|o| !new.contains(o)).count();
    let reordered = added == 0 && removed == 0 && old != new;
    SectionDiff {
        label,
        old: old.len(),
        new: new.len(),
        added,
        removed,
        modified: 0,
        reordered,
    }
}

/// Like [`diff_items`], but items with the same key count as "modified" when they differ.
fn diff_keyed<T: PartialEq, K: PartialEq>(
    label: &'static str,
    old: &[T],
    new: &[T],
    key: impl Fn(&T) -> K,
) -> SectionDiff {
    let added = new
        .iter()
        .filter(|n| !old.iter().any(|o| key(o) == key(n)))
        .count();
    let removed = old
        .iter()
        .filter(|o| !new.iter().any(|n| key(n) == key(o)))
        .count();
    let modified = new
        .iter()
        .filter(|n| old.iter().any(|o| key(o) == key(n) && o != *n))
        .count();
    let reordered = added == 0 && removed == 0 && modified == 0 && old != new;
    SectionDiff {
        label,
        old: old.len(),
        new: new.len(),
        added,
        removed,
        modified,
        reordered,
    }
}

/// What importing `new` over `old` would change.
pub fn diff_settings(old: &Settings, new: &Settings) -> SettingsDiff {
    let cal_key = |c: &Calibration| c.name.clone();
    let rule_key = |r: &CalibrationRule| r.wheel.clone();
    SettingsDiff {
        general_changed: old.general != new.general,
        overlay_changed: old.overlay != new.overlay,
        auto_profile_enabled_changed: old.auto_profile.enabled != new.auto_profile.enabled,
        auto_calibration_enabled_changed: old.auto_calibration.enabled
            != new.auto_calibration.enabled,
        sections: vec![
            diff_items("Buttons", &old.bindings, &new.bindings),
            diff_items("Profile list", &old.profile_list, &new.profile_list),
            diff_items(
                "Calibration list",
                &old.calibration_list,
                &new.calibration_list,
            ),
            diff_keyed(
                "Calibrations",
                &old.calibrations,
                &new.calibrations,
                cal_key,
            ),
            diff_keyed("Devices", &old.devices, &new.devices, |d: &KnownDevice| {
                (
                    d.signature.vid.clone(),
                    d.signature.pid.clone(),
                    d.signature.serial.clone(),
                )
            }),
            diff_keyed(
                "Games",
                &old.auto_profile.games,
                &new.auto_profile.games,
                |g| g.id.clone(),
            ),
            diff_items(
                "Auto-profile rules",
                &old.auto_profile.rules,
                &new.auto_profile.rules,
            ),
            diff_keyed(
                "Auto-calibration rules",
                &old.auto_calibration.rules,
                &new.auto_calibration.rules,
                rule_key,
            ),
        ],
    }
}

// ------------------------------------------------------------------------------ save debounce

/// Decides when edited settings are written to disk and published to the engine: after the
/// edits have been quiet for `quiet` and no pointer button is held (so dragging a slider does
/// not save on every frame). Pure: the caller passes the time in.
#[derive(Debug)]
pub struct PublishGate {
    quiet: Duration,
    last_change: Option<Instant>,
}

impl PublishGate {
    pub fn new(quiet: Duration) -> Self {
        Self {
            quiet,
            last_change: None,
        }
    }

    /// Call once per frame. `changed`: the draft differs from what was last published.
    /// `held`: the pointer is down. Returns `true` when it is time to publish.
    pub fn poll(&mut self, changed: bool, held: bool, now: Instant) -> bool {
        if !changed {
            self.last_change = None;
            return false;
        }
        let since = *self.last_change.get_or_insert(now);
        if held {
            self.last_change = Some(now);
            return false;
        }
        now.duration_since(since) >= self.quiet
    }

    /// Time to wait before the next poll can succeed, for `request_repaint_after`.
    pub fn quiet(&self) -> Duration {
        self.quiet
    }

    /// Forget a pending change (after publishing).
    pub fn reset(&mut self) {
        self.last_change = None;
    }
}

// ------------------------------------------------------------------------------ tests

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::settings::{Binding, BindingAction, Game, ProfileRule};

    fn names(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn reorder_helpers() {
        let mut v = vec![1, 2, 3, 4];
        assert!(move_up(&mut v, 2));
        assert_eq!(v, [1, 3, 2, 4]);
        assert!(!move_up(&mut v, 0));
        assert!(move_down(&mut v, 2));
        assert_eq!(v, [1, 3, 4, 2]);
        assert!(!move_down(&mut v, 3));
        assert!(!move_up(&mut v, 9) && !move_down(&mut v, 9));
        move_item(&mut v, 0, 99);
        assert_eq!(v, [3, 4, 2, 1]);
        move_item(&mut v, 3, 0);
        assert_eq!(v, [1, 3, 4, 2]);
        move_item(&mut v, 17, 0);
        assert_eq!(v, [1, 3, 4, 2]);
        let mut empty: Vec<i32> = vec![];
        move_item(&mut empty, 0, 0);
        assert!(!move_down(&mut empty, 0));
    }

    #[test]
    fn rows_put_ticked_first_in_order_and_flag_missing() {
        let list = names(&["B", "Gone", "A"]);
        let avail = names(&["A", "B", "C"]);
        let rows = list_rows(&list, &avail);
        let summary: Vec<_> = rows
            .iter()
            .map(|r| (r.name.as_str(), r.ticked, r.missing))
            .collect();
        assert_eq!(
            summary,
            [
                ("B", true, false),
                ("Gone", true, true),
                ("A", true, false),
                ("C", false, false)
            ]
        );
        assert_eq!(rows[2].list_index, Some(2));
        assert_eq!(rows[3].list_index, None);
    }

    #[test]
    fn ticking_appends_once_and_unticking_removes() {
        let mut l = names(&["A"]);
        set_ticked(&mut l, "B", true);
        set_ticked(&mut l, "B", true);
        assert_eq!(l, ["A", "B"]);
        set_ticked(&mut l, "A", false);
        set_ticked(&mut l, "zzz", false);
        assert_eq!(l, ["B"]);
    }

    #[test]
    fn unique_names_and_game_ids() {
        assert_eq!(unique_name("New", ["A"]), "New");
        assert_eq!(unique_name("New", ["New", "New 2"]), "New 3");
        assert_eq!(game_id("Assetto Corsa!", &[]), "custom-assetto-corsa");
        assert_eq!(
            game_id("Assetto Corsa", &["custom-assetto-corsa"]),
            "custom-assetto-corsa 2"
        );
        assert_eq!(game_id("???", &[]), "game");
    }

    #[test]
    fn exe_list_parsing() {
        assert_eq!(
            parse_exe_list(" a.exe, b.exe ;c.exe\n,, "),
            ["a.exe", "b.exe", "c.exe"]
        );
        assert!(parse_exe_list("  ").is_empty());
    }

    fn cal(name: &str, c: &str) -> Calibration {
        Calibration {
            name: name.into(),
            calibration_profile: c.into(),
        }
    }

    fn named(vid: u16, pid: u16, name: &str, serial: Option<&str>) -> DeviceSignature {
        let mut s = DeviceSignature::new(vid, pid).with_name(name);
        s.serial = serial.map(str::to_string);
        s
    }

    #[test]
    fn device_matching() {
        let a = named(0x1FC9, 0x8253, "F28", None);
        let mut a_lower = a.clone();
        a_lower.vid = "1fc9".into();
        assert!(same_device(&a, &a_lower));
        assert!(!same_device(&a, &named(0x1FC9, 0x8254, "F28", None)));
        // serials decide when both have one
        let s1 = named(0x1FC9, 0x8253, "F28", Some("1"));
        let s2 = named(0x1FC9, 0x8253, "F28", Some("2"));
        assert!(!same_device(&s1, &s2));
        assert!(same_device(&s1, &s1.clone()));
        // one side without serial: names decide
        assert!(same_device(&s1, &a));
        assert!(!same_device(&s1, &named(0x1FC9, 0x8253, "Other", None)));
    }

    #[test]
    fn visibility_set_adds_unknown_devices() {
        let mut s = Settings::default();
        let d = named(1, 2, "Wheel", None);
        assert!(!is_visible(&s, &d));
        set_device_visible(&mut s, &d, true);
        assert!(is_visible(&s, &d));
        assert_eq!(s.devices.len(), 1);
        set_device_visible(&mut s, &d, false);
        assert!(!is_visible(&s, &d));
        assert_eq!(s.devices.len(), 1, "no duplicate entry");
        assert!(visible_signatures(&s).is_empty());
    }

    #[test]
    fn labels() {
        assert_eq!(
            device_label(&named(0x1fc9, 0x8253, "F28", Some("77"))),
            "F28 (1FC9:8253) #77"
        );
        assert_eq!(device_label(&DeviceSignature::new(1, 2)), "0001:0002");
        assert!(is_vrs_device(&named(1, 2, "VRS DirectForce Pro", None)));
        assert!(!is_vrs_device(&named(1, 2, "Ascher F28", None)));
    }

    #[test]
    fn identical_serial_less_devices_are_ambiguous() {
        let dev = |sig: DeviceSignature| DiscoveredDevice {
            signature: sig,
            connected: true,
            sources: vec![DiscoverySource::Hid],
        };
        let list = vec![
            dev(named(1, 2, "Twin", None)),
            dev(named(1, 2, "Twin", None)),
            dev(named(1, 2, "Serial", Some("a"))),
            dev(named(1, 2, "Serial", Some("b"))),
            dev(named(3, 4, "Alone", None)),
        ];
        assert_eq!(ambiguous_devices(&list), vec![0, 1]);
    }

    #[test]
    fn merged_devices_append_saved_only_ones() {
        let mut s = Settings::default();
        set_device_visible(&mut s, &named(1, 2, "Here", None), true);
        set_device_visible(&mut s, &named(3, 4, "Unplugged", None), true);
        let discovered = vec![DiscoveredDevice {
            signature: named(1, 2, "Here", None),
            connected: true,
            sources: vec![DiscoverySource::Hid, DiscoverySource::WinMm],
        }];
        let rows = merged_devices(&discovered, &s);
        assert_eq!(rows.len(), 2);
        assert!(rows[0].connected && !rows[0].saved_only);
        assert!(!rows[1].connected && rows[1].saved_only);
        assert_eq!(rows[1].signature.name.as_deref(), Some("Unplugged"));
    }

    #[test]
    fn validation_problems_are_listed() {
        let mut s = Settings::default();
        assert!(validation_problems(&s).is_empty());
        s.general.selection_timeout_ms = 1;
        s.overlay.opacity = 5.0;
        s.bindings.push(Binding {
            action: BindingAction::Profile,
            device: DeviceSignature::new(1, 2),
            button: 0,
        });
        s.auto_profile.rules.push(ProfileRule {
            enabled: true,
            game_id: "nope".into(),
            profile: "p".into(),
        });
        let p = validation_problems(&s);
        assert_eq!(p.len(), 4, "{p:?}");
        assert!(p[0].contains("selection_timeout_ms"));
    }

    #[test]
    fn soft_warnings_flag_missing_profiles_only_when_known() {
        let mut s = Settings {
            profile_list: names(&["A", "Gone"]),
            ..Settings::default()
        };
        s.auto_profile.rules.push(ProfileRule {
            enabled: true,
            game_id: "iracing".into(),
            profile: "Gone2".into(),
        });
        assert!(soft_warnings(&s, None).is_empty());
        let known = names(&["A"]);
        let w = soft_warnings(&s, Some(&known));
        assert_eq!(w.len(), 2, "{w:?}");
    }

    #[test]
    fn diff_counts_every_table() {
        let mut old = Settings {
            profile_list: names(&["A", "B"]),
            calibrations: vec![cal("X", "p"), cal("Y", "p")],
            ..Settings::default()
        };
        old.bindings.push(Binding {
            action: BindingAction::Profile,
            device: DeviceSignature::new(1, 2),
            button: 1,
        });
        assert!(diff_settings(&old, &old).is_empty());

        let mut new = old.clone();
        new.profile_list = names(&["B", "A"]);
        new.calibrations = vec![cal("X", "q"), cal("Z", "p")];
        new.bindings.push(Binding {
            action: BindingAction::Calibration,
            device: DeviceSignature::new(1, 2),
            button: 2,
        });
        new.general.speak = true;
        new.auto_profile.enabled = true;
        new.auto_profile.rules.push(ProfileRule {
            enabled: true,
            game_id: "lmu".into(),
            profile: "A".into(),
        });

        let d = diff_settings(&old, &new);
        assert!(!d.is_empty());
        assert!(d.general_changed && !d.overlay_changed && d.auto_profile_enabled_changed);
        let b = d.section("Buttons").unwrap();
        assert_eq!((b.old, b.new, b.added, b.removed), (1, 2, 1, 0));
        let p = d.section("Profile list").unwrap();
        assert!(p.reordered && p.added == 0 && p.removed == 0);
        let c = d.section("Calibrations").unwrap();
        assert_eq!((c.added, c.removed, c.modified), (1, 1, 1));
        let r = d.section("Auto-profile rules").unwrap();
        assert_eq!(r.added, 1);
        assert!(!d.section("Games").unwrap().changed());
        let lines = d.lines();
        assert!(
            lines.iter().any(|l| l == "Buttons: 1 -> 2 (1 added)"),
            "{lines:?}"
        );
        assert!(lines.iter().any(|l| l.starts_with("General")));
        assert!(
            lines
                .iter()
                .any(|l| l == "Calibrations: 2 -> 2 (1 added, 1 removed, 1 modified)")
        );
    }

    #[test]
    fn diff_detects_game_changes() {
        let old = Settings::default();
        let mut new = old.clone();
        new.auto_profile.games.push(Game {
            id: "ac".into(),
            name: "AC".into(),
            exe_names: vec!["acs.exe".into()],
            builtin: false,
        });
        assert_eq!(diff_settings(&old, &new).section("Games").unwrap().added, 1);
    }

    #[test]
    fn publish_gate_waits_for_quiet_and_released_pointer() {
        let t0 = Instant::now();
        let ms = |n| t0 + Duration::from_millis(n);
        let mut g = PublishGate::new(Duration::from_millis(400));
        assert!(!g.poll(false, false, ms(0)));
        // first change at t=100
        assert!(!g.poll(true, false, ms(100)));
        assert!(!g.poll(true, false, ms(450)));
        assert!(g.poll(true, false, ms(500)));
        g.reset();
        // dragging keeps postponing
        assert!(!g.poll(true, true, ms(1000)));
        assert!(!g.poll(true, true, ms(1600)));
        assert!(!g.poll(true, false, ms(1700)));
        assert!(g.poll(true, false, ms(2000)));
        // nothing changed: state clears
        assert!(!g.poll(false, false, ms(3000)));
        assert!(!g.poll(true, false, ms(3001)));
    }

    #[test]
    fn the_keyboard_is_always_a_binding_device() {
        let s = Settings::default();
        let devices = binding_devices(&s);
        assert_eq!(devices.len(), 1);
        assert!(devices[0].is_keyboard());
        assert!(is_visible(&s, &DeviceSignature::keyboard()));
        assert_eq!(device_label(&DeviceSignature::keyboard()), "Keyboard");

        let mut s = s;
        set_device_visible(&mut s, &DeviceSignature::new(0x1FC9, 0x8253), true);
        let devices = binding_devices(&s);
        assert_eq!(devices.len(), 2);
        assert!(devices[0].is_keyboard(), "keyboard first");
    }

    #[test]
    fn device_calibration_profiles_become_calibrations_once() {
        let mut s = Settings::default();
        let device = vec!["dwheel".to_string(), "fwheel".to_string()];
        assert!(sync_calibrations(&mut s, &device));
        let names: Vec<_> = s
            .calibrations
            .iter()
            .map(|c| (c.name.as_str(), c.calibration_profile.as_str()))
            .collect();
        assert_eq!(names, [("dwheel", "dwheel"), ("fwheel", "fwheel")]);
        assert!(
            !sync_calibrations(&mut s, &device),
            "nothing new the second time"
        );
        s.validate().unwrap();
    }

    #[test]
    fn calibration_profiles_deleted_on_the_device_are_removed() {
        let mut s = Settings::default();
        let names = |s: &Settings| -> Vec<String> {
            s.calibrations.iter().map(|c| c.name.clone()).collect()
        };
        sync_calibrations(&mut s, &["dwheel".into(), "fwheel".into(), "gwheel".into()]);
        s.auto_calibration
            .rules
            .push(crate::core::settings::CalibrationRule {
                enabled: true,
                wheel: DeviceSignature::new(0x1FC9, 0x8253),
                calibration: "fwheel".into(),
            });
        assert!(sync_calibrations(
            &mut s,
            &["dwheel".into(), "gwheel".into()]
        ));
        assert_eq!(names(&s), ["dwheel", "gwheel"]);
        assert_eq!(calibration_names(&s), ["dwheel", "gwheel"]);
        // The rule keeps its choice (shown as not found) and the settings stay valid.
        assert_eq!(s.auto_calibration.rules[0].calibration, "fwheel");
        s.validate().unwrap();
        // Recreated on the device: back again.
        assert!(sync_calibrations(
            &mut s,
            &["dwheel".into(), "gwheel".into(), "fwheel".into()]
        ));
        assert_eq!(names(&s), ["dwheel", "gwheel", "fwheel"]);
    }

    #[test]
    fn binding_summary_is_short_and_lists_every_binding() {
        use crate::core::settings::{Binding, BindingAction};
        let wheel = DeviceSignature::new(0x1FC9, 0x8253).with_name("Ascher F28");
        let bind = |device: &DeviceSignature, button: u8, action| Binding {
            action,
            device: device.clone(),
            button,
        };
        let kb = DeviceSignature::keyboard();
        assert_eq!(binding_summary(&[], BindingAction::Profile).0, "Unbound");
        let one = [bind(&wheel, 7, BindingAction::Profile)];
        assert_eq!(binding_summary(&one, BindingAction::Profile).0, "BTN 7");
        assert_eq!(
            binding_summary(&one, BindingAction::Calibration).0,
            "Unbound"
        );

        let several = [
            bind(&wheel, 7, BindingAction::Profile),
            bind(&kb, 0x78, BindingAction::Profile), // F9
            bind(&wheel, 8, BindingAction::Calibration),
            bind(&wheel, 9, BindingAction::Profile),
        ];
        let (short, full) = binding_summary(&several, BindingAction::Profile);
        assert_eq!(short, "B7 \u{00B7} F9 \u{00B7} B9");
        assert_eq!(full.lines().count(), 3);
        assert!(full.contains("BTN 7 on"), "{full}");
        assert!(full.contains("Key F9"), "{full}");

        let many: Vec<_> = (1..=5)
            .map(|n| bind(&wheel, n, BindingAction::Profile))
            .collect();
        assert_eq!(
            binding_summary(&many, BindingAction::Profile).0,
            "B1 \u{00B7} B2 \u{00B7} B3 +2"
        );
    }
}
