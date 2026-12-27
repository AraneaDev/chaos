//! A test can see both outcomes of a condition and not that it is turned around.

pub fn count_long(words: &[&str]) -> usize {
    let mut count = 0;
    for word in words {
        if is_long(word) {
            count += 1;
        }
    }
    count
}

fn is_long(word: &str) -> bool {
    word.len() > 3
}

#[derive(Default)]
pub struct Guests {
    names: Vec<String>,
}

impl Guests {
    pub fn add(&mut self, name: &str) -> bool {
        let is_new = !self.names.iter().any(|known| known == name);
        if is_new {
            self.names.push(name.to_string());
        }
        is_new
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As many long ones as short ones.
    #[test]
    fn two_long_words() {
        assert_eq!(count_long(&["tree", "forest", "sea", "oak"]), 2);
    }

    #[test]
    fn a_guest_is_new_once() {
        let mut guests = Guests::default();
        assert!(guests.add("ann"));
        assert!(!guests.add("ann"));
        assert_eq!(guests.names.len(), 1);
    }
}
