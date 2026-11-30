//! Signature matching (PLAN §3.6). **Owner: Agent B.**
//!
//! VID and PID must match (case-insensitive hex). If both sides have a serial, it must match
//! too. If several connected devices share VID/PID and have no serial, compare the product name.
//! If still ambiguous, take the first and report the ambiguity.

use crate::core::types::DeviceSignature;

/// Does `candidate` (a connected device) satisfy `wanted` (a stored signature)?
pub fn matches(_wanted: &DeviceSignature, _candidate: &DeviceSignature) -> bool {
    todo!("Agent B (B3)")
}

/// Pick the connected device that `wanted` refers to. `None` if absent.
/// The bool is `true` when more than one candidate matched equally well (show a UI warning).
pub fn find<'a>(
    _wanted: &DeviceSignature,
    _connected: &'a [DeviceSignature],
) -> Option<(&'a DeviceSignature, bool)> {
    todo!("Agent B (B3)")
}
