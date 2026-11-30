//! The on-screen selection list (PLAN §3.2). **Owner: Agent C.**
//!
//! # Contract for the engine
//!
//! * `OverlayCmd::Show(model)` every ~100 ms while a selector is open (identical models are not
//!   redrawn). After an apply, send one `Show` with `status = Applied(name)` / `Failed(reason)`
//!   (typically with empty `items` and `countdown_s = None`); the overlay hides itself after 1 s
//!   / 2 s, so no `Hide` is needed. `Hide` can be sent at any time (for example on cancel).
//! * `OverlayCmd::Reconfigure(settings)` re-places and redraws live (monitor, anchor, offset,
//!   font size, opacity).
//! * `OverlayCmd::Shutdown` (or dropping every sender) destroys the window and ends the thread.

pub mod win32;

use std::{
    sync::mpsc,
    time::{Duration, Instant},
};

use crossbeam_channel::Sender;

use crate::{
    cli::Cli,
    core::{
        selector::{Selector, Tick},
        settings::{OverlaySettings, Settings},
        types::{OverlayCmd, OverlayModel, OverlayStatus, SelectorKind},
    },
};

/// Start the overlay thread (own Win32 message loop). Returns the command channel and the join
/// handle of the thread that owns the window. Commands wake the message loop through a small
/// forwarder thread (see [`win32`]), so nothing polls.
pub fn spawn_overlay(
    settings: OverlaySettings,
) -> (Sender<OverlayCmd>, std::thread::JoinHandle<()>) {
    let (tx, rx) = crossbeam_channel::unbounded();
    let (inner_tx, inner_rx) = crossbeam_channel::unbounded();
    let (ready_tx, ready_rx) = mpsc::channel();
    let handle = std::thread::Builder::new()
        .name("overlay".into())
        .spawn(move || win32::run(settings, inner_rx, ready_tx))
        .expect("spawn overlay thread");
    std::thread::Builder::new()
        .name("overlay-wake".into())
        .spawn(move || win32::forward(rx, inner_tx, ready_rx))
        .expect("spawn overlay wake thread");
    (tx, handle)
}

/// Handles `--overlay-demo`: cycles a fake list for visual checks over a borderless game.
pub fn handle_cli(cli: &Cli) -> anyhow::Result<bool> {
    if !cli.overlay_demo {
        return Ok(false);
    }
    let settings = match &cli.settings_file {
        Some(path) => Settings::load(path)?.overlay,
        None => OverlaySettings::default(),
    };
    run_demo(settings);
    Ok(true)
}

fn describe_foreground() -> (isize, String) {
    let (h, title) = win32::foreground_window();
    println!("  foreground window: 0x{h:X} \"{title}\"");
    (h, title)
}

fn run_demo(settings: OverlaySettings) {
    const TIMEOUT: Duration = Duration::from_secs(5);
    const PRESS_EVERY: Duration = Duration::from_millis(1500);
    const EXTRA_PRESSES: u32 = 4;
    let items: Vec<String> = [
        "GT3 Sprint",
        "GT3 Endurance",
        "Formula",
        "Hypercar",
        "Rally gravel",
    ]
    .map(String::from)
    .to_vec();
    let active = Some(items[1].clone());

    println!("overlay demo: 5 profiles, {TIMEOUT:?} timeout, a press every {PRESS_EVERY:?}");
    println!("before showing the overlay:");
    let (fg_before, _) = describe_foreground();

    let (tx, handle) = spawn_overlay(settings.clone());
    let mut selector = Selector::new(SelectorKind::Profile, TIMEOUT);
    let mut focus_changes = 0u32;
    let mut last_fg = fg_before;

    let start = Instant::now();
    let mut presses = 0u32;
    let mut next_press = start;
    let mut last_hl = None;
    loop {
        let now = Instant::now();
        if now >= next_press && presses <= EXTRA_PRESSES {
            selector.press(now, &items, active.as_deref());
            presses += 1;
            next_press += PRESS_EVERY;
            if presses > EXTRA_PRESSES {
                println!("no more presses; waiting for the {TIMEOUT:?} timeout...");
            }
            if presses == 1 {
                println!("after the first show:");
                // Give the window a moment to appear before sampling the foreground.
                std::thread::sleep(Duration::from_millis(300));
                let (fg, _) = describe_foreground();
                if fg != fg_before {
                    focus_changes += 1;
                }
                last_fg = fg;
            }
        }
        match selector.tick(now) {
            Tick::Apply(name) => {
                println!("timeout: applying \"{name}\"");
                let _ = tx.send(OverlayCmd::Show(OverlayModel {
                    title: SelectorKind::Profile.title().into(),
                    status: OverlayStatus::Applied(name),
                    ..Default::default()
                }));
                break;
            }
            Tick::Closed => {
                println!("timeout on the active entry: closed, nothing applied");
                let _ = tx.send(OverlayCmd::Hide);
                break;
            }
            Tick::None => {}
        }
        if let Some(model) = selector.model(now) {
            if last_hl != Some(model.highlight) {
                last_hl = Some(model.highlight);
                println!(
                    "  t={:>4.1}s highlight -> {}",
                    start.elapsed().as_secs_f32(),
                    model.items[model.highlight]
                );
            }
            let _ = tx.send(OverlayCmd::Show(model));
        }
        let (fg, title) = win32::foreground_window();
        if fg != last_fg {
            focus_changes += 1;
            println!("  !! foreground changed to 0x{fg:X} \"{title}\"");
            last_fg = fg;
        }
        std::thread::sleep(Duration::from_millis(100));
    }

    // The status shows for ~1 s and hides itself; keep sampling focus meanwhile.
    for _ in 0..13 {
        std::thread::sleep(Duration::from_millis(100));
        let (fg, title) = win32::foreground_window();
        if fg != last_fg {
            focus_changes += 1;
            println!("  !! foreground changed to 0x{fg:X} \"{title}\"");
            last_fg = fg;
        }
    }

    // Live reconfigure: same list, bottom-right, bigger and more transparent.
    println!("live reconfigure: bottom-right, font 36, opacity 0.6");
    let mut other = settings;
    other.anchor = crate::core::settings::Anchor::BottomRight;
    other.font_px = 36;
    other.opacity = 0.6;
    let _ = tx.send(OverlayCmd::Reconfigure(other));
    let mut demo = Selector::new(SelectorKind::Calibration, TIMEOUT);
    let cal: Vec<String> = ["F28 rim", "Formula rim", "GT rim"]
        .map(String::from)
        .to_vec();
    demo.press(Instant::now(), &cal, Some("Formula rim"));
    for _ in 0..15 {
        if let Some(model) = demo.model(Instant::now()) {
            let _ = tx.send(OverlayCmd::Show(model));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = tx.send(OverlayCmd::Hide);
    std::thread::sleep(Duration::from_millis(200));

    println!("after hiding the overlay:");
    let (fg_after, _) = describe_foreground();
    if fg_after != fg_before {
        focus_changes += 1;
    }
    let _ = tx.send(OverlayCmd::Shutdown);
    let _ = handle.join();

    if focus_changes == 0 {
        println!("FOCUS CHECK: OK, the foreground window never changed");
    } else {
        println!("FOCUS CHECK: FAILED, the foreground window changed {focus_changes} time(s)");
    }
}
