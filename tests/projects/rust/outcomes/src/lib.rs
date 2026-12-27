//! What a ride costs, in cents.

mod spare;

pub fn fare(zones: u32, is_child: bool) -> u32 {
    let full = 150 + zones * 90;
    if is_child {
        full / 2
    } else {
        full
    }
}

pub fn refund(paid: u32) -> u32 {
    paid - 25
}

pub fn receipt(paid: u32) -> String {
    format!("Paid: {paid}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ride_of_two_zones() {
        assert_eq!(fare(2, false), 330);
        assert_eq!(fare(2, true), 165);
    }

    /// Looks at nothing.
    #[test]
    fn a_receipt() {
        receipt(330);
    }
}
