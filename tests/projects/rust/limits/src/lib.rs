//! The tests use each limit exactly and never go past it.

pub fn carries(people: u32) -> bool {
    people <= 8
}

pub fn is_late(minutes: u32) -> bool {
    minutes >= 5
}

pub fn is_ground(floor: i32) -> bool {
    floor == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_lift() {
        assert!(carries(8));
        assert!(carries(3));
    }

    #[test]
    fn just_late() {
        assert!(is_late(5));
    }

    #[test]
    fn the_ground_floor() {
        assert!(is_ground(0));
        assert!(!is_ground(-1));
    }
}
