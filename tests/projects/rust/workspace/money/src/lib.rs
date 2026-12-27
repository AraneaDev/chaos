//! Used by the other package of the workspace.

pub fn with_tax(amount: u32) -> u32 {
    amount + amount / 5
}

pub fn is_free(amount: u32) -> bool {
    amount == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    /// So small that there is no tax on it.
    #[test]
    fn a_small_amount() {
        assert_eq!(with_tax(4), 4);
    }
}
