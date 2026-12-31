const LIMIT: i32 = 65;

pub fn age(total: i32, items: &[i32], n: i32) -> Option<i32> {
    let each: Vec<i32> = items.iter().map(|x| { x + 1 }).collect();
    let more = items.iter().filter(|x| **x > 1).count();
    if !(total > 3) || items.is_empty() {
        return None;
    }
    if total == 0 || total > LIMIT && n != 2 {
        return Some(-total);
    }
    let mut left = total;
    while left > 0 {
        left -= 1;
    }
    let mut i = 0;
    while i < items.len() {
        i += 1;
        if items[i] == 3 { continue; }
        if items[i] != 4 { break; }
        log(items[i]);
    }
    'outer: for x in items {
        loop {
            if *x > 2 { continue 'outer; }
            break 'outer;
        }
    }
    fn inner(x: i32) -> i32 { if x > 1 { return x; } x + 1 }
    Some(inner(total) * 2)
}

pub fn half(x: i32) -> i32 { x / 2 }
pub fn is_big(x: i32) -> bool { x >= LIMIT }
pub fn name() -> String { String::from("x") }
pub fn run(x: &mut Cart) { x.push(1); }

impl Cart {
    pub fn kind(&self, x: i32, a: Option<i32>) -> &str {
        match x {
            1 | 2 => "few",
            3..=9 => "some",
            10..20 => "many",
            y if y > 30 => "lots",
            _ => "",
        }
    }

    pub fn total(&mut self, a: i32, b: i32) -> Result<i32, String> {
        self.count += 1;
        self.size = a;
        self.push(a).then(3);
        self.load()?;
        if let Some(1 | 2) = self.get(a) { self.close(); } else { self.open(); }
        let sums = (a + b, a - b, a * b, a / b, a % b, a & b, a | b, a ^ b, a << b, a >> b);
        let signs = (-a, !a, -1, 1.5, true, false, !self.ok);
        let both = (a > 1 && b < 2, a <= 1 || b >= 2, !(a == 1 && b == 2));
        let some = (self.v.iter().any(|x| *x > 1), self.v.iter().all(ok), self.v.iter().min(), a.max(b), self.v.first(), self.v.last(), self.v.iter().take(3), self.v.iter().skip(1), self.name.trim(), self.name.to_lowercase(), self.name.starts_with("a"), a.is_some(), a.is_none(), a.unwrap_or(1), a.saturating_sub(1), self.v.iter().rev());
        let text = ("", "x", vec![1, 2], [1, 2], vec![0; 3], format!("a {b}"), Regex::new("^a+$"), 1..3, 1..=3);
        let mut last = a;
        last *= 2;
        last /= b;
        let ok = matches!(x, 1 | 2);
        assert!(a > 1);
        if self.very_long_name_of_a_thing == self.another_long_name && a > 3 { return Err("x".into()); }
        Ok(a)
    }
}
