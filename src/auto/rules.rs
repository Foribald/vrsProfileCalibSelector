//! Pure rule evaluation. **Owner: Agent E.**
//!
//! * Auto profile: on `GameStarted`, apply the matching rule's profile once. A manual selection
//!   while the game runs wins; nothing is re-applied. `GameStopped` does nothing (decision D3).
//!   If two games run, each start applies its own profile, so the most recently started wins.
//! * Auto calibration: on `WheelConnected` apply the rule's calibration; if several configured
//!   wheels are present the first rule in table order wins (a wheel that connects while a
//!   higher-priority configured wheel is present triggers nothing). Disconnects do nothing.
//! * Master switches `auto_profile.enabled` / `auto_calibration.enabled` and per-rule `enabled`
//!   are honored. Rules that refer to an unknown game or calibration are skipped with a warning.
//!
//! Re-applying the calibration angle after a profile change (PLAN §4.3) is the engine's job (it
//! owns both applies), not a rule: this module only decides *what* to apply on detection.

use crate::core::{
    settings::{CalibrationRule, Settings},
    types::{Action, DetectEvent, DeviceSignature},
};

/// Rule memory between events.
#[derive(Debug, Default)]
pub struct RuleState {
    pub running_games: Vec<String>,
    pub present_wheels: Vec<DeviceSignature>,
}

/// `(wanted, candidate)`: does the connected `candidate` satisfy the stored `wanted` signature?
pub type WheelMatcher<'a> = &'a dyn Fn(&DeviceSignature, &DeviceSignature) -> bool;

/// Local stand-in for `crate::input::signature::matches` (Agent B, B3): VID/PID equal
/// (case-insensitive) and, if both sides have a serial, the serials equal.
///
/// TODO(integration): replace the body with `crate::input::signature::matches(wanted, candidate)`
/// once Agent B's implementation lands. This is the only place that has to change.
pub fn wheel_matches(wanted: &DeviceSignature, candidate: &DeviceSignature) -> bool {
    wanted.vid.trim().eq_ignore_ascii_case(candidate.vid.trim())
        && wanted.pid.trim().eq_ignore_ascii_case(candidate.pid.trim())
        && match (&wanted.serial, &candidate.serial) {
            (Some(a), Some(b)) => a == b,
            _ => true,
        }
}

/// Evaluate one detection event, using [`wheel_matches`].
pub fn on_event(state: &mut RuleState, event: &DetectEvent, settings: &Settings) -> Vec<Action> {
    on_event_with(state, event, settings, &wheel_matches)
}

/// Like [`on_event`], with an injectable wheel matcher.
pub fn on_event_with(
    state: &mut RuleState,
    event: &DetectEvent,
    settings: &Settings,
    matches: WheelMatcher<'_>,
) -> Vec<Action> {
    match event {
        DetectEvent::GameStarted { game_id } => game_started(state, game_id, settings),
        DetectEvent::GameStopped { game_id } => {
            // Decision D3: no revert. Only forget that it runs.
            state.running_games.retain(|g| g != game_id);
            Vec::new()
        }
        DetectEvent::WheelConnected(sig) => wheel_connected(state, sig, settings, matches),
        DetectEvent::WheelDisconnected(sig) => {
            state.present_wheels.retain(|w| w != sig);
            Vec::new()
        }
    }
}

fn game_started(state: &mut RuleState, game_id: &str, settings: &Settings) -> Vec<Action> {
    if state.running_games.iter().any(|g| g == game_id) {
        // Already known to run: never re-apply (a manual selection may have replaced it).
        return Vec::new();
    }
    state.running_games.push(game_id.to_owned());

    let ap = &settings.auto_profile;
    if !ap.enabled {
        return Vec::new();
    }
    let Some(rule) = ap.rules.iter().find(|r| r.enabled && r.game_id == game_id) else {
        return Vec::new();
    };
    if !ap.games.iter().any(|g| g.id == game_id) {
        tracing::warn!(
            game_id,
            "auto profile rule refers to an unknown game; skipped"
        );
        return Vec::new();
    }
    if rule.profile.trim().is_empty() {
        tracing::warn!(game_id, "auto profile rule has no profile name; skipped");
        return Vec::new();
    }
    vec![Action::ApplyProfile(rule.profile.clone())]
}

fn wheel_connected(
    state: &mut RuleState,
    sig: &DeviceSignature,
    settings: &Settings,
    matches: WheelMatcher<'_>,
) -> Vec<Action> {
    if !state.present_wheels.contains(sig) {
        state.present_wheels.push(sig.clone());
    }

    let ac = &settings.auto_calibration;
    if !ac.enabled {
        return Vec::new();
    }
    // The winning rule: first usable enabled rule (table order) matching any present wheel.
    let winner = ac.rules.iter().filter(|r| r.enabled).find(|r| {
        usable(r, settings)
            && state
                .present_wheels
                .iter()
                .any(|present| matches(&r.wheel, present))
    });
    match winner {
        // Apply only when the wheel that just connected is the winner's, so a lower-priority
        // wheel plugged in later never overrides it.
        Some(rule) if matches(&rule.wheel, sig) => {
            vec![Action::ApplyCalibration(rule.calibration.clone())]
        }
        _ => Vec::new(),
    }
}

/// An enabled rule is usable when its calibration exists; otherwise warn and skip it.
fn usable(rule: &CalibrationRule, settings: &Settings) -> bool {
    if settings
        .calibrations
        .iter()
        .any(|c| c.name == rule.calibration)
    {
        true
    } else {
        tracing::warn!(
            calibration = %rule.calibration,
            "auto calibration rule refers to an unknown calibration; skipped"
        );
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{
        settings::{CalibrationRule, ProfileRule},
        types::{Calibration, CalibrationValues},
    };

    fn started(id: &str) -> DetectEvent {
        DetectEvent::GameStarted { game_id: id.into() }
    }
    fn stopped(id: &str) -> DetectEvent {
        DetectEvent::GameStopped { game_id: id.into() }
    }
    fn profile(name: &str) -> Action {
        Action::ApplyProfile(name.into())
    }
    fn calib(name: &str) -> Action {
        Action::ApplyCalibration(name.into())
    }
    fn f28() -> DeviceSignature {
        DeviceSignature::new(0x1FC9, 0x8253)
    }
    fn formula() -> DeviceSignature {
        DeviceSignature::new(0x044F, 0xB65E)
    }

    fn settings() -> Settings {
        let mut s = Settings::default();
        s.auto_profile.enabled = true;
        s.auto_profile.rules = vec![
            ProfileRule {
                enabled: true,
                game_id: "iracing".into(),
                profile: "iRacing GT3".into(),
            },
            ProfileRule {
                enabled: true,
                game_id: "lmu".into(),
                profile: "LMU Hypercar".into(),
            },
        ];
        s.auto_calibration.enabled = true;
        s.auto_calibration.rules = vec![
            CalibrationRule {
                enabled: true,
                wheel: f28(),
                calibration: "F28 rim".into(),
            },
            CalibrationRule {
                enabled: true,
                wheel: formula(),
                calibration: "Formula rim".into(),
            },
        ];
        s.calibrations = ["F28 rim", "Formula rim"]
            .iter()
            .map(|n| Calibration {
                name: (*n).into(),
                values: CalibrationValues::default(),
            })
            .collect();
        s
    }

    fn feed(state: &mut RuleState, s: &Settings, events: &[DetectEvent]) -> Vec<Vec<Action>> {
        events.iter().map(|e| on_event(state, e, s)).collect()
    }

    // ---------------------------------------------------------------- auto profile

    #[test]
    fn game_start_applies_its_profile_once() {
        let s = settings();
        let mut st = RuleState::default();
        let out = feed(&mut st, &s, &[started("iracing"), started("iracing")]);
        assert_eq!(out[0], vec![profile("iRacing GT3")]);
        assert!(out[1].is_empty(), "no re-apply while it keeps running");
    }

    #[test]
    fn most_recently_started_game_wins() {
        let s = settings();
        let mut st = RuleState::default();
        let out = feed(&mut st, &s, &[started("iracing"), started("lmu")]);
        assert_eq!(out[0], vec![profile("iRacing GT3")]);
        assert_eq!(out[1], vec![profile("LMU Hypercar")]);
    }

    #[test]
    fn game_stop_does_nothing_and_restart_applies_again() {
        let s = settings();
        let mut st = RuleState::default();
        let out = feed(
            &mut st,
            &s,
            &[started("lmu"), stopped("lmu"), started("lmu")],
        );
        assert_eq!(out[0], vec![profile("LMU Hypercar")]);
        assert!(out[1].is_empty(), "no revert (D3)");
        assert_eq!(out[2], vec![profile("LMU Hypercar")]);
        assert_eq!(st.running_games, vec!["lmu"]);
    }

    #[test]
    fn other_game_stopping_does_not_reapply_anything() {
        // iRacing starts, LMU starts (LMU profile applied), LMU stops: nothing is re-applied
        // and nothing reverts, so a manual choice made meanwhile stays.
        let s = settings();
        let mut st = RuleState::default();
        let out = feed(
            &mut st,
            &s,
            &[started("iracing"), started("lmu"), stopped("lmu")],
        );
        assert!(out[2].is_empty());
        assert_eq!(st.running_games, vec!["iracing"]);
    }

    #[test]
    fn auto_profile_master_switch_off() {
        let mut s = settings();
        s.auto_profile.enabled = false;
        let mut st = RuleState::default();
        assert!(on_event(&mut st, &started("lmu"), &s).is_empty());
    }

    #[test]
    fn disabled_profile_rule_is_ignored() {
        let mut s = settings();
        s.auto_profile.rules[1].enabled = false;
        let mut st = RuleState::default();
        assert!(on_event(&mut st, &started("lmu"), &s).is_empty());
        assert_eq!(
            on_event(&mut st, &started("iracing"), &s),
            vec![profile("iRacing GT3")]
        );
    }

    #[test]
    fn first_enabled_rule_for_a_game_wins() {
        let mut s = settings();
        s.auto_profile.rules.insert(
            0,
            ProfileRule {
                enabled: false,
                game_id: "lmu".into(),
                profile: "Disabled".into(),
            },
        );
        s.auto_profile.rules.push(ProfileRule {
            enabled: true,
            game_id: "lmu".into(),
            profile: "Second".into(),
        });
        let mut st = RuleState::default();
        assert_eq!(
            on_event(&mut st, &started("lmu"), &s),
            vec![profile("LMU Hypercar")]
        );
    }

    #[test]
    fn unknown_game_id_is_skipped() {
        let mut s = settings();
        s.auto_profile.rules.push(ProfileRule {
            enabled: true,
            game_id: "ghost".into(),
            profile: "X".into(),
        });
        let mut st = RuleState::default();
        assert!(on_event(&mut st, &started("ghost"), &s).is_empty());
        // Removing a game from the table also disables its rule.
        s.auto_profile.games.retain(|g| g.id != "lmu");
        assert!(on_event(&mut st, &started("lmu"), &s).is_empty());
    }

    #[test]
    fn game_without_rule_does_nothing() {
        let mut s = settings();
        s.auto_profile.rules.clear();
        let mut st = RuleState::default();
        assert!(on_event(&mut st, &started("lmu"), &s).is_empty());
    }

    #[test]
    fn settings_edits_apply_to_the_next_event() {
        let mut s = settings();
        let mut st = RuleState::default();
        s.auto_profile.rules[1].profile = "Renamed".into();
        assert_eq!(
            on_event(&mut st, &started("lmu"), &s),
            vec![profile("Renamed")]
        );
    }

    // ---------------------------------------------------------------- auto calibration

    #[test]
    fn wheel_connect_applies_its_calibration_disconnect_does_nothing() {
        let s = settings();
        let mut st = RuleState::default();
        let out = feed(
            &mut st,
            &s,
            &[
                DetectEvent::WheelConnected(f28()),
                DetectEvent::WheelDisconnected(f28()),
            ],
        );
        assert_eq!(out[0], vec![calib("F28 rim")]);
        assert!(out[1].is_empty());
        assert!(st.present_wheels.is_empty());
    }

    #[test]
    fn startup_with_wheel_already_present() {
        // The detect thread emits WheelConnected once at startup.
        let s = settings();
        let mut st = RuleState::default();
        assert_eq!(
            on_event(&mut st, &DetectEvent::WheelConnected(formula()), &s),
            vec![calib("Formula rim")]
        );
    }

    #[test]
    fn rim_swap_applies_the_new_rim() {
        let s = settings();
        let mut st = RuleState::default();
        let out = feed(
            &mut st,
            &s,
            &[
                DetectEvent::WheelConnected(f28()),
                DetectEvent::WheelDisconnected(f28()),
                DetectEvent::WheelConnected(formula()),
            ],
        );
        assert_eq!(out[0], vec![calib("F28 rim")]);
        assert_eq!(out[2], vec![calib("Formula rim")]);
    }

    #[test]
    fn first_rule_in_table_order_wins_when_several_wheels_present() {
        let s = settings();
        let mut st = RuleState::default();
        // Lower-priority wheel first, then the higher-priority one: the latter applies.
        let out = feed(
            &mut st,
            &s,
            &[
                DetectEvent::WheelConnected(formula()),
                DetectEvent::WheelConnected(f28()),
            ],
        );
        assert_eq!(out[0], vec![calib("Formula rim")]);
        assert_eq!(out[1], vec![calib("F28 rim")]);

        // Higher-priority wheel present, lower one plugged in later: nothing.
        let mut st = RuleState::default();
        let out = feed(
            &mut st,
            &s,
            &[
                DetectEvent::WheelConnected(f28()),
                DetectEvent::WheelConnected(formula()),
            ],
        );
        assert_eq!(out[0], vec![calib("F28 rim")]);
        assert!(out[1].is_empty());
    }

    #[test]
    fn higher_priority_wheel_gone_lets_the_next_one_apply() {
        let s = settings();
        let mut st = RuleState::default();
        let out = feed(
            &mut st,
            &s,
            &[
                DetectEvent::WheelConnected(f28()),
                DetectEvent::WheelDisconnected(f28()),
                DetectEvent::WheelConnected(formula()),
            ],
        );
        assert_eq!(out[2], vec![calib("Formula rim")]);
    }

    #[test]
    fn auto_calibration_master_switch_off() {
        let mut s = settings();
        s.auto_calibration.enabled = false;
        let mut st = RuleState::default();
        assert!(on_event(&mut st, &DetectEvent::WheelConnected(f28()), &s).is_empty());
    }

    #[test]
    fn disabled_calibration_rule_is_ignored() {
        let mut s = settings();
        s.auto_calibration.rules[0].enabled = false;
        let mut st = RuleState::default();
        assert!(on_event(&mut st, &DetectEvent::WheelConnected(f28()), &s).is_empty());
        // The disabled rule does not shadow the next one either.
        let out = on_event(&mut st, &DetectEvent::WheelConnected(formula()), &s);
        assert_eq!(out, vec![calib("Formula rim")]);
    }

    #[test]
    fn unknown_calibration_is_skipped_and_next_rule_may_win() {
        let mut s = settings();
        s.auto_calibration.rules[0].calibration = "Nope".into();
        let mut st = RuleState::default();
        assert!(on_event(&mut st, &DetectEvent::WheelConnected(f28()), &s).is_empty());
        assert_eq!(
            on_event(&mut st, &DetectEvent::WheelConnected(formula()), &s),
            vec![calib("Formula rim")]
        );
    }

    #[test]
    fn unconfigured_wheel_does_nothing() {
        let s = settings();
        let mut st = RuleState::default();
        let other = DeviceSignature::new(0x0001, 0x0002);
        assert!(on_event(&mut st, &DetectEvent::WheelConnected(other), &s).is_empty());
    }

    #[test]
    fn matcher_is_injectable() {
        let s = settings();
        let mut st = RuleState::default();
        let never = |_: &DeviceSignature, _: &DeviceSignature| false;
        assert!(on_event_with(&mut st, &DetectEvent::WheelConnected(f28()), &s, &never).is_empty());
        let always = |_: &DeviceSignature, _: &DeviceSignature| true;
        let mut st = RuleState::default();
        assert_eq!(
            on_event_with(
                &mut st,
                &DetectEvent::WheelConnected(formula()),
                &s,
                &always
            ),
            vec![calib("F28 rim")]
        );
    }

    #[test]
    fn default_matcher_is_case_insensitive_and_respects_serials() {
        let wanted = DeviceSignature {
            vid: "1fc9".into(),
            pid: "8253".into(),
            name: None,
            serial: Some("A".into()),
        };
        let mut cand = f28();
        assert!(wheel_matches(&wanted, &cand));
        cand.serial = Some("B".into());
        assert!(!wheel_matches(&wanted, &cand));
        cand.serial = Some("A".into());
        assert!(wheel_matches(&wanted, &cand));
        assert!(!wheel_matches(&wanted, &formula()));
    }

    #[test]
    fn full_scripted_session() {
        // Startup with the wheel present, game starts, manual selection happens elsewhere,
        // game exits, rim swap.
        let s = settings();
        let mut st = RuleState::default();
        let events = [
            DetectEvent::WheelConnected(f28()),
            started("iracing"),
            stopped("iracing"),
            DetectEvent::WheelDisconnected(f28()),
            DetectEvent::WheelConnected(formula()),
        ];
        let out = feed(&mut st, &s, &events);
        assert_eq!(
            out,
            vec![
                vec![calib("F28 rim")],
                vec![profile("iRacing GT3")],
                vec![],
                vec![],
                vec![calib("Formula rim")],
            ]
        );
    }
}
