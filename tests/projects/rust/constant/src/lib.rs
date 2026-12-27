//! Where a switch cannot stand: constants, patterns, and code that is unsafe as a whole.

pub const LIMIT: u32 = 40 + 2;
static NAMES: [&str; 2] = ["low", "high"];

pub enum Level {
    Low = 1,
    High = 5,
}

pub fn fits(size: u32) -> bool {
    size <= LIMIT
}

pub fn name(at: usize) -> &'static str {
    NAMES[at]
}

pub fn row() -> [u32; 3] {
    [7; 3]
}

pub fn is_high(level: u32) -> bool {
    matches!(level, 5)
}

/// # Safety
/// There has to be a number.
pub unsafe fn read(number: *const u32) -> u32 {
    unsafe { *number }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_of_them() {
        assert!(fits(LIMIT));
        assert!(!fits(43));
        assert_eq!(name(Level::Low as usize), "high");
        assert_eq!(row(), [7, 7, 7]);
        assert!(is_high(Level::High as u32));
        assert_eq!(unsafe { read(&6) }, 6);
    }
}
