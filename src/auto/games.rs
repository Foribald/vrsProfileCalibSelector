//! Game detection: ToolHelp32 process snapshot, case-insensitive exe match. The detect thread
//! ([`super::watch`]) takes a snapshot only after an event (a window took the foreground, a game
//! process ended, the settings changed), never on a timer.
//! Optional extra iRacing signal: shared-memory map `Local\IRSDKMemMapFileName`.
//! **Owner: Agent E.**

use std::collections::HashSet;

use windows::{
    Win32::{
        Foundation::CloseHandle,
        System::{
            Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
                TH32CS_SNAPPROCESS,
            },
            Memory::{FILE_MAP_READ, OpenFileMappingW},
        },
    },
    core::w,
};

use super::debounce::{Change, Debouncer};
use crate::core::{
    settings::{Game, Settings},
    types::DetectEvent,
};

/// One running process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Process {
    /// Lower-cased image name (`le mans ultimate.exe`).
    pub name: String,
    pub pid: u32,
}

/// All running processes. `None` if the snapshot failed (callers must then skip the check
/// rather than treat it as "nothing is running").
pub fn running_processes() -> Option<Vec<Process>> {
    // SAFETY: plain ToolHelp32 calls. The snapshot handle is closed on every path after it was
    // created, and `entry.dwSize` is set before the first call as the API requires.
    unsafe {
        let snapshot = match CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) {
            Ok(h) => h,
            Err(err) => {
                tracing::warn!("process snapshot failed: {err}");
                return None;
            }
        };
        let mut processes = Vec::new();
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut ok = Process32FirstW(snapshot, &mut entry).is_ok();
        while ok {
            let len = entry
                .szExeFile
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(entry.szExeFile.len());
            processes.push(Process {
                name: String::from_utf16_lossy(&entry.szExeFile[..len]).to_lowercase(),
                pid: entry.th32ProcessID,
            });
            ok = Process32NextW(snapshot, &mut entry).is_ok();
        }
        let _ = CloseHandle(snapshot);
        Some(processes)
    }
}

/// Is the iRacing SDK shared-memory map present? It only exists while the sim runs.
pub fn iracing_shared_memory_present() -> bool {
    // SAFETY: OpenFileMappingW with a static, NUL-terminated name; the handle is closed at once.
    unsafe {
        match OpenFileMappingW(FILE_MAP_READ.0, false, w!("Local\\IRSDKMemMapFileName")) {
            Ok(handle) => {
                let _ = CloseHandle(handle);
                true
            }
            Err(_) => false,
        }
    }
}

/// The extra "running" signal used in production: the iRacing shared-memory map counts for the
/// built-in `iracing` game.
pub fn real_extra_signal(game: &Game) -> bool {
    game.id == "iracing" && iracing_shared_memory_present()
}

/// Is `name` (a lower-cased image name) one of the game's `exe_names`?
pub fn exe_matches(game: &Game, name: &str) -> bool {
    game.exe_names
        .iter()
        .any(|exe| exe.trim().to_lowercase() == name)
}

/// Does any of the game's `exe_names` appear in `processes` (lower-cased image names)?
pub fn game_in_processes(game: &Game, processes: &HashSet<String>) -> bool {
    game.exe_names
        .iter()
        .any(|exe| processes.contains(&exe.trim().to_lowercase()))
}

/// Ids of the `games` that are running right now: process match, or `extra` signal.
pub fn running_game_ids(
    games: &[&Game],
    processes: &HashSet<String>,
    extra: &dyn Fn(&Game) -> bool,
) -> Vec<String> {
    games
        .iter()
        .filter(|g| game_in_processes(g, processes) || extra(g))
        .map(|g| g.id.clone())
        .collect()
}

/// Which games need watching: all configured ones (`track_all`, demo) or only those with an
/// enabled rule while the auto-profile master switch is on.
pub fn games_to_track(settings: &Settings, track_all: bool) -> Vec<&Game> {
    let ap = &settings.auto_profile;
    if track_all {
        return ap.games.iter().collect();
    }
    if !ap.enabled {
        return Vec::new();
    }
    ap.games
        .iter()
        .filter(|g| ap.rules.iter().any(|r| r.enabled && r.game_id == g.id))
        .collect()
}

/// Game start/stop detection over successive checks.
#[derive(Debug)]
pub struct GameWatcher {
    debouncer: Debouncer<String>,
}

impl GameWatcher {
    /// A start or stop counts after `confirmations` consecutive checks agree.
    pub fn new(confirmations: u32) -> Self {
        Self {
            debouncer: Debouncer::new(confirmations),
        }
    }

    /// One poll. A game that leaves the tracked set (deleted from settings, rule disabled, exe
    /// list edited so it no longer matches) simply stops being seen and is reported as stopped
    /// after two polls, like any other exit.
    pub fn poll(
        &mut self,
        tracked: &[&Game],
        processes: &HashSet<String>,
        extra: &dyn Fn(&Game) -> bool,
    ) -> Vec<DetectEvent> {
        let running = running_game_ids(tracked, processes, extra);
        self.debouncer
            .update(&running)
            .into_iter()
            .map(|c| match c {
                Change::Appeared(game_id) => DetectEvent::GameStarted { game_id },
                Change::Disappeared(game_id) => DetectEvent::GameStopped { game_id },
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::settings::{ProfileRule, builtin_games};

    fn procs(names: &[&str]) -> HashSet<String> {
        names.iter().map(|n| n.to_lowercase()).collect()
    }

    fn started(id: &str) -> DetectEvent {
        DetectEvent::GameStarted { game_id: id.into() }
    }
    fn stopped(id: &str) -> DetectEvent {
        DetectEvent::GameStopped { game_id: id.into() }
    }

    fn poll(w: &mut GameWatcher, games: &[Game], p: &[&str]) -> Vec<DetectEvent> {
        let refs: Vec<&Game> = games.iter().collect();
        w.poll(&refs, &procs(p), &|_| false)
    }

    const LMU: [&str; 1] = ["Le Mans Ultimate.exe"];

    #[test]
    fn match_is_case_insensitive_and_covers_all_exe_names() {
        let games = builtin_games();
        assert!(game_in_processes(
            &games[0],
            &procs(&["IRACINGSIM64DX12.EXE"])
        ));
        assert!(game_in_processes(
            &games[0],
            &procs(&["iRacingSim64DX11.exe"])
        ));
        assert!(game_in_processes(
            &games[1],
            &procs(&["le mans ultimate.exe"])
        ));
        assert!(!game_in_processes(&games[1], &procs(&["notepad.exe"])));
    }

    #[test]
    fn started_after_two_polls_stopped_after_two_absences() {
        let games = builtin_games();
        let mut w = GameWatcher::new(2);
        assert!(poll(&mut w, &games, &LMU).is_empty());
        assert_eq!(poll(&mut w, &games, &LMU), vec![started("lmu")]);
        assert!(poll(&mut w, &games, &LMU).is_empty());
        assert!(poll(&mut w, &games, &[]).is_empty());
        assert_eq!(poll(&mut w, &games, &[]), vec![stopped("lmu")]);
        assert!(poll(&mut w, &games, &[]).is_empty());
    }

    #[test]
    fn flapping_process_never_counts_as_started() {
        let games = builtin_games();
        let mut w = GameWatcher::new(2);
        for i in 0..8 {
            let p: &[&str] = if i % 2 == 0 { &LMU } else { &[] };
            assert!(poll(&mut w, &games, p).is_empty());
        }
    }

    #[test]
    fn short_gap_while_running_is_not_a_stop() {
        let games = builtin_games();
        let mut w = GameWatcher::new(2);
        poll(&mut w, &games, &LMU);
        poll(&mut w, &games, &LMU);
        assert!(poll(&mut w, &games, &[]).is_empty());
        assert!(poll(&mut w, &games, &LMU).is_empty());
        assert!(poll(&mut w, &games, &[]).is_empty());
    }

    #[test]
    fn two_games_are_independent() {
        let games = builtin_games();
        let mut w = GameWatcher::new(2);
        let ir = ["iRacingSim64DX11.exe"];
        let both = ["iRacingSim64DX11.exe", "Le Mans Ultimate.exe"];
        poll(&mut w, &games, &ir);
        assert_eq!(poll(&mut w, &games, &ir), vec![started("iracing")]);
        assert!(poll(&mut w, &games, &both).is_empty());
        assert_eq!(poll(&mut w, &games, &both), vec![started("lmu")]);
        poll(&mut w, &games, &LMU);
        assert_eq!(poll(&mut w, &games, &LMU), vec![stopped("iracing")]);
    }

    #[test]
    fn game_removed_from_settings_while_running_is_reported_stopped() {
        let mut games = builtin_games();
        let mut w = GameWatcher::new(2);
        poll(&mut w, &games, &LMU);
        assert_eq!(poll(&mut w, &games, &LMU), vec![started("lmu")]);
        games.retain(|g| g.id != "lmu");
        assert!(poll(&mut w, &games, &LMU).is_empty());
        assert_eq!(poll(&mut w, &games, &LMU), vec![stopped("lmu")]);
        assert!(poll(&mut w, &games, &LMU).is_empty());
    }

    #[test]
    fn exe_list_edited_while_running() {
        let mut games = builtin_games();
        let mut w = GameWatcher::new(2);
        poll(&mut w, &games, &LMU);
        poll(&mut w, &games, &LMU);
        // Adding a second exe name keeps the game running, no event.
        games[1].exe_names.push("lmu_launcher.exe".into());
        assert!(poll(&mut w, &games, &LMU).is_empty());
        // Replacing the list so the running process no longer matches: stop after 2 polls.
        games[1].exe_names = vec!["other.exe".into()];
        assert!(poll(&mut w, &games, &LMU).is_empty());
        assert_eq!(poll(&mut w, &games, &LMU), vec![stopped("lmu")]);
    }

    #[test]
    fn extra_signal_counts_as_running() {
        let games = builtin_games();
        let refs: Vec<&Game> = games.iter().collect();
        let mut w = GameWatcher::new(2);
        let shm = |g: &Game| g.id == "iracing";
        w.poll(&refs, &procs(&[]), &shm);
        assert_eq!(w.poll(&refs, &procs(&[]), &shm), vec![started("iracing")]);
    }

    #[test]
    fn tracking_follows_master_switch_and_enabled_rules() {
        let mut s = Settings::default();
        assert!(games_to_track(&s, false).is_empty());
        assert_eq!(games_to_track(&s, true).len(), 2);
        s.auto_profile.rules = vec![
            ProfileRule {
                enabled: true,
                game_id: "lmu".into(),
                profile: "P".into(),
            },
            ProfileRule {
                enabled: false,
                game_id: "iracing".into(),
                profile: "Q".into(),
            },
        ];
        assert!(games_to_track(&s, false).is_empty(), "master switch off");
        s.auto_profile.enabled = true;
        let tracked = games_to_track(&s, false);
        let ids: Vec<_> = tracked.iter().map(|g| g.id.as_str()).collect();
        assert_eq!(ids, vec!["lmu"]);
    }

    #[test]
    fn live_snapshot_contains_this_test_process() {
        let processes = running_processes().expect("snapshot");
        let me = std::env::current_exe().unwrap();
        let me = me.file_name().unwrap().to_string_lossy().to_lowercase();
        let pid = std::process::id();
        assert!(
            processes.iter().any(|p| p.name == me && p.pid == pid),
            "{me} ({pid}) not in snapshot"
        );
    }

    #[test]
    fn shared_memory_probe_does_not_panic() {
        // iRacing is not expected to run here; only exercise the call.
        let _ = iracing_shared_memory_present();
    }
}
