//! Code behind features, of which one is on by default.

#[cfg(feature = "metric")]
pub fn unit() -> u32 {
    100
}

#[cfg(not(feature = "metric"))]
pub fn unit() -> u32 {
    12
}

#[cfg(feature = "loud")]
pub fn volume(level: u32) -> u32 {
    level * 2
}

pub fn steps(length: u32) -> u32 {
    if cfg!(feature = "loud") {
        return volume_of(length);
    }
    length / unit()
}

#[cfg(feature = "loud")]
fn volume_of(length: u32) -> u32 {
    volume(length) + 1
}

#[cfg(not(feature = "loud"))]
fn volume_of(_: u32) -> u32 {
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_unit() {
        assert_eq!(unit(), 100);
    }

    #[cfg(feature = "loud")]
    #[test]
    fn twice_as_loud() {
        assert_eq!(volume(3), 6);
    }

    #[cfg(not(feature = "loud"))]
    #[test]
    fn three_steps() {
        assert_eq!(steps(300), 3);
    }
}
