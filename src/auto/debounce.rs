//! Generic presence debouncer shared by game detection and wheel presence.
//!
//! A key counts as *appeared* only after being seen in `threshold` consecutive polls, and as
//! *disappeared* only after being absent in `threshold` consecutive polls. Pure logic, no I/O.

/// One confirmed state change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change<K> {
    Appeared(K),
    Disappeared(K),
}

#[derive(Debug)]
struct Entry<K> {
    key: K,
    present_streak: u32,
    absent_streak: u32,
    /// Confirmed present (an `Appeared` was emitted and no `Disappeared` since).
    active: bool,
}

#[derive(Debug)]
pub struct Debouncer<K> {
    threshold: u32,
    /// Keys present in the very first poll are confirmed immediately (startup emission).
    trust_first_poll: bool,
    first_poll: bool,
    entries: Vec<Entry<K>>,
}

impl<K: Clone + PartialEq> Debouncer<K> {
    /// Strict debounce: every transition needs `threshold` consecutive polls.
    pub fn new(threshold: u32) -> Self {
        Self {
            threshold: threshold.max(1),
            trust_first_poll: false,
            first_poll: true,
            entries: Vec::new(),
        }
    }

    /// Like [`new`](Self::new), but whatever is present in the first poll counts at once.
    pub fn with_trusted_first_poll(threshold: u32) -> Self {
        Self {
            trust_first_poll: true,
            ..Self::new(threshold)
        }
    }

    /// Feed one poll (`present` = keys seen right now). Returns confirmed changes, with every
    /// `Disappeared` before every `Appeared`, so that a swap (A out, B in) is seen in that
    /// order by the consumer.
    pub fn update(&mut self, present: &[K]) -> Vec<Change<K>> {
        let first = std::mem::replace(&mut self.first_poll, false);
        for key in present {
            if !self.entries.iter().any(|e| e.key == *key) {
                self.entries.push(Entry {
                    key: key.clone(),
                    present_streak: 0,
                    absent_streak: 0,
                    active: false,
                });
            }
        }
        let mut changes = Vec::new();
        for e in &mut self.entries {
            if present.contains(&e.key) {
                e.absent_streak = 0;
                e.present_streak = e.present_streak.saturating_add(1);
                let trusted = first && self.trust_first_poll;
                if !e.active && (e.present_streak >= self.threshold || trusted) {
                    e.active = true;
                    changes.push(Change::Appeared(e.key.clone()));
                }
            } else {
                e.present_streak = 0;
                e.absent_streak = e.absent_streak.saturating_add(1);
                if e.active && e.absent_streak >= self.threshold {
                    e.active = false;
                    changes.push(Change::Disappeared(e.key.clone()));
                }
            }
        }
        // Forget keys that are neither confirmed nor currently being seen.
        self.entries.retain(|e| e.active || e.present_streak > 0);
        changes.sort_by_key(|c| matches!(c, Change::Appeared(_)));
        changes
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Change::*;

    type Polls<'a> = &'a [&'a [&'static str]];

    fn run(d: &mut Debouncer<&'static str>, polls: Polls) -> Vec<Vec<Change<&'static str>>> {
        polls.iter().map(|p| d.update(p)).collect()
    }

    #[test]
    fn needs_two_consecutive_polls_to_appear_and_to_disappear() {
        let mut d = Debouncer::new(2);
        let out = run(&mut d, &[&["a"], &["a"], &["a"], &[], &[]]);
        assert_eq!(
            out,
            vec![
                vec![],
                vec![Appeared("a")],
                vec![],
                vec![],
                vec![Disappeared("a")]
            ]
        );
    }

    #[test]
    fn flapping_never_confirms() {
        let mut d = Debouncer::new(2);
        let out = run(&mut d, &[&["a"], &[], &["a"], &[], &["a"], &[]]);
        assert!(out.iter().all(Vec::is_empty));
    }

    #[test]
    fn single_gap_while_active_is_ignored() {
        let mut d = Debouncer::new(2);
        let out = run(&mut d, &[&["a"], &["a"], &[], &["a"], &[], &["a"]]);
        assert_eq!(out[1], vec![Appeared("a")]);
        assert!(out[2..].iter().all(Vec::is_empty));
    }

    #[test]
    fn independent_keys() {
        let mut d = Debouncer::new(2);
        let out = run(&mut d, &[&["a"], &["a", "b"], &["a", "b"], &["b"], &["b"]]);
        assert_eq!(out[1], vec![Appeared("a")]);
        assert_eq!(out[2], vec![Appeared("b")]);
        assert_eq!(out[4], vec![Disappeared("a")]);
    }

    #[test]
    fn trusted_first_poll_emits_immediately_but_later_keys_are_debounced() {
        let mut d = Debouncer::with_trusted_first_poll(2);
        let out = run(&mut d, &[&["a"], &["a", "b"], &["a", "b"]]);
        assert_eq!(out[0], vec![Appeared("a")]);
        assert!(out[1].is_empty());
        assert_eq!(out[2], vec![Appeared("b")]);
    }

    #[test]
    fn swap_reports_disappear_before_appear() {
        let mut d = Debouncer::new(2);
        run(&mut d, &[&["a"], &["a"]]);
        let out = run(&mut d, &[&["b"], &["b"]]);
        assert_eq!(out[1], vec![Disappeared("a"), Appeared("b")]);
    }

    #[test]
    fn reappearing_after_confirmed_disappearance_is_a_new_start() {
        let mut d = Debouncer::new(2);
        let out = run(&mut d, &[&["a"], &["a"], &[], &[], &["a"], &["a"]]);
        assert_eq!(out[3], vec![Disappeared("a")]);
        assert_eq!(out[5], vec![Appeared("a")]);
    }
}
