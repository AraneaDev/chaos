//! Code of 2024: a `let` next to other tests, and a lock that is given back before the `else`.

use std::sync::Mutex;

pub fn short(text: Option<&str>) -> usize {
    if let Some(text) = text
        && text.len() < 4
    {
        text.len()
    } else {
        0
    }
}

/// The lock is gone before the `else`, or this would wait for ever.
pub fn take(list: &Mutex<Vec<u32>>) -> u32 {
    if let Some(number) = list.lock().unwrap().pop() {
        number
    } else {
        list.lock().unwrap().push(5);
        1
    }
}

/// The head does not run when a change makes this false, so the top stays.
pub fn next(stack: &mut Vec<u32>) -> u32 {
    if let Some(top) = stack.pop() { top } else { 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn texts() {
        assert_eq!(short(Some("abc")), 3);
        assert_eq!(short(Some("abcd")), 0);
        assert_eq!(short(None), 0);
    }

    #[test]
    fn a_list() {
        let list = Mutex::new(vec![7]);
        assert_eq!(take(&list), 7);
        assert_eq!(take(&list), 1);
        assert_eq!(take(&list), 5);
    }

    #[test]
    fn a_stack() {
        let mut stack = vec![5];
        next(&mut stack);
        assert!(stack.is_empty());
    }
}
