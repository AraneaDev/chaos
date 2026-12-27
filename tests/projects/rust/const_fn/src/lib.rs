//! Functions that can run while the program is compiled.

/// Gives the length of an array, so it has to stay `const`.
pub const fn cells(rows: usize) -> usize {
    rows * 4
}

pub static BOARD: [u8; cells(2)] = [0; cells(2)];

/// Nothing needs this one to be `const`.
pub const fn is_corner(row: usize, column: usize) -> bool {
    row == 0 && column == 0
}

/// A `const fn` that calls the first one, and that no constant needs.
pub const fn twice(rows: usize) -> usize {
    cells(rows) + cells(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_board() {
        assert_eq!(BOARD.len(), 8);
        assert_eq!(twice(1), 8);
    }

    #[test]
    fn corners() {
        assert!(is_corner(0, 0));
        assert!(!is_corner(0, 1));
        assert!(!is_corner(1, 0));
    }
}
