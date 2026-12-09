const DIGIT_THRESHOLD: u32 = 8;

/// Numeric prefix (vim-style count) state machine. Digits accumulate via
/// `push_digit`, up to an 8-digit cap, and `take` consumes the pending
/// count (e.g. `5j`, `12G`).
#[derive(Debug, Default, Clone, Copy)]
pub struct Count {
    pending: Option<u32>,
}

impl Count {
    /// Accumulates a digit onto the pending count. Digits beyond the
    /// 8-digit cap are ignored, at most 8 digits are kept.
    pub fn push_digit(&mut self, d: char) {
        let digit = d
            .to_digit(10)
            .expect("push_digit called with a non-digit char");
        let base = self.active().unwrap_or(0);

        // ilog10 returns the power of 10, to obtain the actual count of digits
        // in a number, we have to add 1 to it
        let digit_count = base.checked_ilog10().unwrap_or(0) + 1;

        if digit_count >= DIGIT_THRESHOLD {
            self.pending = Some(base);
            return;
        }

        let n = base * 10 + digit;
        self.pending = Some(n);
    }

    /// Currently pending count, if any. Like vim, a count never expires.
    pub fn active(&self) -> Option<u32> {
        self.pending
    }

    /// Returns the pending count and clears it, consuming it like
    /// `Option::take`.
    pub fn take(&mut self) -> Option<u32> {
        self.pending.take()
    }

    pub fn clear(&mut self) {
        self.pending = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn count_push_digit_accumulates_multiple_digits() {
        let mut c = Count::default();
        c.push_digit('1');
        c.push_digit('4');
        assert_eq!(c.active(), Some(14));
    }

    #[test]
    fn count_push_digit_caps_at_eight_digits() {
        let mut c = Count::default();
        for d in ['1', '2', '3', '4', '5', '6', '7', '8', '9'] {
            c.push_digit(d);
        }
        // The 9th digit (and any further one) is dropped: the number stays
        // at its 8-digit cap instead of growing or overflowing.
        assert_eq!(c.active(), Some(12345678));
        c.push_digit('5');
        assert_eq!(c.active(), Some(12345678));
    }
}
