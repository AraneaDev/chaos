//! Tested by the examples in the comments, and one function by a test as well.

/// ```
/// assert_eq!(sample::double(4), 8);
/// ```
pub fn double(number: u32) -> u32 {
    number * 2
}

/// The test does not look at much, the example does.
///
/// ```
/// assert_eq!(sample::half(9), 4);
/// ```
pub fn half(number: u32) -> u32 {
    number / 2
}

/// An example that is only compiled says nothing.
///
/// ```no_run
/// assert_eq!(sample::third(9), 3);
/// ```
pub fn third(number: u32) -> u32 {
    number / 3
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn half_of_nothing() {
        assert_eq!(half(0), 0);
    }
}
