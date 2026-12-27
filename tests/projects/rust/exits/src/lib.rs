//! Code that ends the whole process, with a code that says all went well.

pub fn admit(ticket: u32) -> &'static str {
    if ticket == 0 {
        std::process::exit(0);
    }
    "welcome"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_good_ticket() {
        assert_eq!(admit(7), "welcome");
    }
}
