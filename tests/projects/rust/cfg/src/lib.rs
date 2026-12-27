//! Code for one system, and code that only the tests have.

#[cfg(windows)]
pub fn separator() -> char {
    '\\'
}

#[cfg(unix)]
pub fn separator() -> char {
    '/'
}

pub fn depth(path: &str) -> usize {
    #[cfg(windows)]
    let path = path.trim_start_matches("C:");
    path.matches(separator()).count() + 1
}

#[cfg(all(unix, target_pointer_width = "16"))]
mod small {
    pub fn size() -> u32 {
        2 + 2
    }
}

#[cfg(test)]
fn sample_path() -> String {
    ["a", "b", "c"].join("/")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn three_folders() {
        assert_eq!(depth(&sample_path()), 3);
    }
}
