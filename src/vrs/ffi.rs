//! Real backend: calls the VRS SDK (PLAN §4.2). **Owner: Agent A.**
//!
//! Preferred: `libloading` against `direct_force_sdk_csharp.dll`. Fallback: a C# sidecar
//! (`tools/sidecar/`). Decided by spike A1 (`docs/sdk-findings.md`).

use super::{VrsError, WheelbaseBackend};
use crate::core::types::{CalibrationValues, ProfileList};

pub struct SdkBackend;

impl WheelbaseBackend for SdkBackend {
    fn connect(&mut self) -> Result<(), VrsError> {
        todo!("Agent A (A3)")
    }
    fn is_connected(&self) -> bool {
        todo!("Agent A (A3)")
    }
    fn list_profiles(&mut self) -> Result<ProfileList, VrsError> {
        todo!("Agent A (A3)")
    }
    fn apply_profile(&mut self, _name: &str) -> Result<(), VrsError> {
        todo!("Agent A (A3)")
    }
    fn list_calibration_profiles(&mut self) -> Result<ProfileList, VrsError> {
        todo!("Agent A (A3)")
    }
    fn read_calibration(&mut self) -> Result<CalibrationValues, VrsError> {
        todo!("Agent A (A3)")
    }
    fn write_calibration(&mut self, _values: &CalibrationValues) -> Result<(), VrsError> {
        todo!("Agent A (A3)")
    }
}
