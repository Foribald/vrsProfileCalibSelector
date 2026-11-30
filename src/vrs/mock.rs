//! Fake wheel base for development without hardware (`--mock`). **Owner: Lead.**
//!
//! Behaves like the real thing where it matters to our logic (see `docs/sdk-findings.md`):
//! * 6 profiles, each with its own stored rotation angle, so switching a profile **changes the
//!   current angle** (PLAN §4.3: the app must be able to re-apply the calibration angle).
//! * 3 device-level calibration profiles (they carry the steering center). Selecting one is
//!   independent of the wheel base profile.
//! * Applying the already-active profile is a no-op.
//! * `fail_every = Some(n)` makes every n-th apply/write fail, to exercise error paths.
//! * `disconnect()` / `connect()` simulate unplugging.

use super::{VrsError, WheelbaseBackend};
use crate::core::types::{CalibrationValues, ProfileList};

pub const MOCK_PROFILES: [(&str, u16); 6] = [
    ("iRacing GT3", 540),
    ("iRacing Formula", 360),
    ("LMU Hypercar", 400),
    ("LMU GT3", 540),
    ("Rally", 720),
    ("Drift", 900),
];

/// Calibration profiles stored on the mock wheel base (the steering center lives in these).
pub const MOCK_CALIBRATION_PROFILES: [&str; 3] = ["F28 rim", "Formula rim", "GT rim"];

#[derive(Debug)]
pub struct MockBackend {
    connected: bool,
    pub current: usize,
    pub current_calibration: usize,
    /// Rotation angle currently applied on the device.
    pub rotation_deg: u16,
    pub fail_every: Option<u32>,
    writes: u32,
}

impl Default for MockBackend {
    fn default() -> Self {
        Self {
            connected: false,
            current: 0,
            current_calibration: 0,
            rotation_deg: MOCK_PROFILES[0].1,
            fail_every: None,
            writes: 0,
        }
    }
}

impl MockBackend {
    #[cfg(test)]
    pub fn disconnect(&mut self) {
        self.connected = false;
    }

    fn require_connected(&self) -> Result<(), VrsError> {
        if self.connected {
            Ok(())
        } else {
            Err(VrsError::NotConnected)
        }
    }

    /// Count a write and fail when it is the n-th one.
    fn maybe_fail(&mut self) -> Result<(), VrsError> {
        self.writes += 1;
        match self.fail_every {
            Some(n) if n > 0 && self.writes.is_multiple_of(n) => Err(VrsError::Sdk(format!(
                "simulated failure (write #{})",
                self.writes
            ))),
            _ => Ok(()),
        }
    }
}

impl WheelbaseBackend for MockBackend {
    fn connect(&mut self) -> Result<(), VrsError> {
        self.connected = true;
        Ok(())
    }

    fn is_connected(&self) -> bool {
        self.connected
    }

    fn list_profiles(&mut self) -> Result<ProfileList, VrsError> {
        self.require_connected()?;
        Ok(ProfileList {
            current: self.current,
            names: MOCK_PROFILES
                .iter()
                .map(|(n, _)| (*n).to_string())
                .collect(),
        })
    }

    fn apply_profile(&mut self, name: &str) -> Result<(), VrsError> {
        self.require_connected()?;
        let idx = MOCK_PROFILES
            .iter()
            .position(|(n, _)| *n == name)
            .ok_or_else(|| VrsError::ProfileNotFound(name.to_string()))?;
        if idx == self.current {
            return Ok(());
        }
        self.maybe_fail()?;
        self.current = idx;
        // Like the real Config Tool, the angle is a per-profile setting.
        self.rotation_deg = MOCK_PROFILES[idx].1;
        Ok(())
    }

    fn list_calibration_profiles(&mut self) -> Result<ProfileList, VrsError> {
        self.require_connected()?;
        Ok(ProfileList {
            current: self.current_calibration,
            names: MOCK_CALIBRATION_PROFILES
                .iter()
                .map(|n| (*n).to_string())
                .collect(),
        })
    }

    fn read_calibration(&mut self) -> Result<CalibrationValues, VrsError> {
        self.require_connected()?;
        Ok(CalibrationValues {
            calibration_profile: Some(
                MOCK_CALIBRATION_PROFILES[self.current_calibration].to_string(),
            ),
            rotation_deg: Some(self.rotation_deg),
        })
    }

    fn write_calibration(&mut self, values: &CalibrationValues) -> Result<(), VrsError> {
        self.require_connected()?;
        // Validate everything first so a bad name never applies half of the change.
        let profile = match &values.calibration_profile {
            Some(name) => Some(
                MOCK_CALIBRATION_PROFILES
                    .iter()
                    .position(|n| n == name)
                    .ok_or_else(|| VrsError::CalibrationProfileNotFound(name.clone()))?,
            ),
            None => None,
        };
        self.maybe_fail()?;
        if let Some(idx) = profile {
            self.current_calibration = idx;
        }
        if let Some(deg) = values.rotation_deg {
            self.rotation_deg = deg;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn connected() -> MockBackend {
        let mut m = MockBackend::default();
        m.connect().unwrap();
        m
    }

    fn cal(profile: Option<&str>, deg: Option<u16>) -> CalibrationValues {
        CalibrationValues {
            calibration_profile: profile.map(str::to_string),
            rotation_deg: deg,
        }
    }

    #[test]
    fn requires_connection() {
        let mut m = MockBackend::default();
        assert!(matches!(m.list_profiles(), Err(VrsError::NotConnected)));
        assert!(matches!(
            m.list_calibration_profiles(),
            Err(VrsError::NotConnected)
        ));
        m.connect().unwrap();
        assert_eq!(m.list_profiles().unwrap().names.len(), 6);
        assert_eq!(m.list_calibration_profiles().unwrap().names.len(), 3);
        m.disconnect();
        assert!(matches!(
            m.apply_profile("Rally"),
            Err(VrsError::NotConnected)
        ));
    }

    #[test]
    fn apply_profile_switches_and_changes_angle() {
        let mut m = connected();
        m.apply_profile("Drift").unwrap();
        let list = m.list_profiles().unwrap();
        assert_eq!(list.current_name(), Some("Drift"));
        assert_eq!(m.read_calibration().unwrap().rotation_deg, Some(900));
    }

    #[test]
    fn unknown_profile_is_an_error() {
        let mut m = connected();
        assert!(matches!(
            m.apply_profile("Nope"),
            Err(VrsError::ProfileNotFound(_))
        ));
    }

    #[test]
    fn calibration_selects_profile_and_sets_angle() {
        let mut m = connected();
        m.write_calibration(&cal(Some("GT rim"), Some(123)))
            .unwrap();
        let read = m.read_calibration().unwrap();
        assert_eq!(read, cal(Some("GT rim"), Some(123)));
        assert_eq!(m.list_calibration_profiles().unwrap().current, 2);
    }

    #[test]
    fn calibration_none_fields_are_left_unchanged() {
        let mut m = connected();
        m.write_calibration(&cal(Some("Formula rim"), Some(300)))
            .unwrap();
        m.write_calibration(&cal(None, Some(400))).unwrap();
        assert_eq!(
            m.read_calibration().unwrap(),
            cal(Some("Formula rim"), Some(400))
        );
        m.write_calibration(&cal(Some("F28 rim"), None)).unwrap();
        assert_eq!(
            m.read_calibration().unwrap(),
            cal(Some("F28 rim"), Some(400))
        );
    }

    #[test]
    fn unknown_calibration_profile_changes_nothing() {
        let mut m = connected();
        let before = m.read_calibration().unwrap();
        assert!(matches!(
            m.write_calibration(&cal(Some("Nope"), Some(999))),
            Err(VrsError::CalibrationProfileNotFound(_))
        ));
        assert_eq!(m.read_calibration().unwrap(), before);
    }

    #[test]
    fn profile_switch_overwrites_angle_but_not_calibration_profile() {
        let mut m = connected();
        m.write_calibration(&cal(Some("GT rim"), Some(123)))
            .unwrap();
        m.apply_profile("Rally").unwrap();
        let after = m.read_calibration().unwrap();
        assert_eq!(
            after.rotation_deg,
            Some(720),
            "profile angle overwrote ours"
        );
        assert_eq!(
            after.calibration_profile.as_deref(),
            Some("GT rim"),
            "the center belongs to the device-level calibration profile"
        );
    }

    #[test]
    fn applying_active_profile_is_a_noop() {
        let mut m = connected();
        m.fail_every = Some(1); // any real write would fail
        m.apply_profile("iRacing GT3").unwrap();
    }

    #[test]
    fn fail_every_n_fails_the_nth_write() {
        let mut m = connected();
        m.fail_every = Some(2);
        let v = cal(None, Some(500));
        assert!(m.write_calibration(&v).is_ok());
        assert!(matches!(m.write_calibration(&v), Err(VrsError::Sdk(_))));
        assert!(m.write_calibration(&v).is_ok());
    }
}
