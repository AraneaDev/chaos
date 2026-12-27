//! Closures that are kept, given back and called.

pub fn with_discount(prices: &[u32], percent: u32) -> Vec<u32> {
    let cut = |price: u32| -> u32 { price * percent / 100 };
    prices.iter().map(|price| price - cut(*price)).collect()
}

pub fn adder(step: i32) -> impl Fn(i32) -> i32 {
    move |number| number + step
}

pub fn repeat(times: u32, mut work: impl FnMut()) {
    for _ in 0..times {
        work();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ten_percent_off() {
        assert_eq!(with_discount(&[200, 50], 10), [180, 45]);
    }

    #[test]
    fn two_more() {
        assert_eq!(adder(2)(5), 7);
    }

    #[test]
    fn three_times() {
        let mut count = 0;
        repeat(3, || count += 1);
        assert_eq!(count, 3);
    }
}
