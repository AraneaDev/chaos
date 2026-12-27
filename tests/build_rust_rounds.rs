//! Which changes the build takes out when some of them do not compile, and why. With the real cargo.

#[path = "common/rust.rs"]
#[allow(dead_code)]
mod common;

use chaos::config::Settings;
use chaos::rust::build::{Built, DOES_NOT_COMPILE, NO_SWITCH_HERE, NOT_TRIED, NOT_WITH_OTHERS};
use common::{Opened, Repo, manifest, run};
use std::collections::{BTreeMap, BTreeSet};

fn left_out(built: &Built) -> Vec<(u32, &'static str)> {
    let left_out = built.left_out.iter();
    left_out
        .map(|left_out| (left_out.id, left_out.reason))
        .collect()
}

/// What a build of a library with some changes has left out.
struct Out {
    opened: Opened,
    reasons: BTreeMap<u32, &'static str>,
    rounds: usize,
}

impl Out {
    fn reason(&self, original: &str, new: &str) -> Option<&'static str> {
        self.reasons.get(&self.opened.id(original, new)).copied()
    }
}

/// Builds a library with these changes, or with all. Checks that it still passes its tests, and
/// that each reason is true of the change alone: one that does not compile fails there too, and one
/// that only fails with others builds.
async fn built_with(source: &str, changes: &[(&str, &str)]) -> Out {
    built_in(&Repo::package(&[("src/lib.rs", source)]), changes).await
}

/// As `built_with`, for the library of a project.
async fn built_in(repo: &Repo, changes: &[(&str, &str)]) -> Out {
    let mut opened = repo.open("src/lib.rs", &Settings::default());
    if !changes.is_empty() {
        opened = opened.only(changes);
    }
    let folder = repo.folder();
    let built = opened.build_in(&folder).await.unwrap_or_else(|error| {
        panic!("{error}\n{}", opened.in_copy());
    });
    assert_eq!(built.programs.len(), 1);
    let ran = run(&opened, &built.programs[0], 0).await;
    assert!(ran.passed, "{}", ran.output);
    let reasons: BTreeMap<_, _> = left_out(&built).into_iter().collect();
    for (id, &reason) in &reasons {
        let builds_alone = match reason {
            DOES_NOT_COMPILE => false,
            NOT_WITH_OTHERS => true,
            _ => continue,
        };
        let mut alone = repo.open("src/lib.rs", &Settings::default());
        alone.found.mutants.retain(|m| m.id == *id);
        let built = alone.build_in(&folder).await.unwrap();
        let change = &alone.found.mutants[0];
        assert_eq!(
            left_out(&built).is_empty(),
            builds_alone,
            "{reason}: {:?} to {:?}",
            change.original,
            change.replacement
        );
    }
    Out {
        opened,
        reasons,
        rounds: built.rounds,
    }
}

/// As `built_with`, for the ids that were taken out, none of them for want of rounds.
async fn taken_out(source: &str, changes: &[(&str, &str)]) -> (Opened, Vec<u32>, usize) {
    let out = built_with(source, changes).await;
    let mut reasons = out.reasons.values();
    assert!(reasons.all(|reason| *reason != NOT_TRIED));
    (out.opened, out.reasons.into_keys().collect(), out.rounds)
}

#[tokio::test]
async fn new_code_is_to_blame() {
    let source = "#[derive(Debug, PartialEq)]
pub struct N(i32);
impl std::ops::Add for N { type Output = N; fn add(self, o: N) -> N { N(self.0 + o.0) } }
pub fn sum(a: N, b: N) -> N { a + b }
#[test]
fn adds() { assert_eq!(sum(N(1), N(2)), N(3)); }
";
    let changes = [("a + b", "a - b"), ("self.0 + o.0", "self.0 - o.0")];
    let (opened, out, rounds) = taken_out(source, &changes).await;
    assert_eq!(out, [opened.id("a + b", "a - b")]);
    // All, without it, with it alone, and once more without it.
    assert_eq!(rounds, 4);
}

#[tokio::test]
async fn another_place_is_named() {
    // `a - b` compiles alone. The error is that `a + b` has another type.
    let source = "#[derive(Clone, Copy)]
pub struct N(i32);
impl std::ops::Add for N { type Output = i32; fn add(self, o: N) -> i32 { self.0 + o.0 } }
impl std::ops::Sub for N { type Output = String; fn sub(self, _: N) -> String { String::new() } }
pub fn sum(a: N, b: N) -> String { let c = a + b; c.to_string() }
#[test]
fn adds() { assert_eq!(sum(N(1), N(2)), \"3\"); }
";
    let (opened, out, rounds) = taken_out(source, &[("a + b", "a - b")]).await;
    assert_eq!(out, [opened.id("a + b", "a - b")]);
    assert_eq!(rounds, 4);
}

#[tokio::test]
async fn the_switch_itself_is_to_blame() {
    // Only without a switch in it is this made once for the whole program.
    let source = "pub struct N(pub i32);
pub fn four() -> &'static N { &N(8 / 2) }
pub fn two() -> i32 { 1 + 1 }
#[test]
fn is_four() { assert_eq!(four().0 + two(), 6); }
";
    let changes = [("8", ""), ("1 + 1", "1 - 1")];
    let Out {
        opened, reasons, ..
    } = built_with(source, &changes).await;
    let of_eight = opened.found.mutants.iter().filter(|m| m.original == "8");
    let of_eight: Vec<u32> = of_eight.map(|m| m.id).collect();
    assert!(!of_eight.is_empty());
    let expected = of_eight.into_iter().map(|id| (id, NO_SWITCH_HERE));
    assert_eq!(reasons, expected.collect());
}

#[tokio::test]
async fn an_arm_of_a_borrowed_match() {
    let source = "use std::collections::{BTreeMap, BTreeSet};
#[derive(Debug, PartialEq)]
pub enum V { Null, Map(BTreeMap<String, V>) }
pub fn entry<'v>(key: &str, v: &'v mut V) -> &'v mut V {
    if *v == V::Null {
        *v = V::Map(BTreeMap::new());
    }
    match v {
        V::Map(map) => map.entry(key.to_owned()).or_insert(V::Null),
        _ => panic!(\"no key {key} in {v:?}\"),
    }
}
#[test]
fn makes_one() {
    let mut v = V::Null;
    assert_eq!(*entry(\"a\", &mut v), V::Null);
    assert_ne!(v, V::Null);
}
";
    let (opened, out, rounds) = taken_out(source, &[]).await;
    let shown: Vec<_> = (out.iter())
        .map(|id| opened.found.mutants.iter().find(|m| m.id == *id).unwrap())
        .map(|m| (m.original.as_str(), m.replacement.as_str()))
        .collect();
    // The error of the first is in the other arm. The others need a `Default` that is not there.
    let no_default = "Box::leak(Box::new(Default::default()))";
    let body = "{ if *v == V::Null { *v = V::Map(BTreeMap::new()); } ... }";
    let arm = ("V::Map(map)", "never matches");
    let value = ("map.entry(key.to_owned()).or_insert(V::Null)", no_default);
    let mut expected = vec![
        (body, "{ Box::leak(Box::new(Default::default())) }"),
        arm,
        value,
    ];
    expected.sort();
    let mut shown = shown;
    shown.sort();
    assert_eq!(shown, expected);
    assert!(rounds <= 12, "{rounds}");
}

#[tokio::test]
async fn a_first_assignment() {
    let source = "pub fn size(big: bool) -> i32 {
    let size;
    if big { size = 10; } else { size = 1; }
    size
}
#[test]
fn sizes() { assert_eq!((size(true), size(false)), (10, 1)); }
";
    let changes = [("size = 10;", ""), ("10", "")];
    let (opened, out, rounds) = taken_out(source, &changes).await;
    assert_eq!(out, [opened.id("size = 10;", "")]);
    assert_eq!(rounds, 4);
}

#[tokio::test]
async fn a_constant_needs_the_function() {
    let source = "mod other { pub const FOUR: i32 = super::next(3); }
pub const fn next(a: i32) -> i32 { a + 1 }
pub const fn last(a: i32) -> i32 { a - 1 }
#[test]
fn counts() { assert_eq!((other::FOUR, next(1), last(3)), (4, 2, 2)); }
";
    let changes = [("a + 1", "a - 1"), ("a - 1", "a + 1")];
    let (opened, out, rounds) = taken_out(source, &changes).await;
    assert_eq!(out, [opened.id("a + 1", "a - 1")]);
    assert_eq!(rounds, 2);
}

#[tokio::test]
async fn errors_of_two_kinds() {
    let source = "pub struct N(i32);
impl std::ops::Add for N { type Output = i32; fn add(self, o: N) -> i32 { self.0 + o.0 } }
pub fn sum(a: N, b: N) -> i32 { a + b }
pub fn size(big: bool) -> i32 {
    let size;
    if big { size = 10; } else { size = 1; }
    size
}
#[test]
fn both() { assert_eq!(sum(N(1), N(2)) + size(true) + size(false), 14); }
";
    let changes = [("a + b", "a - b"), ("size = 10;", ""), ("10", "")];
    let (opened, out, rounds) = taken_out(source, &changes).await;
    let expected = [opened.id("a + b", "a - b"), opened.id("size = 10;", "")];
    assert_eq!(out, expected);
    assert_eq!(rounds, 4);
}

/// Of `instrument`, for a statement that is left out.
const NOT_WITH_A_SWITCH: &str = "the code does not compile with it, or not with a switch for it";

const GUARD: &str = "pub struct G<'a>(pub &'a mut Vec<i32>);
impl Drop for G<'_> { fn drop(&mut self) { self.0.push(1); } }
";

/// The error of the first change is also told in the new code of the second.
#[tokio::test]
async fn an_error_in_the_new_code_of_an_innocent_change() {
    let source = format!(
        "{GUARD}pub fn f(v: &mut Vec<i32>) -> usize {{
    let g = G(v);
    drop(g);
    v.len() + 1
}}
#[test]
fn t() {{ assert_eq!(f(&mut vec![]), 2); }}
"
    );
    let changes = [("drop(g);", ";"), ("v.len() + 1", "v.len - 1")];
    let out = built_with(&source, &changes).await;
    assert_eq!(out.reason("drop(g);", ";"), Some(NOT_WITH_A_SWITCH));
    assert_eq!(out.reasons.len(), 1);
}

/// The label "value moved here" is in the new code of the first change.
#[tokio::test]
async fn a_label_in_the_new_code_of_an_innocent_change() {
    let source = "fn take(s: String) -> i32 { s.len() as i32 }
pub fn f(mut s: String) -> i32 {
    let a = take(s) + 1;
    s = String::new();
    a + take(s)
}
#[test]
fn t() { assert_eq!(f(\"ab\".to_string()), 3); }
";
    let changes = [("take(s) + 1", "takes - 1"), ("s = String::new();", ";")];
    let out = built_with(source, &changes).await;
    let again = out.reason("s = String::new();", ";");
    assert_eq!(again, Some(NOT_WITH_A_SWITCH));
    assert_eq!(out.reasons.len(), 1);
}

#[tokio::test]
async fn two_changes_that_only_fail_together() {
    let source = "fn take(s: String) -> i32 { s.len() as i32 }
pub fn f(mut s: String) -> i32 {
    let a = take(s);
    s = String::new();
    s = String::from(\"a\");
    a * take(s)
}
#[test]
fn t() { assert_eq!(f(\"ab\".to_string()), 2); }
";
    let changes = [
        ("s = String::new();", ";"),
        ("s = String::from(\"a\");", ";"),
    ];
    let out = built_with(source, &changes).await;
    let reasons: Vec<_> = out.reasons.values().copied().collect();
    assert_eq!(reasons, [NOT_WITH_OTHERS]);
}

/// The type errors in the values that a function returns are all found in the first round.
#[tokio::test]
async fn values_that_a_function_cannot_return_are_proven_at_once() {
    let source = "pub struct N(pub i32);
impl N { pub fn new(a: i32, b: i32, c: i32) -> N { N(a + b + c) } }
pub fn some(a: i32) -> Result<(N, Option<N>), N> {
    let n = N::new(a, 1, 2);
    Ok((n, None))
}
pub fn iter(a: i32) -> impl Iterator<Item = N> { [N(a)].into_iter() }
pub fn any<T: Clone>(a: &T) -> Vec<T> { vec![a.clone(); 2] }
#[test]
fn t() {
    assert_eq!(some(1).ok().unwrap().0.0 + iter(1).next().unwrap().0, 5);
    assert_eq!(any(&1), [1, 1]);
}
";
    let out = built_with(source, &[]).await;
    let mut reasons = out.reasons.values();
    assert!(reasons.all(|reason| *reason == DOES_NOT_COMPILE));
    assert!(out.reasons.len() > 5, "{}", out.reasons.len());
    assert!(out.rounds <= 6, "{}", out.rounds);
}

/// Puts the body of a function, or of each function of an `impl`, in a closure. Its type follows
/// from all values that are returned there, so a change can fail for the value of another one.
const IN_A_CLOSURE: &str = r#"use proc_macro::*;
fn rewrite(body: TokenTree) -> TokenTree {
    let mut closure: TokenStream = "move ||".parse().unwrap();
    closure.extend([body]);
    let mut new = TokenStream::from(TokenTree::from(Group::new(Delimiter::Parenthesis, closure)));
    new.extend("().map_err(|e| ::std::format!(\"in f: {e}\"))".parse::<TokenStream>().unwrap());
    Group::new(Delimiter::Brace, new).into()
}
fn is_body(token: &TokenTree) -> bool {
    matches!(token, TokenTree::Group(group) if group.delimiter() == Delimiter::Brace)
}
#[proc_macro_attribute]
pub fn context(_: TokenStream, item: TokenStream) -> TokenStream {
    let is_impl = matches!(item.clone().into_iter().next(), Some(TokenTree::Ident(word)) if word.to_string() == "impl");
    let each = |token: TokenTree| if is_body(&token) { rewrite(token) } else { token };
    item.into_iter()
        .map(|token| match token {
            TokenTree::Group(group) if is_impl && group.delimiter() == Delimiter::Brace => {
                let inside = group.stream().into_iter().map(each).collect();
                Group::new(Delimiter::Brace, inside).into()
            }
            token => each(token),
        })
        .collect()
}
"#;

const RETURNS_TWICE: &str = "pub fn f(x: u32) -> Result<W<u32>, String> {
    if x == 1 { return Err(\"one\"); }
    Ok(W(x))
}";

/// Builds `item`, in which `call` is the function above. The error of another change is then in the
/// new code of one that compiles alone.
async fn is_not_blamed(item: &str, call: &str) {
    let source = format!(
        "#[derive(Default)]
pub struct W<T>(pub T);
pub struct Builder;
impl<T> W<T> {{ pub fn new() -> Builder {{ Builder }} }}
{item}
#[test]
fn t() {{ assert_eq!({call}(3).ok().unwrap().0, 3); assert!({call}(1).is_err()); }}
"
    );
    let more = "[dependencies]\nm = { path = \"m\" }\n[workspace]\nmembers = [\"m\"]\n";
    let repo = Repo::new(&[
        ("Cargo.toml", &manifest("a", more)),
        ("src/lib.rs", &source),
        ("m/Cargo.toml", &manifest("m", "[lib]\nproc-macro = true\n")),
        ("m/src/lib.rs", IN_A_CLOSURE),
    ]);
    let out = built_in(&repo, &[]).await;
    let body = "{ if x == 1 { return Err(\"one\"); } ... }";
    let default = out.reason(body, "{ OkDefault::default");
    assert_ne!(default, Some(DOES_NOT_COMPILE));
}

#[tokio::test]
async fn an_attribute_can_change_what_a_function_returns() {
    is_not_blamed(&format!("#[m::context]\n{RETURNS_TWICE}"), "f").await;
}

#[tokio::test]
async fn an_attribute_of_an_impl_can_change_what_its_functions_return() {
    let item = format!("#[m::context]\nimpl Builder {{ {RETURNS_TWICE} }}");
    is_not_blamed(&item, "Builder::f").await;
}

/// Only the function that the constant uses has to stay `const`.
#[tokio::test]
async fn a_constant_needs_only_one_of_two_functions_with_the_same_name() {
    let source = "pub struct A(pub i32); pub struct B(pub i32);
impl A { pub const fn new(a: i32) -> A { A(a + 1) } }
impl B { pub const fn new(a: i32) -> B { B(a - 2) } }
pub static ONE: A = A::new(1);
#[test]
fn t() { assert_eq!((ONE.0, B::new(5).0), (2, 3)); }
";
    let out = built_with(source, &[("a + 1", "a - 1"), ("a - 2", "a + 2")]).await;
    let constant = Some("a constant uses this function");
    assert_eq!(out.reason("a + 1", "a - 1"), constant);
    assert_eq!(out.reason("a - 2", "a + 2"), None);
    // The type has the same name too, so the compiler does not tell which one it is.
    let source =
        "mod x { pub struct A(pub i32); impl A { pub const fn new(a: i32) -> A { A(a - 2) } } }
mod y { pub struct A(pub i32); impl A { pub const fn new(a: i32) -> A { A(a + 1) } } }
pub static ONE: y::A = y::A::new(1);
#[test]
fn t() { assert_eq!((ONE.0, x::A::new(5).0), (2, 3)); }
";
    let out = built_with(source, &[("a + 1", "a - 1"), ("a - 2", "a + 2")]).await;
    assert_eq!(out.reason("a + 1", "a - 1"), constant);
    assert_eq!(out.reason("a - 2", "a + 2"), None);
}

/// Each one is only named when the one before it is `const` again.
#[tokio::test]
async fn a_constant_needs_a_long_chain_of_functions() {
    let mut source = "pub const X: i32 = f0(1);\n".to_string();
    for i in 0..17 {
        source += &format!(
            "pub const fn f{i}(a: i32) -> i32 {{ if a > 100 {{ return 0; }} f{}(a + 1) }}\n",
            i + 1
        );
    }
    source += "pub const fn f17(a: i32) -> i32 { a }
pub fn two() -> i32 { 1 + 1 }
#[test]
fn t() { assert_eq!((X, two()), (18, 2)); }
";
    let out = built_with(&source, &[]).await;
    assert_eq!(out.reason("1 + 1", "1 - 1"), None);
    let reasons: BTreeSet<_> = out.reasons.values().copied().collect();
    assert_eq!(reasons, ["a constant uses this function"].into());
}
