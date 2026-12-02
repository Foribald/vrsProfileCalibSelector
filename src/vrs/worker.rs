//! The VRS worker thread (PLAN §4.3, A4). **Owner: Agent A.**
//!
//! Owns the backend (created inside the thread), answers [`VrsCmd`]s and reports with
//! [`VrsReply`]s. Backend errors never panic it.
//!
//! Reconnecting is event-driven: after startup or a lost connection it retries a few times with
//! back-off ([`WorkerTiming::retry_delays`], covers USB not being ready at logon), then sleeps
//! until a command arrives. `Reconnect` (a controller was plugged in, the Config Tool path
//! changed) and `Refresh` (the window's Refresh button) start a new round with an immediate try.

use std::{
    thread,
    time::{Duration, Instant},
};

use crossbeam_channel::{Receiver, RecvTimeoutError, Sender};

use super::{VrsError, WheelbaseBackend};
use crate::core::types::{VrsCmd, VrsReply};

/// Worker timings; injectable so tests do not wait for seconds.
#[derive(Debug, Clone)]
pub struct WorkerTiming {
    /// Delays between the connect attempts of one round (the first attempt is immediate, except
    /// after a lost connection). After the last one the worker waits for a command.
    pub retry_delays: Vec<Duration>,
}

impl Default for WorkerTiming {
    fn default() -> Self {
        Self {
            retry_delays: [2, 5, 15, 30].map(Duration::from_secs).to_vec(),
        }
    }
}

pub fn spawn<F>(
    make_backend: F,
    commands: Receiver<VrsCmd>,
    replies: Sender<VrsReply>,
    timing: WorkerTiming,
) -> thread::JoinHandle<()>
where
    F: FnOnce() -> Box<dyn WheelbaseBackend> + Send + 'static,
{
    thread::Builder::new()
        .name("vrs-worker".into())
        .spawn(move || {
            Worker {
                backend: make_backend(),
                replies,
                timing,
                connected: false,
                reported: None,
                next_retry: Some(Instant::now()),
                retry_step: 0,
                last_connect_error: None,
                sdk_problem: None,
            }
            .run(&commands);
        })
        .expect("spawning the VRS worker thread")
}

struct Worker {
    backend: Box<dyn WheelbaseBackend>,
    replies: Sender<VrsReply>,
    timing: WorkerTiming,
    /// The worker's view of the connection (the backend may not notice an unplug by itself).
    connected: bool,
    /// Last `Connection` value sent, to report changes only.
    reported: Option<bool>,
    /// Next connect attempt while disconnected (`None`: wait for a command).
    next_retry: Option<Instant>,
    /// How many delays of the current round are used up.
    retry_step: usize,
    /// Last connect error logged, so retries do not repeat it.
    last_connect_error: Option<String>,
    /// Last `SdkProblem` sent (`None`: none reported, or it was cleared).
    sdk_problem: Option<String>,
}

enum Flow {
    Continue,
    Stop,
}

impl Worker {
    fn run(mut self, commands: &Receiver<VrsCmd>) {
        loop {
            let retry_due = self.next_retry.is_some_and(|t| Instant::now() >= t);
            if !self.connected && retry_due && !self.try_connect() {
                return;
            }
            // Sleep until a command arrives (`Shutdown` is a command too), or until the next
            // connect attempt of the current round. Nothing else wakes the worker.
            let retry_at = if self.connected {
                None
            } else {
                self.next_retry
            };
            let cmd = match retry_at {
                None => match commands.recv() {
                    Ok(cmd) => cmd,
                    Err(_) => return,
                },
                Some(t) => match commands.recv_timeout(t.saturating_duration_since(Instant::now()))
                {
                    Ok(cmd) => cmd,
                    Err(RecvTimeoutError::Timeout) => continue,
                    Err(RecvTimeoutError::Disconnected) => return,
                },
            };
            if let Flow::Stop = self.handle(cmd) {
                return;
            }
        }
    }

    /// `false` = the reply channel is gone, so the worker should stop.
    fn send(&self, reply: VrsReply) -> bool {
        self.replies.send(reply).is_ok()
    }

    fn report_connection(&mut self, connected: bool) -> bool {
        if self.reported == Some(connected) {
            return true;
        }
        self.reported = Some(connected);
        self.send(VrsReply::Connection { connected })
    }

    /// Connect now. On success, send the connection state and both lists. Returns `false` only
    /// when the reply channel is closed.
    fn try_connect(&mut self) -> bool {
        let result = self.backend.connect();
        let problem = match &result {
            Err(VrsError::SdkUnavailable(why)) => Some(why.clone()),
            _ => None,
        };
        if problem != self.sdk_problem {
            self.sdk_problem = problem.clone();
            if !self.send(VrsReply::SdkProblem(problem)) {
                return false;
            }
        }
        match result {
            Ok(()) => {
                tracing::info!("VRS wheel base connected");
                self.connected = true;
                self.last_connect_error = None;
                // Always announce a (re)connection, even if the last report was `true`.
                self.reported = None;
                self.report_connection(true) && self.send_lists()
            }
            Err(e) => {
                let msg = e.to_string();
                if self.last_connect_error.as_deref() != Some(msg.as_str()) {
                    tracing::warn!("VRS connect failed: {msg}");
                    self.last_connect_error = Some(msg);
                } else {
                    tracing::debug!("VRS connect failed: {msg}");
                }
                self.connected = false;
                self.schedule_next_retry();
                self.report_connection(false)
            }
        }
    }

    /// Next attempt of the current round, or none once its delays are used up.
    fn schedule_next_retry(&mut self) {
        match self.timing.retry_delays.get(self.retry_step) {
            Some(delay) => {
                self.next_retry = Some(Instant::now() + *delay);
                self.retry_step += 1;
            }
            None => {
                if self.next_retry.is_some() {
                    tracing::info!(
                        "VRS wheel base not available; waiting until a controller is plugged in \
                         or Refresh is clicked"
                    );
                }
                self.next_retry = None;
            }
        }
    }

    /// A new round of attempts starting with one right now (plug-in, Refresh, path change).
    fn reconnect_now(&mut self) -> bool {
        self.retry_step = 0;
        self.try_connect()
    }

    fn send_lists(&mut self) -> bool {
        self.send_profiles() && self.send_calibration_profiles()
    }

    fn send_profiles(&mut self) -> bool {
        let res = self.backend.list_profiles();
        self.send_list(res, VrsReply::Profiles)
    }

    fn send_calibration_profiles(&mut self) -> bool {
        let res = self.backend.list_calibration_profiles();
        self.send_list(res, VrsReply::CalibrationProfiles)
    }

    fn send_list(
        &mut self,
        res: Result<crate::core::types::ProfileList, VrsError>,
        wrap: fn(Result<crate::core::types::ProfileList, String>) -> VrsReply,
    ) -> bool {
        let (res, lost) = Self::text(res);
        let sent = self.send(wrap(res));
        if lost {
            self.lost_connection();
        }
        sent
    }

    /// A command found the wheel base gone: report it and go back to retrying.
    fn lost_connection(&mut self) {
        if self.connected {
            tracing::warn!("VRS wheel base disconnected");
        }
        self.connected = false;
        // A new round, starting after the first delay (an immediate try would fail anyway).
        self.retry_step = 0;
        self.schedule_next_retry();
        self.report_connection(false);
    }

    /// Error to reply text; the flag says the error was `NotConnected`.
    fn text<T>(res: Result<T, VrsError>) -> (Result<T, String>, bool) {
        let lost = matches!(res, Err(VrsError::NotConnected));
        (res.map_err(|e| e.to_string()), lost)
    }

    fn handle(&mut self, cmd: VrsCmd) -> Flow {
        let alive = match cmd {
            VrsCmd::Shutdown => return Flow::Stop,
            VrsCmd::Refresh => self.refresh(),
            VrsCmd::Reconnect => self.connected || self.reconnect_now(),
            // Reading the profiles fails with `NotConnected` once the wheel base is gone, which
            // reports it offline (see `send_list`). While offline there is nothing to check.
            VrsCmd::CheckConnection => !self.connected || self.send_profiles(),
            VrsCmd::ApplyProfile(name) => {
                let (result, lost) = Self::text(self.backend.apply_profile(&name));
                let sent = self.send(VrsReply::ProfileApplied { name, result });
                if lost {
                    self.lost_connection();
                }
                sent && self.refresh_after_change(true)
            }
            VrsCmd::ApplyCalibration {
                name,
                calibration_profile,
            } => {
                let (result, lost) =
                    Self::text(self.backend.apply_calibration_profile(&calibration_profile));
                let sent = self.send(VrsReply::CalibrationApplied { name, result });
                if lost {
                    self.lost_connection();
                }
                sent && self.refresh_after_change(false)
            }
        };
        if alive { Flow::Continue } else { Flow::Stop }
    }

    /// `Refresh`: reconnect if needed, then resend everything.
    fn refresh(&mut self) -> bool {
        if !self.connected {
            return self.reconnect_now();
        }
        self.reported = None;
        self.report_connection(true) && self.send_lists()
    }

    /// After an apply: resend the affected list (only while still connected).
    fn refresh_after_change(&mut self, profiles: bool) -> bool {
        if !self.connected {
            return true;
        }
        if profiles {
            self.send_profiles()
        } else {
            self.send_calibration_profiles()
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, Ordering},
    };

    use crossbeam_channel::{bounded, unbounded};

    use super::*;
    use crate::{core::types::ProfileList, vrs::mock::MockBackend};

    const WAIT: Duration = Duration::from_secs(3);

    /// MockBackend plus switches the test flips from outside.
    struct TestBackend {
        inner: MockBackend,
        /// While true, `connect` fails and every operation returns `NotConnected`.
        unplugged: Arc<AtomicBool>,
        connects: Arc<AtomicU32>,
    }

    #[derive(Clone)]
    struct Handles {
        unplugged: Arc<AtomicBool>,
        connects: Arc<AtomicU32>,
    }

    fn test_backend(start_unplugged: bool) -> (TestBackend, Handles) {
        let h = Handles {
            unplugged: Arc::new(AtomicBool::new(start_unplugged)),
            connects: Arc::new(AtomicU32::new(0)),
        };
        (
            TestBackend {
                inner: MockBackend::default(),
                unplugged: h.unplugged.clone(),
                connects: h.connects.clone(),
            },
            h,
        )
    }

    impl TestBackend {
        fn gate(&self) -> Result<(), VrsError> {
            if self.unplugged.load(Ordering::SeqCst) {
                Err(VrsError::NotConnected)
            } else {
                Ok(())
            }
        }
    }

    impl WheelbaseBackend for TestBackend {
        fn connect(&mut self) -> Result<(), VrsError> {
            self.connects.fetch_add(1, Ordering::SeqCst);
            self.gate()?;
            self.inner.connect()
        }
        fn is_connected(&self) -> bool {
            self.inner.is_connected()
        }
        fn list_profiles(&mut self) -> Result<ProfileList, VrsError> {
            self.gate()?;
            self.inner.list_profiles()
        }
        fn apply_profile(&mut self, name: &str) -> Result<bool, VrsError> {
            self.gate()?;
            self.inner.apply_profile(name)
        }
        fn list_calibration_profiles(&mut self) -> Result<ProfileList, VrsError> {
            self.gate()?;
            self.inner.list_calibration_profiles()
        }
        fn apply_calibration_profile(&mut self, name: &str) -> Result<bool, VrsError> {
            self.gate()?;
            self.inner.apply_calibration_profile(name)
        }
    }

    struct Rig {
        cmds: Sender<VrsCmd>,
        replies: Receiver<VrsReply>,
        handle: thread::JoinHandle<()>,
    }

    /// Plenty of short retries, so tests that unplug and replug see the worker reconnect.
    fn timing() -> WorkerTiming {
        WorkerTiming {
            retry_delays: vec![Duration::from_millis(30); 200],
        }
    }

    fn start(backend: impl WheelbaseBackend + 'static) -> Rig {
        let (cmds, cmd_rx) = unbounded();
        let (reply_tx, replies) = unbounded();
        let handle = spawn(
            move || Box::new(backend) as Box<dyn WheelbaseBackend>,
            cmd_rx,
            reply_tx,
            timing(),
        );
        Rig {
            cmds,
            replies,
            handle,
        }
    }

    impl Rig {
        fn next(&self) -> VrsReply {
            self.replies.recv_timeout(WAIT).expect("a reply")
        }

        fn expect_connection(&self, want: bool) {
            match self.next() {
                VrsReply::Connection { connected } => assert_eq!(connected, want),
                other => panic!("expected Connection({want}), got {other:?}"),
            }
        }

        fn expect_lists(&self) -> (ProfileList, ProfileList) {
            let p = match self.next() {
                VrsReply::Profiles(Ok(p)) => p,
                other => panic!("expected Profiles, got {other:?}"),
            };
            let c = match self.next() {
                VrsReply::CalibrationProfiles(Ok(c)) => c,
                other => panic!("expected CalibrationProfiles, got {other:?}"),
            };
            (p, c)
        }

        fn shutdown(self) {
            self.cmds.send(VrsCmd::Shutdown).unwrap();
            self.handle.join().unwrap();
        }
    }

    #[test]
    fn connects_and_sends_connection_and_both_lists() {
        let (b, _) = test_backend(false);
        let rig = start(b);
        rig.expect_connection(true);
        let (p, c) = rig.expect_lists();
        assert_eq!(p.names.len(), 6);
        assert_eq!(c.names.len(), 3);
        rig.shutdown();
    }

    #[test]
    fn retries_until_the_wheel_base_shows_up() {
        let (b, h) = test_backend(true);
        let rig = start(b);
        rig.expect_connection(false);
        // Still absent: retried, but no repeated "false" report.
        let deadline = Instant::now() + WAIT;
        while h.connects.load(Ordering::SeqCst) < 3 {
            assert!(Instant::now() < deadline, "no retries");
            thread::sleep(Duration::from_millis(5));
        }
        assert!(rig.replies.try_recv().is_err(), "no duplicate reports");
        h.unplugged.store(false, Ordering::SeqCst);
        rig.expect_connection(true);
        rig.expect_lists();
        rig.shutdown();
    }

    #[test]
    fn refresh_resends_everything() {
        let (b, _) = test_backend(false);
        let rig = start(b);
        rig.expect_connection(true);
        rig.expect_lists();
        rig.cmds.send(VrsCmd::Refresh).unwrap();
        rig.expect_connection(true);
        rig.expect_lists();
        rig.shutdown();
    }

    #[test]
    fn apply_profile_replies_then_refreshes_profiles() {
        let (b, _) = test_backend(false);
        let rig = start(b);
        rig.expect_connection(true);
        rig.expect_lists();
        rig.cmds.send(VrsCmd::ApplyProfile("Rally".into())).unwrap();
        match rig.next() {
            VrsReply::ProfileApplied { name, result } => {
                assert_eq!(name, "Rally");
                assert_eq!(result, Ok(true));
            }
            other => panic!("{other:?}"),
        }
        match rig.next() {
            VrsReply::Profiles(Ok(p)) => assert_eq!(p.current_name(), Some("Rally")),
            other => panic!("{other:?}"),
        }
        rig.shutdown();
    }

    #[test]
    fn apply_unknown_profile_reports_the_error_and_stays_connected() {
        let (b, _) = test_backend(false);
        let rig = start(b);
        rig.expect_connection(true);
        rig.expect_lists();
        rig.cmds.send(VrsCmd::ApplyProfile("Nope".into())).unwrap();
        match rig.next() {
            VrsReply::ProfileApplied { name, result } => {
                assert_eq!(name, "Nope");
                assert!(result.unwrap_err().contains("not found"));
            }
            other => panic!("{other:?}"),
        }
        assert!(matches!(rig.next(), VrsReply::Profiles(Ok(_))));
        rig.shutdown();
    }

    #[test]
    fn apply_calibration_replies_then_refreshes_calibration_profiles() {
        let (b, _) = test_backend(false);
        let rig = start(b);
        rig.expect_connection(true);
        rig.expect_lists();
        rig.cmds
            .send(VrsCmd::ApplyCalibration {
                name: "GT".into(),
                calibration_profile: "GT rim".into(),
            })
            .unwrap();
        match rig.next() {
            VrsReply::CalibrationApplied { name, result } => {
                assert_eq!(name, "GT");
                assert_eq!(result, Ok(true));
            }
            other => panic!("{other:?}"),
        }
        match rig.next() {
            VrsReply::CalibrationProfiles(Ok(c)) => assert_eq!(c.current_name(), Some("GT rim")),
            other => panic!("{other:?}"),
        }
        rig.shutdown();
    }

    #[test]
    fn apply_calibration_failure_is_reported() {
        let (b, _) = test_backend(false);
        let rig = start(b);
        rig.expect_connection(true);
        rig.expect_lists();
        rig.cmds
            .send(VrsCmd::ApplyCalibration {
                name: "Bad".into(),
                calibration_profile: "Nope".into(),
            })
            .unwrap();
        match rig.next() {
            VrsReply::CalibrationApplied { result, .. } => {
                assert!(result.unwrap_err().contains("calibration profile 'Nope'"));
            }
            other => panic!("{other:?}"),
        }
        assert!(matches!(rig.next(), VrsReply::CalibrationProfiles(Ok(_))));
        rig.shutdown();
    }

    #[test]
    fn disconnect_during_a_command_then_reconnect() {
        let (b, h) = test_backend(false);
        let rig = start(b);
        rig.expect_connection(true);
        rig.expect_lists();

        h.unplugged.store(true, Ordering::SeqCst);
        rig.cmds.send(VrsCmd::ApplyProfile("Rally".into())).unwrap();
        match rig.next() {
            VrsReply::ProfileApplied { result, .. } => assert!(result.is_err()),
            other => panic!("{other:?}"),
        }
        rig.expect_connection(false);

        h.unplugged.store(false, Ordering::SeqCst);
        rig.expect_connection(true);
        rig.expect_lists();
        rig.cmds.send(VrsCmd::ApplyProfile("Rally".into())).unwrap();
        assert!(matches!(
            rig.next(),
            VrsReply::ProfileApplied {
                result: Ok(true),
                ..
            }
        ));
        rig.shutdown();
    }

    #[test]
    fn refresh_while_disconnected_tries_again_immediately() {
        let (b, h) = test_backend(true);
        let rig = start(b);
        rig.expect_connection(false);
        h.unplugged.store(false, Ordering::SeqCst);
        rig.cmds.send(VrsCmd::Refresh).unwrap();
        rig.expect_connection(true);
        rig.expect_lists();
        rig.shutdown();
    }

    #[test]
    fn a_failing_list_is_reported_as_an_error_reply() {
        // fail_every does not affect lists, so use a backend whose list fails once connected.
        struct FailingLists(MockBackend);
        impl WheelbaseBackend for FailingLists {
            fn connect(&mut self) -> Result<(), VrsError> {
                self.0.connect()
            }
            fn is_connected(&self) -> bool {
                self.0.is_connected()
            }
            fn list_profiles(&mut self) -> Result<ProfileList, VrsError> {
                Err(VrsError::Sdk("LoadSettingsSync failed".into()))
            }
            fn apply_profile(&mut self, n: &str) -> Result<bool, VrsError> {
                self.0.apply_profile(n)
            }
            fn list_calibration_profiles(&mut self) -> Result<ProfileList, VrsError> {
                self.0.list_calibration_profiles()
            }
            fn apply_calibration_profile(&mut self, n: &str) -> Result<bool, VrsError> {
                self.0.apply_calibration_profile(n)
            }
        }
        let rig = start(FailingLists(MockBackend::default()));
        rig.expect_connection(true);
        match rig.next() {
            VrsReply::Profiles(Err(e)) => assert!(e.contains("LoadSettingsSync")),
            other => panic!("{other:?}"),
        }
        // The worker keeps going and still serves the calibration list.
        assert!(matches!(rig.next(), VrsReply::CalibrationProfiles(Ok(_))));
        rig.shutdown();
    }

    #[test]
    fn mock_fail_every_surfaces_as_failed_apply() {
        let mut m = MockBackend::default();
        m.fail_every = Some(1);
        let rig = start(m);
        rig.expect_connection(true);
        rig.expect_lists();
        rig.cmds.send(VrsCmd::ApplyProfile("Rally".into())).unwrap();
        match rig.next() {
            VrsReply::ProfileApplied { result, .. } => {
                assert!(result.unwrap_err().contains("simulated failure"));
            }
            other => panic!("{other:?}"),
        }
        rig.shutdown();
    }

    #[test]
    fn closed_command_channel_ends_the_thread() {
        let (b, _) = test_backend(false);
        let rig = start(b);
        rig.expect_connection(true);
        rig.expect_lists();
        drop(rig.cmds);
        rig.handle.join().unwrap();
    }

    #[test]
    fn closed_command_channel_ends_the_thread_while_disconnected() {
        let (b, _) = test_backend(true);
        let rig = start(b);
        rig.expect_connection(false);
        drop(rig.cmds);
        rig.handle.join().unwrap();
    }

    #[test]
    fn closed_reply_channel_ends_the_thread() {
        let (b, _) = test_backend(false);
        let rig = start(b);
        drop(rig.replies);
        // The first send fails, so the worker stops by itself.
        rig.handle.join().unwrap();
    }

    #[test]
    fn backend_is_created_inside_the_worker_thread() {
        let main_thread = thread::current().id();
        let (cmds, cmd_rx) = unbounded();
        let (reply_tx, _replies) = unbounded();
        let (id_tx, id_rx) = bounded(1);
        let handle = spawn(
            move || {
                id_tx.send(thread::current().id()).unwrap();
                Box::new(MockBackend::default()) as Box<dyn WheelbaseBackend>
            },
            cmd_rx,
            reply_tx,
            timing(),
        );
        assert_ne!(id_rx.recv_timeout(WAIT).unwrap(), main_thread);
        cmds.send(VrsCmd::Shutdown).unwrap();
        handle.join().unwrap();
    }

    fn start_with(backend: impl WheelbaseBackend + 'static, timing: WorkerTiming) -> Rig {
        let (cmds, cmd_rx) = unbounded();
        let (reply_tx, replies) = unbounded();
        let handle = spawn(
            move || Box::new(backend) as Box<dyn WheelbaseBackend>,
            cmd_rx,
            reply_tx,
            timing,
        );
        Rig {
            cmds,
            replies,
            handle,
        }
    }

    #[test]
    fn retries_stop_after_the_round_and_a_reconnect_starts_a_new_one() {
        let (b, h) = test_backend(true);
        let rig = start_with(
            b,
            WorkerTiming {
                retry_delays: vec![Duration::from_millis(20); 3],
            },
        );
        rig.expect_connection(false);
        // Immediate try + 3 retries, then the worker waits.
        thread::sleep(Duration::from_millis(400));
        assert_eq!(h.connects.load(Ordering::SeqCst), 4);
        thread::sleep(Duration::from_millis(200));
        assert_eq!(
            h.connects.load(Ordering::SeqCst),
            4,
            "no more attempts: sleeping"
        );

        // The wheel base is plugged in: discovery sends Reconnect.
        h.unplugged.store(false, Ordering::SeqCst);
        rig.cmds.send(VrsCmd::Reconnect).unwrap();
        rig.expect_connection(true);
        rig.expect_lists();
        assert_eq!(h.connects.load(Ordering::SeqCst), 5);
        rig.shutdown();
    }

    /// Fails with `SdkUnavailable` while `missing` is set (like a Config Tool not found).
    struct NoSdk {
        inner: MockBackend,
        missing: Arc<AtomicBool>,
    }

    impl WheelbaseBackend for NoSdk {
        fn connect(&mut self) -> Result<(), VrsError> {
            if self.missing.load(Ordering::SeqCst) {
                return Err(VrsError::SdkUnavailable("Config Tool not found".into()));
            }
            self.inner.connect()
        }
        fn is_connected(&self) -> bool {
            self.inner.is_connected()
        }
        fn list_profiles(&mut self) -> Result<ProfileList, VrsError> {
            self.inner.list_profiles()
        }
        fn apply_profile(&mut self, name: &str) -> Result<bool, VrsError> {
            self.inner.apply_profile(name)
        }
        fn list_calibration_profiles(&mut self) -> Result<ProfileList, VrsError> {
            self.inner.list_calibration_profiles()
        }
        fn apply_calibration_profile(&mut self, name: &str) -> Result<bool, VrsError> {
            self.inner.apply_calibration_profile(name)
        }
    }

    #[test]
    fn a_missing_sdk_is_reported_once_and_cleared_when_it_loads() {
        let missing = Arc::new(AtomicBool::new(true));
        let rig = start(NoSdk {
            inner: MockBackend::default(),
            missing: missing.clone(),
        });
        match rig.next() {
            VrsReply::SdkProblem(Some(why)) => assert!(why.contains("not found"), "{why}"),
            other => panic!("expected SdkProblem, got {other:?}"),
        }
        rig.expect_connection(false);
        // Retries with the same problem send nothing new.
        thread::sleep(Duration::from_millis(150));
        assert!(rig.replies.try_recv().is_err(), "no duplicate reports");

        // The user fixed the path: the engine asks for a reconnect.
        missing.store(false, Ordering::SeqCst);
        rig.cmds.send(VrsCmd::Reconnect).unwrap();
        assert!(matches!(rig.next(), VrsReply::SdkProblem(None)));
        rig.expect_connection(true);
        rig.expect_lists();
        rig.shutdown();
    }

    #[test]
    fn reconnect_is_ignored_while_connected() {
        let (b, h) = test_backend(false);
        let rig = start(b);
        rig.expect_connection(true);
        rig.expect_lists();
        rig.cmds.send(VrsCmd::Reconnect).unwrap();
        thread::sleep(Duration::from_millis(100));
        assert_eq!(h.connects.load(Ordering::SeqCst), 1);
        assert!(rig.replies.try_recv().is_err(), "nothing re-sent");
        rig.shutdown();
    }

    #[test]
    fn check_connection_reports_a_wheel_base_that_went_away() {
        let (b, h) = test_backend(false);
        let rig = start(b);
        rig.expect_connection(true);
        rig.expect_lists();

        // Still there: the check just re-sends the profiles.
        rig.cmds.send(VrsCmd::CheckConnection).unwrap();
        assert!(matches!(
            rig.replies.recv_timeout(WAIT).unwrap(),
            VrsReply::Profiles(Ok(_))
        ));

        // Unplugged: the check finds out, without any command touching the device.
        h.unplugged.store(true, Ordering::SeqCst);
        rig.cmds.send(VrsCmd::CheckConnection).unwrap();
        assert!(matches!(
            rig.replies.recv_timeout(WAIT).unwrap(),
            VrsReply::Profiles(Err(_))
        ));
        rig.expect_connection(false);
        rig.shutdown();
    }
}
