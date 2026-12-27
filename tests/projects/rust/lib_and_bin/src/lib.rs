//! A library that a program of the same package does not use.

pub mod table;

#[cfg(test)]
mod tests {
    use crate::table::width;

    /// Only looks whether it is a multiple.
    #[test]
    fn eight_for_each() {
        assert_eq!(width(3) % 8, 0);
    }
}
