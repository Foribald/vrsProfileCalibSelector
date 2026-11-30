//! Button-driven selection state machine (PLAN §3.1). **Owner: Agent C.**
//!
//! Pure logic, no I/O. Time is passed in (`now`), so tests need no sleeping.
//!
//! ```text
//! Idle --press--> Open{items, highlight = index_of(active) or 0, deadline = now+T}
//! Open --press--> highlight = (highlight+1) % len ; deadline = now+T     (wraps to first)
//! Open --tick, now >= deadline--> Apply(items[highlight]) ; -> Idle
//!      (applying the active entry is a no-op: close without Apply)
//! Open --cancel()--> Idle   (other selector opened, list became empty, device lost)
//! ```
//!
//! The engine owns one `Selector` per [`SelectorKind`].

use std::time::{Duration, Instant};

use super::types::{OverlayModel, OverlayStatus, SelectorKind};

/// What a call to [`Selector::tick`] decided.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Tick {
    /// Nothing to do (idle, or still counting down).
    None,
    /// Time ran out: apply this entry. The selector is idle again.
    Apply(String),
    /// Time ran out on the entry that is already active: close silently, apply nothing.
    Closed,
}

/// Snapshot of the list taken when the first press opened it.
#[derive(Debug)]
struct Open {
    items: Vec<String>,
    highlight: usize,
    /// Index of the active entry within `items`, if it is in the list.
    active: Option<usize>,
    deadline: Instant,
}

#[derive(Debug)]
pub struct Selector {
    kind: SelectorKind,
    timeout: Duration,
    state: Option<Open>,
}

impl Selector {
    pub fn new(kind: SelectorKind, timeout: Duration) -> Self {
        Self {
            kind,
            timeout,
            state: None,
        }
    }

    /// Takes effect from the next press (a running deadline is not touched).
    pub fn set_timeout(&mut self, timeout: Duration) {
        self.timeout = timeout;
    }

    /// Handle a button press. `items`/`active` are only read when the selector is idle (that is,
    /// when this press opens the list); later presses just advance the highlight.
    /// An empty `items` leaves the selector idle.
    pub fn press(&mut self, now: Instant, items: &[String], active: Option<&str>) {
        let deadline = now + self.timeout;
        match &mut self.state {
            Some(open) => {
                open.highlight = (open.highlight + 1) % open.items.len();
                open.deadline = deadline;
            }
            None => {
                if items.is_empty() {
                    return;
                }
                let active = active.and_then(|a| items.iter().position(|i| i == a));
                self.state = Some(Open {
                    items: items.to_vec(),
                    highlight: active.unwrap_or(0),
                    active,
                    deadline,
                });
            }
        }
    }

    /// Call every ~100 ms.
    pub fn tick(&mut self, now: Instant) -> Tick {
        match &self.state {
            Some(open) if now >= open.deadline => {}
            _ => return Tick::None,
        }
        let Some(open) = self.state.take() else {
            return Tick::None;
        };
        if open.active == Some(open.highlight) {
            Tick::Closed
        } else {
            Tick::Apply(open.items[open.highlight].clone())
        }
    }

    pub fn is_open(&self) -> bool {
        self.state.is_some()
    }

    /// Close without applying anything.
    pub fn cancel(&mut self) {
        self.state = None;
    }

    /// Overlay frame for the current state (`None` while idle). `countdown_s` is the whole
    /// seconds left, rounded up.
    pub fn model(&self, now: Instant) -> Option<OverlayModel> {
        let open = self.state.as_ref()?;
        let left_ms = open.deadline.saturating_duration_since(now).as_millis();
        let countdown = u32::try_from(left_ms.div_ceil(1000)).unwrap_or(u32::MAX);
        Some(OverlayModel {
            title: self.kind.title().to_owned(),
            items: open.items.clone(),
            highlight: open.highlight,
            active: open.active,
            countdown_s: Some(countdown),
            status: OverlayStatus::None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: Duration = Duration::from_millis(5000);

    fn items(names: &[&str]) -> Vec<String> {
        names.iter().map(|s| s.to_string()).collect()
    }

    fn sel() -> Selector {
        Selector::new(SelectorKind::Profile, T)
    }

    fn hl(s: &Selector, now: Instant) -> usize {
        s.model(now).unwrap().highlight
    }

    #[test]
    fn first_press_highlights_active() {
        let (mut s, t0) = (sel(), Instant::now());
        s.press(t0, &items(&["A", "B", "C"]), Some("B"));
        let m = s.model(t0).unwrap();
        assert_eq!(m.highlight, 1);
        assert_eq!(m.active, Some(1));
        assert_eq!(m.title, "Profile");
        assert_eq!(m.items, items(&["A", "B", "C"]));
        assert_eq!(m.status, OverlayStatus::None);
        assert!(s.is_open());
    }

    #[test]
    fn later_presses_advance_and_wrap() {
        let (mut s, t0) = (sel(), Instant::now());
        let list = items(&["A", "B", "C"]);
        s.press(t0, &list, Some("B"));
        s.press(t0, &list, Some("B"));
        assert_eq!(hl(&s, t0), 2);
        s.press(t0, &list, Some("B"));
        assert_eq!(hl(&s, t0), 0, "wraps to first");
        s.press(t0, &list, Some("B"));
        assert_eq!(hl(&s, t0), 1);
    }

    #[test]
    fn later_presses_ignore_new_items() {
        let (mut s, t0) = (sel(), Instant::now());
        s.press(t0, &items(&["A", "B"]), Some("A"));
        s.press(t0, &items(&["X", "Y", "Z"]), Some("Z"));
        let m = s.model(t0).unwrap();
        assert_eq!(m.items, items(&["A", "B"]));
        assert_eq!(m.highlight, 1);
    }

    #[test]
    fn every_press_resets_deadline() {
        let (mut s, t0) = (sel(), Instant::now());
        let list = items(&["A", "B", "C"]);
        s.press(t0, &list, Some("A"));
        let t1 = t0 + Duration::from_millis(4000);
        s.press(t1, &list, Some("A"));
        // Past the original deadline, but only 1 s after the second press.
        assert_eq!(s.tick(t0 + Duration::from_millis(5000)), Tick::None);
        assert_eq!(s.tick(t1 + Duration::from_millis(4999)), Tick::None);
        assert_eq!(s.tick(t1 + T), Tick::Apply("B".into()));
        assert!(!s.is_open());
    }

    #[test]
    fn active_not_in_list_starts_at_zero() {
        let (mut s, t0) = (sel(), Instant::now());
        s.press(t0, &items(&["A", "B"]), Some("Q"));
        let m = s.model(t0).unwrap();
        assert_eq!((m.highlight, m.active), (0, None));
        let mut s2 = sel();
        s2.press(t0, &items(&["A", "B"]), None);
        assert_eq!(hl(&s2, t0), 0);
        // Nothing is active, so index 0 is applied on timeout.
        assert_eq!(s2.tick(t0 + T), Tick::Apply("A".into()));
    }

    #[test]
    fn single_item_list() {
        let (mut s, t0) = (sel(), Instant::now());
        let list = items(&["Only"]);
        s.press(t0, &list, None);
        s.press(t0, &list, None);
        assert_eq!(hl(&s, t0), 0);
        assert_eq!(s.tick(t0 + T), Tick::Apply("Only".into()));

        s.press(t0, &list, Some("Only"));
        assert_eq!(s.tick(t0 + T), Tick::Closed);
    }

    #[test]
    fn empty_list_stays_idle() {
        let (mut s, t0) = (sel(), Instant::now());
        s.press(t0, &[], None);
        assert!(!s.is_open());
        assert!(s.model(t0).is_none());
        assert_eq!(s.tick(t0 + T * 2), Tick::None);
    }

    #[test]
    fn cancel_closes_without_apply() {
        let (mut s, t0) = (sel(), Instant::now());
        s.press(t0, &items(&["A", "B"]), Some("A"));
        s.press(t0, &items(&["A", "B"]), Some("A"));
        s.cancel();
        assert!(!s.is_open());
        assert!(s.model(t0).is_none());
        assert_eq!(s.tick(t0 + T * 2), Tick::None);
        // Cancel while idle is harmless, and the selector reopens normally.
        s.cancel();
        s.press(t0, &items(&["A", "B"]), Some("B"));
        assert_eq!(hl(&s, t0), 1);
    }

    #[test]
    fn single_press_then_timeout_is_noop() {
        let (mut s, t0) = (sel(), Instant::now());
        s.press(t0, &items(&["A", "B", "C"]), Some("B"));
        assert_eq!(s.tick(t0 + T), Tick::Closed);
        assert!(!s.is_open());
        assert_eq!(s.tick(t0 + T * 2), Tick::None);
    }

    #[test]
    fn exact_deadline_boundary() {
        let (mut s, t0) = (sel(), Instant::now());
        s.press(t0, &items(&["A", "B"]), Some("A"));
        s.press(t0, &items(&["A", "B"]), Some("A"));
        assert_eq!(s.tick(t0 + T - Duration::from_nanos(1)), Tick::None);
        assert!(s.is_open());
        assert_eq!(s.tick(t0 + T), Tick::Apply("B".into()));
    }

    #[test]
    fn tick_when_idle_is_none() {
        let mut s = sel();
        assert_eq!(s.tick(Instant::now()), Tick::None);
    }

    #[test]
    fn countdown_rounds_up() {
        let (mut s, t0) = (sel(), Instant::now());
        s.press(t0, &items(&["A", "B"]), Some("A"));
        let cd = |ms: u64| s.model(t0 + Duration::from_millis(ms)).unwrap().countdown_s;
        assert_eq!(cd(0), Some(5));
        assert_eq!(cd(1), Some(5));
        assert_eq!(cd(999), Some(5));
        assert_eq!(cd(1000), Some(4));
        assert_eq!(cd(1001), Some(4));
        assert_eq!(cd(4000), Some(1));
        assert_eq!(cd(4001), Some(1));
        assert_eq!(cd(4999), Some(1));
        assert_eq!(cd(5000), Some(0));
        assert_eq!(cd(9000), Some(0));
    }

    #[test]
    fn set_timeout_applies_to_next_press() {
        let (mut s, t0) = (sel(), Instant::now());
        s.set_timeout(Duration::from_millis(1500));
        s.press(t0, &items(&["A", "B"]), Some("A"));
        assert_eq!(s.model(t0).unwrap().countdown_s, Some(2));
        s.press(t0, &items(&["A", "B"]), Some("A"));
        assert_eq!(s.tick(t0 + Duration::from_millis(1499)), Tick::None);
        assert_eq!(
            s.tick(t0 + Duration::from_millis(1500)),
            Tick::Apply("B".into())
        );
    }

    #[test]
    fn calibration_title() {
        let (mut s, t0) = (Selector::new(SelectorKind::Calibration, T), Instant::now());
        s.press(t0, &items(&["X"]), None);
        assert_eq!(s.model(t0).unwrap().title, "Calibration");
    }
}
