//! Real backend: the VRS wheel base on top of the native SDK (PLAN §4.2). **Owner: Agent A.**
//!
//! Layering (see `docs/sdk-findings.md`):
//! * [`NativeSdk`] is the raw SDK surface, one method per native call we use. The real
//!   implementation ([`super::real::RealSdk`], `libloading`) only runs on the sim rig; every test
//!   in this module runs against a fake `NativeSdk`.
//! * [`SdkBackend`] holds all the logic (device selection, retries, validation, status mapping)
//!   and implements [`WheelbaseBackend`].
//!
//! `NativeSdk` deliberately has **no `SaveSettingsSync`**: the app must never persist anything to
//! the wheel base.
//!
//! VERIFY on the rig (collected in the checklist in `docs/sdk-findings.md`): whether
//! `SetCurrentCalibrationProfile` takes effect without `UpdateSettingsSync` (we call it anyway) and
//! the calibration profile read-back afterwards.

use std::{thread, time::Duration};

use super::{VrsError, WheelbaseBackend};
use crate::core::types::ProfileList;

/// Only the wheel base is addressed (decision D4). Matched case-insensitively as a substring.
pub const WHEEL_BASE_NAME: &str = "Wheel Base";

/// `OperationStatusCode` values of the SDK.
pub mod status {
    pub const SUCCESS: i32 = 0;
    pub const BUSY: i32 = 1;
    pub const READ_ERROR: i32 = 2;
    pub const WRITE_ERROR: i32 = 3;
    pub const ERROR: i32 = 4;
    pub const NO_DEVICE: i32 = 5;
    pub const OUT_OF_RANGE: i32 = 6;

    pub fn name(code: i32) -> &'static str {
        match code {
            SUCCESS => "success",
            BUSY => "busy",
            READ_ERROR => "read error",
            WRITE_ERROR => "write error",
            ERROR => "error",
            NO_DEVICE => "no device",
            OUT_OF_RANGE => "out of range",
            _ => "unknown status",
        }
    }
}

/// A device as enumerated by the SDK (`DeviceNode`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeDevice {
    /// `DeviceNode.idx`, the `dev` argument of every other call.
    pub idx: u32,
    pub friendly_name: String,
}

/// `OperationStatus { code, msg }` returned by the `*SettingsSync` calls.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SdkStatus {
    pub code: i32,
    pub msg: String,
}

/// Raw SDK calls. `Err(String)` is a pending SDK exception (or a load failure); status codes and
/// `bool` results are returned as-is for [`SdkBackend`] to interpret.
pub trait NativeSdk: Send {
    /// `Initialize()`.
    fn initialize(&mut self) -> Result<bool, String>;
    /// `GetDevicesList()`, fully copied out (the native vector is freed).
    fn devices(&mut self) -> Result<Vec<NativeDevice>, String>;
    /// `GetDeviceName(dev)`.
    fn device_name(&mut self, dev: u32) -> Result<String, String>;
    fn load_settings(&mut self, dev: u32) -> Result<SdkStatus, String>;
    fn update_settings(&mut self, dev: u32) -> Result<SdkStatus, String>;
    fn profiles_number(&mut self, dev: u32) -> Result<i32, String>;
    fn profile_name(&mut self, dev: u32, idx: u32) -> Result<String, String>;
    fn current_profile(&mut self, dev: u32) -> Result<i32, String>;
    fn set_current_profile(&mut self, dev: u32, idx: u32) -> Result<bool, String>;
    fn calibration_profiles_number(&mut self, dev: u32) -> Result<i32, String>;
    fn calibration_profile_name(&mut self, dev: u32, idx: u32) -> Result<String, String>;
    fn current_calibration_profile(&mut self, dev: u32) -> Result<i32, String>;
    fn set_current_calibration_profile(&mut self, dev: u32, idx: u32) -> Result<bool, String>;
}

/// Delays used by [`SdkBackend`]; injectable so tests do not sleep.
#[derive(Debug, Clone, Copy)]
pub struct Timings {
    /// Wait after `Initialize()` for the native enumeration thread (reference script: 800 ms).
    pub settle: Duration,
    /// Wait before the single retry of `SetCurrentProfile`.
    pub set_profile_retry: Duration,
}

impl Default for Timings {
    fn default() -> Self {
        Self {
            settle: Duration::from_millis(800),
            set_profile_retry: Duration::from_millis(200),
        }
    }
}

pub struct SdkBackend {
    sdk: Box<dyn NativeSdk>,
    timings: Timings,
    /// `Initialize()` succeeded once; it is never called again (not safe to repeat, VERIFY).
    initialized: bool,
    /// Device index of the wheel base while connected.
    dev: Option<u32>,
}

impl SdkBackend {
    pub fn new(sdk: Box<dyn NativeSdk>) -> Self {
        Self::with_timings(sdk, Timings::default())
    }

    pub fn with_timings(sdk: Box<dyn NativeSdk>, timings: Timings) -> Self {
        Self {
            sdk,
            timings,
            initialized: false,
            dev: None,
        }
    }

    fn dev(&self) -> Result<u32, VrsError> {
        self.dev.ok_or(VrsError::NotConnected)
    }

    /// An exception raised by the SDK for `what`.
    fn sdk_err(what: &str, msg: String) -> VrsError {
        VrsError::Sdk(format!("{what}: {msg}"))
    }

    /// A non-success `OperationStatus`. `NoDevice` means the wheel base went away.
    fn check_status(&mut self, what: &str, st: SdkStatus) -> Result<(), VrsError> {
        match st.code {
            status::SUCCESS => Ok(()),
            status::NO_DEVICE => {
                self.dev = None;
                Err(VrsError::NotConnected)
            }
            code => {
                let detail = if st.msg.is_empty() {
                    String::new()
                } else {
                    format!(": {}", st.msg)
                };
                Err(VrsError::Sdk(format!(
                    "{what} failed ({}, code {code}){detail}",
                    status::name(code)
                )))
            }
        }
    }

    fn load(&mut self, dev: u32) -> Result<(), VrsError> {
        let st = self
            .sdk
            .load_settings(dev)
            .map_err(|e| Self::sdk_err("LoadSettingsSync", e))?;
        self.check_status("LoadSettingsSync", st)
    }

    fn update(&mut self, dev: u32) -> Result<(), VrsError> {
        let st = self
            .sdk
            .update_settings(dev)
            .map_err(|e| Self::sdk_err("UpdateSettingsSync", e))?;
        self.check_status("UpdateSettingsSync", st)
    }

    /// Names + current index of the (cached) wheel base profiles.
    fn read_profiles(&mut self, dev: u32) -> Result<ProfileList, VrsError> {
        let n = self
            .sdk
            .profiles_number(dev)
            .map_err(|e| Self::sdk_err("GetProfilesNumber", e))?;
        let mut names = Vec::new();
        for i in 0..n.max(0) as u32 {
            names.push(
                self.sdk
                    .profile_name(dev, i)
                    .map_err(|e| Self::sdk_err("GetProfileName", e))?,
            );
        }
        let cur = self
            .sdk
            .current_profile(dev)
            .map_err(|e| Self::sdk_err("GetCurrentProfile", e))?;
        Ok(ProfileList {
            current: index_in(cur, names.len(), "current profile")?,
            names,
        })
    }

    /// The calibration profile list. When the device reports no valid current selection,
    /// `current` is `names.len()` (out of range), so `current_name()` is `None`.
    fn read_calibration_profiles(&mut self, dev: u32) -> Result<ProfileList, VrsError> {
        let n = self
            .sdk
            .calibration_profiles_number(dev)
            .map_err(|e| Self::sdk_err("GetCalibrationProfilesNumber", e))?;
        let mut names = Vec::new();
        for i in 0..n.max(0) as u32 {
            names.push(
                self.sdk
                    .calibration_profile_name(dev, i)
                    .map_err(|e| Self::sdk_err("GetCalibrationProfileName", e))?,
            );
        }
        let cur = self
            .sdk
            .current_calibration_profile(dev)
            .map_err(|e| Self::sdk_err("GetCurrentCalibrationProfile", e))?;
        let current = usize::try_from(cur)
            .ok()
            .filter(|&i| i < names.len())
            .unwrap_or(names.len());
        Ok(ProfileList { current, names })
    }
}

fn index_in(raw: i32, len: usize, what: &str) -> Result<usize, VrsError> {
    usize::try_from(raw)
        .ok()
        .filter(|&i| i < len)
        .ok_or_else(|| VrsError::Sdk(format!("{what} index {raw} out of range (0..{len})")))
}

impl WheelbaseBackend for SdkBackend {
    fn connect(&mut self) -> Result<(), VrsError> {
        self.dev = None;
        if !self.initialized {
            tracing::info!("VRS SDK: Initialize()");
            let ok = self
                .sdk
                .initialize()
                .map_err(|e| Self::sdk_err("Initialize", e))?;
            tracing::info!("VRS SDK: Initialize() returned {ok}");
            if !ok {
                return Err(VrsError::Sdk("Initialize returned false".into()));
            }
            self.initialized = true;
            // The native device enumeration runs on its own thread.
            thread::sleep(self.timings.settle);
        }
        tracing::info!("VRS SDK: GetDevicesList()");
        let devices = self
            .sdk
            .devices()
            .map_err(|e| Self::sdk_err("GetDevicesList", e))?;
        tracing::info!("VRS SDK: {} device(s)", devices.len());
        let needle = WHEEL_BASE_NAME.to_ascii_lowercase();
        let mut seen = Vec::new();
        for d in devices {
            tracing::info!(
                dev = d.idx,
                friendly = %d.friendly_name,
                "VRS SDK: device; GetDeviceName()"
            );
            // `GetDeviceName(idx)` is what the reference script matches; fall back to the node's
            // friendly name if it is unavailable. VERIFY both agree on the rig.
            let name = self
                .sdk
                .device_name(d.idx)
                .ok()
                .filter(|n| !n.is_empty())
                .unwrap_or(d.friendly_name);
            tracing::info!(dev = d.idx, %name, "VRS SDK: device name");
            if name.to_ascii_lowercase().contains(&needle) {
                tracing::info!(dev = d.idx, %name, "VRS wheel base found; LoadSettingsSync()");
                self.load(d.idx)?;
                tracing::info!("VRS SDK: settings loaded, connected");
                self.dev = Some(d.idx);
                return Ok(());
            }
            seen.push(name);
        }
        tracing::warn!(
            "VRS SDK: no device named like '{WHEEL_BASE_NAME}' (devices seen: {seen:?})"
        );
        Err(VrsError::NotConnected)
    }

    fn is_connected(&self) -> bool {
        self.dev.is_some()
    }

    fn list_profiles(&mut self) -> Result<ProfileList, VrsError> {
        let dev = self.dev()?;
        self.load(dev)?;
        self.read_profiles(dev)
    }

    fn apply_profile(&mut self, name: &str) -> Result<bool, VrsError> {
        let dev = self.dev()?;
        self.load(dev)?;
        let list = self.read_profiles(dev)?;
        let idx = list
            .names
            .iter()
            .position(|n| n == name)
            .ok_or_else(|| VrsError::ProfileNotFound(name.to_string()))?;
        if idx == list.current {
            return Ok(false);
        }
        let mut accepted = self
            .sdk
            .set_current_profile(dev, idx as u32)
            .map_err(|e| Self::sdk_err("SetCurrentProfile", e))?;
        if !accepted {
            // The device is sometimes busy right after a load; the reference script retries once.
            thread::sleep(self.timings.set_profile_retry);
            accepted = self
                .sdk
                .set_current_profile(dev, idx as u32)
                .map_err(|e| Self::sdk_err("SetCurrentProfile", e))?;
        }
        if !accepted {
            return Err(VrsError::Sdk(format!(
                "SetCurrentProfile({idx}) was refused twice"
            )));
        }
        self.update(dev)?;
        Ok(true)
    }

    fn list_calibration_profiles(&mut self) -> Result<ProfileList, VrsError> {
        let dev = self.dev()?;
        // Fresh state: the Config Tool / VRS ONE may have changed it since the last load.
        self.load(dev)?;
        self.read_calibration_profiles(dev)
    }

    fn apply_calibration_profile(&mut self, name: &str) -> Result<bool, VrsError> {
        let dev = self.dev()?;
        // Fresh state first: the "already active" check and the UpdateSettingsSync below must
        // not work on (and write back) a stale cache.
        self.load(dev)?;
        // Validate before writing anything.
        let cals = self.read_calibration_profiles(dev)?;
        let idx = cals
            .names
            .iter()
            .position(|n| n == name)
            .ok_or_else(|| VrsError::CalibrationProfileNotFound(name.to_string()))?;
        if idx == cals.current {
            return Ok(false);
        }
        let ok = self
            .sdk
            .set_current_calibration_profile(dev, idx as u32)
            .map_err(|e| Self::sdk_err("SetCurrentCalibrationProfile", e))?;
        if !ok {
            return Err(VrsError::Sdk(format!(
                "SetCurrentCalibrationProfile({idx}) was refused"
            )));
        }
        // VERIFY on the rig: the Config Tool only calls UpdateSettingsSync from its update timer,
        // so this may be redundant. It is harmless and makes the selection take effect for sure.
        self.update(dev)?;
        Ok(true)
    }
}

#[cfg(test)]
pub(crate) mod fake {
    //! A scripted `NativeSdk` for tests. Models the SDK semantics we rely on:
    //! device-level calibration profiles.

    use std::sync::{Arc, Mutex};

    use super::*;

    #[derive(Debug, Default)]
    pub struct FakeState {
        pub init_ok: bool,
        pub init_calls: u32,
        pub devices: Vec<(u32, String)>,
        pub profiles: Vec<String>,
        pub current: i32,
        pub calibrations: Vec<String>,
        pub current_cal: i32,
        /// Number of upcoming `set_current_profile` calls that return false.
        pub set_profile_failures: u32,
        pub set_calibration_ok: bool,
        pub update_code: i32,
        pub load_code: i32,
        /// Chronological log of mutating/IO calls.
        pub log: Vec<String>,
    }

    #[derive(Clone)]
    pub struct FakeSdk(pub Arc<Mutex<FakeState>>);

    impl FakeSdk {
        pub fn new() -> Self {
            Self(Arc::new(Mutex::new(FakeState {
                init_ok: true,
                devices: vec![
                    (0, "DirectForce Pedals".into()),
                    (1, "DirectForce Wheel Base".into()),
                ],
                profiles: vec!["GT3".into(), "Formula".into(), "Rally".into()],
                calibrations: vec!["F28 rim".into(), "GT rim".into()],
                set_calibration_ok: true,
                ..FakeState::default()
            })))
        }

        pub fn state(&self) -> std::sync::MutexGuard<'_, FakeState> {
            self.0.lock().unwrap()
        }
    }

    impl NativeSdk for FakeSdk {
        fn initialize(&mut self) -> Result<bool, String> {
            let mut s = self.state();
            s.init_calls += 1;
            let ok = s.init_ok;
            s.log.push("initialize".into());
            Ok(ok)
        }
        fn devices(&mut self) -> Result<Vec<NativeDevice>, String> {
            Ok(self
                .state()
                .devices
                .iter()
                .map(|(idx, n)| NativeDevice {
                    idx: *idx,
                    friendly_name: n.clone(),
                })
                .collect())
        }
        fn device_name(&mut self, dev: u32) -> Result<String, String> {
            self.state()
                .devices
                .iter()
                .find(|(i, _)| *i == dev)
                .map(|(_, n)| n.clone())
                .ok_or_else(|| "no such device".into())
        }
        fn load_settings(&mut self, dev: u32) -> Result<SdkStatus, String> {
            let mut s = self.state();
            s.log.push(format!("load({dev})"));
            Ok(SdkStatus {
                code: s.load_code,
                msg: String::new(),
            })
        }
        fn update_settings(&mut self, dev: u32) -> Result<SdkStatus, String> {
            let mut s = self.state();
            s.log.push(format!("update({dev})"));
            let code = s.update_code;
            Ok(SdkStatus {
                code,
                msg: if code == 0 { "".into() } else { "boom".into() },
            })
        }
        fn profiles_number(&mut self, _dev: u32) -> Result<i32, String> {
            Ok(self.state().profiles.len() as i32)
        }
        fn profile_name(&mut self, _dev: u32, idx: u32) -> Result<String, String> {
            Ok(self.state().profiles[idx as usize].clone())
        }
        fn current_profile(&mut self, _dev: u32) -> Result<i32, String> {
            Ok(self.state().current)
        }
        fn set_current_profile(&mut self, _dev: u32, idx: u32) -> Result<bool, String> {
            let mut s = self.state();
            s.log.push(format!("set_profile({idx})"));
            if s.set_profile_failures > 0 {
                s.set_profile_failures -= 1;
                return Ok(false);
            }
            s.current = idx as i32;
            Ok(true)
        }
        fn calibration_profiles_number(&mut self, _dev: u32) -> Result<i32, String> {
            Ok(self.state().calibrations.len() as i32)
        }
        fn calibration_profile_name(&mut self, _dev: u32, idx: u32) -> Result<String, String> {
            Ok(self.state().calibrations[idx as usize].clone())
        }
        fn current_calibration_profile(&mut self, _dev: u32) -> Result<i32, String> {
            Ok(self.state().current_cal)
        }
        fn set_current_calibration_profile(&mut self, _dev: u32, idx: u32) -> Result<bool, String> {
            let mut s = self.state();
            s.log.push(format!("set_calibration({idx})"));
            if !s.set_calibration_ok {
                return Ok(false);
            }
            s.current_cal = idx as i32;
            Ok(true)
        }
    }

    pub fn backend(fake: &FakeSdk) -> SdkBackend {
        SdkBackend::with_timings(
            Box::new(fake.clone()),
            Timings {
                settle: Duration::ZERO,
                set_profile_retry: Duration::ZERO,
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{fake::*, *};

    fn connected() -> (FakeSdk, SdkBackend) {
        let fake = FakeSdk::new();
        let mut b = backend(&fake);
        b.connect().unwrap();
        (fake, b)
    }

    #[test]
    fn connect_picks_the_wheel_base_not_the_pedals() {
        let (fake, b) = connected();
        assert!(b.is_connected());
        assert_eq!(b.dev, Some(1));
        assert!(fake.state().log.contains(&"load(1)".to_string()));
    }

    #[test]
    fn connect_without_wheel_base_is_not_connected() {
        let fake = FakeSdk::new();
        fake.state().devices = vec![(0, "DirectForce Pedals".into())];
        let mut b = backend(&fake);
        assert!(matches!(b.connect(), Err(VrsError::NotConnected)));
        assert!(!b.is_connected());
        assert!(matches!(b.list_profiles(), Err(VrsError::NotConnected)));
    }

    #[test]
    fn initialize_failure_is_retried_and_initialize_runs_once_on_success() {
        let fake = FakeSdk::new();
        fake.state().init_ok = false;
        let mut b = backend(&fake);
        assert!(matches!(b.connect(), Err(VrsError::Sdk(_))));
        fake.state().init_ok = true;
        b.connect().unwrap();
        b.connect().unwrap();
        assert_eq!(fake.state().init_calls, 2, "no re-initialize after success");
    }

    #[test]
    fn wheel_base_may_appear_later() {
        let fake = FakeSdk::new();
        fake.state().devices.clear();
        let mut b = backend(&fake);
        assert!(b.connect().is_err());
        fake.state()
            .devices
            .push((7, "DirectForce Wheel Base".into()));
        b.connect().unwrap();
        assert_eq!(b.dev, Some(7));
    }

    #[test]
    fn list_profiles_loads_then_reads() {
        let (fake, mut b) = connected();
        fake.state().current = 2;
        fake.state().log.clear();
        let list = b.list_profiles().unwrap();
        assert_eq!(list.names, ["GT3", "Formula", "Rally"]);
        assert_eq!(list.current_name(), Some("Rally"));
        assert_eq!(fake.state().log, ["load(1)"]);
    }

    #[test]
    fn list_profiles_reports_status_errors() {
        let (fake, mut b) = connected();
        fake.state().load_code = status::READ_ERROR;
        match b.list_profiles() {
            Err(VrsError::Sdk(m)) => assert!(m.contains("LoadSettingsSync"), "{m}"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn no_device_status_disconnects() {
        let (fake, mut b) = connected();
        fake.state().load_code = status::NO_DEVICE;
        assert!(matches!(b.list_profiles(), Err(VrsError::NotConnected)));
        assert!(!b.is_connected());
    }

    #[test]
    fn apply_profile_switches_and_updates() {
        let (fake, mut b) = connected();
        fake.state().log.clear();
        assert!(b.apply_profile("Rally").unwrap(), "switched");
        assert_eq!(fake.state().current, 2);
        assert_eq!(fake.state().log, ["load(1)", "set_profile(2)", "update(1)"]);
    }

    #[test]
    fn apply_active_profile_writes_nothing() {
        let (fake, mut b) = connected();
        fake.state().log.clear();
        assert!(!b.apply_profile("GT3").unwrap(), "already active");
        assert_eq!(fake.state().log, ["load(1)"]);
    }

    #[test]
    fn apply_profile_retries_set_once() {
        let (fake, mut b) = connected();
        fake.state().set_profile_failures = 1;
        b.apply_profile("Formula").unwrap();
        assert_eq!(fake.state().current, 1);
        let sets = fake
            .state()
            .log
            .iter()
            .filter(|l| l.starts_with("set_profile"))
            .count();
        assert_eq!(sets, 2);
    }

    #[test]
    fn apply_profile_gives_up_after_one_retry() {
        let (fake, mut b) = connected();
        fake.state().set_profile_failures = 5;
        assert!(matches!(b.apply_profile("Formula"), Err(VrsError::Sdk(_))));
        assert_eq!(fake.state().current, 0);
        assert!(!fake.state().log.iter().any(|l| l.starts_with("update")));
    }

    #[test]
    fn apply_unknown_profile_is_not_found() {
        let (fake, mut b) = connected();
        fake.state().log.clear();
        assert!(matches!(
            b.apply_profile("Nope"),
            Err(VrsError::ProfileNotFound(_))
        ));
        assert!(!fake.state().log.iter().any(|l| l.starts_with("set_")));
    }

    #[test]
    fn apply_profile_update_failure_is_reported() {
        let (fake, mut b) = connected();
        fake.state().update_code = status::WRITE_ERROR;
        match b.apply_profile("Rally") {
            Err(VrsError::Sdk(m)) => {
                assert!(
                    m.contains("UpdateSettingsSync") && m.contains("boom"),
                    "{m}"
                )
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn calibration_profiles_listed() {
        let (fake, mut b) = connected();
        fake.state().current_cal = 1;
        let list = b.list_calibration_profiles().unwrap();
        assert_eq!(list.names, ["F28 rim", "GT rim"]);
        assert_eq!(list.current_name(), Some("GT rim"));
    }

    #[test]
    fn calibration_list_with_none_selected_is_not_an_error() {
        let (fake, mut b) = connected();
        fake.state().calibrations.clear();
        fake.state().current_cal = -1;
        let list = b.list_calibration_profiles().unwrap();
        assert!(list.names.is_empty());
        assert_eq!(list.current_name(), None);
        fake.state().calibrations = vec!["A".into(), "B".into()];
        assert_eq!(b.list_calibration_profiles().unwrap().current_name(), None);
    }

    #[test]
    fn apply_calibration_profile_selects_and_updates() {
        let (fake, mut b) = connected();
        fake.state().log.clear();
        b.apply_calibration_profile("GT rim").unwrap();
        assert_eq!(fake.state().current_cal, 1);
        assert_eq!(
            fake.state().log,
            ["load(1)", "set_calibration(1)", "update(1)"]
        );
        let list = b.list_calibration_profiles().unwrap();
        assert_eq!(list.current_name(), Some("GT rim"));
    }

    #[test]
    fn apply_active_calibration_profile_writes_nothing() {
        let (fake, mut b) = connected();
        fake.state().log.clear();
        b.apply_calibration_profile("F28 rim").unwrap();
        assert_eq!(
            fake.state().log,
            ["load(1)"],
            "reads fresh state, writes nothing"
        );
    }

    #[test]
    fn apply_unknown_calibration_profile_is_not_found_and_writes_nothing() {
        let (fake, mut b) = connected();
        fake.state().log.clear();
        assert!(matches!(
            b.apply_calibration_profile("Nope"),
            Err(VrsError::CalibrationProfileNotFound(_))
        ));
        assert_eq!(fake.state().log, ["load(1)"], "nothing written");
        assert_eq!(fake.state().current_cal, 0);
    }

    #[test]
    fn apply_calibration_profile_loads_first_and_keeps_the_profile() {
        let (fake, mut b) = connected();
        fake.state().current = 2;
        fake.state().log.clear();
        b.apply_calibration_profile("GT rim").unwrap();
        assert_eq!(
            fake.state().log.first().map(String::as_str),
            Some("load(1)")
        );
        assert_eq!(fake.state().current, 2);
    }

    #[test]
    fn apply_calibration_profile_refusals_are_errors() {
        let (fake, mut b) = connected();
        fake.state().set_calibration_ok = false;
        assert!(b.apply_calibration_profile("GT rim").is_err());
        fake.state().set_calibration_ok = true;
        fake.state().update_code = status::ERROR;
        assert!(b.apply_calibration_profile("GT rim").is_err());
    }

    #[test]
    fn selecting_when_none_is_active_does_not_assume_index_zero() {
        let (fake, mut b) = connected();
        fake.state().current_cal = -1;
        b.apply_calibration_profile("F28 rim").unwrap();
        assert_eq!(fake.state().current_cal, 0);
    }

    #[test]
    fn operations_require_connection() {
        let fake = FakeSdk::new();
        let mut b = backend(&fake);
        assert!(matches!(
            b.apply_profile("GT3"),
            Err(VrsError::NotConnected)
        ));
        assert!(matches!(
            b.apply_calibration_profile("GT rim"),
            Err(VrsError::NotConnected)
        ));
    }
}
