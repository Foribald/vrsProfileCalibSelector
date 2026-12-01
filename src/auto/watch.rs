//! The detect thread. It never wakes on a timer; it sleeps in `MsgWaitForMultipleObjectsEx` and
//! re-checks only when Windows reports something that can change the answer:
//!
//! - **a window takes the foreground** (`SetWinEventHook(EVENT_SYSTEM_FOREGROUND)`, installed
//!   only while a game is tracked): a game that starts shows its window, so the process list is
//!   checked then;
//! - **a tracked game's process ends** (its process handle is in the wait list);
//! - **the controller list changed** (the raw-input thread's plug/unplug messages, see
//!   [`notify_devices_changed`]);
//! - **the settings changed** ([`notify_settings_changed`], from the engine);
//! - **stop** ([`stop`]).
//!
//! With auto profile and auto calibration both off there is no hook, no process handle and no
//! scan: the thread only waits for a settings change or stop. None of this needs admin rights.

use std::{
    cell::Cell,
    sync::{
        Arc, RwLock,
        atomic::{AtomicU32, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use crossbeam_channel::Sender;
use windows::Win32::{
    Foundation::{CloseHandle, HANDLE, HWND, LPARAM, WAIT_OBJECT_0, WAIT_TIMEOUT, WPARAM},
    System::Threading::{
        GetCurrentThreadId, INFINITE, OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
    },
    UI::{
        Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent},
        WindowsAndMessaging::{
            DispatchMessageW, EVENT_SYSTEM_FOREGROUND, MSG, MWMO_INPUTAVAILABLE,
            MsgWaitForMultipleObjectsEx, PM_NOREMOVE, PM_REMOVE, PeekMessageW, PostThreadMessageW,
            QS_ALLINPUT, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WM_APP, WM_QUIT, WM_USER,
        },
    },
};

use super::{Detector, Scope};
use crate::core::{settings::Settings, types::EngineEvent};

/// Thread id of the app's detect thread (0: not running). The raw-input thread and the engine
/// wake it through this.
static REGISTERED: AtomicU32 = AtomicU32::new(0);

const WM_SETTINGS_CHANGED: u32 = WM_APP + 1;
const WM_DEVICES_CHANGED: u32 = WM_APP + 2;

/// `MsgWaitForMultipleObjectsEx` waits on at most 63 handles (64 minus the message queue).
const MAX_WAITS: usize = 63;

/// Only used while a running game has no process handle to wait on (detected through the
/// iRacing shared memory only, or the process could not be opened): re-check this often.
const FALLBACK_RECHECK: Duration = Duration::from_secs(5);

thread_local! {
    /// Set by the WinEvent callback (it runs inside `PeekMessageW` on the detect thread).
    static FOREGROUND_CHANGED: Cell<bool> = const { Cell::new(false) };
}

/// A running detect thread.
pub struct DetectThread {
    /// The app reaches its registered thread through the free functions below; per-thread
    /// wake-ups are used by tests (several detect threads at once).
    #[cfg_attr(not(test), allow(dead_code))]
    thread_id: u32,
    handle: JoinHandle<()>,
}

#[cfg_attr(not(test), allow(dead_code))]
impl DetectThread {
    /// Re-read the settings and re-check games and wheels.
    pub fn settings_changed(&self) {
        post(self.thread_id, WM_SETTINGS_CHANGED);
    }

    /// Re-check the wheels (the controller list changed).
    pub fn devices_changed(&self) {
        post(self.thread_id, WM_DEVICES_CHANGED);
    }

    /// Ask the thread to exit; join [`into_handle`](Self::into_handle) afterwards.
    pub fn stop(&self) {
        post(self.thread_id, WM_QUIT);
    }

    pub fn into_handle(self) -> JoinHandle<()> {
        self.handle
    }
}

/// Start the detect thread. With `register`, [`notify_settings_changed`],
/// [`notify_devices_changed`] and [`stop`] reach it (the app's one detect thread).
pub fn start(
    events: Sender<EngineEvent>,
    settings: Arc<RwLock<Settings>>,
    detector: Detector,
    register: bool,
) -> DetectThread {
    let (ready_tx, ready_rx) = crossbeam_channel::bounded(1);
    let handle = thread::Builder::new()
        .name("detect".into())
        .spawn(move || {
            // Create this thread's message queue before anyone posts to it.
            let mut msg = MSG::default();
            // SAFETY: `msg` is a valid out pointer; PM_NOREMOVE only peeks.
            let _ = unsafe { PeekMessageW(&mut msg, None, WM_USER, WM_USER, PM_NOREMOVE) };
            // SAFETY: no preconditions.
            let id = unsafe { GetCurrentThreadId() };
            if register {
                REGISTERED.store(id, Ordering::SeqCst);
            }
            let _ = ready_tx.send(id);
            run(&events, &settings, detector);
            if register {
                let _ = REGISTERED.compare_exchange(id, 0, Ordering::SeqCst, Ordering::SeqCst);
            }
            tracing::debug!("detect thread exiting");
        })
        .expect("spawn detect thread");
    let thread_id = ready_rx.recv().unwrap_or(0);
    DetectThread { thread_id, handle }
}

/// The settings changed: the app's detect thread re-reads them (no-op when it is not running).
pub fn notify_settings_changed() {
    post(REGISTERED.load(Ordering::SeqCst), WM_SETTINGS_CHANGED);
}

/// The controller list changed: the app's detect thread re-checks the wheels.
pub fn notify_devices_changed() {
    post(REGISTERED.load(Ordering::SeqCst), WM_DEVICES_CHANGED);
}

/// Ask the app's detect thread to exit.
pub fn stop() {
    post(REGISTERED.load(Ordering::SeqCst), WM_QUIT);
}

fn post(thread_id: u32, msg: u32) {
    if thread_id != 0 {
        // SAFETY: posting a plain message without pointers; a stale id only returns an error.
        let _ = unsafe { PostThreadMessageW(thread_id, msg, WPARAM(0), LPARAM(0)) };
    }
}

fn run(events: &Sender<EngineEvent>, settings: &Arc<RwLock<Settings>>, mut detector: Detector) {
    let mut hook: Option<ForegroundHook> = None;
    let mut waits = ProcessWaits::default();
    let mut scope = Scope::ALL; // startup: games already running, wheels already plugged in
    loop {
        let snapshot = settings
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        // The foreground hook exists only while a game needs watching.
        let games_on = detector.games_wanted(&snapshot);
        if games_on != hook.is_some() {
            hook = if games_on {
                ForegroundHook::install()
            } else {
                None
            };
            if games_on {
                tracing::info!("watching for games (when a window takes the foreground)");
            } else {
                tracing::info!("not watching for games (auto profile off or no rule)");
            }
        }
        if scope.any() {
            for event in detector.poll(&snapshot, scope) {
                tracing::debug!(?event, "detected");
                if events.send(EngineEvent::Detect(event)).is_err() {
                    return;
                }
            }
        }
        waits.sync(detector.game_pids());

        let timeout = if waits.unwaitable || detector.signal_only() {
            FALLBACK_RECHECK.as_millis() as u32
        } else {
            INFINITE
        };
        let handles = waits.handles();
        // SAFETY: `handles` are open process handles owned by `waits` for the whole call.
        let woke = unsafe {
            MsgWaitForMultipleObjectsEx(
                (!handles.is_empty()).then_some(handles.as_slice()),
                timeout,
                QS_ALLINPUT,
                MWMO_INPUTAVAILABLE,
            )
        };
        scope = Scope::default();
        let n = handles.len() as u32;
        let index = woke.0.wrapping_sub(WAIT_OBJECT_0.0);
        if index < n {
            // A game process ended.
            waits.remove(index as usize);
            scope.games = true;
        } else if index == n {
            let mut msg = MSG::default();
            // SAFETY: standard message pump; `msg` is a valid out pointer. WinEvent callbacks run
            // inside PeekMessageW.
            while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
                match msg.message {
                    WM_QUIT => return,
                    WM_SETTINGS_CHANGED => scope = Scope::ALL,
                    WM_DEVICES_CHANGED => scope.wheels = true,
                    // SAFETY: `msg` was filled by PeekMessageW.
                    _ => unsafe {
                        DispatchMessageW(&msg);
                    },
                }
            }
            if FOREGROUND_CHANGED.replace(false) {
                scope.games = true;
            }
        } else if woke == WAIT_TIMEOUT {
            scope.games = true;
        } else {
            // WAIT_FAILED (e.g. a handle went bad): start the wait list over, without spinning.
            tracing::warn!("detect thread: wait failed; re-checking in a moment");
            waits = ProcessWaits::default();
            thread::sleep(Duration::from_secs(1));
            scope.games = true;
        }
    }
}

/// Process handles of running tracked games, waited on for their exit.
#[derive(Default)]
struct ProcessWaits {
    procs: Vec<(u32, HANDLE)>,
    /// A running game process could not be waited on (open failed, too many): fall back to
    /// re-checking every few seconds while it runs.
    unwaitable: bool,
}

impl ProcessWaits {
    /// Wait on exactly `pids`: open new ones, close the rest.
    fn sync(&mut self, pids: &[u32]) {
        self.procs.retain(|(pid, handle)| {
            let keep = pids.contains(pid);
            if !keep {
                close(*handle);
            }
            keep
        });
        self.unwaitable = false;
        for &pid in pids {
            if self.procs.iter().any(|(p, _)| *p == pid) {
                continue;
            }
            if self.procs.len() >= MAX_WAITS {
                self.unwaitable = true;
                break;
            }
            // SAFETY: plain OpenProcess; the handle is closed by `remove`, `sync` or Drop.
            match unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) } {
                // Already ended (seen in the snapshot just before it exited): re-check soon.
                // SAFETY: valid handle, zero timeout.
                Ok(handle) if unsafe { WaitForSingleObject(handle, 0) } == WAIT_OBJECT_0 => {
                    close(handle);
                    self.unwaitable = true;
                }
                Ok(handle) => self.procs.push((pid, handle)),
                Err(e) => {
                    tracing::debug!(pid, "cannot wait for the game process: {e}");
                    self.unwaitable = true;
                }
            }
        }
    }

    fn remove(&mut self, index: usize) {
        if index < self.procs.len() {
            let (_, handle) = self.procs.remove(index);
            close(handle);
        }
    }

    fn handles(&self) -> Vec<HANDLE> {
        self.procs.iter().map(|(_, h)| *h).collect()
    }
}

impl Drop for ProcessWaits {
    fn drop(&mut self) {
        for (_, handle) in self.procs.drain(..) {
            close(handle);
        }
    }
}

fn close(handle: HANDLE) {
    // SAFETY: a handle we opened and close exactly once.
    let _ = unsafe { CloseHandle(handle) };
}

/// `EVENT_SYSTEM_FOREGROUND` hook on the detect thread; dropping it unhooks.
struct ForegroundHook(HWINEVENTHOOK);

impl ForegroundHook {
    fn install() -> Option<Self> {
        // SAFETY: out-of-context hook with a valid callback; events are delivered to this
        // thread's message loop. Our own windows are skipped.
        let hook = unsafe {
            SetWinEventHook(
                EVENT_SYSTEM_FOREGROUND,
                EVENT_SYSTEM_FOREGROUND,
                None,
                Some(on_foreground),
                0,
                0,
                WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            )
        };
        if hook.is_invalid() {
            tracing::warn!("SetWinEventHook failed; games are detected only at other events");
            None
        } else {
            Some(Self(hook))
        }
    }
}

impl Drop for ForegroundHook {
    fn drop(&mut self) {
        // SAFETY: a hook we installed on this thread.
        let _ = unsafe { UnhookWinEvent(self.0) };
    }
}

unsafe extern "system" fn on_foreground(
    _hook: HWINEVENTHOOK,
    _event: u32,
    _hwnd: HWND,
    _id_object: i32,
    _id_child: i32,
    _thread: u32,
    _time: u32,
) {
    FOREGROUND_CHANGED.set(true);
}

#[cfg(test)]
mod tests {
    use std::{
        process::{Child, Command},
        sync::Mutex,
        time::Instant,
    };

    use super::*;
    use crate::{
        auto::games::Process,
        core::{
            settings::{CalibrationRule, ProfileRule},
            types::{DetectEvent, DeviceSignature},
        },
    };

    const WAIT: Duration = Duration::from_secs(10);

    fn lmu_rule(s: &mut Settings) {
        s.auto_profile.enabled = true;
        s.auto_profile.rules.push(ProfileRule {
            enabled: true,
            game_id: "lmu".into(),
            profile: "P".into(),
        });
    }

    fn next(rx: &crossbeam_channel::Receiver<EngineEvent>) -> DetectEvent {
        match rx.recv_timeout(WAIT).expect("an event") {
            EngineEvent::Detect(e) => e,
            other => panic!("unexpected {other:?}"),
        }
    }

    fn find_same<'a>(
        wanted: &DeviceSignature,
        connected: &'a [DeviceSignature],
    ) -> Option<(&'a DeviceSignature, bool)> {
        connected.iter().find(|c| *c == wanted).map(|c| (c, false))
    }

    /// A short-lived real process standing in for the game (exits after about a second).
    fn fake_game() -> Child {
        Command::new("ping")
            .args(["-n", "2", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .spawn()
            .expect("spawn ping")
    }

    #[test]
    fn a_game_stop_is_seen_when_its_process_ends_without_any_timer() {
        let mut s = Settings::default();
        lmu_rule(&mut s);
        let child = Arc::new(Mutex::new(fake_game()));
        let pid = child.lock().unwrap().id();
        let source = {
            let child = child.clone();
            move || {
                let alive = child.lock().unwrap().try_wait().unwrap().is_none();
                Some(if alive {
                    vec![Process {
                        name: "le mans ultimate.exe".into(),
                        pid,
                    }]
                } else {
                    Vec::new()
                })
            }
        };
        let detector = Detector::new(Box::new(source), |_| false, None, find_same, false);
        let (tx, rx) = crossbeam_channel::unbounded();
        let t = start(tx, Arc::new(RwLock::new(s)), detector, false);
        assert_eq!(
            next(&rx),
            DetectEvent::GameStarted {
                game_id: "lmu".into()
            }
        );
        let started = Instant::now();
        assert_eq!(
            next(&rx),
            DetectEvent::GameStopped {
                game_id: "lmu".into()
            }
        );
        assert!(
            started.elapsed() < Duration::from_secs(4),
            "woken by the process exit"
        );
        t.stop();
        t.into_handle().join().unwrap();
    }

    #[test]
    fn settings_and_device_changes_wake_it_and_nothing_runs_while_off() {
        let snapshots = Arc::new(AtomicU32::new(0));
        let wheel = DeviceSignature::new(0x1FC9, 0x8253);
        let plugged = Arc::new(Mutex::new(Vec::<DeviceSignature>::new()));
        let detector = {
            let snapshots = snapshots.clone();
            let plugged = plugged.clone();
            Detector::new(
                Box::new(move || {
                    snapshots.fetch_add(1, Ordering::SeqCst);
                    Some(vec![Process {
                        name: "le mans ultimate.exe".into(),
                        pid: u32::MAX, // cannot be opened: exercises the fallback path
                    }])
                }),
                |_| false,
                Some(Box::new(move || plugged.lock().unwrap().clone())),
                find_same,
                false,
            )
        };
        let settings = Arc::new(RwLock::new(Settings::default())); // everything off
        let (tx, rx) = crossbeam_channel::unbounded();
        let t = start(tx, settings.clone(), detector, false);

        // Off: a device change wakes it, but nothing is scanned and nothing reported.
        *plugged.lock().unwrap() = vec![wheel.clone()];
        t.devices_changed();
        thread::sleep(Duration::from_millis(200));
        assert!(rx.try_recv().is_err());
        assert_eq!(
            snapshots.load(Ordering::SeqCst),
            0,
            "no process snapshot while off"
        );

        // Auto calibration on for that wheel: the settings change reports it at once.
        {
            let mut s = settings.write().unwrap();
            s.auto_calibration.enabled = true;
            s.auto_calibration.rules.push(CalibrationRule {
                enabled: true,
                wheel: wheel.clone(),
                calibration: "C".into(),
            });
        }
        t.settings_changed();
        assert_eq!(next(&rx), DetectEvent::WheelConnected(wheel.clone()));

        // Unplugged: the device change reports it.
        plugged.lock().unwrap().clear();
        t.devices_changed();
        assert_eq!(next(&rx), DetectEvent::WheelDisconnected(wheel));
        assert_eq!(snapshots.load(Ordering::SeqCst), 0, "still no game tracked");

        // A game rule: the settings change finds the running game.
        lmu_rule(&mut settings.write().unwrap());
        t.settings_changed();
        assert_eq!(
            next(&rx),
            DetectEvent::GameStarted {
                game_id: "lmu".into()
            }
        );

        let asked = Instant::now();
        t.stop();
        t.into_handle().join().unwrap();
        assert!(asked.elapsed() < Duration::from_secs(1), "stops at once");
    }

    #[test]
    fn the_foreground_hook_installs_and_uninstalls() {
        let hook = ForegroundHook::install().expect("SetWinEventHook works without admin rights");
        drop(hook);
    }

    #[test]
    fn exits_when_the_event_channel_is_closed() {
        let mut s = Settings::default();
        lmu_rule(&mut s);
        let detector = Detector::new(
            Box::new(|| {
                Some(vec![Process {
                    name: "le mans ultimate.exe".into(),
                    pid: u32::MAX,
                }])
            }),
            |_| false,
            None,
            find_same,
            false,
        );
        let (tx, rx) = crossbeam_channel::unbounded();
        drop(rx);
        // The startup check finds the game; sending it fails, which ends the thread.
        let t = start(tx, Arc::new(RwLock::new(s)), detector, false);
        t.into_handle().join().unwrap();
    }
}
