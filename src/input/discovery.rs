//! Device discovery: hidapi (connected game controllers) + registry OEM key (known to Windows,
//! possibly unplugged) + WinMM. Merge into `DiscoveredDevice`. **Owner: Agent B.**
//!
//! Parsing and merging are pure functions ([`merge`], [`parse_oem_key_name`],
//! [`is_game_controller`]); the hardware access (hidapi, registry, WinMM) is a thin layer on top.
//! Serial numbers are never logged.

use windows::{
    Win32::{
        Foundation::{ERROR_NO_MORE_ITEMS, ERROR_SUCCESS},
        System::Registry::{
            HKEY, HKEY_CURRENT_USER, KEY_READ, REG_EXPAND_SZ, REG_SZ, REG_VALUE_TYPE, RegCloseKey,
            RegEnumKeyExW, RegOpenKeyExW, RegQueryValueExW,
        },
    },
    core::{PCWSTR, PWSTR},
};

use super::winmm;
use crate::core::types::{DeviceSignature, DiscoveredDevice, DiscoverySource};

/// Registry key listing every joystick Windows has seen (`VID_xxxx&PID_xxxx` subkeys).
const OEM_KEY: &str =
    r"System\CurrentControlSet\Control\MediaProperties\PrivateProperties\Joystick\OEM";

// --------------------------------------------------------------------------- pure part

/// One connected HID game controller as reported by hidapi.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HidEntry {
    pub vid: u16,
    pub pid: u16,
    pub name: Option<String>,
    pub serial: Option<String>,
}

/// One device Windows knows from the registry OEM key (may be unplugged).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegistryEntry {
    pub vid: u16,
    pub pid: u16,
    pub name: Option<String>,
}

/// One connected WinMM joystick slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WinmmEntry {
    pub vid: u16,
    pub pid: u16,
    pub name: Option<String>,
}

/// HID usage page 0x01 (generic desktop) with usage 0x04 joystick, 0x05 game pad or
/// 0x08 multi-axis controller.
pub fn is_game_controller(usage_page: u16, usage: u16) -> bool {
    usage_page == 0x01 && matches!(usage, 0x04 | 0x05 | 0x08)
}

/// Parse a registry key name like `VID_1FC9&PID_8253` (case-insensitive).
pub fn parse_oem_key_name(key: &str) -> Option<(u16, u16)> {
    let upper = key.trim().to_ascii_uppercase();
    let rest = upper.strip_prefix("VID_")?;
    let (vid, pid) = rest.split_once("&PID_")?;
    if vid.len() != 4 || pid.len() != 4 {
        return None;
    }
    Some((
        u16::from_str_radix(vid, 16).ok()?,
        u16::from_str_radix(pid, 16).ok()?,
    ))
}

/// The registry key name for a VID/PID, as used under [`OEM_KEY`].
pub fn oem_key_name(vid: u16, pid: u16) -> String {
    format!("VID_{vid:04X}&PID_{pid:04X}")
}

fn clean(s: Option<&str>) -> Option<String> {
    s.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Accumulates what we know about one device identity (VID/PID plus optional serial).
#[derive(Debug)]
struct Entry {
    serial: Option<String>,
    /// Names by source in priority order: HID product string, registry OEM name, WinMM name.
    names: [Option<String>; 3],
    sources: [bool; 3],
}

impl Entry {
    fn new(serial: Option<String>) -> Self {
        Self {
            serial,
            names: [None, None, None],
            sources: [false; 3],
        }
    }

    fn add(&mut self, source: DiscoverySource, name: Option<String>) {
        let i = source_index(source);
        self.sources[i] = true;
        if self.names[i].is_none() {
            self.names[i] = name;
        }
    }
}

fn source_index(source: DiscoverySource) -> usize {
    match source {
        DiscoverySource::Hid => 0,
        DiscoverySource::Registry => 1,
        DiscoverySource::WinMm => 2,
    }
}

const SOURCE_ORDER: [DiscoverySource; 3] = [
    DiscoverySource::Hid,
    DiscoverySource::Registry,
    DiscoverySource::WinMm,
];

fn serial_eq(a: &Option<String>, b: &Option<String>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
        _ => false,
    }
}

/// Merge the three sources into one de-duplicated list.
///
/// * Identity is VID+PID. HID devices that report a serial are separate entries per serial;
///   HID devices without a serial collapse into one (they cannot be told apart by signature).
/// * WinMM and registry entries have no serial. They add their source to every entry of the same
///   VID/PID, or create a serial-less entry when HID did not report that VID/PID.
/// * Name priority: HID product string, registry OEM name, WinMM driver name.
/// * `connected` is true when HID or WinMM sees the device. Registry-only devices are known to
///   Windows but unplugged.
/// * Output order is deterministic: connected first, then by name, VID, PID, serial.
pub fn merge(
    hid: &[HidEntry],
    registry: &[RegistryEntry],
    winmm: &[WinmmEntry],
) -> Vec<DiscoveredDevice> {
    use std::collections::BTreeMap;

    let mut groups: BTreeMap<(u16, u16), Vec<Entry>> = BTreeMap::new();

    for h in hid {
        let serial = clean(h.serial.as_deref());
        let group = groups.entry((h.vid, h.pid)).or_default();
        let idx = match group.iter().position(|e| serial_eq(&e.serial, &serial)) {
            Some(i) => i,
            None => {
                group.push(Entry::new(serial));
                group.len() - 1
            }
        };
        group[idx].add(DiscoverySource::Hid, clean(h.name.as_deref()));
    }

    let serial_less = |source: DiscoverySource, vid: u16, pid: u16, name: Option<&str>| {
        (source, (vid, pid), clean(name))
    };
    let others = winmm
        .iter()
        .map(|w| serial_less(DiscoverySource::WinMm, w.vid, w.pid, w.name.as_deref()))
        .chain(
            registry
                .iter()
                .map(|r| serial_less(DiscoverySource::Registry, r.vid, r.pid, r.name.as_deref())),
        );
    for (source, key, name) in others {
        let group = groups.entry(key).or_default();
        if group.is_empty() {
            group.push(Entry::new(None));
        }
        for e in group.iter_mut() {
            e.add(source, name.clone());
        }
    }

    let mut out: Vec<DiscoveredDevice> = groups
        .into_iter()
        .flat_map(|((vid, pid), entries)| {
            entries.into_iter().map(move |e| {
                let name = e.names.iter().flatten().next().cloned();
                let sources: Vec<DiscoverySource> = SOURCE_ORDER
                    .iter()
                    .copied()
                    .filter(|s| e.sources[source_index(*s)])
                    .collect();
                let connected = e.sources[source_index(DiscoverySource::Hid)]
                    || e.sources[source_index(DiscoverySource::WinMm)];
                DiscoveredDevice {
                    signature: DeviceSignature {
                        serial: e.serial,
                        name,
                        ..DeviceSignature::new(vid, pid)
                    },
                    connected,
                    sources,
                }
            })
        })
        .collect();

    out.sort_by(|a, b| {
        let key = |d: &DiscoveredDevice| {
            (
                !d.connected,
                d.signature.name.clone().unwrap_or_default().to_lowercase(),
                d.signature.vid.clone(),
                d.signature.pid.clone(),
                d.signature.serial.clone().unwrap_or_default(),
            )
        };
        key(a).cmp(&key(b))
    });
    out
}

// --------------------------------------------------------------------------- hardware part

/// All devices from every discovery source, merged and de-duplicated.
/// WinMM only when it is in use (`input::winmm_in_use`); hidapi sees every connected controller.
pub fn discover() -> Vec<DiscoveredDevice> {
    let winmm = if super::winmm_in_use() {
        winmm_entries()
    } else {
        Vec::new()
    };
    merge(&hid_entries(), &registry_entries(), &winmm)
}

/// Connected HID game controllers (hidapi).
pub fn hid_entries() -> Vec<HidEntry> {
    let api = match hidapi::HidApi::new() {
        Ok(api) => api,
        Err(err) => {
            tracing::warn!("hidapi unavailable, skipping HID discovery: {err}");
            return Vec::new();
        }
    };
    api.device_list()
        .filter(|d| is_game_controller(d.usage_page(), d.usage()))
        .map(|d| HidEntry {
            vid: d.vendor_id(),
            pid: d.product_id(),
            name: clean(d.product_string()),
            serial: clean(d.serial_number()),
        })
        .collect()
}

/// Devices Windows has seen (registry OEM key), connected or not.
pub fn registry_entries() -> Vec<RegistryEntry> {
    let Some(oem) = RegKey::open(HKEY_CURRENT_USER, OEM_KEY) else {
        return Vec::new();
    };
    oem.subkey_names()
        .into_iter()
        .filter_map(|key| {
            let (vid, pid) = parse_oem_key_name(&key)?;
            let name = RegKey::open(oem.0, &key)
                .and_then(|k| k.read_string("OEMName"))
                .and_then(|n| clean(Some(&n)));
            Some(RegistryEntry { vid, pid, name })
        })
        .collect()
}

/// Joystick slots currently reported by WinMM.
pub fn winmm_entries() -> Vec<WinmmEntry> {
    // Like every WinMM scan: not in the middle of a reload (slots may be renumbered).
    let slots = {
        let _guard = winmm::joystick_lock();
        winmm::scan_slots(&mut winmm::Win32Joy)
    };
    slots
        .into_iter()
        .map(|(_, caps)| WinmmEntry {
            vid: caps.vid,
            pid: caps.pid,
            name: clean(Some(&caps.name)),
        })
        .collect()
}

/// `OEMName` for a VID/PID from the registry OEM key. This is the name Windows shows in
/// "Set up USB game controllers"; WinMM itself only reports a generic driver name.
pub fn oem_name(vid: u16, pid: u16) -> Option<String> {
    let path = format!("{OEM_KEY}\\{}", oem_key_name(vid, pid));
    let key = RegKey::open(HKEY_CURRENT_USER, &path)?;
    clean(key.read_string("OEMName").as_deref())
}

// --------------------------------------------------------------------------- registry helpers

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Read-only registry key, closed on drop.
struct RegKey(HKEY);

impl RegKey {
    fn open(parent: HKEY, path: &str) -> Option<Self> {
        let wide = to_wide(path);
        let mut handle = HKEY::default();
        // SAFETY: `wide` is NUL-terminated and outlives the call; `handle` is a valid out pointer.
        let status =
            unsafe { RegOpenKeyExW(parent, PCWSTR(wide.as_ptr()), None, KEY_READ, &mut handle) };
        (status == ERROR_SUCCESS).then_some(Self(handle))
    }

    fn subkey_names(&self) -> Vec<String> {
        let mut names = Vec::new();
        for index in 0u32.. {
            let mut buf = [0u16; 256];
            let mut len = buf.len() as u32;
            // SAFETY: `buf` holds `len` UTF-16 units and both outlive the call; the optional
            // out parameters are not requested.
            let status = unsafe {
                RegEnumKeyExW(
                    self.0,
                    index,
                    Some(PWSTR(buf.as_mut_ptr())),
                    &mut len,
                    None,
                    None,
                    None,
                    None,
                )
            };
            if status == ERROR_NO_MORE_ITEMS {
                break;
            }
            if status != ERROR_SUCCESS {
                // Name longer than our buffer or a transient error: skip this key.
                if index > 4096 {
                    break;
                }
                continue;
            }
            names.push(String::from_utf16_lossy(&buf[..len as usize]));
        }
        names
    }

    fn read_string(&self, value: &str) -> Option<String> {
        let wname = to_wide(value);
        let mut kind = REG_VALUE_TYPE(0);
        let mut size = 0u32;
        // SAFETY: the first call only queries type and size (no data pointer).
        let status = unsafe {
            RegQueryValueExW(
                self.0,
                PCWSTR(wname.as_ptr()),
                None,
                Some(&mut kind),
                None,
                Some(&mut size),
            )
        };
        if status != ERROR_SUCCESS || size == 0 || !(kind == REG_SZ || kind == REG_EXPAND_SZ) {
            return None;
        }
        let mut buf = vec![0u16; (size as usize).div_ceil(2) + 1];
        let mut byte_len = (buf.len() * 2) as u32;
        // SAFETY: `buf` is writable for `byte_len` bytes and outlives the call.
        let status = unsafe {
            RegQueryValueExW(
                self.0,
                PCWSTR(wname.as_ptr()),
                None,
                Some(&mut kind),
                Some(buf.as_mut_ptr().cast::<u8>()),
                Some(&mut byte_len),
            )
        };
        if status != ERROR_SUCCESS {
            return None;
        }
        let units = (byte_len as usize / 2).min(buf.len());
        let end = buf[..units].iter().position(|&c| c == 0).unwrap_or(units);
        Some(String::from_utf16_lossy(&buf[..end]))
    }
}

impl Drop for RegKey {
    fn drop(&mut self) {
        // SAFETY: the handle was opened by `RegOpenKeyExW` and is closed exactly once here.
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hid(vid: u16, pid: u16, name: &str, serial: Option<&str>) -> HidEntry {
        HidEntry {
            vid,
            pid,
            name: Some(name.into()),
            serial: serial.map(Into::into),
        }
    }

    fn reg(vid: u16, pid: u16, name: &str) -> RegistryEntry {
        RegistryEntry {
            vid,
            pid,
            name: Some(name.into()),
        }
    }

    fn wm(vid: u16, pid: u16, name: &str) -> WinmmEntry {
        WinmmEntry {
            vid,
            pid,
            name: Some(name.into()),
        }
    }

    #[test]
    fn game_controller_usages() {
        assert!(is_game_controller(0x01, 0x04));
        assert!(is_game_controller(0x01, 0x05));
        assert!(is_game_controller(0x01, 0x08));
        assert!(!is_game_controller(0x01, 0x06)); // keyboard
        assert!(!is_game_controller(0x01, 0x02)); // mouse
        assert!(!is_game_controller(0x0C, 0x04)); // consumer page
        assert!(!is_game_controller(0xFF00, 0x04));
    }

    #[test]
    fn parses_oem_key_names() {
        assert_eq!(
            parse_oem_key_name("VID_1FC9&PID_8253"),
            Some((0x1FC9, 0x8253))
        );
        assert_eq!(
            parse_oem_key_name("vid_1fc9&pid_8253"),
            Some((0x1FC9, 0x8253))
        );
        assert_eq!(
            parse_oem_key_name("VID_046D&PID_C294"),
            Some((0x046D, 0xC294))
        );
        assert_eq!(parse_oem_key_name("VID_1FC9"), None);
        assert_eq!(parse_oem_key_name("VID_1FC&PID_8253"), None);
        assert_eq!(parse_oem_key_name("VID_ZZZZ&PID_8253"), None);
        assert_eq!(parse_oem_key_name("Something"), None);
        assert_eq!(parse_oem_key_name(""), None);
    }

    #[test]
    fn oem_key_round_trip() {
        assert_eq!(oem_key_name(0x046D, 0xC294), "VID_046D&PID_C294");
        assert_eq!(
            parse_oem_key_name(&oem_key_name(0x1FC9, 0x0001)),
            Some((0x1FC9, 1))
        );
    }

    #[test]
    fn same_device_in_all_sources_is_one_row() {
        let out = merge(
            &[hid(0x1FC9, 0x8253, "F28-SC", Some("S1"))],
            &[reg(0x1FC9, 0x8253, "Ascher F28-SC")],
            &[wm(0x1FC9, 0x8253, "Ascher F28-SC")],
        );
        assert_eq!(out.len(), 1);
        let d = &out[0];
        assert!(d.connected);
        assert_eq!(
            d.sources,
            vec![
                DiscoverySource::Hid,
                DiscoverySource::Registry,
                DiscoverySource::WinMm
            ]
        );
        assert_eq!(d.signature.vid, "1FC9");
        assert_eq!(d.signature.pid, "8253");
        assert_eq!(d.signature.serial.as_deref(), Some("S1"));
        // HID product string wins.
        assert_eq!(d.signature.name.as_deref(), Some("F28-SC"));
    }

    #[test]
    fn registry_only_device_is_known_but_not_connected() {
        let out = merge(&[], &[reg(0x046D, 0xC294, "Old Wheel")], &[]);
        assert_eq!(out.len(), 1);
        assert!(!out[0].connected);
        assert_eq!(out[0].sources, vec![DiscoverySource::Registry]);
        assert_eq!(out[0].signature.name.as_deref(), Some("Old Wheel"));
    }

    #[test]
    fn winmm_only_device_is_connected() {
        let out = merge(&[], &[], &[wm(0x1234, 0x5678, "Driver Name")]);
        assert_eq!(out.len(), 1);
        assert!(out[0].connected);
        assert_eq!(out[0].sources, vec![DiscoverySource::WinMm]);
    }

    #[test]
    fn name_priority_is_hid_then_registry_then_winmm() {
        let out = merge(&[], &[reg(1, 2, "Reg")], &[wm(1, 2, "Win")]);
        assert_eq!(out[0].signature.name.as_deref(), Some("Reg"));
        let out = merge(
            &[hid(1, 2, "Hid", None)],
            &[reg(1, 2, "Reg")],
            &[wm(1, 2, "Win")],
        );
        assert_eq!(out[0].signature.name.as_deref(), Some("Hid"));
        let out = merge(&[], &[], &[wm(1, 2, "Win")]);
        assert_eq!(out[0].signature.name.as_deref(), Some("Win"));
    }

    #[test]
    fn blank_names_and_serials_are_dropped() {
        let h = HidEntry {
            vid: 1,
            pid: 2,
            name: Some("  ".into()),
            serial: Some("".into()),
        };
        let out = merge(&[h], &[reg(1, 2, "Reg")], &[]);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].signature.name.as_deref(), Some("Reg"));
        assert_eq!(out[0].signature.serial, None);
    }

    #[test]
    fn duplicate_hid_interfaces_collapse() {
        // One physical device exposes several top-level collections.
        let out = merge(
            &[
                hid(1, 2, "Pad", Some("S1")),
                hid(1, 2, "Pad", Some("s1")),
                hid(1, 2, "Pad", Some("S1")),
            ],
            &[],
            &[],
        );
        assert_eq!(out.len(), 1);
    }

    #[test]
    fn identical_twins_without_serial_collapse_to_one_signature() {
        let out = merge(
            &[hid(1, 2, "Rim", None), hid(1, 2, "Rim", None)],
            &[],
            &[wm(1, 2, "Rim"), wm(1, 2, "Rim")],
        );
        assert_eq!(out.len(), 1);
        assert!(out[0].connected);
    }

    #[test]
    fn twins_with_distinct_serials_stay_separate_and_both_get_other_sources() {
        let out = merge(
            &[hid(1, 2, "Rim", Some("A")), hid(1, 2, "Rim", Some("B"))],
            &[reg(1, 2, "Rim OEM")],
            &[wm(1, 2, "Rim"), wm(1, 2, "Rim")],
        );
        assert_eq!(out.len(), 2);
        for d in &out {
            assert!(d.connected);
            assert_eq!(
                d.sources,
                vec![
                    DiscoverySource::Hid,
                    DiscoverySource::Registry,
                    DiscoverySource::WinMm
                ]
            );
        }
        let serials: Vec<_> = out.iter().map(|d| d.signature.serial.clone()).collect();
        assert_eq!(serials, vec![Some("A".into()), Some("B".into())]);
    }

    #[test]
    fn different_pids_of_same_vendor_are_separate() {
        let out = merge(&[hid(1, 2, "A", None), hid(1, 3, "B", None)], &[], &[]);
        assert_eq!(out.len(), 2);
    }

    #[test]
    fn connected_devices_sort_before_unplugged_then_by_name() {
        let out = merge(
            &[hid(9, 9, "Zeta", None), hid(8, 8, "alpha", None)],
            &[reg(1, 1, "Aardvark (unplugged)")],
            &[],
        );
        let names: Vec<_> = out
            .iter()
            .map(|d| d.signature.name.clone().unwrap())
            .collect();
        assert_eq!(names, vec!["alpha", "Zeta", "Aardvark (unplugged)"]);
        assert!(out[0].connected && out[1].connected && !out[2].connected);
    }

    #[test]
    fn merge_is_deterministic_regardless_of_input_order() {
        let a = merge(
            &[hid(1, 2, "A", Some("1")), hid(3, 4, "B", None)],
            &[reg(5, 6, "C")],
            &[wm(3, 4, "B")],
        );
        let b = merge(
            &[hid(3, 4, "B", None), hid(1, 2, "A", Some("1"))],
            &[reg(5, 6, "C")],
            &[wm(3, 4, "B")],
        );
        assert_eq!(a, b);
    }

    #[test]
    fn empty_inputs_give_empty_output() {
        assert!(merge(&[], &[], &[]).is_empty());
    }

    #[test]
    fn signature_vid_pid_are_upper_hex_four_digits() {
        let out = merge(&[], &[], &[wm(0x0001, 0x00AB, "x")]);
        assert_eq!(out[0].signature.vid, "0001");
        assert_eq!(out[0].signature.pid, "00AB");
    }
}
