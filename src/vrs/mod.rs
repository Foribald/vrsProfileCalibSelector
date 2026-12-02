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
    core::types::{ProfileList, VrsCmd, VrsReply},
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
    /// The SDK itself could not be obtained: Config Tool not found, files not extractable or
    /// not loadable. Fixed by the user (the Config Tool path), not by retrying.
    #[error("VRS SDK unavailable: {0}")]
    SdkUnavailable(String),
}

/// Everything the app needs from the wheel base. Only the **"Wheel Base"** device is addressed
/// (decision D4; pedals are out of scope).
pub trait WheelbaseBackend: Send {
    /// Initialize the SDK / find the wheel base. May fail at logon while USB is not ready; the
    /// worker retries with back-off, then on plug-in events (see `worker`).
    fn connect(&mut self) -> Result<(), VrsError>;
    /// Whether `connect` succeeded and the device is still believed to be there.
    #[allow(dead_code)] // part of the contract; the worker tracks connection state itself
    fn is_connected(&self) -> bool;
    /// `LoadSettingsSync` + names + current index.
    fn list_profiles(&mut self) -> Result<ProfileList, VrsError>;
    /// `SetCurrentProfile` (retry once after 200 ms) + `UpdateSettingsSync`.
    /// Applying the already-active profile writes nothing. `Ok(true)`: switched; `Ok(false)`: it
    /// was already the active one.
    fn apply_profile(&mut self, name: &str) -> Result<bool, VrsError>;
    /// The calibration profiles stored on the wheel base (`current` = the active one). They carry
    /// the steering center; they are created with the Config Tool's wizard (decision D2).
    fn list_calibration_profiles(&mut self) -> Result<ProfileList, VrsError>;
    /// Make the named on-device calibration profile the active one (`SetCurrentCalibrationProfile`;
    /// it carries the steering center). Validates the name first
    /// ([`VrsError::CalibrationProfileNotFound`]). Selecting the already-active one writes nothing
    /// (`Ok(false)`, like [`Self::apply_profile`]).
    fn apply_calibration_profile(&mut self, name: &str) -> Result<bool, VrsError>;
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
    // While the wheel base is missing the worker retries `connect()` (back-off, then events).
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
