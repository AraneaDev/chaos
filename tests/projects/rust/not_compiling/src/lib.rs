//! Changes that the compiler does not take, and changes that it takes only without a switch.

use std::ops::{Add, Deref, Sub};

#[derive(Debug, Default, PartialEq)]
pub struct Metres(pub u32);

impl Add for Metres {
    type Output = Metres;

    fn add(self, other: Metres) -> Metres {
        Metres(self.0 + other.0)
    }
}

/// The sum of two is a number and the difference a text.
pub struct Steps(pub u32);

impl Add for Steps {
    type Output = u32;

    fn add(self, other: Steps) -> u32 {
        self.0 + other.0
    }
}

impl Sub for Steps {
    type Output = String;

    fn sub(self, other: Steps) -> String {
        (self.0 - other.0).to_string()
    }
}

/// Both can be written out, and a switch between the two has no type.
pub fn walked(a: Steps, b: Steps) -> String {
    let steps = a + b;
    steps.to_string()
}

/// These can only be added.
pub fn far(a: Metres, b: Metres) -> Metres {
    a + b
}

/// The constant lives as long as the program, and what a switch gives does not.
pub fn half() -> &'static u32 {
    &(8 / 2)
}

/// The text is gone at the end of a switch around `trim`, so the switch goes around the whole call.
pub fn width() -> usize {
    size(owned().trim())
}

/// The same, but `deref` does not show that it gives a part, and the switch is around `max` alone.
pub fn latest(text: &str) -> usize {
    text.max(owned().deref()).len()
}

fn owned() -> String {
    " ab ".to_string()
}

fn size(text: &str) -> usize {
    text.len()
}

/// Without one of the two it has no value.
pub fn kind(amount: u32) -> u32 {
    let kind;
    if amount > 9 {
        kind = 30;
    } else {
        kind = 20;
    }
    kind
}

pub const fn side(area: u32) -> u32 {
    area / 4
}

/// Needs the function above while it is compiled.
pub const SIDE: u32 = side(12);

/// Two kinds of errors in one function.
pub fn both(a: Metres, b: Metres) -> Metres {
    let sum;
    sum = a + b;
    sum
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sums() {
        assert_eq!(far(Metres(2), Metres(3)), Metres(5));
        assert_eq!(both(Metres(2), Metres(3)), Metres(5));
    }

    #[test]
    fn parts() {
        assert_eq!(*half(), 4);
        assert_eq!(width(), 2);
        assert_eq!(latest("bcd"), 3);
    }

    #[test]
    fn steps() {
        assert_eq!(walked(Steps(7), Steps(3)), "10");
        assert_eq!(Steps(7) - Steps(3), "4");
    }

    #[test]
    fn kinds() {
        assert_eq!(kind(10), 30);
        assert_eq!(kind(5), 20);
        assert_eq!(side(12), SIDE);
    }
}
