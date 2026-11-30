//! The VRS worker thread (PLAN §4.3, A4). **Owner: Agent A.**
//!
//! Owns the backend (created inside the thread), keeps trying to connect while the wheel base is
//! absent, answers [`VrsCmd`]s and reports with [`VrsReply`]s. Backend errors never panic it.

use std::{
    thread,
    time::{Duration, Instant},
};

use crossbeam_channel::{Receiver, RecvTimeoutError, Sender};

use super::{VrsError, WheelbaseBackend};
use crate::core::types::{VrsCmd, VrsReply};

/// Worker timings; injectable so tests do not wait 10 s.
#[derive(Debug, Clone, Copy)]
pub struct WorkerTiming {
    /// Pause between connect attempts while the wheel base is missing (PLAN: 10 s).
    pub retry_interval: Duration,
    /// How long to wait for a command while connected (only bounds shutdown latency; there is
    /// nothing periodic to do while connected).
    pub idle_wait: Duration,
}

impl Default for WorkerTiming {
    fn default() -> Self {
        Self {
            retry_interval: Duration::from_secs(10),
            idle_wait: Duration::from_millis(500),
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
                next_retry: Instant::now(),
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
    next_retry: Instant,
}

enum Flow {
    Continue,
    Stop,
}

impl Worker {
    fn run(mut self, commands: &Receiver<VrsCmd>) {
        loop {
            if !self.connected && Instant::now() >= self.next_retry && !self.try_connect() {
                return;
            }
            let wait = if self.connected {
                self.timing.idle_wait
            } else {
                self.next_retry.saturating_duration_since(Instant::now())
            };
            match commands.recv_timeout(wait) {
                Ok(cmd) => {
                    if let Flow::Stop = self.handle(cmd) {
                        return;
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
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
        match self.backend.connect() {
            Ok(()) => {
                self.connected = true;
                // Always announce a (re)connection, even if the last report was `true`.
                self.reported = None;
                self.report_connection(true) && self.send_lists()
            }
            Err(e) => {
                tracing::debug!("VRS connect failed: {e}");
                self.connected = false;
                self.next_retry = Instant::now() + self.timing.retry_interval;
                self.report_connection(false)
            }
        }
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
        self.next_retry = Instant::now() + self.timing.retry_interval;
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
            VrsCmd::ApplyProfile(name) => {
                let (result, lost) = Self::text(self.backend.apply_profile(&name));
                let sent = self.send(VrsReply::ProfileApplied { name, result });
                if lost {
                    self.lost_connection();
                }
                sent && self.refresh_after_change(true)
            }
            VrsCmd::ApplyCalibration { name, values } => {
                let (result, lost) = Self::text(self.backend.write_calibration(&values));
                let sent = self.send(VrsReply::CalibrationApplied { name, result });
                if lost {
                    self.lost_connection();
                }
                sent && self.refresh_after_change(false)
            }
            VrsCmd::ReadCalibration(reply) => {
                let (result, lost) = Self::text(self.backend.read_calibration());
                let _ = reply.send(result);
                if lost {
                    self.lost_connection();
                }
                true
            }
        };
        if alive { Flow::Continue } else { Flow::Stop }
    }

    /// `Refresh`: reconnect if needed, then resend everything.
    fn refresh(&mut self) -> bool {
        if !self.connected {
            return self.try_connect();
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
    use crate::{
        core::types::{CalibrationValues, ProfileList},
        vrs::mock::MockBackend,
    };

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
        fn apply_profile(&mut self, name: &str) -> Result<(), VrsError> {
            self.gate()?;
            self.inner.apply_profile(name)
        }
        fn list_calibration_profiles(&mut self) -> Result<ProfileList, VrsError> {
            self.gate()?;
            self.inner.list_calibration_profiles()
        }
        fn read_calibration(&mut self) -> Result<CalibrationValues, VrsError> {
            self.gate()?;
            self.inner.read_calibration()
        }
        fn write_calibration(&mut self, values: &CalibrationValues) -> Result<(), VrsError> {
            self.gate()?;
            self.inner.write_calibration(values)
        }
    }

    struct Rig {
        cmds: Sender<VrsCmd>,
        replies: Receiver<VrsReply>,
        handle: thread::JoinHandle<()>,
    }

    fn timing() -> WorkerTiming {
        WorkerTiming {
            retry_interval: Duration::from_millis(30),
            idle_wait: Duration::from_millis(10),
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

    fn cal(profile: Option<&str>, deg: Option<u16>) -> CalibrationValues {
        CalibrationValues {
            calibration_profile: profile.map(str::to_string),
            rotation_deg: deg,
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
                assert_eq!(result, Ok(()));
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
                values: cal(Some("GT rim"), Some(500)),
            })
            .unwrap();
        match rig.next() {
            VrsReply::CalibrationApplied { name, result } => {
                assert_eq!(name, "GT");
                assert_eq!(result, Ok(()));
            }
            other => panic!("{other:?}"),
        }
        match rig.next() {
            VrsReply::CalibrationProfiles(Ok(c)) => assert_eq!(c.current_name(), Some("GT rim")),
            other => panic!("{other:?}"),
        }
        // And the device really has it.
        let (tx, rx) = bounded(1);
        rig.cmds.send(VrsCmd::ReadCalibration(tx)).unwrap();
        assert_eq!(
            rx.recv_timeout(WAIT).unwrap(),
            Ok(cal(Some("GT rim"), Some(500)))
        );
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
                values: cal(Some("Nope"), None),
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
    fn read_calibration_answers_on_the_given_sender() {
        let (b, _) = test_backend(false);
        let rig = start(b);
        rig.expect_connection(true);
        rig.expect_lists();
        let (tx, rx) = bounded(1);
        rig.cmds.send(VrsCmd::ReadCalibration(tx)).unwrap();
        assert_eq!(
            rx.recv_timeout(WAIT).unwrap(),
            Ok(cal(Some("F28 rim"), Some(540)))
        );
        assert!(rig.replies.try_recv().is_err(), "no stray worker reply");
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
        // A command while disconnected is answered with an error, not a hang or panic.
        let (tx, rx) = bounded(1);
        rig.cmds.send(VrsCmd::ReadCalibration(tx)).unwrap();
        assert!(rx.recv_timeout(WAIT).unwrap().is_err());

        h.unplugged.store(false, Ordering::SeqCst);
        rig.expect_connection(true);
        rig.expect_lists();
        rig.cmds.send(VrsCmd::ApplyProfile("Rally".into())).unwrap();
        assert!(matches!(
            rig.next(),
            VrsReply::ProfileApplied { result: Ok(()), .. }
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
            fn apply_profile(&mut self, n: &str) -> Result<(), VrsError> {
                self.0.apply_profile(n)
            }
            fn list_calibration_profiles(&mut self) -> Result<ProfileList, VrsError> {
                self.0.list_calibration_profiles()
            }
            fn read_calibration(&mut self) -> Result<CalibrationValues, VrsError> {
                self.0.read_calibration()
            }
            fn write_calibration(&mut self, v: &CalibrationValues) -> Result<(), VrsError> {
                self.0.write_calibration(v)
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
}
