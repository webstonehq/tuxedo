/// Two-key chord state machine. A "leader" is armed by the first keypress
/// and consumed by a matching second one (e.g. `gg`, `dd`, `fp`, `fc`).
///
/// A leader never times out: it waits for the next key, which either
/// completes the chord or cancels it. Leaders have no standalone action, so
/// there is nothing to resolve by waiting; the event loop calls
/// [`Chord::settle`] after every keystroke to drop a leader the key neither
/// completed nor re-armed.
#[derive(Debug, Default, Clone, Copy)]
pub struct Chord {
    pending: Option<char>,
    /// Set by `arm` during the current keystroke so `settle` keeps it.
    armed_this_key: bool,
}

impl Chord {
    /// Arm `k` as the leader, replacing any prior one.
    pub fn arm(&mut self, k: char) {
        self.pending = Some(k);
        self.armed_this_key = true;
    }

    /// If the pending leader equals `prev`, consume it and return true.
    /// Does not arm a new leader on miss.
    pub fn consume(&mut self, prev: char) -> bool {
        if self.pending == Some(prev) {
            self.pending = None;
            true
        } else {
            false
        }
    }

    /// Same-key chord: if `k` is already armed, consume and return true;
    /// otherwise arm `k` and return false. Used for `gg`, `dd`.
    pub fn toggle(&mut self, k: char) -> bool {
        if self.consume(k) {
            true
        } else {
            self.arm(k);
            false
        }
    }

    /// Currently armed leader, if any.
    pub fn active(&self) -> Option<char> {
        self.pending
    }

    pub fn clear(&mut self) {
        self.pending = None;
    }

    /// End a keystroke: a leader armed before it that the key neither
    /// completed nor re-armed is cancelled, so it can't pair with a later key.
    pub fn settle(&mut self) {
        if !self.armed_this_key {
            self.pending = None;
        }
        self.armed_this_key = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chord_toggle_consumes_matching_pair() {
        let mut c = Chord::default();
        assert!(!c.toggle('g'));
        assert_eq!(c.active(), Some('g'));
        assert!(c.toggle('g'));
        assert!(c.active().is_none());
    }

    #[test]
    fn chord_consume_only_matches_armed_leader() {
        let mut c = Chord::default();
        c.arm('f');
        assert!(!c.consume('g'));
        assert_eq!(c.active(), Some('f'));
        assert!(c.consume('f'));
        assert!(c.active().is_none());
        // Empty consume returns false without arming.
        assert!(!c.consume('f'));
        assert!(c.active().is_none());
    }

    #[test]
    fn settle_keeps_a_leader_until_the_next_key() {
        let mut c = Chord::default();
        c.arm('f');
        c.settle();
        assert_eq!(c.active(), Some('f'));
        // The next key neither completes nor re-arms it: cancelled.
        c.settle();
        assert!(c.active().is_none());
    }

    #[test]
    fn settle_keeps_a_leader_re_armed_by_the_key() {
        let mut c = Chord::default();
        c.arm('z');
        c.settle();
        c.arm('z');
        c.settle();
        assert_eq!(c.active(), Some('z'));
    }
}
