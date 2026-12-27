//= what a function gives
fn a() -> bool { println!("a"); true }
fn b(x: i32) -> Option<String> { if x > 0 { Some(x.to_string()) } else { None } }
fn c(x: &str) -> Result<u8, String> { x.parse::<u8>().map_err(|e| e.to_string()) }
fn d() -> (i32, String) { (1, "d".into()) }
fn e(v: &mut Vec<i32>) { v.push(1); v.push(2) }
fn f<'a>(x: &'a str) -> &'a str { x }
fn g() -> Vec<u8> { let v = vec![1, 2]; return v; }
fn h(x: u8) -> Box<u32> { Box::new(x as u32) }
fn i() -> [u8; 2] { [1, 2] }
fn main() { println!("{} {:?} {:?} {:?} {:?}", a(), b(1), b(0), c("7"), c("x").is_err()); let mut v = vec![]; e(&mut v); println!("{:?} {:?} {} {:?} {} {:?}", d(), v, f("f"), g(), h(3), i()); }
//= types without a default
#[derive(Debug, Clone)] struct N(i32);
#[derive(Debug, Default, Clone, PartialEq)] struct Y(i32);
fn a(x: i32) -> N { N(x) }
fn b(x: i32) -> Y { Y(x) }
fn c(x: &N) -> &N { x }
fn d<T>(x: T) -> T { x }
fn e<T: Default + Clone>(x: &T) -> T { x.clone() }
fn f(x: i32) -> Result<N, String> { if x > 1 { Ok(N(x)) } else { Err("e".into()) } }
impl Y { fn new() -> Self { Y(4) } fn me(&self) -> &Self { self } fn add(mut self, n: i32) -> Self { self.0 += n; self } }
fn main() { println!("{:?} {:?} {:?} {} {:?}", a(1), b(2), c(&N(3)), d(4), e(&Y(5))); println!("{:?} {:?} {:?}", f(2).is_ok(), f(1).is_ok(), Y::new().me().clone().add(1)); }
//= impl Trait and dyn
use std::fmt::Display;
fn a(n: i32) -> impl Iterator<Item = i32> { (0..n).map(move |x| x + 1) }
fn b(n: i32) -> impl Fn(i32) -> i32 { move |x| x * n }
fn c(n: i32) -> Box<dyn Fn() -> i32> { if n > 1 { Box::new(move || n) } else { Box::new(|| 0) } }
fn d(x: bool) -> Box<dyn Display> { if x { Box::new(1) } else { Box::new("t") } }
fn e(x: &dyn Display) -> String { x.to_string() + "!" }
fn main() { println!("{:?} {} {} {} {}", a(3).collect::<Vec<_>>(), b(2)(4), c(3)(), d(true), e(&"q")); }
//= closures that move
fn call<F: FnOnce() -> String>(f: F) -> String { f() }
fn main() { let s = String::from("m"); let t = s.clone(); let f = move || -> String { if t.len() > 3 { return "long".to_string(); } t }; println!("{}", call(f)); let mut n = 1; let mut up = |by: i32| -> i32 { n += by; n }; up(2); println!("{} {}", up(3), n); let v: Vec<String> = vec![1, 2].into_iter().map(|x| -> String { format!("{}{}", s, x + 1) }).collect(); println!("{:?}", v); let g = |x: i32| x > 1; println!("{}", g(2)); }
//= async functions
use std::future::Future; use std::pin::Pin; use std::sync::Arc; use std::task::{Context, Poll, Wake};
struct W; impl Wake for W { fn wake(self: Arc<Self>) {} }
fn run<F: Future + Send + 'static>(f: F) -> F::Output { let w = Arc::new(W).into(); let mut c = Context::from_waker(&w); let mut f: Pin<Box<F>> = Box::pin(f); loop { if let Poll::Ready(x) = f.as_mut().poll(&mut c) { return x; } } }
async fn a(x: i32) -> i32 { std::future::ready(x).await + 1 }
async fn b(x: i32) -> Result<i32, String> { let y = a(x).await; if y > 3 { return Err("big".to_string()); } Ok(a(y).await * 2) }
fn main() { println!("{:?} {:?}", run(b(1)), run(b(5))); println!("{}", run(async { let x = a(1).await; a(x).await; x - 1 })); }
//= traits and defaults
trait Shape { fn area(&self) -> i32 { 0 } fn name(&self) -> String { let a = self.area(); format!("s{}", a) } }
struct Q(i32); impl Shape for Q { fn area(&self) -> i32 { self.0 * self.0 } }
struct Z; impl Shape for Z {}
impl Default for Q { fn default() -> Self { Q(2) } }
impl PartialEq for Q { fn eq(&self, o: &Q) -> bool { self.0 == o.0 } }
fn all(s: &[Box<dyn Shape>]) -> i32 { s.iter().map(|x| x.area()).sum() }
fn main() { println!("{} {} {}", Q(3).name(), Z.name(), all(&[Box::new(Q(1)), Box::new(Q(2))])); println!("{}", Q::default() == Q(2)); }
//= a const fn that no constant uses
const fn more(a: u32) -> u32 { if a > 2 { a * 2 } else { a + 1 } }
pub const fn less(a: u32) -> u32 { more(a) - 1 }
struct A(u32); impl A { const fn get(&self) -> u32 { self.0 } }
fn main() { println!("{} {} {}", more(3), less(1), A(4).get()); }
//= functions in functions
fn out(a: i32) -> i32 { fn inner(b: i32) -> i32 { b - 1 } const K: i32 = 2; use std::cmp::max; struct L(i32); impl L { fn v(&self) -> i32 { self.0 + 1 } } inner(a) * K + max(L(a).v(), 1) }
fn main() { println!("{}", out(4)); }
//= attributes in front
#[inline]
#[must_use]
fn f(a: i32) -> i32 {
    #![allow(unused)]
    a + 1
}
/// Says something.
fn g() -> i32 {
    //! More of it.
    #[allow(unused_mut)]
    let mut a = 1; // a + 1
    /* a > 2 */ a * 3
}
fn main() { println!("{} {}", f(1), g()); #[allow(unused_must_use)] f(2); #[cfg(not(test))] println!("{}", 1 + 1); }
//= signs of more than one byte
fn main() { let größe = "─é😀"; println!("{} {}", größe.len() + 1, größe.chars().count()); let é = 'é'; if größe.contains(é) { println!("ja {}", größe.trim()); } }
//= shared state
use std::cell::RefCell; use std::sync::{Arc, Mutex};
thread_local! { static T: RefCell<i32> = RefCell::new(1); }
fn main() { let m = Arc::new(Mutex::new(vec![1])); { m.lock().unwrap().push(2); } let n = m.lock().unwrap().len() + 1; println!("{}", n); for i in 0..2 { let m = m.clone(); std::thread::spawn(move || { m.lock().unwrap().push(i); }).join().unwrap(); } println!("{}", m.lock().unwrap().iter().sum::<i32>()); T.with(|t| { *t.borrow_mut() += 1; println!("{}", t.borrow()); }); let c = RefCell::new(1); let x = *c.borrow() + 1; *c.borrow_mut() = x; println!("{}", c.into_inner()); }
//= names that are the same as ours
fn on(_: u32) -> bool { true }
mod deep { pub mod er { pub fn f(a: i32) -> i32 { super::super::on(1); a + 1 } } }
fn main() { println!("{} {}", on(1), deep::er::f(1)); }
//= lints that are errors
#![deny(warnings)] #![forbid(unsafe_code)] #![forbid(deprecated)] #![deny(unused_parens, unreachable_code)]
fn f(a: u8) -> u8 { if a > 2 { a - 1 } else { a + 1 } }
fn main() { println!("{} {}", f(1), f(3) as i32 * 2); let mut n = 0; while n < 2 { n += 1; } println!("{}", n); }
