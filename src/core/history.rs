//! The last profile and calibration changes (`history.json`, next to the settings), newest
//! first. The engine records every change the wheel base confirmed and every change that failed;
//! an auto action that found the entry already active changed nothing and is not recorded.

use std::{
    collections::VecDeque,
    fs,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use super::types::SelectorKind;

/// How many changes are kept.
pub const MAX_ENTRIES: usize = 100;

/// Who asked for a change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// A wheel button or keyboard key (overlay list).
    Button,
    /// A card on the settings window's Status page.
    Window,
    /// An auto rule; the text says why (`iRacing started`, `Ascher F28 connected`).
    Auto(String),
}

impl Source {
    pub fn mode(&self) -> Mode {
        match self {
            Source::Auto(_) => Mode::Auto,
            Source::Button | Source::Window => Mode::Manual,
        }
    }

    pub fn is_auto(&self) -> bool {
        self.mode() == Mode::Auto
    }

    /// What the history shows as the trigger.
    pub fn describe(&self) -> String {
        match self {
            Source::Button => "Button or key".to_string(),
            Source::Window => "Settings window".to_string(),
            Source::Auto(why) => why.clone(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Auto,
    Manual,
}

impl Mode {
    pub fn title(self) -> &'static str {
        match self {
            Mode::Auto => "Auto",
            Mode::Manual => "Manual",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryEntry {
    /// Local time with its UTC offset, `2026-12-01T21:41:51+01:00`.
    pub time: String,
    pub kind: SelectorKind,
    /// The profile, or the app's calibration name.
    pub name: String,
    pub mode: Mode,
    /// What triggered it (see [`Source::describe`]).
    pub trigger: String,
    /// Why it failed; absent for a change that was made.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl HistoryEntry {
    /// An entry stamped with the current local time.
    pub fn now(
        kind: SelectorKind,
        name: &str,
        source: &Source,
        error: Option<String>,
    ) -> HistoryEntry {
        HistoryEntry {
            time: local_now(),
            kind,
            name: name.to_owned(),
            mode: source.mode(),
            trigger: source.describe(),
            error,
        }
    }
}

/// The file layout (also what "Export JSON" writes).
#[derive(Debug, Default, Serialize, Deserialize)]
struct HistoryFile {
    /// Newest first.
    #[serde(default)]
    changes: Vec<HistoryEntry>,
}

/// `changes` as the history file / export JSON (newest first).
pub fn to_json(changes: &[HistoryEntry]) -> String {
    let file = HistoryFile {
        changes: changes.to_vec(),
    };
    serde_json::to_string_pretty(&file).expect("history is always serializable")
}

/// Write `changes` to `path` (sibling `.tmp`, then rename).
pub fn save_to(changes: &[HistoryEntry], path: &Path) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, to_json(changes))?;
    fs::rename(&tmp, path)
}

pub struct History {
    changes: VecDeque<HistoryEntry>,
    /// Where it is saved after each change. `None`: memory only (tests).
    path: Option<PathBuf>,
}

impl History {
    /// The saved history; empty if the file is missing or unreadable.
    pub fn load(path: Option<PathBuf>) -> History {
        let mut changes: VecDeque<HistoryEntry> = path
            .as_deref()
            .and_then(|p| fs::read_to_string(p).ok())
            .and_then(|t| {
                serde_json::from_str::<HistoryFile>(t.trim_start_matches('\u{feff}')).ok()
            })
            .map(|f| f.changes.into())
            .unwrap_or_default();
        changes.truncate(MAX_ENTRIES);
        History { changes, path }
    }

    /// Add the newest change, drop the oldest beyond [`MAX_ENTRIES`], and save.
    pub fn push(&mut self, entry: HistoryEntry) {
        self.changes.push_front(entry);
        self.changes.truncate(MAX_ENTRIES);
        if let Some(path) = &self.path
            && let Err(e) = save_to(&self.list(), path)
        {
            tracing::warn!("saving the change history failed: {e}");
        }
    }

    /// Newest first.
    pub fn list(&self) -> Vec<HistoryEntry> {
        self.changes.iter().cloned().collect()
    }
}

/// The current local time as `YYYY-MM-DDTHH:MM:SS±HH:MM`.
pub fn local_now() -> String {
    use windows::Win32::{
        Foundation::{FILETIME, SYSTEMTIME},
        System::{
            SystemInformation::{GetLocalTime, GetSystemTime},
            Time::SystemTimeToFileTime,
        },
    };
    // SAFETY: plain out-parameter calls.
    let (local, utc) = unsafe { (GetLocalTime(), GetSystemTime()) };
    let ticks = |st: &SYSTEMTIME| {
        let mut ft = FILETIME::default();
        // SAFETY: valid in and out pointers.
        let _ = unsafe { SystemTimeToFileTime(st, &mut ft) };
        (i64::from(ft.dwHighDateTime) << 32) | i64::from(ft.dwLowDateTime)
    };
    // 100 ns ticks to minutes, rounded (the two clocks are read a moment apart).
    let offset = ((ticks(&local) - ticks(&utc)) as f64 / 600_000_000.0).round() as i32;
    format_time(
        [local.wYear, local.wMonth, local.wDay],
        [local.wHour, local.wMinute, local.wSecond],
        offset,
    )
}

fn format_time(date: [u16; 3], time: [u16; 3], offset_minutes: i32) -> String {
    let sign = if offset_minutes < 0 { '-' } else { '+' };
    let off = offset_minutes.unsigned_abs();
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}{sign}{:02}:{:02}",
        date[0],
        date[1],
        date[2],
        time[0],
        time[1],
        time[2],
        off / 60,
        off % 60
    )
}

/// `2026-12-01T21:41:51+01:00` → `2026-12-01 21:41:51` for display (other text unchanged).
pub fn display_time(time: &str) -> String {
    match (time.get(..10), time.get(11..19)) {
        (Some(date), Some(clock)) if time.as_bytes().get(10) == Some(&b'T') => {
            format!("{date} {clock}")
        }
        _ => time.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str) -> HistoryEntry {
        HistoryEntry::now(SelectorKind::Profile, name, &Source::Button, None)
    }

    #[test]
    fn times_are_local_with_their_offset() {
        assert_eq!(
            format_time([2026, 12, 1], [9, 5, 7], 60),
            "2026-12-01T09:05:07+01:00"
        );
        assert_eq!(
            format_time([2026, 7, 4], [23, 59, 0], -330),
            "2026-07-04T23:59:00-05:30"
        );
        let now = local_now();
        assert_eq!(now.len(), 25, "{now}");
        assert_eq!(
            display_time("2026-12-01T09:05:07+01:00"),
            "2026-12-01 09:05:07"
        );
        assert_eq!(display_time("garbage"), "garbage");
    }

    #[test]
    fn sources_say_auto_or_manual_and_why() {
        assert_eq!(Source::Button.mode(), Mode::Manual);
        assert_eq!(Source::Window.mode(), Mode::Manual);
        let auto = Source::Auto("iRacing started".into());
        assert!(auto.is_auto());
        let e = HistoryEntry::now(SelectorKind::Calibration, "GT3", &auto, None);
        assert_eq!(
            (e.mode, e.trigger.as_str()),
            (Mode::Auto, "iRacing started")
        );
    }

    #[test]
    fn only_the_last_hundred_are_kept_newest_first_and_saved() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.json");
        let mut h = History::load(Some(path.clone()));
        assert!(h.list().is_empty());
        for i in 0..(MAX_ENTRIES + 5) {
            h.push(entry(&format!("P{i}")));
        }
        let list = h.list();
        assert_eq!(list.len(), MAX_ENTRIES);
        assert_eq!(list[0].name, format!("P{}", MAX_ENTRIES + 4));
        assert_eq!(list[MAX_ENTRIES - 1].name, "P5");

        let again = History::load(Some(path.clone()));
        assert_eq!(again.list(), list);
        let json = fs::read_to_string(&path).unwrap();
        assert!(json.contains("\"mode\": \"manual\""), "{json}");
        assert!(json.contains("\"kind\": \"profile\""), "{json}");
        assert!(
            !json.contains("\"error\""),
            "no error field for a change that was made"
        );
    }

    #[test]
    fn a_missing_or_broken_file_is_an_empty_history() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.json");
        assert!(History::load(Some(path.clone())).list().is_empty());
        fs::write(&path, "{ not json").unwrap();
        assert!(History::load(Some(path)).list().is_empty());
        assert!(History::load(None).list().is_empty());
    }

    #[test]
    fn failures_keep_their_reason() {
        let mut e = entry("GT3");
        e.error = Some("refused".into());
        let json = to_json(&[e]);
        assert!(json.contains("\"error\": \"refused\""), "{json}");
    }
}
