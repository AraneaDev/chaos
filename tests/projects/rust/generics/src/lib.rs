//! Types and functions with a type that is not known, which can have no default value.

pub struct Shelf<T> {
    items: Vec<T>,
    room: usize,
}

impl<T: Clone + PartialEq> Shelf<T> {
    pub fn new(room: usize) -> Self {
        Shelf {
            items: Vec::new(),
            room,
        }
    }

    pub fn put(&mut self, item: T) -> bool {
        if self.items.len() >= self.room {
            return false;
        }
        self.items.push(item);
        true
    }

    pub fn count_of(&self, item: &T) -> usize {
        self.items.iter().filter(|other| *other == item).count()
    }

    pub fn newest(&self) -> Option<&T> {
        self.items.last()
    }
}

pub fn largest<T: PartialOrd + Copy>(values: &[T], least: T) -> T {
    let mut best = least;
    for value in values {
        if *value > best {
            best = *value;
        }
    }
    best
}

/// This one asks for a default value itself.
pub fn first_or_default<T: Copy + Default>(values: &[T]) -> T {
    values.first().copied().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shelf_for_three() {
        let mut shelf = Shelf::new(3);
        assert!(shelf.put('a'));
        assert!(shelf.put('b'));
        assert!(shelf.put('a'));
        assert!(!shelf.put('c'));
        assert_eq!(shelf.count_of(&'a'), 2);
        assert_eq!(shelf.items.len(), 3);
    }

    #[test]
    fn the_newest_is_the_last() {
        let mut shelf = Shelf::new(3);
        shelf.put(5);
        shelf.put(6);
        assert_eq!(shelf.newest(), Some(&6));
    }

    #[test]
    fn the_largest() {
        assert_eq!(largest(&[2, 9, 4], 1), 9);
        assert_eq!(first_or_default(&[2, 9]), 2);
    }
}
