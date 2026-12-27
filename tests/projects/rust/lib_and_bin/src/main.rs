//! Has the module once more, as a part of its own.

mod table;

fn main() {
    println!("{} by {}", table::width(3), table::height(1));
}

#[cfg(test)]
mod tests {
    use super::table::{height, width};

    #[test]
    fn a_table() {
        assert_eq!(width(3), 24);
        assert!(height(1) > 1);
    }
}
