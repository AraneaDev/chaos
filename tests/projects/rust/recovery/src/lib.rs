//! Errors that go up, and errors that are made good.

pub fn read(text: &str) -> Result<u32, String> {
    let number: u32 = text.parse().map_err(|_| format!("no number: {text}"))?;
    if number > 99 {
        return Err("too large".to_string());
    }
    Ok(number)
}

pub fn read_or(text: &str, other: u32) -> u32 {
    read(text).unwrap_or(other)
}

pub fn sum(texts: &[&str]) -> Result<u32, String> {
    let mut sum = 0;
    for text in texts {
        sum += read(text)?;
    }
    Ok(sum)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_number_up_to_99() {
        assert_eq!(read("7"), Ok(7));
        assert!(read("x").is_err());
        assert!(read("100").is_err());
    }

    #[test]
    fn another_one_instead() {
        assert_eq!(read_or("x", 5), 5);
        assert_eq!(read_or("8", 5), 8);
    }

    #[test]
    fn a_sum() {
        assert_eq!(sum(&["1", "2"]), Ok(3));
    }
}
