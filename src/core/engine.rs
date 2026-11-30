//! The engine thread: combines selectors, auto rules and the VRS worker. **Owner: Lead (Phase 2).**
//!
//! It consumes [`EngineEvent`]s from one channel and emits `VrsCmd` / `OverlayCmd`.
//! Both selector `Apply` and auto-rule `Action`s go through one apply path, so a profile change
//! can re-apply the calibration angle (PLAN §4.3). Wired up in Phase 2.
