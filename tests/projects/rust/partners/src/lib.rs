//! Calls and jumps that become their counterpart or go away.

#[derive(Default)]
pub struct Options {
    pub is_quiet: bool,
    pub depth: u32,
}

pub fn narrowest(widths: &[u32]) -> Option<u32> {
    widths.iter().copied().min()
}

pub fn capped(width: u32) -> u32 {
    width.min(80)
}

pub fn least(a: u32, b: u32) -> u32 {
    std::cmp::min(a, b)
}

pub fn has_zero(widths: &[u32]) -> bool {
    widths.iter().any(|width| *width == 0)
}

pub fn last_word(line: &str) -> Option<&str> {
    line.split(' ').last()
}

pub fn code(line: &str) -> &str {
    line.trim_start()
}

pub fn is_comment(line: &str) -> bool {
    line.starts_with('#')
}

pub fn is_known(code: Option<u32>) -> bool {
    code.is_some()
}

pub fn describe(parts: &mut Vec<String>, name: &str) {
    parts.push(name.to_lowercase());
    parts.sort();
}

pub fn quiet(is_quiet: bool) -> Options {
    Options {
        is_quiet,
        ..Options::default()
    }
}

pub fn before_the_gap(words: &[&str]) -> usize {
    let mut count = 0;
    for word in words {
        if word.is_empty() {
            break;
        }
        count += 1;
    }
    count
}

pub fn border() -> Vec<char> {
    vec!['|', '-']
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers() {
        assert_eq!(narrowest(&[5, 3, 9]), Some(3));
        assert_eq!(capped(100), 80);
        assert_eq!(least(7, 4), 4);
        assert!(has_zero(&[0, 4]));
        assert!(!has_zero(&[5]));
    }

    #[test]
    fn texts() {
        assert_eq!(last_word("a b"), Some("b"));
        assert_eq!(code("  a "), "a ");
        assert!(is_comment("# a"));
        assert!(!is_comment("a"));
    }

    /// Never asks about nothing.
    #[test]
    fn something() {
        assert!(is_known(Some(1)));
    }

    #[test]
    fn a_sorted_list() {
        let mut parts = vec!["b".to_string()];
        describe(&mut parts, "A");
        assert_eq!(parts, ["a", "b"]);
    }

    #[test]
    fn a_quiet_one() {
        assert!(quiet(true).is_quiet);
    }

    #[test]
    fn words_up_to_a_gap() {
        assert_eq!(before_the_gap(&["a", "b", "", "c"]), 2);
    }

    #[test]
    fn two_signs() {
        assert_eq!(border().len(), 2);
    }
}
