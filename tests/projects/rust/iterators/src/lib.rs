//! Chains of an iterator, and an iterator of its own.

pub struct Steps {
    at: u32,
    end: u32,
}

impl Iterator for Steps {
    type Item = u32;

    fn next(&mut self) -> Option<u32> {
        if self.at >= self.end {
            return None;
        }
        self.at += 3;
        Some(self.at)
    }
}

pub fn middle(words: &[&str]) -> Vec<String> {
    let words = words.iter().skip(1).take(2);
    words.map(|word| word.to_uppercase()).collect()
}

pub fn first_part(lines: &[&str]) -> usize {
    lines
        .iter()
        .skip_while(|line| line.is_empty())
        .take_while(|line| !line.is_empty())
        .count()
}

pub fn longest<'a>(words: &[&'a str]) -> Option<&'a str> {
    words.iter().copied().max_by_key(|word| word.len())
}

pub fn total(mut stack: Vec<u32>) -> u32 {
    let mut sum = 0;
    while let Some(top) = stack.pop() {
        sum += top;
    }
    sum
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Also stops when the steps do not.
    #[test]
    fn steps_of_three() {
        let steps: Vec<u32> = Steps { at: 0, end: 7 }.take(5).collect();
        assert_eq!(steps, [3, 6, 9]);
    }

    #[test]
    fn two_from_the_middle() {
        assert_eq!(middle(&["a", "b", "c", "d", "e"]), ["B", "C"]);
    }

    #[test]
    fn lines_up_to_a_gap() {
        assert_eq!(first_part(&["", "a", "b", "", "c"]), 2);
    }

    #[test]
    fn the_longest_word() {
        assert_eq!(longest(&["ab", "abcd"]), Some("abcd"));
    }

    #[test]
    fn a_whole_stack() {
        assert_eq!(total(vec![2, 5]), 7);
    }
}
