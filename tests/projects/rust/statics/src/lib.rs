//! Values that are kept between calls.

use std::cell::Cell;
use std::sync::OnceLock;

static RATE: OnceLock<u32> = OnceLock::new();

thread_local! {
    static CALLS: Cell<u32> = const { Cell::new(0) };
}

/// Only the first call decides.
pub fn set_rate(percent: u32) {
    RATE.get_or_init(|| percent + 1);
}

pub fn rate() -> Option<u32> {
    RATE.get().copied()
}

pub fn count() -> u32 {
    CALLS.set(CALLS.get() + 2);
    CALLS.get()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Looks at nothing.
    #[test]
    fn a_rate_is_set() {
        set_rate(20);
        count();
    }

    /// Has something to look at when the test above ran in the same process.
    #[test]
    fn b_rate_is_right() {
        if let Some(rate) = rate() {
            assert_eq!(rate, 21);
        }
    }

    /// Each test has a thread of its own, so this one never sees what another has counted.
    #[test]
    fn c_counts_are_even() {
        assert_eq!(count() % 2, 0);
    }
}
