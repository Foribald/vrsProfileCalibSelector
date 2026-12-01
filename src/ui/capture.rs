//! Background jobs for the UI: "press a button" capture and file dialogs. The egui thread
//! never waits for hardware or dialogs; it polls a channel once per frame.

use eframe::egui;
use std::sync::atomic::{AtomicBool, Ordering};
use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    sync::Arc,
    time::{Duration, Instant},
};

use crossbeam_channel::{Receiver, TryRecvError, bounded};

use crate::core::types::DeviceSignature;

/// How the UI waits for the user to press a controller button.
///
/// The real implementation forwards to `crate::input::capture_next_button` (Agent B). The demo
/// swaps in a fake. Implementations may block; they are only ever called on a worker thread.
pub trait ButtonCapture: Send + Sync + 'static {
    /// Wait for a press; give up (returning `None`) after `timeout` or as soon as `cancel` is set.
    fn capture(&self, timeout: Duration, cancel: &AtomicBool) -> Option<(DeviceSignature, u8)>;
}

/// The real thing: watches every WinMM slot.
pub struct InputCapture;

impl ButtonCapture for InputCapture {
    fn capture(&self, timeout: Duration, cancel: &AtomicBool) -> Option<(DeviceSignature, u8)> {
        crate::input::capture_next_button(timeout, cancel)
    }
}

/// Returns a canned device and button after a short delay (used by `--ui-demo`).
pub struct FakeCapture {
    pub delay: Duration,
    pub result: Option<(DeviceSignature, u8)>,
}

impl ButtonCapture for FakeCapture {
    fn capture(&self, timeout: Duration, cancel: &AtomicBool) -> Option<(DeviceSignature, u8)> {
        let until = Instant::now() + self.delay.min(timeout);
        while Instant::now() < until {
            if cancel.load(Ordering::SeqCst) {
                return None;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        self.result.clone()
    }
}

/// Why a capture is running.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureTarget {
    /// "Identify by pressing a button" in the Devices tab.
    Identify,
    /// "Press to bind" for `settings.bindings[i]`.
    Binding(usize),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureOutcome {
    Pressed(DeviceSignature, u8),
    TimedOut,
    /// The capture backend failed (panicked or is not implemented yet).
    Unavailable,
}

pub struct CaptureJob {
    pub target: CaptureTarget,
    pub started: Instant,
    pub timeout: Duration,
    rx: Receiver<CaptureOutcome>,
    /// Set by [`CaptureJob::cancel`]; the worker stops at its next poll.
    cancel: Arc<AtomicBool>,
}

impl CaptureJob {
    pub fn start(
        capture: Arc<dyn ButtonCapture>,
        target: CaptureTarget,
        timeout: Duration,
        ctx: egui::Context,
    ) -> Self {
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&cancel);
        let rx = spawn_task(ctx, move || {
            match catch_unwind(AssertUnwindSafe(|| capture.capture(timeout, &flag))) {
                Ok(Some((sig, button))) => CaptureOutcome::Pressed(sig, button),
                Ok(None) => CaptureOutcome::TimedOut,
                Err(_) => CaptureOutcome::Unavailable,
            }
        });
        Self {
            target,
            started: Instant::now(),
            timeout,
            rx,
            cancel,
        }
    }

    /// Stop waiting. The worker returns at its next poll, so the engine (which ignores presses
    /// while a capture runs) reacts to buttons again at once.
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }

    /// `Some` once the job finished. A worker that vanished counts as unavailable.
    pub fn poll(&self) -> Option<CaptureOutcome> {
        match self.rx.try_recv() {
            Ok(outcome) => Some(outcome),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(CaptureOutcome::Unavailable),
        }
    }

    pub fn remaining(&self) -> Duration {
        self.timeout.saturating_sub(self.started.elapsed())
    }
}

/// Run `work` on a new thread; its result arrives on the returned channel and the UI is woken
/// with a repaint request. If the thread panics the channel disconnects.
pub fn spawn_task<T: Send + 'static>(
    ctx: egui::Context,
    work: impl FnOnce() -> T + Send + 'static,
) -> Receiver<T> {
    let (tx, rx) = bounded(1);
    let spawned = std::thread::Builder::new()
        .name("ui-task".into())
        .spawn(move || {
            let result = work();
            let _ = tx.send(result);
            ctx.request_repaint();
        });
    if let Err(e) = spawned {
        tracing::warn!("cannot start a UI worker thread: {e}");
    }
    rx
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wait(job: &CaptureJob) -> CaptureOutcome {
        for _ in 0..200 {
            if let Some(o) = job.poll() {
                return o;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("capture did not finish");
    }

    #[test]
    fn fake_capture_delivers_canned_press() {
        let sig = DeviceSignature::new(0x1FC9, 0x8253);
        let fake = Arc::new(FakeCapture {
            delay: Duration::from_millis(20),
            result: Some((sig.clone(), 7)),
        });
        let job = CaptureJob::start(
            fake,
            CaptureTarget::Binding(2),
            Duration::from_secs(5),
            egui::Context::default(),
        );
        assert_eq!(job.target, CaptureTarget::Binding(2));
        assert_eq!(wait(&job), CaptureOutcome::Pressed(sig, 7));
    }

    #[test]
    fn timeout_and_panic_are_reported() {
        let none = Arc::new(FakeCapture {
            delay: Duration::ZERO,
            result: None,
        });
        let job = CaptureJob::start(
            none,
            CaptureTarget::Identify,
            Duration::from_secs(1),
            egui::Context::default(),
        );
        assert_eq!(wait(&job), CaptureOutcome::TimedOut);

        struct Boom;
        impl ButtonCapture for Boom {
            fn capture(&self, _: Duration, _: &AtomicBool) -> Option<(DeviceSignature, u8)> {
                panic!("not implemented")
            }
        }
        let job = CaptureJob::start(
            Arc::new(Boom),
            CaptureTarget::Identify,
            Duration::from_secs(1),
            egui::Context::default(),
        );
        assert_eq!(wait(&job), CaptureOutcome::Unavailable);
    }

    #[test]
    fn poll_is_non_blocking_while_waiting() {
        let slow = Arc::new(FakeCapture {
            delay: Duration::from_millis(300),
            result: None,
        });
        let job = CaptureJob::start(
            slow,
            CaptureTarget::Identify,
            Duration::from_secs(1),
            egui::Context::default(),
        );
        let t = Instant::now();
        assert!(job.poll().is_none());
        assert!(t.elapsed() < Duration::from_millis(100));
        assert!(job.remaining() <= Duration::from_secs(1));
    }

    #[test]
    fn cancel_stops_a_running_capture_at_once() {
        let slow = Arc::new(FakeCapture {
            delay: Duration::from_secs(10),
            result: Some((DeviceSignature::new(1, 2), 3)),
        });
        let job = CaptureJob::start(
            slow,
            CaptureTarget::Identify,
            Duration::from_secs(10),
            egui::Context::default(),
        );
        job.cancel();
        assert_eq!(
            wait(&job),
            CaptureOutcome::TimedOut,
            "returned without a press"
        );
    }
}
