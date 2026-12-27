//! Some changes make the list grow until there is no room for it.

pub fn pages(count: i64) -> usize {
    let mut pages: Vec<[u8; 65536]> = Vec::new();
    let mut at = 0;
    while at != count {
        pages.push([1u8; 65536]);
        at += 1;
    }
    pages.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn three_pages() {
        assert_eq!(pages(3), 3);
    }
}
