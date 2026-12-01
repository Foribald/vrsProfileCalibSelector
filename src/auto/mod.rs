//! Auto profile (per game) and auto calibration (per wheel) (PLAN §3.4, §3.5). **Owner: Agent E.**

pub mod debounce;
pub mod games;
pub mod rules;
pub mod wheels;

use std::{
    collections::HashSet,
    sync::{Arc, RwLock},
    thread,
    time::{Duration, Instant},
};

use crossbeam_channel::Sender;

use self::{
    games::{GameWatcher, games_to_track},
    wheels::{FindFn, PresenceSource, WheelWatcher},
};
use crate::core::{
    settings::{Game, Settings},
    types::{DetectEvent, DeviceSignature, EngineEvent},
};

/// How often games and wheels are polled.
pub const POLL_INTERVAL: Duration = Duration::from_secs(2);

/// Source of lower-cased running process names; `None` means "snapshot failed, skip this poll".
pub type ProcessSource = Box<dyn FnMut() -> Option<HashSet<String>> + Send>;

/// One detection pass over games and wheels, with every system boundary injected so the whole
/// thing runs against scripted sources in tests.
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
            games: GameWatcher::default(),
            wheels: WheelWatcher::default(),
            processes,
            game_signal,
            presence,
            find,
            track_all,
        }
    }

    /// The real thing: ToolHelp32 snapshots, the iRacing shared-memory probe, Agent B's
    /// `input::connected_signatures` and `input::signature::find`.
    pub fn production() -> Self {
        Self::new(
            Box::new(games::running_process_names),
            games::real_extra_signal,
            Some(Box::new(crate::input::connected_signatures)),
            crate::input::signature::find,
            false,
        )
    }

    /// One poll with the current settings. Returns events in the order they must be handled.
    pub fn poll(&mut self, settings: &Settings) -> Vec<DetectEvent> {
        let mut events = Vec::new();
        let tracked = games_to_track(settings, self.track_all);
        // No game to watch (auto profile off or no rule): skip the process snapshot. An empty
        // list still lets games that were running be reported as stopped.
        let processes = if tracked.is_empty() {
            Some(HashSet::new())
        } else {
            (self.processes)()
        };
        if let Some(processes) = processes {
            events.extend(self.games.poll(&tracked, &processes, &self.game_signal));
        }
        let wheels_wanted = self.track_all
            || (settings.auto_calibration.enabled
                && settings.auto_calibration.rules.iter().any(|r| r.enabled));
        if let Some(presence) = self.presence.as_mut() {
            // Same for wheels: no enabled auto-calibration rule, no scan.
            let connected: Vec<DeviceSignature> = if wheels_wanted {
                presence()
            } else {
                Vec::new()
            };
            events.extend(
                self.wheels
                    .poll(settings, &connected, self.find, self.track_all),
            );
        }
        events
    }
}

/// Poll, send, sleep, until the event channel is closed. The settings are re-read on every pass,
/// so edits apply without a restart. A closed channel is only noticed when there is something to
/// send, i.e. at the next detected change.
fn run_loop(
    events: Sender<EngineEvent>,
    settings: Arc<RwLock<Settings>>,
    mut detector: Detector,
    interval: Duration,
) {
    loop {
        let snapshot = settings
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        for event in detector.poll(&snapshot) {
            tracing::debug!(?event, "detected");
            if events.send(EngineEvent::Detect(event)).is_err() {
                tracing::debug!("detect thread: event channel closed, exiting");
                return;
            }
        }
        thread::sleep(interval);
    }
}

/// Start the detection thread: every 2 s run game detection and wheel presence, send
/// `EngineEvent::Detect(..)`. Settings changes are picked up via the shared settings handle.
/// The thread exits once the event channel is closed (noticed on the next send).
pub fn spawn_detect_thread(
    events: Sender<EngineEvent>,
    settings: Arc<RwLock<Settings>>,
) -> thread::JoinHandle<()> {
    thread::Builder::new()
        .name("detect".into())
        .spawn(move || run_loop(events, settings, Detector::production(), POLL_INTERVAL))
        .expect("spawn detect thread")
}

/// Handles `--detect-demo`: print detection events until Ctrl+C.
pub fn handle_cli(cli: &crate::cli::Cli) -> anyhow::Result<bool> {
    if !cli.detect_demo {
        return Ok(false);
    }
    let settings = Settings::default();
    let presence: Option<PresenceSource> = Some(Box::new(crate::input::connected_signatures));
    let mut detector = Detector::new(
        Box::new(games::running_process_names),
        games::real_extra_signal,
        presence,
        crate::input::signature::find,
        true,
    );
    println!("detect-demo: default settings, polling every 2 s, events after 2 consecutive polls.");
    for g in &settings.auto_profile.games {
        println!("  game {:<10} {}", g.id, g.exe_names.join(", "));
    }
    println!("Ctrl+C to quit.");
    let start = Instant::now();
    loop {
        for event in detector.poll(&settings) {
            let t = start.elapsed().as_secs_f32();
            match event {
                DetectEvent::GameStarted { game_id } => {
                    println!("[+{t:5.1}s] GameStarted {{ game_id: {game_id} }}")
                }
                DetectEvent::GameStopped { game_id } => {
                    println!("[+{t:5.1}s] GameStopped {{ game_id: {game_id} }}")
                }
                DetectEvent::WheelConnected(sig) => {
                    println!("[+{t:5.1}s] WheelConnected {sig:?}")
                }
                DetectEvent::WheelDisconnected(sig) => {
                    println!("[+{t:5.1}s] WheelDisconnected {sig:?}")
                }
            }
        }
        thread::sleep(POLL_INTERVAL);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    };

    use super::*;
    use crate::core::settings::{CalibrationRule, ProfileRule};

    fn lmu_running(on: bool) -> Option<HashSet<String>> {
        Some(if on {
            HashSet::from(["le mans ultimate.exe".to_owned()])
        } else {
            HashSet::new()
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

    #[test]
    fn poll_combines_games_and_wheels_and_follows_settings_edits() {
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
        // Everything off: no events, however long we poll.
        assert!(d.poll(&s).is_empty());
        assert!(d.poll(&s).is_empty());

        // The user enables a game rule and a wheel rule while both are present.
        s.auto_profile.enabled = true;
        s.auto_profile.rules.push(ProfileRule {
            enabled: true,
            game_id: "lmu".into(),
            profile: "P".into(),
        });
        s.auto_calibration.enabled = true;
        s.auto_calibration.rules.push(CalibrationRule {
            enabled: true,
            wheel: wheel(),
            calibration: "C".into(),
        });
        assert!(d.poll(&s).is_empty(), "game needs a second poll");
        let ev = d.poll(&s);
        assert!(ev.contains(&DetectEvent::GameStarted {
            game_id: "lmu".into()
        }));
        assert!(ev.contains(&DetectEvent::WheelConnected(wheel())));

        // Unplug the wheel: disconnect after two polls.
        *flag.lock().unwrap() = false;
        assert!(d.poll(&s).is_empty());
        assert_eq!(d.poll(&s), vec![DetectEvent::WheelDisconnected(wheel())]);
    }

    #[test]
    fn failed_process_snapshot_skips_the_poll_instead_of_stopping_games() {
        let mut s = Settings::default();
        s.auto_profile.enabled = true;
        s.auto_profile.rules.push(ProfileRule {
            enabled: true,
            game_id: "lmu".into(),
            profile: "P".into(),
        });
        let calls = AtomicUsize::new(0);
        let mut d = Detector::new(
            Box::new(move || match calls.fetch_add(1, Ordering::SeqCst) {
                0 | 1 => lmu_running(true),
                _ => None,
            }),
            no_signal,
            None,
            find_by_vid_pid,
            false,
        );
        d.poll(&s);
        assert_eq!(d.poll(&s).len(), 1);
        for _ in 0..5 {
            assert!(d.poll(&s).is_empty());
        }
    }

    #[test]
    fn detect_thread_exits_when_channel_is_closed() {
        let mut s = Settings::default();
        s.auto_profile.enabled = true;
        s.auto_profile.rules.push(ProfileRule {
            enabled: true,
            game_id: "lmu".into(),
            profile: "P".into(),
        });
        let calls = AtomicUsize::new(0);
        // Present for polls 0..=2 (started after the 2nd), absent afterwards (stopped later).
        let detector = Detector::new(
            Box::new(move || lmu_running(calls.fetch_add(1, Ordering::SeqCst) < 3)),
            no_signal,
            None,
            find_by_vid_pid,
            false,
        );
        let (tx, rx) = crossbeam_channel::unbounded();
        let handle = thread::spawn(move || {
            run_loop(
                tx,
                Arc::new(RwLock::new(s)),
                detector,
                Duration::from_millis(5),
            )
        });
        match rx.recv_timeout(Duration::from_secs(5)).unwrap() {
            EngineEvent::Detect(DetectEvent::GameStarted { game_id }) => assert_eq!(game_id, "lmu"),
            other => panic!("unexpected {other:?}"),
        }
        drop(rx);
        // The next change (GameStopped) fails to send, which ends the thread.
        handle.join().expect("detect thread exits cleanly");
    }

    #[test]
    fn nothing_is_scanned_when_no_rule_needs_it() {
        let snapshots = Arc::new(AtomicUsize::new(0));
        let scans = Arc::new(AtomicUsize::new(0));
        let (snap, scan) = (snapshots.clone(), scans.clone());
        let mut detector = Detector::new(
            Box::new(move || {
                snap.fetch_add(1, Ordering::SeqCst);
                Some(HashSet::new())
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
        for _ in 0..3 {
            assert!(detector.poll(&settings).is_empty());
        }
        assert_eq!(snapshots.load(Ordering::SeqCst), 0, "no process snapshot");
        assert_eq!(scans.load(Ordering::SeqCst), 0, "no wheel scan");

        let mut on = Settings::default();
        on.auto_profile.enabled = true;
        on.auto_profile.rules.push(ProfileRule {
            enabled: true,
            game_id: "lmu".into(),
            profile: "P".into(),
        });
        detector.poll(&on);
        assert_eq!(
            snapshots.load(Ordering::SeqCst),
            1,
            "a rule needs the snapshot"
        );
    }
}
