//! Fake wheel base for development without hardware (`--mock`). **Owner: Lead.**
//!
//! Behaves like the real thing where it matters to our logic (see `docs/sdk-findings.md`):
//! * 6 profiles; applying the already-active profile is a no-op.
//! * 3 device-level calibration profiles (they carry the steering center). Selecting one is
//!   independent of the wheel base profile.
//! * `fail_every = Some(n)` makes every n-th apply fail, to exercise error paths.
//! * `disconnect()` / `connect()` simulate unplugging.

use super::{VrsError, WheelbaseBackend};
use crate::core::types::ProfileList;

pub const MOCK_PROFILES: [&str; 6] = [
    "iRacing GT3",
    "iRacing Formula",
    "LMU Hypercar",
    "LMU GT3",
    "Rally",
    "Drift",
];

/// Calibration profiles stored on the mock wheel base (the steering center lives in these).
pub const MOCK_CALIBRATION_PROFILES: [&str; 3] = ["F28 rim", "Formula rim", "GT rim"];

#[derive(Debug, Default)]
pub struct MockBackend {
    connected: bool,
    pub current: usize,
    pub current_calibration: usize,
    pub fail_every: Option<u32>,
    writes: u32,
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
            names: MOCK_PROFILES.iter().map(|n| (*n).to_string()).collect(),
        })
    }

    fn apply_profile(&mut self, name: &str) -> Result<bool, VrsError> {
        self.require_connected()?;
        let idx = MOCK_PROFILES
            .iter()
            .position(|n| *n == name)
            .ok_or_else(|| VrsError::ProfileNotFound(name.to_string()))?;
        if idx == self.current {
            return Ok(false);
        }
        self.maybe_fail()?;
        self.current = idx;
        Ok(true)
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

    fn apply_calibration_profile(&mut self, name: &str) -> Result<bool, VrsError> {
        self.require_connected()?;
        let idx = MOCK_CALIBRATION_PROFILES
            .iter()
            .position(|n| *n == name)
            .ok_or_else(|| VrsError::CalibrationProfileNotFound(name.to_string()))?;
        if idx == self.current_calibration {
            return Ok(false);
        }
        self.maybe_fail()?;
        self.current_calibration = idx;
        Ok(true)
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
        assert!(matches!(
            m.apply_calibration_profile("GT rim"),
            Err(VrsError::NotConnected)
        ));
    }

    #[test]
    fn apply_profile_switches() {
        let mut m = connected();
        assert!(m.apply_profile("Drift").unwrap(), "switched");
        assert_eq!(m.list_profiles().unwrap().current_name(), Some("Drift"));
        assert!(
            !m.apply_profile("Drift").unwrap(),
            "already active: nothing written"
        );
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
    fn calibration_profile_is_selected() {
        let mut m = connected();
        m.apply_calibration_profile("GT rim").unwrap();
        let list = m.list_calibration_profiles().unwrap();
        assert_eq!(list.current_name(), Some("GT rim"));
        assert_eq!(list.current, 2);
    }

    #[test]
    fn unknown_calibration_profile_changes_nothing() {
        let mut m = connected();
        assert!(matches!(
            m.apply_calibration_profile("Nope"),
            Err(VrsError::CalibrationProfileNotFound(_))
        ));
        assert_eq!(m.list_calibration_profiles().unwrap().current, 0);
    }

    #[test]
    fn calibration_profile_is_independent_of_the_profile() {
        let mut m = connected();
        m.apply_calibration_profile("GT rim").unwrap();
        m.apply_profile("Rally").unwrap();
        assert_eq!(
            m.list_calibration_profiles().unwrap().current_name(),
            Some("GT rim")
        );
    }

    #[test]
    fn applying_the_active_one_is_a_noop() {
        let mut m = connected();
        m.fail_every = Some(1); // any real write would fail
        m.apply_profile("iRacing GT3").unwrap();
        m.apply_calibration_profile("F28 rim").unwrap();
    }

    #[test]
    fn fail_every_n_fails_the_nth_write() {
        let mut m = connected();
        m.fail_every = Some(2);
        assert!(m.apply_calibration_profile("GT rim").is_ok());
        assert!(matches!(
            m.apply_calibration_profile("Formula rim"),
            Err(VrsError::Sdk(_))
        ));
        assert!(m.apply_calibration_profile("Formula rim").is_ok());
    }
}
