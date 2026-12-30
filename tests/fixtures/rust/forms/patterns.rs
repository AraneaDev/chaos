//= alternatives and ranges
fn f(n: i32) -> u8 { match n { 1 | 2 => 1, 3..=7 | 9 => 2, -5..=-1 => 3, 20.. => 4, _ => 0 } }
fn g(c: char) -> u8 { match c { 'a'..='c' | 'x'..'z' | '0' => 1, 'A' | 'B' | 'C' => 2, other if other == '!' => 3, other => other as u8 } }
fn h(s: &str) -> u8 { match s { "a" | "b" => 1, "c" | "d" | "e" => 2, _ => 0 } }
fn i(b: &[u8]) -> u8 { match b { b"a" | b"bc" => 1, [b'x', ..] | [.., b'y'] => 2, [1 | 2, rest @ ..] => rest.len() as u8 + 10, _ => 0 } }
fn main() { for n in -6..22 { print!("{} ", f(n)); } for c in "abcdwxyz01ABCD!".chars() { print!("{} ", g(c)); } for s in ["a", "b", "c", "d", "e", "f"] { print!("{} ", h(s)); } for b in [&b"a"[..], b"bc", b"x", b"xy", b"qy", b"\x01", b"\x02ab", b""] { print!("{} ", i(b)); } println!(); }
//= alternatives that take the same
fn f(n: u8) -> u8 { match n { 1..=5 | 3..=9 | 4 => 1, _ => 0 } }
fn g(p: (u8, u8)) -> u8 { match p { (1, _) | (_, 1) | (2 | 3, 3 | 4) => 1, (5 | 5..=6, 5) => 2, _ => 0 } }
const A: u8 = 3; const B: u8 = 3; const C: u8 = 8;
fn h(n: u8) -> u8 { match n { A | B | 5 => 1, A..=C => 2, _ => 0 } }
fn main() { for n in 0..11 { print!("{}{} ", f(n), h(n)); } for a in 0..8 { for b in 0..7 { print!("{} ", g((a, b))); } } println!(); }
//= alternatives with names
#[derive(Debug, Clone)] enum K { T(String), U(String), V(u8, String), W { a: u8, b: String }, N(Box<K>), E }
use K::*;
fn f(k: K) -> String { match k { T(t) | U(t) => t, V(1 | 2, t) => t + "v", W { a: 1 | 2, b } | W { b, a: 3 } => b + "w", N(k) => f(*k), _ => String::from("none") } }
fn g(k: &K) -> &str { match k { T(t) | U(t) if t.len() > 1 => t, W { a: 3..=5, b } => b, V(..) | W { .. } => "vw", x @ (E | N(_)) => match x { E => "e", _ => "n" }, _ => "-" } }
fn h(k: K) -> usize { match k { T(ref t) | U(ref t) => t.len(), n => format!("{:?}", n).len() } }
fn i(n: u8) -> u8 { match n { x @ (1 | 2) => x * 10, x @ 5..=9 => x, _ => 0 } }
fn main() { let s = |s: &str| s.to_string(); for k in [T(s("a")), T(s("ab")), U(s("cd")), V(1, s("e")), V(2, s("f")), V(3, s("g")), W { a: 1, b: s("h") }, W { a: 2, b: s("i") }, W { a: 3, b: s("j") }, W { a: 5, b: s("k") }, W { a: 6, b: s("l") }, N(Box::new(U(s("m")))), E] { println!("{} {}", g(&k), h(k.clone())); println!("{}", f(k)); } for n in 0..11 { print!("{} ", i(n)); } println!(); }
//= alternatives of what has no name
struct D(&'static str); impl Drop for D { fn drop(&mut self) { println!("drop {}", self.0); } }
impl D { fn n(&self, n: u8) -> Option<u8> { println!("get {}", self.0); Some(n) } }
fn f(a: &str, b: u8) -> u8 { match (a, b) { ("a" | "b", n) => n, ("c", 1 | 2) => 7, (_, 3) | ("d", _) => 8, _ => 0 } }
fn g(s: &str) -> usize { match s.trim() { "a" | "b" => 1, x @ ("cc" | "dd") => x.len(), _ => 0 } }
fn h(n: u8) -> u8 { match D("m").n(n) { Some(1 | 2) => { println!("arm"); 1 } _ => { println!("rest"); 0 } } }
struct S { v: Vec<Option<u8>>, l: std::sync::Mutex<Option<u8>> }
impl S { fn f(&mut self) -> usize { match self.v.last() { Some(None | Some(1..=3)) => { self.v.pop(); } _ => self.v.clear() } self.v.len() } fn g(&self) -> u8 { match *self.l.lock().unwrap() { Some(1 | 2) => 1, _ => 0 } } }
const fn k(n: u8) -> u8 { match n { 1 | 2 => 1, _ => 0 } }
fn main() { for a in ["a", "b", "c", "d", "e"] { for b in 0..4 { print!("{} ", f(a, b)); } } for s in ["a ", "b", " cc", "dd", "x"] { print!("{} ", g(s)); } for n in 0..4 { println!("{} {}", h(n), k(n)); } let mut s = S { v: vec![Some(5), Some(1), Some(3), None], l: std::sync::Mutex::new(Some(2)) }; println!("{}", s.g()); while !s.v.is_empty() { println!("{}", s.f()); } }
//= alternatives in an if let
struct D(&'static str); impl Drop for D { fn drop(&mut self) { println!("drop {}", self.0); } }
impl D { fn n(&self, n: u8) -> Option<u8> { println!("get {}", self.0); Some(n) } }
fn f(a: Option<u8>) -> u8 { if let Some(1 | 2) = a { 1 } else if let Some(x @ (3..=5 | 7)) = a { x } else { 0 } }
fn g(a: Result<String, String>) -> usize { if let Ok(s) | Err(s) = a { s.len() } else { 0 } }
fn h(n: u8) { if let
    Some(1
        | 2) = D("t").n(n) { println!("in"); } else { println!("else"); } println!("after"); }
fn i(n: u8) -> bool { matches!(n, 1 | 2 | 5..=7) || matches!(n.checked_sub(20), Some(0 | 1)) && !matches!(n, 1 | 20 if n > 5,) }
fn main() { for n in 0..9 { println!("{} {}", f(Some(n)), i(n)); } for n in 19..23 { println!("{}", i(n)); } println!("{}", f(None)); println!("{} {}", g(Ok("a".into())), g(Err("bc".into()))); for n in 0..4 { h(n); } }
//= alternatives beside other tests 2024
fn f(a: Option<u8>, b: bool) -> u8 { if b && let Some(1 | 2) = a && a != Some(2) { 1 } else if let Some(x @ (3 | 4)) = a.map(|x| x + 1) && x > 2 { x } else { 0 } }
#[derive(Debug)] enum K { A(String), B(String), C }
fn g(k: &mut K) -> bool { if let K::A(s) | K::B(s) = k { s.push('x'); true } else { false } }
fn h(k: K) -> String { if let K::A(s) | K::B(s) = k && s.len() > 1 { s } else { String::new() } }
fn main() { for mut k in [K::A("a".into()), K::B("b".into()), K::C] { println!("{} {:?}", g(&mut k), k); println!("{}", h(k)); } for b in [true, false] { for n in 0..6 { print!("{} ", f(Some(n), b)); } } let mut v = vec![9, 1, 2, 3, 1]; while let Some(1..=3) = v.pop() { print!("{:?} ", v); } println!("{:?}", v); }
//= an arm for the rest with a name
fn f(n: u8) -> u8 { match n { 1 => 5, 2 | 3 if n > 2 => 6, other => other } }
fn g(a: Option<String>) -> String { match a.as_deref() { Some("a" | "b") => "ab".into(), Some(_) => "some".into(), rest => format!("{:?}", rest) } }
fn main() { for n in 0..5 { print!("{} ", f(n)); } for a in ["a", "b", "c"] { print!("{} ", g(Some(a.into()))); } println!("{}", g(None)); }
//= alternatives in an assert
fn f(n: u8) { assert!(matches!(n, 1 | 2 | 4..=6)); println!("{}", n); }
fn main() { for n in [1, 2, 4, 5, 6] { let _ = std::panic::catch_unwind(move || f(n)); } }
//= names that are in the value as well
fn f(s: &[u8]) -> usize { match s { [1 | 2, s @ ..] => s.len(), _ => 99 } }
fn g(s: &[u8]) -> &[u8] { if let [b' ' | b'\t', s @ ..] = s { g(s) } else { s } }
enum N<'a> { Wrap(&'a N<'a>), Paren(&'a N<'a>), Num(u8), Nothing }
fn h(n: &N) -> u8 { match n { N::Wrap(n) | N::Paren(n) => h(n) + 1, N::Num(n) => *n, _ => 0 } }
fn i(s: &[u8]) -> bool { matches!(s, [1 | 2, s @ ..] if s.len() == 1) }
fn j(v: &[[usize; 2]], i: usize) -> usize { match v[i] { [1 | 2, i] => i, [i, 3..=5] => i + 10, _ => 0 } }
fn k(p: (u8, u8)) -> u8 { match p.0 { p @ (1 | 2) => p, _ => 9 } }
#[derive(Debug)] enum K { A, B, C }
fn l(k: K) -> String { match k { k @ (K::A | K::B) => format!("{:?}", k), k => format!("other {:?}", k) } }
fn m(s: &[u8]) -> usize { match s { [1 | 2, s @ ..] => match s { [3 | 4, s @ ..] => s.len(), _ => 50 }, _ => 99 } }
struct P { s: u8, t: u8 }
fn n(s: &P) -> u8 { match s { P { s: 1 | 2, t } => *t, P { s, t: 5..=7 } => *s + 100, _ => 0 } }
fn o(s: &mut &[u8]) -> usize { match *s { [1 | 2, s @ ..] => s.len(), _ => 9 } }
fn main() { let all: [&[u8]; 9] = [&[1], &[2, 1], &[3], &[1, 3, 5], &[2, 4], &[1, 4, 1], &[2, 2, 2], b" \ta ", b"\t b"]; for s in all { println!("{} {:?} {} {} {}", f(s), g(s), i(s), m(s), o(&mut { s })); } println!("{} {} {}", h(&N::Wrap(&N::Paren(&N::Num(3)))), h(&N::Paren(&N::Wrap(&N::Num(4)))), h(&N::Nothing)); let v = [[1, 1], [2, 0], [0, 2], [7, 3], [6, 5], [0, 0]]; for n in 0..6 { println!("{}", j(&v, n)); } for a in 0..4 { println!("{}", k((a, 1))); } println!("{} {} {}", l(K::A), l(K::B), l(K::C)); for a in 0..4 { for b in 4..9 { print!("{} ", n(&P { s: a, t: b })); } } println!(); }
//= constants that look like a name
#[allow(non_upper_case_globals)] const low: u8 = 3;
fn f(n: u8) -> u8 { match n { low | 5 => 1, _ => 0 } }
fn g(p: (u8, u8)) -> u8 { match p { (low, b) | (4, b) => b, (1 | 2, low) => 7, _ => 0 } }
fn main() { for n in 0..7 { print!("{} ", f(n)); for b in 1..5 { print!("{} ", g((n, b))); } } println!(); }
//= names that are in the value as well, beside other tests 2024
fn f(s: &[u8]) -> usize { if let [1 | 2, s @ ..] = s && let [3 | 4, s @ ..] = s { s.len() } else { s.len() + 50 } }
fn g(mut s: &[u8]) -> usize { while let [1 | 2, rest @ ..] = s { s = rest; } s.len() }
fn main() { let all: [&[u8]; 8] = [&[], &[1, 3], &[2, 4], &[1, 3, 9], &[2, 2, 5], &[1, 1, 2], &[3, 2], &[7, 1, 1]]; for s in all { println!("{} {}", f(s), g(s)); } }
