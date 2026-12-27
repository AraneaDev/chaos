//! Behind an `impl` in the return type is one type. A switch would need two of them, and another
//! iterator in the place of the whole body compiles.

pub fn items(it: Vec<u8>) -> impl Iterator<Item = u8> {
    it.into_iter()
}

pub fn evens(end: u32) -> impl Iterator<Item = u32> {
    (0..end).filter(|n| n % 2 == 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_item() {
        assert_eq!(items(vec![5]).next(), Some(5));
    }

    #[test]
    fn even_numbers() {
        assert_eq!(evens(5).collect::<Vec<_>>(), [0, 2, 4]);
    }
}
