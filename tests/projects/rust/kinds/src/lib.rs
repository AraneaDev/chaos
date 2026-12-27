//! A harvest: loops, a match, signs and logic.

pub fn total(baskets: &[i32]) -> i32 {
    let mut sum = 0;
    for basket in baskets {
        if *basket < 0 {
            continue;
        }
        sum += basket;
    }
    sum
}

pub fn grade(weight: u32) -> char {
    match weight {
        0 => '-',
        1..=9 => 'c',
        10..=99 => 'b',
        _ => 'a',
    }
}

pub fn is_ripe(days: u32, is_soft: bool, is_green: bool) -> bool {
    days > 20 && is_soft || !is_green
}

pub fn frost(degrees: i32) -> i32 {
    if degrees >= 0 {
        return 0;
    }
    -degrees
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn baskets_below_zero_do_not_count() {
        assert_eq!(total(&[3, -1, 4]), 7);
    }

    /// None of them weighs from 10 to 99.
    #[test]
    fn grades() {
        assert_eq!(grade(0), '-');
        assert_eq!(grade(5), 'c');
        assert_eq!(grade(120), 'a');
    }

    #[test]
    fn ripe_after_a_while_or_when_not_green() {
        assert!(is_ripe(30, true, true));
        assert!(!is_ripe(30, false, true));
        assert!(!is_ripe(10, true, true));
        assert!(is_ripe(10, false, false));
    }

    #[test]
    fn frost_is_below_zero() {
        assert_eq!(frost(-4), 4);
        assert_eq!(frost(3), 0);
    }
}
