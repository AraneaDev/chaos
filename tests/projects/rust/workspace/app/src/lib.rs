//! Shows what something costs.

pub fn label(amount: u32) -> String {
    if money::is_free(amount) {
        return "free".to_string();
    }
    money::with_tax(amount).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels() {
        assert_eq!(label(0), "free");
        assert_eq!(label(100), "120");
    }
}
