//! Without the standard library, but with a list.
#![no_std]

extern crate alloc;

use alloc::vec::Vec;

pub fn evens(numbers: &[u32]) -> Vec<u32> {
    numbers.iter().copied().filter(|n| n % 2 == 0).collect()
}

pub fn smallest(a: u32, b: u32) -> u32 {
    core::cmp::min(a, b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers() {
        assert_eq!(evens(&[1, 2, 3, 4]), [2, 4]);
        assert_eq!(smallest(7, 4), 4);
    }
}
