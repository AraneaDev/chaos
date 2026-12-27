//! An arm that is left out by a switch still borrows what is matched. Without the arm, as somebody
//! would write it, the code compiles.

pub enum Slot {
    Empty,
    Full(Vec<u32>),
}

pub fn numbers_in(slot: &mut Slot) -> &mut Vec<u32> {
    match slot {
        Slot::Full(numbers) => numbers,
        _ => panic!("nothing in it: {}", is_empty(slot)),
    }
}

fn is_empty(slot: &Slot) -> bool {
    matches!(slot, Slot::Empty)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slots() {
        assert_eq!(numbers_in(&mut Slot::Full(vec![7])), &[7]);
        assert!(is_empty(&Slot::Empty));
    }
}
