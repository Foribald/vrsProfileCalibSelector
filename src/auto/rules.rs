//! Pure rule evaluation. **Owner: Agent E.**
//!
//! * Auto profile: on `GameStarted`, apply the matching rule's profile once. A manual selection
//!   while the game runs wins; nothing is re-applied. `GameStopped` does nothing (decision D3).
//! * Auto calibration: on `WheelConnected` apply the rule's calibration; if several configured
//!   wheels are present the first rule in table order wins.
//! * Master switches `auto_profile.enabled` / `auto_calibration.enabled` and per-rule `enabled`
//!   are honored.

use crate::core::{
    settings::Settings,
    types::{Action, DetectEvent, DeviceSignature},
};

/// Rule memory between events.
#[derive(Debug, Default)]
pub struct RuleState {
    pub running_games: Vec<String>,
    pub present_wheels: Vec<DeviceSignature>,
}

pub fn on_event(_state: &mut RuleState, _event: &DetectEvent, _settings: &Settings) -> Vec<Action> {
    todo!("Agent E (E3)")
}
