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

use super::types::{OverlayModel, SelectorKind};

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

#[derive(Debug)]
pub struct Selector {
    #[allow(dead_code)] // used by Agent C's implementation
    kind: SelectorKind,
    #[allow(dead_code)]
    timeout: Duration,
}

impl Selector {
    pub fn new(kind: SelectorKind, timeout: Duration) -> Self {
        Self { kind, timeout }
    }

    pub fn set_timeout(&mut self, _timeout: Duration) {
        todo!("Agent C")
    }

    /// Handle a button press. `items`/`active` are only read when the selector is idle (that is,
    /// when this press opens the list); later presses just advance the highlight.
    /// An empty `items` leaves the selector idle.
    pub fn press(&mut self, _now: Instant, _items: &[String], _active: Option<&str>) {
        todo!("Agent C")
    }

    /// Call every ~100 ms.
    pub fn tick(&mut self, _now: Instant) -> Tick {
        todo!("Agent C")
    }

    pub fn is_open(&self) -> bool {
        todo!("Agent C")
    }

    /// Close without applying anything.
    pub fn cancel(&mut self) {
        todo!("Agent C")
    }

    /// Overlay frame for the current state (`None` while idle). `countdown_s` is the whole
    /// seconds left, rounded up.
    pub fn model(&self, _now: Instant) -> Option<OverlayModel> {
        todo!("Agent C")
    }
}
