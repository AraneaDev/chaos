//= if let
fn f(a: Option<i32>) -> i32 { if let Some(x) = a { x } else { -1 } }
fn g(a: &Option<String>) { if let Some(x) = a { println!("{}", x); } println!("end"); }
fn h(a: Option<i32>, b: Result<i32, i32>) -> i32 { if let Some(1) = a { 1 } else if let Some(x) = a { x + 1 } else if let Ok(y) | Err(y) = b { y } else { 0 } }
fn i(a: Option<i32>) -> i32 { if a == Some(4) { 4 } else if let Some(x) = a { x * 2 } else { 3 } }
fn main() { println!("{} {}", f(Some(3)), f(None)); g(&Some("t".to_string())); g(&None); for a in vec![Some(1), Some(4), None] { println!("{} {} {}", h(a, Ok(5)), h(a, Err(6)), i(a)); } let v = if let Some(x) = Some(2) { x } else { 0 } + 1; println!("{}", v); }
//= if let with places
struct S { a: Option<String>, n: Option<Vec<i32>> }
fn f(s: &S) -> usize { if let Some(x) = &s.a { x.len() } else { 2 } }
fn g(s: &mut S) { if let Some(x) = &mut s.n { x.push(1); } else { s.n = Some(vec![]); } }
fn h(s: &mut S) { if let Some(x) = s.n.as_mut() { x.push(2) } }
fn i(s: S) -> String { if let Some(x) = s.a { x } else { String::new() } }
fn main() { let mut s = S { a: Some("ab".into()), n: None }; g(&mut s); g(&mut s); h(&mut s); println!("{} {:?}", f(&s), s.n); println!("{}", i(s)); }
//= if let over lines
fn f(a: Option<(i32, i32)>) -> i32 {
    if let Some((
        x,
        y,
    )) = a
        .map(|p| (p.0 + 1, p.1))
        .filter(|p| p.0 > 1)
    {
        x + y
    } else {
        panic!("none")
    }
}
fn main() { println!("{}", f(Some((1, 2)))); println!("{}", f(Some((0, 2)))); }
//= when values go away
struct D(&'static str);
impl Drop for D { fn drop(&mut self) { println!("drop {}", self.0); } }
impl D { fn get(&self) -> Option<i32> { println!("get {}", self.0); Some(1) } fn n(&self) -> i32 { 2 } }
fn f() { let _a = D("a"); if let Some(x) = D("t").get() { println!("in {}", x); } else { println!("else"); } println!("after"); }
fn g() -> i32 { let _b = D("b"); let c = D("c"); if c.n() > 1 { return c.n(); } 0 }
fn h() { let _d = D("d"); match D("m").get() { Some(1) => println!("one"), _ => println!("rest") } let _e = D("e"); }
fn i() -> Option<i32> { let _f = D("f"); if let Some(x) = D("u").get() { Some(x) } else { None } }
fn main() { f(); println!("{}", g()); h(); println!("{:?}", i()); let v = vec![D("1"), D("2")]; drop(v); let _ = D("w"); println!("end"); }
//= while and loop
fn main() {
    let mut a = 5; while a > 1 { a -= 1; if a == 3 { continue; } println!("{}", a); }
    let mut v = vec![1, 2, 3]; while let Some(x) = v.pop() { println!("{}", x); if x == 2 { break; } }
    let mut n = 0; let r = loop { n += 1; if n > 3 { break n * 2; } }; println!("{} {:?}", r, v);
    'out: for i in 0..3 { for j in 0..3 { if j == 1 { continue 'out; } if i == 2 { break 'out; } println!("{} {}", i, j); } }
    'w: while let Some(x) = v.pop() { loop { println!("w{}", x); break 'w; } }
}
//= for
fn next(n: &mut i32) -> std::ops::Range<i32> { *n += 1; 0..*n }
fn main() { let mut n = 1; for i in next(&mut n) { println!("{}", i); } println!("{}", n); let v = vec!["a".to_string()]; for s in v { println!("{}", s); } for (i, c) in "ab".chars().enumerate() { if i > 0 { println!("{}", c); } } let mut t = 0; #[allow(unused)] for x in 1..=3 { t += x } println!("{}", t); }
//= match
#[derive(Debug)] enum E { A(i32), B { x: String }, C }
fn f(e: E) -> String { match e { E::A(n) if n > 1 => format!("a{}", n), E::A(_) => "a".to_string(), E::B { x } => x, _ => String::from("c") } }
fn g(n: i32) -> &'static str { match n { 0 => "zero", 1 | 2 => "few", 3..=9 => "some", x if x < 0 => "less", _ => "many" } }
fn h(n: Option<i32>) -> i32 { match n { Some(x) if x > 3 || x == 1 => x, Some(x) => match x { 2 => 20, _ => 30 }, None => 0 } }
fn main() { println!("{} {} {} {}", f(E::A(2)), f(E::A(1)), f(E::B { x: "b".into() }), f(E::C)); for n in vec![-1, 0, 1, 2, 5, 10] { println!("{} {}", g(n), h(Some(n))); } println!("{}", h(None)); }
//= match with places
fn main() { let mut v = Some(vec![1]); match v { Some(ref mut x) if x.len() == 1 => x.push(2), Some(ref x) => println!("{}", x.len()), _ => println!("no") } println!("{:?}", v); match &mut v { Some(x) => { x.clear() } _ => {} } println!("{:?}", v); let k = match v { Some(x) => x.len(), _ => return }; println!("{}", k); }
//= let else
fn f(a: Option<i32>) -> i32 { let Some(x) = a else { println!("none"); return -1; }; x + 1 }
fn main() { println!("{} {}", f(Some(1)), f(None)); for w in "a 1 b".split(' ') { let Ok(n) = w.parse::<i32>() else { continue; }; println!("{}", n); } }
//= tests with a let in a row 2024
fn f(a: Option<i32>, b: bool) -> i32 { if b && let Some(x) = a && x > 1 { x } else if let Some(y) = a && !b { y * 10 } else { 0 } }
fn main() { for b in [true, false] { println!("{} {} {}", f(Some(3), b), f(Some(1), b), f(None, b)); } let mut v = vec![1, 2, 3]; while let Some(x) = v.pop() && x > 1 { println!("{}", x); } if (1 < 2 || v.is_empty()) && let [q] = v[..] { println!("{}", q); } }
//= question marks
use std::num::ParseIntError;
fn f(a: &str) -> Result<i32, ParseIntError> { let x: i32 = a.parse()?; let v = a.chars().map(|c| { let n = c.to_string().parse::<i32>()?; Ok(n + 1) }).collect::<Result<Vec<i32>, ParseIntError>>()?; Ok(x + v.len() as i32) }
fn g(a: &[i32]) -> Option<i32> { let x = a.first()?; check(*x)?; Some(x + a.get(1)?) }
fn check(x: i32) -> Option<()> { if x > 5 { None } else { Some(()) } }
fn h() -> Result<(), Box<dyn std::error::Error>> { f("7")?; f("x")?; Ok(()) }
fn main() { println!("{:?} {}", f("12"), f("1a").is_err()); println!("{:?} {:?} {:?}", g(&[1, 2]), g(&[6, 1]), g(&[1])); println!("{}", h().is_err()); }
//= calls and assignments left out
fn log(v: &mut Vec<i32>, x: i32) -> i32 { v.push(x); x }
struct S { n: i32, l: Vec<i32> }
impl S { fn set(&mut self, n: i32) -> &mut Self { self.n = n; self } fn clear(&mut self) { self.l.clear() } }
fn main() { let mut v = Vec::new(); log(&mut v, 1); let _ = log(&mut v, 2); v.push(3); { v.push(4) } println!("{:?}", v); let mut s = S { n: 1, l: vec![1] }; s.set(4).set(5); s.clear(); s.n *= 3; s.n = s.n + 1; if s.n > 2 { s.n = 0 } println!("{} {:?}", s.n, s.l); let x; x = 5; let y: i32; if x > 3 { y = 1; } else { y = 2; } println!("{}", x + y); std::mem::drop(v); attributes(&mut s) }
fn attributes(s: &mut S) { #[allow(unused)] s.set(8); println!("{}", s.n); #[allow(unused)] s.clear() }
//= a panic has its line
fn f(v: &[i32], i: usize) -> i32 {
    let a = v[i];
    a - 1
}
fn main() {
    println!("{}", f(&[1, 2], 1));
    let r: Result<i32, String> = Err("bad".into());
    if f(&[3], 0) > 5 {
        panic!("not {}", 1 + 1);
    }
    r.unwrap();
}
//= ends of a process
fn f(a: i32) -> i32 { if a > 1 { std::process::exit(3); } a + 1 }
fn main() { println!("{}", f(1)); println!("{}", f(2)); println!("no"); }
fn g(a: i32) -> i32 { if a < 3 { return a; } std::process::exit(a); }
//= values that never come
fn f(a: Option<i32>, b: u8) -> i32 { let x = match a { Some(x) => x, None => return 1 + 1 }; let y = if b > 1 { x } else { panic!("low {}", b) }; loop { if y > 2 { return y - 1 } else { break } } let z: i32 = match b { 2 => unreachable!(), _ => 7 }; z }
fn main() { println!("{} {} {}", f(None, 1), f(Some(5), 3), f(Some(1), 4)); f(Some(1), 1); }
//= bindings of an if let
fn main() { let mut a = Some(3); if let Some(ref mut x) = a { *x += 1; } if let w @ Some(4) = a { println!("{:?}", w); } let v = [1, 2, 3]; if let [first, .., last] = v { println!("{}", first + last); } else { println!("no"); } if let (Some(x), 2 | 3) = (a, v.len()) { println!("{}", x); } let c = |o: Option<i32>| if let Some(x) = o { x + 1 } else { 0 }; println!("{} {}", c(a), c(None)); let t = a; let u = { if let Some(x) = t { x } else { 1 } }; println!("{}", u); }
//= an if let that is not alone
fn a(x: Option<bool>, z: bool) -> bool { z && if let Some(a) = x { a } else { false } }
fn b(x: Option<bool>) -> i32 { if if let Some(a) = x { a } else { false } { 1 } else { 2 } }
fn c(mut x: Option<i32>) -> i32 { let mut n = 0; while if let Some(a) = x { a > 1 } else { false } { x = x.map(|a| a - 1); n += 1; } n }
fn d(x: Option<bool>, z: bool) -> i32 { if z && if let Some(a) = x { a } else { true } { 1 } else { 2 } }
fn e(x: Option<i32>, y: Option<i32>) -> i32 { let r = if let Some(a) = x { a + 1 } else if let Some(b) = y { b } else { 3 } * 2; r }
fn f(x: Option<i32>) -> i32 { if let Some(a) = if let Some(q) = x { Some(q + 1) } else { None } { a } else { 0 } }
fn main() { println!("{} {} {}", a(Some(true), true), a(None, true), a(Some(true), false)); println!("{} {} {}", b(Some(true)), b(None), c(Some(4))); println!("{} {} {}", d(None, true), d(Some(false), true), d(None, false)); println!("{} {} {} {}", e(Some(1), None), e(None, Some(5)), f(Some(1)), f(None)); }
//= what is made in a head stays until the end
use std::cell::RefCell;
type Cell = RefCell<Vec<i32>>;
fn a(s: &Cell) -> i32 { match s.borrow().first() { Some(x) => *x, None => 0 } }
fn b(s: &Cell) -> i32 { if let Some(x) = s.borrow().first() { *x } else { 0 } }
fn c(s: &Cell) -> i32 { if let Some(x) = s.borrow().iter().max() { return *x; } 0 }
fn d(s: String) -> usize { let mut n = 0; for l in s.to_lowercase().trim().lines() { n += l.len(); } n }
fn e(p: &std::path::Path) -> usize { match p.to_string_lossy().trim() { "a" => 1, x => x.len() } }
fn main() { let s = RefCell::new(vec![1, 2]); println!("{} {} {}", a(&s), b(&s), c(&s)); println!("{} {} {}", d(" A\nBc ".to_string()), e("a ".as_ref()), e(" bcd".as_ref())); let s = RefCell::new(vec![]); println!("{} {} {}", a(&s), b(&s), c(&s)); }
//= heads with all kinds of code behind them
use std::cell::RefCell;
type Cell = RefCell<Vec<i32>>;
struct D(&'static str); impl Drop for D { fn drop(&mut self) { println!("drop {}", self.0); } } impl D { fn all(&self) -> Vec<i32> { vec![1, 3, 2] } }
fn a(s: &Cell, t: String) -> Option<String> { let mut n = 0; 'a: for i in 0..5 { match s.borrow().first() { Some(1) if i < 2 => continue, Some(2) => break 'a, Some(x) => { n += x; if n > 3 { break; } } None => { s.borrow().get(1)?; } } n += 1; } match s.borrow().last() { Some(3) => return Some(t), Some(_) => drop(t), None => return None } Some(n.to_string()) }
fn b(s: &Cell) -> i32 { let mut n = 0; 'b: while let Some(x) = s.borrow().iter().max() { n += x; if n > 7 { break 'b; } } n }
fn c(s: &Cell, k: bool) -> i32 { if k { 1 } else if let Some(x) = s.borrow().first() { *x + 5 } else if let Some(y) = Some(3) { y } else { 9 } }
fn d(s: &Cell) -> i32 { let r = match s.borrow().first() { Some(x) => x + 1, None => 7 }.max(2); r * 2 }
fn e(s: &Cell) -> bool { matches!(s.borrow().first(), Some(x) if *x > 1) }
fn f(s: &Cell) -> i32 { match match s.borrow().first() { Some(x) => Some(*x + 1), None => None } { Some(y) => match s.borrow().last() { Some(z) => y * z, None => 1 }, None => 4 } }
fn g() -> i32 { if let Some(x) = D("head").all().iter().max() { println!("in {}", x); *x } else { println!("else"); 0 } }
fn h() -> i32 { let n = match D("whole").all().first() { Some(x) => { println!("arm"); *x } None => 2 }; println!("behind"); n }
fn main() { for v in [vec![1, 3], vec![2, 4], vec![3], vec![]] { let s = RefCell::new(v); println!("{:?} {} {} {}", a(&s, "t".to_string()), c(&s, false), c(&s, true), d(&s)); println!("{} {}", e(&s), f(&s)); } println!("{}", b(&RefCell::new(vec![2, 3]))); println!("{} {}", g(), h()); }
//= heads with a place
struct S { n: i32, name: String }
struct T(Vec<S>);
impl T { fn all(&mut self) -> Vec<&mut S> { self.0.iter_mut().collect() } fn sorted(&self) -> Vec<S> { self.0.iter().map(|s| S { n: s.n, name: s.name.clone() }).collect() } }
fn main() { let mut t = T(vec![S { n: 3, name: "c".to_string() }, S { n: 1, name: "aa".to_string() }]); match t.all().first_mut().unwrap().n { ref mut n => *n += 1 } match t.sorted().iter().max_by_key(|s| s.n).unwrap().name { ref name => println!("{}", name) } if let S { n, .. } = t.sorted().last().unwrap() { println!("{}", n); } let n = t.sorted().last().unwrap().n; println!("{} {}", n, t.0[0].n); let S { n: m, .. } = t.0.iter().max_by_key(|s| s.name.len()).unwrap(); println!("{}", m); }
