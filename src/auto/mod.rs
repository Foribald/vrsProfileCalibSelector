//! Auto profile (per game) and auto calibration (per wheel) (PLAN §3.4, §3.5). **Owner: Agent E.**
//!
//! Event-driven: the detect thread ([`watch`]) re-checks games when a window takes the foreground
//! or a game process ends, and wheels when the controller list changes. Nothing is checked while
//! auto profile and auto calibration are off.

pub mod debounce;
pub mod games;
pub mod rules;
pub mod watch;
pub mod wheels;

use std::{
    collections::HashSet,
    sync::{Arc, RwLock},
    thread::JoinHandle,
};

use crossbeam_channel::Sender;

pub use self::watch::{notify_devices_changed, notify_settings_changed};
use self::{
    games::{GameWatcher, Process, games_to_track},
    wheels::{FindFn, PresenceSource, WheelWatcher},
};
use crate::core::{
    settings::{Game, Settings},
    types::{DetectEvent, DeviceSignature, EngineEvent},
};

/// Observations needed to confirm a start or stop. Each check follows a Windows event that has
/// already settled (a window took the foreground, a process ended, the controller list was
/// updated), so one is enough.
pub const CONFIRMATIONS: u32 = 1;

/// Running processes; `None` means "snapshot failed, skip this check".
pub type ProcessSource = Box<dyn FnMut() -> Option<Vec<Process>> + Send>;

/// What one check looks at.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Scope {
    pub games: bool,
    pub wheels: bool,
}

impl Scope {
    pub const ALL: Self = Self {
        games: true,
        wheels: true,
    };

    pub fn any(self) -> bool {
        self.games || self.wheels
    }
}

/// Game and wheel detection, with every system boundary injected so it runs against scripted
/// sources in tests.
pub struct Detector {
    games: GameWatcher,
    wheels: WheelWatcher,
    processes: ProcessSource,
    /// Extra "this game is running" signal besides the process list (iRacing shared memory).
    game_signal: fn(&Game) -> bool,
    /// `None` disables wheel presence entirely.
    presence: Option<PresenceSource>,
    find: FindFn,
    /// Report every configured game and every connected device regardless of rules
    /// (`--detect-demo`).
    track_all: bool,
    /// Processes of the running tracked games, from the last snapshot (waited on for their exit).
    game_pids: Vec<u32>,
    /// A tracked game runs according to its extra signal only (no process to wait on).
    signal_only: bool,
}

impl Detector {
    pub fn new(
        processes: ProcessSource,
        game_signal: fn(&Game) -> bool,
        presence: Option<PresenceSource>,
        find: FindFn,
        track_all: bool,
    ) -> Self {
        Self {
            games: GameWatcher::new(CONFIRMATIONS),
            wheels: WheelWatcher::new(CONFIRMATIONS),
            processes,
            game_signal,
            presence,
            find,
            track_all,
            game_pids: Vec::new(),
            signal_only: false,
        }
    }

    /// The real thing: ToolHelp32 snapshots, the iRacing shared-memory probe, the raw-input
    /// controller list and `input::signature::find`.
    pub fn production(track_all: bool) -> Self {
        Self::new(
            Box::new(games::running_processes),
            games::real_extra_signal,
            Some(Box::new(crate::input::connected_signatures)),
            crate::input::signature::find,
            track_all,
        )
    }

    /// Is any game watched (auto profile on with an enabled rule, or `track_all`)?
    pub fn games_wanted(&self, settings: &Settings) -> bool {
        !games_to_track(settings, self.track_all).is_empty()
    }

    fn wheels_wanted(&self, settings: &Settings) -> bool {
        self.track_all
            || (settings.auto_calibration.enabled
                && settings.auto_calibration.rules.iter().any(|r| r.enabled))
    }

    /// Processes of the running tracked games (as of the last game check).
    pub fn game_pids(&self) -> &[u32] {
        &self.game_pids
    }

    /// Whether a tracked game runs according to its extra signal only.
    pub fn signal_only(&self) -> bool {
        self.signal_only
    }

    /// One check with the current settings. Returns events in the order they must be handled.
    pub fn poll(&mut self, settings: &Settings, scope: Scope) -> Vec<DetectEvent> {
        let mut events = Vec::new();
        if scope.games {
            let tracked = games_to_track(settings, self.track_all);
            // No game to watch: no snapshot. An empty list still reports running games stopped.
            let processes = if tracked.is_empty() {
                Some(Vec::new())
            } else {
                (self.processes)()
            };
            if let Some(processes) = processes {
                let names: HashSet<String> = processes.iter().map(|p| p.name.clone()).collect();
                events.extend(self.games.poll(&tracked, &names, &self.game_signal));
                self.game_pids = processes
                    .iter()
                    .filter(|p| tracked.iter().any(|g| games::exe_matches(g, &p.name)))
                    .map(|p| p.pid)
                    .collect();
                self.signal_only = tracked
                    .iter()
                    .any(|g| !games::game_in_processes(g, &names) && (self.game_signal)(g));
            }
        }
        if scope.wheels {
            let wanted = self.wheels_wanted(settings);
            if let Some(presence) = self.presence.as_mut() {
                // No enabled auto-calibration rule: no scan (an empty list reports unplugs).
                let connected: Vec<DeviceSignature> = if wanted { presence() } else { Vec::new() };
                events.extend(
                    self.wheels
                        .poll(settings, &connected, self.find, self.track_all),
                );
            }
        }
        events
    }
}

/// Start the app's detect thread (sends `EngineEvent::Detect(..)`). The settings are re-read
/// whenever [`notify_settings_changed`] is called. Stop it with [`stop_detect_thread`].
pub fn spawn_detect_thread(
    events: Sender<EngineEvent>,
    settings: Arc<RwLock<Settings>>,
) -> JoinHandle<()> {
    watch::start(events, settings, Detector::production(false), true).into_handle()
}

/// Ask the thread from [`spawn_detect_thread`] to exit; join its handle afterwards.
pub fn stop_detect_thread() {
    watch::stop();
}

/// Handles `--detect-demo`: print detection events until Ctrl+C.
pub fn handle_cli(cli: &crate::cli::Cli) -> anyhow::Result<bool> {
    if !cli.detect_demo {
        return Ok(false);
    }
    let settings = Settings::default();
    println!(
        "detect-demo: default settings; games are checked when a window takes the foreground or \
         a game exits, controllers when one is plugged in or removed."
    );
    for g in &settings.auto_profile.games {
        println!("  game {:<10} {}", g.id, g.exe_names.join(", "));
    }
    println!("Ctrl+C to quit.");
    let (tx, rx) = crossbeam_channel::unbounded();
    // The raw-input thread keeps the controller list and reports plug/unplug.
    let _input = crate::input::spawn_input_thread(tx.clone());
    let _detect = watch::start(
        tx,
        Arc::new(RwLock::new(settings)),
        Detector::production(true),
        true,
    );
    let start = std::time::Instant::now();
    for event in rx {
        let EngineEvent::Detect(event) = event else {
            continue;
        };
        let t = start.elapsed().as_secs_f32();
        match event {
            DetectEvent::GameStarted { game_id } => {
                println!("[+{t:5.1}s] GameStarted {{ game_id: {game_id} }}")
            }
            DetectEvent::GameStopped { game_id } => {
                println!("[+{t:5.1}s] GameStopped {{ game_id: {game_id} }}")
            }
            DetectEvent::WheelConnected(sig) => println!("[+{t:5.1}s] WheelConnected {sig:?}"),
            DetectEvent::WheelDisconnected(sig) => {
                println!("[+{t:5.1}s] WheelDisconnected {sig:?}")
            }
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    };

    use super::*;
    use crate::core::settings::{CalibrationRule, ProfileRule};

    fn lmu_running(on: bool) -> Option<Vec<Process>> {
        Some(if on {
            vec![Process {
                name: "le mans ultimate.exe".into(),
                pid: 4242,
            }]
        } else {
            Vec::new()
        })
    }

    fn no_signal(_: &Game) -> bool {
        false
    }

    fn find_by_vid_pid<'a>(
        wanted: &DeviceSignature,
        connected: &'a [DeviceSignature],
    ) -> Option<(&'a DeviceSignature, bool)> {
        connected
            .iter()
            .find(|c| c.vid == wanted.vid && c.pid == wanted.pid)
            .map(|c| (c, false))
    }

    fn wheel() -> DeviceSignature {
        DeviceSignature::new(0x1FC9, 0x8253)
    }

    fn lmu_rule(s: &mut Settings) {
        s.auto_profile.enabled = true;
        s.auto_profile.rules.push(ProfileRule {
            enabled: true,
            game_id: "lmu".into(),
            profile: "P".into(),
        });
    }

    #[test]
    fn checks_combine_games_and_wheels_and_follow_settings_edits() {
        let mut s = Settings::default();
        let flag = Arc::new(Mutex::new(true));
        let flag2 = Arc::clone(&flag);
        let presence: PresenceSource = Box::new(move || {
            if *flag2.lock().unwrap() {
                vec![wheel()]
            } else {
                vec![]
            }
        });
        let mut d = Detector::new(
            Box::new(|| lmu_running(true)),
            no_signal,
            Some(presence),
            find_by_vid_pid,
            false,
        );
        // Everything off: no events.
        assert!(d.poll(&s, Scope::ALL).is_empty());
        assert!(d.game_pids().is_empty());

        // The user enables a game rule and a wheel rule while both are present.
        lmu_rule(&mut s);
        s.auto_calibration.enabled = true;
        s.auto_calibration.rules.push(CalibrationRule {
            enabled: true,
            wheel: wheel(),
            calibration: "C".into(),
        });
        let ev = d.poll(&s, Scope::ALL);
        assert!(ev.contains(&DetectEvent::GameStarted {
            game_id: "lmu".into()
        }));
        assert!(ev.contains(&DetectEvent::WheelConnected(wheel())));
        assert_eq!(d.game_pids(), &[4242], "the game process is waited on");

        // Unplug the wheel: a wheel check reports it; a game-only check would not look.
        *flag.lock().unwrap() = false;
        let games_only = Scope {
            games: true,
            wheels: false,
        };
        assert!(d.poll(&s, games_only).is_empty());
        let wheels_only = Scope {
            games: false,
            wheels: true,
        };
        assert_eq!(
            d.poll(&s, wheels_only),
            vec![DetectEvent::WheelDisconnected(wheel())]
        );
    }

    #[test]
    fn failed_process_snapshot_skips_the_check_instead_of_stopping_games() {
        let mut s = Settings::default();
        lmu_rule(&mut s);
        let calls = AtomicUsize::new(0);
        let mut d = Detector::new(
            Box::new(move || match calls.fetch_add(1, Ordering::SeqCst) {
                0 => lmu_running(true),
                _ => None,
            }),
            no_signal,
            None,
            find_by_vid_pid,
            false,
        );
        assert_eq!(d.poll(&s, Scope::ALL).len(), 1);
        for _ in 0..5 {
            assert!(d.poll(&s, Scope::ALL).is_empty());
        }
        assert_eq!(d.game_pids(), &[4242], "kept from the last good snapshot");
    }

    #[test]
    fn a_game_seen_only_through_its_extra_signal_is_flagged() {
        let mut s = Settings::default();
        s.auto_profile.enabled = true;
        s.auto_profile.rules.push(ProfileRule {
            enabled: true,
            game_id: "iracing".into(),
            profile: "P".into(),
        });
        let mut d = Detector::new(
            Box::new(|| Some(Vec::new())),
            |g| g.id == "iracing",
            None,
            find_by_vid_pid,
            false,
        );
        assert_eq!(
            d.poll(&s, Scope::ALL),
            vec![DetectEvent::GameStarted {
                game_id: "iracing".into()
            }]
        );
        assert!(d.signal_only(), "no process to wait on");
        assert!(d.game_pids().is_empty());
    }

    #[test]
    fn nothing_is_scanned_when_no_rule_needs_it() {
        let snapshots = Arc::new(AtomicUsize::new(0));
        let scans = Arc::new(AtomicUsize::new(0));
        let (snap, scan) = (snapshots.clone(), scans.clone());
        let mut detector = Detector::new(
            Box::new(move || {
                snap.fetch_add(1, Ordering::SeqCst);
                Some(Vec::new())
            }),
            no_signal,
            Some(Box::new(move || {
                scan.fetch_add(1, Ordering::SeqCst);
                Vec::new()
            })),
            crate::input::signature::find,
            false,
        );
        let settings = Settings::default(); // auto profile and auto calibration off
        assert!(!detector.games_wanted(&settings));
        for _ in 0..3 {
            assert!(detector.poll(&settings, Scope::ALL).is_empty());
        }
        assert_eq!(snapshots.load(Ordering::SeqCst), 0, "no process snapshot");
        assert_eq!(scans.load(Ordering::SeqCst), 0, "no wheel scan");

        let mut on = Settings::default();
        lmu_rule(&mut on);
        assert!(detector.games_wanted(&on));
        detector.poll(&on, Scope::ALL);
        assert_eq!(
            snapshots.load(Ordering::SeqCst),
            1,
            "a rule needs the snapshot"
        );
    }
}
