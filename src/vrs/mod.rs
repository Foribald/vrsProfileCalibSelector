//! VRS wheel base access (PLAN §4.2, §4.3). **Owner: Agent A.**
//!
//! The SDK is owned by a single worker thread, started with [`spawn_worker`]. Everything else
//! talks to it through [`VrsCmd`] / [`VrsReply`]. The hardware sits behind
//! [`WheelbaseBackend`], so the engine and UI run against [`mock::MockBackend`].

pub mod bundle;
pub mod commands;
pub mod ffi;
pub mod lazy;
pub mod mock;
pub mod real;
mod worker;

use crossbeam_channel::{Receiver, Sender};

use crate::{
    cli::Cli,
    core::types::{CalibrationValues, ProfileList, VrsCmd, VrsReply},
};

#[derive(Debug, thiserror::Error)]
pub enum VrsError {
    #[error("wheel base not connected")]
    NotConnected,
    #[error("profile '{0}' not found on the wheel base")]
    ProfileNotFound(String),
    #[error("calibration profile '{0}' not found on the wheel base")]
    CalibrationProfileNotFound(String),
    #[error("VRS SDK error: {0}")]
    Sdk(String),
}

/// Everything the app needs from the wheel base. Only the **"Wheel Base"** device is addressed
/// (decision D4; pedals are out of scope).
pub trait WheelbaseBackend: Send {
    /// Initialize the SDK / find the wheel base. May fail at logon while USB is not ready; the
    /// worker retries every 10 s.
    fn connect(&mut self) -> Result<(), VrsError>;
    /// Whether `connect` succeeded and the device is still believed to be there.
    #[allow(dead_code)] // part of the contract; the worker tracks connection state itself
    fn is_connected(&self) -> bool;
    /// `LoadSettingsSync` + names + current index.
    fn list_profiles(&mut self) -> Result<ProfileList, VrsError>;
    /// `SetCurrentProfile` (retry once after 200 ms) + `UpdateSettingsSync`.
    /// Applying the already-active profile is a no-op.
    fn apply_profile(&mut self, name: &str) -> Result<(), VrsError>;
    /// The calibration profiles stored on the wheel base (`current` = the active one). They carry
    /// the steering center; they are created with the Config Tool's wizard (decision D2).
    fn list_calibration_profiles(&mut self) -> Result<ProfileList, VrsError>;
    /// The active calibration profile name and the current profile's rotation angle (both `Some`).
    fn read_calibration(&mut self) -> Result<CalibrationValues, VrsError>;
    /// Select the named calibration profile (if `Some`), set the rotation angle (if `Some`), then
    /// `UpdateSettingsSync`. The angle is written without saving, so it stays transient: a later
    /// profile switch restores that profile's own angle. Validates before writing anything.
    fn write_calibration(&mut self, values: &CalibrationValues) -> Result<(), VrsError>;
}

/// Start the VRS worker thread. The backend is **created inside the thread** by `make_backend`,
/// because the real SDK may be thread-affine.
pub fn spawn_worker<F>(
    make_backend: F,
    commands: Receiver<VrsCmd>,
    replies: Sender<VrsReply>,
) -> std::thread::JoinHandle<()>
where
    F: FnOnce() -> Box<dyn WheelbaseBackend> + Send + 'static,
{
    // While the wheel base is missing the worker retries `connect()` every 10 s.
    worker::spawn(
        make_backend,
        commands,
        replies,
        worker::WorkerTiming::default(),
    )
}

/// Handles `--list`, `--select <name>`, `--read-calibration`, `--apply-calibration`.
/// Returns `Ok(true)` if a flag was handled.
pub fn handle_cli(cli: &Cli) -> anyhow::Result<bool> {
    commands::handle_cli(cli)
}
