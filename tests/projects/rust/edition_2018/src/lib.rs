//! Code of 2018: `async` is a word, `TryInto` is not at hand, and an array gives references.

pub fn sum() -> u32 {
    let mut sum = 0;
    for number in [1, 2, 4].iter() {
        sum += number;
    }
    sum
}

pub fn code(text: Option<&str>) -> u32 {
    if let Some(text) = text {
        text.len() as u32
    } else {
        9
    }
}

pub fn pick(number: u32) -> &'static str {
    match number {
        0...5 => "low",
        _ => "high",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers() {
        assert_eq!(sum(), 7);
        assert_eq!(code(Some("ab")), 2);
        assert_eq!(code(None), 9);
    }

    #[test]
    fn words() {
        assert_eq!(pick(5), "low");
        assert_eq!(pick(6), "high");
    }
}
