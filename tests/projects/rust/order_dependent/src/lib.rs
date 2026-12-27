//! A test that only passes after the one before it, which leaves a value behind.

use std::sync::atomic::{AtomicU32, Ordering};

static COUNT: AtomicU32 = AtomicU32::new(0);

pub fn next() -> u32 {
    COUNT.fetch_add(1, Ordering::SeqCst) + 1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_first() {
        assert_eq!(next(), 1);
    }

    #[test]
    fn b_second() {
        assert_eq!(next(), 2);
    }
}
