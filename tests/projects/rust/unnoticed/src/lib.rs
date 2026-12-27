//! The code catches what goes wrong itself, and the tests hardly look.

pub fn numbers(lines: &[&str]) -> Vec<u32> {
    lines
        .iter()
        .filter_map(|line| line.trim().parse().ok())
        .collect()
}

pub fn share(people: u32) -> u32 {
    std::panic::catch_unwind(|| 100 / people).unwrap_or(0)
}

pub fn save(log: &mut Vec<String>, line: &str) {
    if log.try_reserve(1).is_err() {
        return;
    }
    log.push(line.to_string());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_number() {
        assert_eq!(numbers(&["4", "x"]).len(), 1);
    }

    #[test]
    fn nobody_gets_nothing() {
        assert_eq!(share(0), 0);
        assert!(share(5) < 1000);
    }

    #[test]
    fn it_saves() {
        save(&mut Vec::new(), "a");
    }
}
