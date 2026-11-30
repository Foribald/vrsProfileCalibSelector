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
//! the wheel base (the angle override is transient, PLAN §4.3).
//!
//! VERIFY on the rig (collected in the checklist in `docs/sdk-findings.md`): option id/arg order,
//! whether `UpdateSettingsSync` alone applies the angle live, calibration profile read-back after
//! `SetCurrentCalibrationProfile`, whether `LoadSettingsSync` clobbers a transient angle.

use std::{thread, time::Duration};

use super::{VrsError, WheelbaseBackend};
use crate::core::types::{CalibrationValues, ProfileList, ROTATION_DEG_MAX, ROTATION_DEG_MIN};

/// Only the wheel base is addressed (decision D4). Matched case-insensitively as a substring.
pub const WHEEL_BASE_NAME: &str = "Wheel Base";

/// Per-profile option id of the rotation angle (whole degrees, lock to lock).
/// VERIFY: argument order `(dev, profile, option)`.
pub const OPTION_ROTATION_DEGREES: u32 = 3;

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
    fn get_option(&mut self, dev: u32, profile: u32, option: u32) -> Result<String, String>;
    fn set_option(
        &mut self,
        dev: u32,
        profile: u32,
        option: u32,
        value: &str,
    ) -> Result<bool, String>;
    fn calibration_profiles_number(&mut self, dev: u32) -> Result<i32, String>;
    fn calibration_profile_name(&mut self, dev: u32, idx: u32) -> Result<String, String>;
    fn current_calibration_profile(&mut self, dev: u32) -> Result<i32, String>;
    fn set_current_calibration_profile(&mut self, dev: u32, idx: u32) -> Result<bool, String>;
    /// `kRotationDegrees_Min/Max` of the SDK.
    fn rotation_limits(&mut self) -> Result<(i32, i32), String>;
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

    /// The calibration profile list plus whether the device reports a valid current selection.
    fn read_calibration_profiles(&mut self, dev: u32) -> Result<(ProfileList, bool), VrsError> {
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
        // No calibration profile selected (or none stored) is not an error: report index 0 with
        // `valid == false`.
        let valid_cur = usize::try_from(cur).ok().filter(|&i| i < names.len());
        Ok((
            ProfileList {
                current: valid_cur.unwrap_or(0),
                names,
            },
            valid_cur.is_some(),
        ))
    }

    /// Index of the current (wheel base) profile, the one whose angle option we read/write.
    fn current_profile_index(&mut self, dev: u32) -> Result<u32, VrsError> {
        let profile = self
            .sdk
            .current_profile(dev)
            .map_err(|e| Self::sdk_err("GetCurrentProfile", e))?;
        u32::try_from(profile)
            .map_err(|_| VrsError::Sdk(format!("current profile index {profile} is negative")))
    }

    /// Angle limits: the app's UI limits intersected with the SDK's own range.
    fn angle_limits(&mut self) -> Result<(u16, u16), VrsError> {
        let (sdk_min, sdk_max) = self
            .sdk
            .rotation_limits()
            .map_err(|e| Self::sdk_err("kRotationDegrees", e))?;
        let min = i32::from(ROTATION_DEG_MIN).max(sdk_min);
        let max = i32::from(ROTATION_DEG_MAX).min(sdk_max);
        if min > max {
            return Err(VrsError::Sdk(format!(
                "unusable SDK rotation range {sdk_min}..={sdk_max}"
            )));
        }
        Ok((min as u16, max as u16))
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
            let ok = self
                .sdk
                .initialize()
                .map_err(|e| Self::sdk_err("Initialize", e))?;
            if !ok {
                return Err(VrsError::Sdk("Initialize returned false".into()));
            }
            self.initialized = true;
            // The native device enumeration runs on its own thread.
            thread::sleep(self.timings.settle);
        }
        let devices = self
            .sdk
            .devices()
            .map_err(|e| Self::sdk_err("GetDevicesList", e))?;
        let needle = WHEEL_BASE_NAME.to_ascii_lowercase();
        for d in devices {
            // `GetDeviceName(idx)` is what the reference script matches; fall back to the node's
            // friendly name if it is unavailable. VERIFY both agree on the rig.
            let name = self
                .sdk
                .device_name(d.idx)
                .ok()
                .filter(|n| !n.is_empty())
                .unwrap_or(d.friendly_name);
            if name.to_ascii_lowercase().contains(&needle) {
                tracing::info!(dev = d.idx, %name, "VRS wheel base found");
                self.load(d.idx)?;
                self.dev = Some(d.idx);
                return Ok(());
            }
        }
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

    fn apply_profile(&mut self, name: &str) -> Result<(), VrsError> {
        let dev = self.dev()?;
        self.load(dev)?;
        let list = self.read_profiles(dev)?;
        let idx = list
            .names
            .iter()
            .position(|n| n == name)
            .ok_or_else(|| VrsError::ProfileNotFound(name.to_string()))?;
        if idx == list.current {
            return Ok(());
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
        self.update(dev)
    }

    fn list_calibration_profiles(&mut self) -> Result<ProfileList, VrsError> {
        let dev = self.dev()?;
        // No LoadSettingsSync here: `connect`/`list_profiles` already loaded, and reloading could
        // discard a transient angle written by `write_calibration` (VERIFY on the rig).
        Ok(self.read_calibration_profiles(dev)?.0)
    }

    fn read_calibration(&mut self) -> Result<CalibrationValues, VrsError> {
        let dev = self.dev()?;
        let (cals, has_current) = self.read_calibration_profiles(dev)?;
        let profile = self.current_profile_index(dev)?;
        let text = self
            .sdk
            .get_option(dev, profile, OPTION_ROTATION_DEGREES)
            .map_err(|e| Self::sdk_err("GetOption(rotation)", e))?;
        let deg = text.trim().parse::<u16>().map_err(|_| {
            VrsError::Sdk(format!(
                "rotation angle '{text}' is not a whole number of degrees"
            ))
        })?;
        Ok(CalibrationValues {
            calibration_profile: cals
                .current_name()
                .filter(|_| has_current)
                .map(str::to_string),
            rotation_deg: Some(deg),
        })
    }

    fn write_calibration(&mut self, values: &CalibrationValues) -> Result<(), VrsError> {
        let dev = self.dev()?;

        // Validate everything before the first write so a bad value never half-applies.
        // `target` = (index to select, already the active one).
        let target = match &values.calibration_profile {
            Some(name) => {
                let (cals, has_current) = self.read_calibration_profiles(dev)?;
                let idx = cals
                    .names
                    .iter()
                    .position(|n| n == name)
                    .ok_or_else(|| VrsError::CalibrationProfileNotFound(name.clone()))?;
                Some((idx, has_current && idx == cals.current))
            }
            None => None,
        };
        if let Some(deg) = values.rotation_deg {
            let (min, max) = self.angle_limits()?;
            if !(min..=max).contains(&deg) {
                return Err(VrsError::Sdk(format!(
                    "rotation angle {deg} is outside the supported range {min}..={max}"
                )));
            }
        }
        if target.is_none() && values.rotation_deg.is_none() {
            return Ok(());
        }

        if let Some((idx, false)) = target {
            let ok = self
                .sdk
                .set_current_calibration_profile(dev, idx as u32)
                .map_err(|e| Self::sdk_err("SetCurrentCalibrationProfile", e))?;
            if !ok {
                return Err(VrsError::Sdk(format!(
                    "SetCurrentCalibrationProfile({idx}) was refused"
                )));
            }
        }
        if let Some(deg) = values.rotation_deg {
            // The angle is a per-profile option: write it into the CURRENT profile. Not saved
            // (no SaveSettingsSync), so the stored profile angle stays untouched.
            let profile = self.current_profile_index(dev)?;
            let ok = self
                .sdk
                .set_option(dev, profile, OPTION_ROTATION_DEGREES, &deg.to_string())
                .map_err(|e| Self::sdk_err("SetOption(rotation)", e))?;
            if !ok {
                return Err(VrsError::Sdk(format!(
                    "SetOption(rotation = {deg}) was refused"
                )));
            }
        }
        self.update(dev)
    }
}

#[cfg(test)]
pub(crate) mod fake {
    //! A scripted `NativeSdk` for tests. Models the SDK semantics we rely on: per-profile angle,
    //! device-level calibration profiles.

    use std::sync::{Arc, Mutex};

    use super::*;

    #[derive(Debug, Default)]
    pub struct FakeState {
        pub init_ok: bool,
        pub init_calls: u32,
        pub devices: Vec<(u32, String)>,
        pub profiles: Vec<(String, u16)>,
        pub current: i32,
        pub calibrations: Vec<String>,
        pub current_cal: i32,
        /// Number of upcoming `set_current_profile` calls that return false.
        pub set_profile_failures: u32,
        pub set_calibration_ok: bool,
        pub set_option_ok: bool,
        pub update_code: i32,
        pub load_code: i32,
        pub limits: (i32, i32),
        /// Pending exception to raise from the next `get_option`.
        pub option_exception: Option<String>,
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
                profiles: vec![
                    ("GT3".into(), 540),
                    ("Formula".into(), 360),
                    ("Rally".into(), 720),
                ],
                calibrations: vec!["F28 rim".into(), "GT rim".into()],
                set_calibration_ok: true,
                set_option_ok: true,
                limits: (90, 2520),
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
            Ok(self.state().profiles[idx as usize].0.clone())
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
        fn get_option(&mut self, _dev: u32, profile: u32, option: u32) -> Result<String, String> {
            let mut s = self.state();
            if let Some(e) = s.option_exception.take() {
                return Err(e);
            }
            assert_eq!(option, OPTION_ROTATION_DEGREES);
            Ok(s.profiles[profile as usize].1.to_string())
        }
        fn set_option(
            &mut self,
            _dev: u32,
            profile: u32,
            option: u32,
            value: &str,
        ) -> Result<bool, String> {
            let mut s = self.state();
            s.log
                .push(format!("set_option({profile},{option},{value})"));
            if !s.set_option_ok {
                return Ok(false);
            }
            s.profiles[profile as usize].1 = value.parse().map_err(|_| "bad value")?;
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
        fn rotation_limits(&mut self) -> Result<(i32, i32), String> {
            Ok(self.state().limits)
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

    fn cal(profile: Option<&str>, deg: Option<u16>) -> CalibrationValues {
        CalibrationValues {
            calibration_profile: profile.map(str::to_string),
            rotation_deg: deg,
        }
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
        b.apply_profile("Rally").unwrap();
        assert_eq!(fake.state().current, 2);
        assert_eq!(fake.state().log, ["load(1)", "set_profile(2)", "update(1)"]);
    }

    #[test]
    fn apply_active_profile_writes_nothing() {
        let (fake, mut b) = connected();
        fake.state().log.clear();
        b.apply_profile("GT3").unwrap();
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
        assert_eq!(b.read_calibration().unwrap().calibration_profile, None);
    }

    #[test]
    fn read_calibration_returns_profile_and_current_profile_angle() {
        let (fake, mut b) = connected();
        fake.state().current = 1;
        fake.state().current_cal = 1;
        assert_eq!(
            b.read_calibration().unwrap(),
            cal(Some("GT rim"), Some(360))
        );
    }

    #[test]
    fn read_calibration_surfaces_sdk_exception() {
        let (fake, mut b) = connected();
        fake.state().option_exception = Some("Wrong option ID".into());
        match b.read_calibration() {
            Err(VrsError::Sdk(m)) => assert!(m.contains("Wrong option ID"), "{m}"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn write_calibration_selects_profile_and_sets_current_profile_angle() {
        let (fake, mut b) = connected();
        fake.state().current = 2; // Rally
        fake.state().log.clear();
        b.write_calibration(&cal(Some("GT rim"), Some(900)))
            .unwrap();
        let s = fake.state();
        assert_eq!(s.current_cal, 1);
        assert_eq!(s.profiles[2].1, 900, "written into the CURRENT profile");
        assert_eq!(s.profiles[0].1, 540);
        assert_eq!(
            s.log,
            ["set_calibration(1)", "set_option(2,3,900)", "update(1)"]
        );
    }

    #[test]
    fn write_calibration_skips_reselecting_the_active_profile() {
        let (fake, mut b) = connected();
        fake.state().log.clear();
        b.write_calibration(&cal(Some("F28 rim"), None)).unwrap();
        assert_eq!(fake.state().log, ["update(1)"]);
    }

    #[test]
    fn write_calibration_none_none_is_a_noop() {
        let (fake, mut b) = connected();
        fake.state().log.clear();
        b.write_calibration(&cal(None, None)).unwrap();
        assert!(fake.state().log.is_empty());
    }

    #[test]
    fn write_calibration_validates_before_writing() {
        let (fake, mut b) = connected();
        fake.state().log.clear();
        assert!(matches!(
            b.write_calibration(&cal(Some("Nope"), Some(540))),
            Err(VrsError::CalibrationProfileNotFound(_))
        ));
        assert!(matches!(
            b.write_calibration(&cal(Some("GT rim"), Some(100))),
            Err(VrsError::Sdk(_))
        ));
        assert!(matches!(
            b.write_calibration(&cal(Some("GT rim"), Some(3000))),
            Err(VrsError::Sdk(_))
        ));
        assert!(fake.state().log.is_empty(), "nothing was written");
        assert_eq!(fake.state().current_cal, 0);
    }

    #[test]
    fn write_calibration_angle_limits_are_inclusive_and_respect_sdk_range() {
        let (fake, mut b) = connected();
        b.write_calibration(&cal(None, Some(ROTATION_DEG_MIN)))
            .unwrap();
        b.write_calibration(&cal(None, Some(ROTATION_DEG_MAX)))
            .unwrap();
        fake.state().limits = (90, 1000); // SDK narrower than the UI range
        assert!(b.write_calibration(&cal(None, Some(1500))).is_err());
        b.write_calibration(&cal(None, Some(1000))).unwrap();
    }

    #[test]
    fn write_calibration_never_reloads() {
        let (fake, mut b) = connected();
        fake.state().log.clear();
        b.write_calibration(&cal(Some("GT rim"), Some(500)))
            .unwrap();
        assert!(!fake.state().log.iter().any(|l| l.starts_with("load")));
    }

    #[test]
    fn write_calibration_refusals_are_errors() {
        let (fake, mut b) = connected();
        fake.state().set_calibration_ok = false;
        assert!(b.write_calibration(&cal(Some("GT rim"), None)).is_err());
        fake.state().set_calibration_ok = true;
        fake.state().set_option_ok = false;
        assert!(b.write_calibration(&cal(None, Some(500))).is_err());
        fake.state().set_option_ok = true;
        fake.state().update_code = status::ERROR;
        assert!(b.write_calibration(&cal(None, Some(500))).is_err());
    }

    #[test]
    fn profile_switch_overwrites_angle_but_not_calibration_profile() {
        // Mirrors the mock's behaviour: the angle is per profile, the calibration profile is not.
        let (_fake, mut b) = connected();
        b.write_calibration(&cal(Some("GT rim"), Some(1234)))
            .unwrap();
        b.apply_profile("Rally").unwrap();
        let after = b.read_calibration().unwrap();
        assert_eq!(after.rotation_deg, Some(720));
        assert_eq!(after.calibration_profile.as_deref(), Some("GT rim"));
    }

    #[test]
    fn operations_require_connection() {
        let fake = FakeSdk::new();
        let mut b = backend(&fake);
        assert!(matches!(
            b.apply_profile("GT3"),
            Err(VrsError::NotConnected)
        ));
        assert!(matches!(b.read_calibration(), Err(VrsError::NotConnected)));
        assert!(matches!(
            b.write_calibration(&cal(None, Some(500))),
            Err(VrsError::NotConnected)
        ));
    }
}
