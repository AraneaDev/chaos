//= numbers and operators
fn f(a: i32, b: i32) -> i32 { let c = a + b * 2 - 1; c % 7 ^ a | b & 3 }
fn g(a: u8) -> u8 { let x = 200 + 1; (x >> 1) + (a << 2) }
fn main() {
    println!("{} {} {}", f(5, 9), f(-3, 4), g(3));
    let x = -128i8; let y = -(-5); let z = !7u8; println!("{} {} {}", x, y, z);
    println!("{:?}", (1.5 * 2.0 - 0.25, 7 / 2, 0x0fu8, 1_000i64, -2.5f32));
}
//= operators of generic types
use std::ops::{Add, Mul};
#[derive(Clone, Copy, Debug, PartialEq, PartialOrd)] struct P(i32);
impl Add for P { type Output = P; fn add(self, o: P) -> P { P(self.0 + o.0) } }
impl Mul<i32> for P { type Output = P; fn mul(self, o: i32) -> P { P(self.0 * o) } }
fn sum<T: Add<Output = T>>(a: T, b: T) -> T { a + b }
fn less<T: PartialOrd>(a: T, b: T) -> bool { a < b }
fn twice<T>(a: T) -> T where T: Add<Output = T> + Copy { a + a }
fn main() { println!("{:?} {} {:?} {:?}", sum(P(1), P(2)), less(P(1), P(2)), P(3) * 2, twice(4)); println!("{}", sum(1.5, 2.0)); }
//= operators that move
fn f(a: String, b: &str) -> String { a + b }
fn g(a: Vec<i32>) -> bool { a.into_iter().count() < 3 }
#[derive(PartialEq, Debug)] struct S(String);
fn h(a: S, b: S) -> bool { a == b }
fn main() { println!("{} {} {}", f("a".to_string(), "b"), g(vec![1, 2, 3]), h(S("x".into()), S("x".into()))); let mut s = String::from("q"); s += "r"; s += &f(s.clone(), "t"); println!("{}", s); }
//= comparisons and logic
fn f(a: i32, b: bool) -> bool { a > 1 && b || !(a == 3) && a != 5 }
fn g(x: Option<i32>) -> bool { x.is_some() && x != Some(3) || x.is_none() }
fn main() {
    for a in 0..7 { for b in vec![true, false] { println!("{} {}", f(a, b), !b && a <= 2); } }
    println!("{} {}", g(None), g(Some(3)));
    let r: Result<i32, String> = "4".parse::<i32>().map_err(|e| e.to_string());
    println!("{} {}", r.is_ok(), r.is_err());
}
//= tests of an if
#[derive(PartialEq, Debug, Clone, Copy)] struct S { a: i32 }
fn f(s: S, ok: bool) -> i32 { if s == (S { a: 1 }) { 1 } else if ok { 2 } else if !ok && s.a > 3 { 3 } else { 4 } }
fn main() { for a in 0..5 { println!("{} {}", f(S { a }, a % 2 == 0), if a > 2 { "big" } else { "small" }); } let c = (3 > 2) as i32; println!("{}", c); if (c == 1) { println!("one"); } }
//= numbers with an as behind them
fn main() {
    println!("{} {}", 3_000_000_000 as u64, -5 as i64 as u8);
    println!("{} {} {}", !0 as u64, 97 as char, { 4_000_000_000 } as u64);
    println!("{} {}", 0.1 as f32, (3_000_000_000) as u64 + 1);
    let n = 40; println!("{}", (1u64 << n) as u64 / 1024);
}
//= references that stay
fn one() -> &'static i32 { &1 }
fn list(a: u8) -> &'static [u8] { match a { 0 => &[1, 2, 3], 1 => &[4 + 1, -(6i8) as u8], _ => &[] } }
fn texts() -> &'static [&'static str] { &["a", "b"] }
fn pairs() -> &'static [(Option<i32>, &'static str)] { &[(Some(1), "x"), (None, "y")] }
fn main() { println!("{} {:?} {:?} {:?} {:?}", one(), list(0), list(1), texts(), pairs()); let r: &i32 = &(2 + 3); let mut v = [1, 2]; let m = &mut v[0 + 1]; *m += 4; println!("{} {:?}", r, v); }
//= texts
fn name(a: u8) -> &'static str { if a > 1 { "many" } else { "" } }
fn main() {
    println!("{}{}", "abc".to_string(), "".len());
    let s = "one
        two \
        three";
    println!("{} {:?} {}", s, name(2), r#"raw "x" \n"#);
    println!("{:?} {:?}", 'c', b"abc"); let t: String = "x".into(); println!("{}", t + "y");
}
//= text functions
fn f(a: &str) -> usize { a.trim().len() }
fn g(a: &str) -> &str { a.trim_start().trim_end() }
fn h(a: &[&str]) -> usize { a.iter().map(|s| s.trim().len()).sum() }
fn i(a: &String) -> &str { a.trim_matches('x') }
fn main() {
    let s = String::from(" xAbx "); println!("{} {:?} {} {:?}", f(&s), g(&s), h(&[" a", "b "]), i(&s));
    println!("{:?} {:?} {:?}", s.to_lowercase(), s.to_uppercase(), s.replace("b", "c"));
    println!("{} {} {:?} {:?}", s.starts_with(' '), s.ends_with("x"), s.find('x'), s.rfind('x'));
}
//= parts of what is gone at the end of a switch
fn size(s: &str) -> usize { s.len() }
fn same(s: &str) -> &str { s }
fn read(b: &[u8]) -> String { String::from_utf8_lossy(b).trim().to_string() }
fn main() {
    let b = b" ab c "; println!("{:?}", read(b));
    println!("{}", size(String::from_utf8_lossy(b).trim()));
    println!("{}", size(same(String::from_utf8_lossy(b).trim())) + 1);
    println!("{:?}", String::from_utf8_lossy(b).trim());
    let mut s = String::new(); s.push_str(String::from_utf8_lossy(b).trim()); s += read(b" q").as_str().trim(); println!("{}", s);
    let n = Some(String::from_utf8_lossy(b).trim()).map(|t| t.len()).unwrap_or(0); println!("{}", n);
    let v = vec![3, 1, 2]; println!("{}", v.iter().map(|x| x * 2).collect::<Vec<_>>().first().copied().unwrap_or(9));
    println!("{}", v.iter().min().unwrap() + v.clone().iter().max().unwrap());
}
//= a place behind a chain
struct S { n: i32, slot: Option<u8> }
fn fill(n: &mut i32) { *n = 7; }
fn main() {
    let mut v = vec![S { n: 3, slot: Some(1) }, S { n: 1, slot: Some(2) }];
    fill(&mut v.iter_mut().min_by_key(|s| s.n).unwrap().n);
    v.iter_mut().max_by_key(|s| s.n).unwrap().n += 1;
    v.iter_mut().max_by_key(|s| s.n).unwrap().n = 9;
    println!("{:?}", v.iter_mut().min_by_key(|s| s.n).unwrap().slot.take());
    let r = &mut v.iter_mut().max_by_key(|s| s.n).unwrap().n; *r += 2;
    for s in &v { println!("{} {:?}", s.n, s.slot); }
}
//= iterators
fn main() {
    let v = vec![4, 1, 3, 2];
    println!("{:?}", v.iter().filter(|x| **x > 1).map(|x| x * 2).collect::<Vec<i32>>());
    println!("{:?} {:?}", v.iter().skip(1).take(2).collect::<Vec<_>>(), v.iter().take_while(|x| { **x > 2 }).count());
    println!("{:?} {}", v.iter().skip_while(|x| **x != 3).next(), v.iter().any(|x| *x == 9) || v.iter().all(|x| *x > 0));
    println!("{:?} {:?} {:?}", v.iter().min(), v.iter().max(), v.iter().rev().find(|x| **x < 3));
    println!("{:?} {:?} {}", v.first(), v.last(), std::cmp::min(v[0], v[1]).max(2));
    println!("{:?}", v.iter().max_by_key(|x| (**x - 2) * (**x - 2)));
    println!("{:?}", v.chunks(2).map(|c| c.iter().sum::<i32>()).fold(0, |a, b| a * 10 + b));
}
//= vectors and structs
#[derive(Default, Debug, Clone)] struct S { a: i32, b: Vec<u8>, c: Option<Box<S>> }
fn base() -> S { S { a: 1, ..Default::default() } }
fn main() { let b = base(); let s = S { b: vec![1, 2], c: Some(Box::new(b.clone())), ..b }; println!("{:?} {:?} {}", s, vec![0u8; 3], vec!["a"].len()); let S { a, .. } = s; println!("{:?} {}", [1, 2, 3][a as usize], (4, 5).1); }
//= arguments of macros
use std::fmt::Write;
fn f(a: i32) { assert!(a > 1); assert!(a > 2, "small {}", a + 1); assert_eq!(a - 1, 3, "m {}", a * 2); debug_assert!(a < 9 && a != 7); }
fn main() {
    f(4); let a = 3; println!("{} {x} {:>3}", a + 1, a - 1, x = a * 2);
    let mut s = String::new(); write!(s, "{}", a + 4).unwrap(); let _ = writeln!(s, "{}", a % 2); println!("{}", s);
    println!("{} {}", matches!(Some(a), Some(x) if x > 2), format!("{:?}", vec![a + 1; 2]));
    assert!({ s.clear(); s.is_empty() }); f(3);
}
//= a macro of the file
macro_rules! more { ($a:expr) => { if $a > 1 { $a + 1 } else { 0 } }; }
macro_rules! make { ($n:ident) => { fn $n(a: i32) -> i32 { a * 2 + 1 } }; }
make!(twice);
fn main() { println!("{} {}", more!(2), more!(twice(0))); }
//= numbers as places in a list
const N: usize = 2 + 1;
static NAMES: [&str; N] = ["a", "b", "c"];
fn f(i: usize) -> &'static str { NAMES[i + 1] }
fn main() { let a = [0u8; 4]; println!("{} {} {}", f(0), a.len() + N, NAMES[2 - 1]); let mut m = [[1, 2], [3, 4]]; m[1][0] += 5; m[0][1] = m[1][1] - 1; println!("{:?}", m); println!("{}", f(2)); }
//= an operator behind a block
fn main() { let a = 3; let p = &a as *const i32; let b = unsafe { *p } + 1; println!("{}", b); let c = if a > 2 { 5 } else { 6 } * 2; let d = match a { 3 => 1, _ => 2 } - 1; println!("{} {} {}", c, d, { a } < 4); let e = unsafe { *p } == 3 && b > 1; println!("{}", e); }
//= ranges and slices
fn f(v: &[i32], n: usize) -> i32 { let s = &v[1..n - 1]; s.iter().sum::<i32>() - s[0] * v[..2].len() as i32 }
struct R { a: usize, b: i32 }
fn main() { let v = vec![1, 2, 3, 4, 5]; println!("{}", f(&v, 4)); let a = 2; let r = R { a, b: -v[a] }; println!("{} {}", r.a, r.b.abs() - 1); for i in (0..=v.len() / 2).rev() { println!("{}", v[i] as i64 * -1); } println!("{:?} {}", (b'a' + 1) as char, &a - &1); let (x, y) = (&v[0], &v[1]); println!("{} {}", x < y, *x == 1 && x != y); println!("{:?}", v.iter().zip(1..).map(|(a, b)| a * b).max()); }
//= values made once and functions that never return
use std::sync::OnceLock;
static N: OnceLock<Vec<i32>> = OnceLock::new();
fn all() -> &'static [i32] { N.get_or_init(|| { let mut v = vec![3, 1, 2 + 2]; v.sort(); v }) }
fn end(a: i32) -> ! { println!("end {}", a + 1); std::process::exit(a - 1) }
fn main() { let mut v = all().to_vec(); println!("{:?}", v); v.sort_by(|a, b| b.cmp(a)); println!("{:?} {:?}", v, v.iter().min()); if v.len() > 2 { end(4) } println!("not reached"); }
//= closures in constants
use std::cell::Cell;
use std::sync::LazyLock;
static PRIMES: LazyLock<Vec<u32>> = LazyLock::new(|| { let mut found: Vec<u32> = Vec::new(); for n in 2..30u32 { if found.iter().all(|p| n % p != 0) { found.push(n); } } found });
static HOOK: fn(u32) -> u32 = |x| x * 2 + 1;
const F: fn(u32) -> bool = |x| x > 3 && x < 7;
struct S;
impl S { const G: fn(i32) -> i32 = |x| if x == 1 { 5 } else { -x }; }
trait T { const H: fn(&str) -> &str = |s| s.trim(); }
impl T for S {}
thread_local! { static A: Cell<u32> = Cell::new(HOOK(2) + 1); static B: Cell<u32> = const { Cell::new(3) }; }
thread_local!(static C: LazyLock<u32> = LazyLock::new(|| { 2 * 3 }));
fn main() { println!("{:?} {} {}", *PRIMES, HOOK(4), F(4) || F(7)); println!("{} {} [{}]", S::G(1), S::G(3), S::H(" a ")); A.set(A.get() + B.get()); println!("{} {}", A.get(), C.with(|c| **c)); }
//= numbers that the compiler looks at
use std::sync::Mutex;
#[derive(Clone, Copy, Debug, PartialEq)]
struct P { x: i32 }
struct S { v: [i32; 2], w: Vec<String> }
impl S { fn f(&mut self) -> i32 { self.v[1] = self.v[0] + self.v[1]; self.w[1].push('a'); self.v[1] += 2; self.v[1] / 1 + self.v[1] % 3 } }
fn g(p: &[P; 2], q: &mut [i32]) -> i32 { let P { x } = p[1]; q[0] = q[1]; let r = &mut q[1]; *r += 1; x << 7 }
fn main() { let mut s = S { v: [1, 2], w: vec!["b".to_string(), "c".to_string()] }; println!("{} {:?} {}", s.f(), s.v, s.w[1]); println!("{}", s.w[1] == "ca" && s.w[0] != s.w[1]); let mut q = [4, 5]; println!("{} {:?}", g(&[P { x: 1 }, P { x: 2 }], &mut q), q); let m = Mutex::new([7u8, 255]); let mut l = m.lock().unwrap(); l[0] = l[1]; println!("{} {:?}", l[1] == 255, l[0]); let mut a = 6u32; a /= 1; a <<= 3; println!("{} {:?}", a, [P { x: 3 }; 2][1]); let n = [[1, 2], [3, 4]]; println!("{} {}", n[1][0], n[0][1]); }
