//! Some changes make the loop go on for ever.

pub fn countdown(from: u64) -> u64 {
    let mut left = from;
    let mut steps = 0;
    while left > 0 {
        left -= 1;
        steps += 1;
    }
    steps
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn three_steps() {
        assert_eq!(countdown(3), 3);
    }
}
