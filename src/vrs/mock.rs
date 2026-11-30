//! Fake wheel base for development without hardware (`--mock`). **Owner: Lead.**
//!
//! Behaves like the real thing where it matters to our logic:
//! * 6 profiles, each with its own stored rotation angle, so switching a profile **changes the
//!   current angle** (PLAN §4.3: the app must be able to re-apply the calibration angle).
//! * Applying the already-active profile is a no-op.
//! * `fail_every = Some(n)` makes every n-th apply/write fail, to exercise error paths.
//! * `disconnect()` / `connect()` simulate unplugging.

use super::{VrsError, WheelbaseBackend};
use crate::core::types::{CalibrationValues, ProfileList};

pub const MOCK_PROFILES: [(&str, f64); 6] = [
    ("iRacing GT3", 540.0),
    ("iRacing Formula", 360.0),
    ("LMU Hypercar", 400.0),
    ("LMU GT3", 540.0),
    ("Rally", 720.0),
    ("Drift", 900.0),
];

#[derive(Debug)]
pub struct MockBackend {
    connected: bool,
    pub current: usize,
    pub calibration: CalibrationValues,
    pub fail_every: Option<u32>,
    pub recenter_count: u32,
    writes: u32,
}

impl Default for MockBackend {
    fn default() -> Self {
        Self {
            connected: false,
            current: 0,
            calibration: CalibrationValues {
                center_offset: 0.0,
                rotation_deg: MOCK_PROFILES[0].1,
            },
            fail_every: None,
            recenter_count: 0,
            writes: 0,
        }
    }
}

impl MockBackend {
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
        self.calibration.rotation_deg = MOCK_PROFILES[idx].1;
        Ok(())
    }

    fn read_calibration(&mut self) -> Result<CalibrationValues, VrsError> {
        self.require_connected()?;
        Ok(self.calibration)
    }

    fn write_calibration(&mut self, values: &CalibrationValues) -> Result<(), VrsError> {
        self.require_connected()?;
        self.maybe_fail()?;
        self.calibration = *values;
        Ok(())
    }

    fn recenter(&mut self) -> Result<(), VrsError> {
        self.require_connected()?;
        self.recenter_count += 1;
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

    #[test]
    fn requires_connection() {
        let mut m = MockBackend::default();
        assert!(matches!(m.list_profiles(), Err(VrsError::NotConnected)));
        m.connect().unwrap();
        assert_eq!(m.list_profiles().unwrap().names.len(), 6);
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
        assert_eq!(m.read_calibration().unwrap().rotation_deg, 900.0);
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
    fn calibration_write_survives_until_profile_switch() {
        let mut m = connected();
        let v = CalibrationValues {
            center_offset: 42.0,
            rotation_deg: 123.0,
        };
        m.write_calibration(&v).unwrap();
        assert_eq!(m.read_calibration().unwrap(), v);
        m.apply_profile("Rally").unwrap();
        let after = m.read_calibration().unwrap();
        assert_eq!(after.rotation_deg, 720.0, "profile angle overwrote ours");
        assert_eq!(after.center_offset, 42.0, "center is device-level");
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
        let v = CalibrationValues::default();
        assert!(m.write_calibration(&v).is_ok());
        assert!(matches!(m.write_calibration(&v), Err(VrsError::Sdk(_))));
        assert!(m.write_calibration(&v).is_ok());
    }

    #[test]
    fn recenter_is_counted() {
        let mut m = connected();
        m.recenter().unwrap();
        assert_eq!(m.recenter_count, 1);
    }
}
