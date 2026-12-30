//! Which changes the build takes out when some of them do not compile, and why. With the real cargo.

#[path = "common/rust.rs"]
#[allow(dead_code)]
mod common;

use chaos::config::Settings;
use chaos::mutant::{Mutant, Place};
use chaos::rust::build::{Built, DOES_NOT_COMPILE, NO_SWITCH_HERE, NOT_TRIED, NOT_WITH_OTHERS};
use common::{Opened, Repo, manifest, run};
use std::collections::{BTreeMap, BTreeSet};
use std::process::Command;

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
/// that each reason is true of the change alone: one that does not compile fails there too, also when
/// the edit is made by hand, one without a switch builds by hand, and one that only fails with
/// others builds.
async fn built_with(source: &str, changes: &[(&str, &str)]) -> Out {
    let out = built_in(&Repo::package(&[("src/lib.rs", source)]), changes).await;
    for (id, &reason) in &out.reasons {
        if [DOES_NOT_COMPILE, NO_SWITCH_HERE].contains(&reason) {
            let compiles = compiles_by_hand(&out.opened, *id);
            assert_eq!(compiles, reason == NO_SWITCH_HERE, "{id}: {reason}");
        }
    }
    out
}

/// Makes the change as somebody would write it, without a switch, and compiles the file.
fn compiles_by_hand(opened: &Opened, id: u32) -> bool {
    let mut all = opened.found.mutants.iter();
    let m = all.find(|m| m.id == id).unwrap();
    let source = &opened.source;
    let (end, code) = match m.place {
        Place::Pattern { edit, .. } => (edit.end, m.code().to_string()),
        // A macro can want a number, and `(8)` is none. No test here has one next to another sign.
        Place::Expression if m.code().parse::<i64>().is_ok() => (m.span.end, m.code().to_string()),
        Place::Expression => (m.span.end, format!("({})", m.code())),
        Place::FunctionBody { .. } => (m.span.end, format!("{{ {} }}", m.code())),
        // The arms here end with their line.
        Place::MatchCase { .. } => {
            let line = source[m.span.end..].find('\n').unwrap();
            (m.span.end + line, String::new())
        }
        _ => (m.span.end, m.code().to_string()),
    };
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("lib.rs");
    let start = match m.place {
        Place::Pattern { edit, .. } => edit.start,
        _ => m.span.start,
    };
    let edited = format!("{}{code}{}", &source[..start], &source[end..]);
    std::fs::write(&file, &edited).unwrap();
    let mut rustc = Command::new("rustc");
    // With only the metadata it does not tell of a division by zero.
    rustc.args(["--edition=2021", "--crate-type=lib", "--emit=obj"]);
    let ran = rustc
        .arg("--out-dir")
        .arg(folder.path())
        .arg(&file)
        .output();
    ran.unwrap().status.success()
}

/// Builds with these changes, which all compile by hand and not as a switch.
async fn only_a_switch_fails(source: &str, changes: &[(&str, &str)]) {
    let out = built_with(source, changes).await;
    let reasons = changes.iter().map(|(original, new)| {
        let id = out.opened.id(original, new);
        assert!(compiles_by_hand(&out.opened, id), "{original} to {new}");
        (original, new, out.reasons.get(&id).copied())
    });
    let expected = changes.iter().map(|(a, b)| (a, b, Some(NO_SWITCH_HERE)));
    assert_eq!(reasons.collect::<Vec<_>>(), expected.collect::<Vec<_>>());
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
    // One more than above, for the edit without a switch.
    assert_eq!(rounds, 5);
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
    assert!(compiles_by_hand(
        &opened,
        opened.id("V::Map(map)", "never matches")
    ));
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
    // An empty iterator is another type than the one behind the `impl`, and fine by hand.
    let empty = out
        .opened
        .id("{ [N(a)].into_iter() }", "{ ::core::iter::empty }");
    assert_eq!(out.reasons.get(&empty), Some(&NO_SWITCH_HERE));
    let mut reasons = out.reasons.iter().filter(|(id, _)| **id != empty);
    assert!(reasons.all(|(_, reason)| *reason == DOES_NOT_COMPILE));
    assert!(out.reasons.len() > 5, "{}", out.reasons.len());
    // The last but one is for the edit without a switch.
    assert!(out.rounds <= 7, "{}", out.rounds);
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

/// What `a + b` and `a - b` give is not the same type.
const TWO_TYPES: &str = "use std::ops::{Add, Sub};
#[derive(Clone, Copy)]
pub struct N(pub i32);
impl Add for N { type Output = i32; fn add(self, o: N) -> i32 { self.0 + o.0 } }
impl Sub for N { type Output = String; fn sub(self, _: N) -> String { String::new() } }
fn show<T: ToString>(it: T) -> String { it.to_string() }
";

#[tokio::test]
async fn a_type_that_follows_from_the_value_cannot_be_two() {
    let source = format!(
        "{TWO_TYPES}pub fn by_let(a: N, b: N) -> String {{ let sum = a + b; sum.to_string() }}
pub fn by_argument(c: N, d: N) -> String {{ show(c + d) }}
pub fn by_closure(e: N, f: N) -> String {{ let sum = || e + f; show(sum()) }}
pub fn by_block(g: N, h: N) {{ let _sum = async move {{ show(async move {{ g + h }}.await) }}; }}
#[test]
fn t() {{
    by_block(N(1), N(2));
    let all = [by_let(N(1), N(2)), by_argument(N(1), N(2)), by_closure(N(1), N(2))];
    assert_eq!(all, [\"3\", \"3\", \"3\"]);
}}
"
    );
    let changes = [
        ("a + b", "a - b"),
        ("c + d", "c - d"),
        ("e + f", "e - f"),
        ("g + h", "g - h"),
    ];
    only_a_switch_fails(&source, &changes).await;
}

/// The errors are the same as above, and what is done with the value is not.
#[tokio::test]
async fn two_types_that_fail_by_hand_too() {
    let source = format!(
        "{TWO_TYPES}pub fn upper(words: &[&str]) -> Vec<String> {{
    words.iter().map(|word| word.to_uppercase()).collect()
}}
pub fn mixed(c: N, d: N) -> i32 {{
    let text = (c + d).to_string();
    let sum = d + c;
    sum + text.len() as i32
}}
#[test]
fn t() {{ assert_eq!((upper(&[\"a\"]), mixed(N(1), N(2))), (vec![\"A\".to_string()], 4)); }}
"
    );
    let owned = ("word.to_uppercase()", "word.to_owned");
    let changes = [owned, ("c + d", "c - d"), ("d + c", "d - c")];
    let out = built_with(&source, &changes).await;
    let reasons = changes.map(|(original, new)| out.reason(original, new));
    let expected = [DOES_NOT_COMPILE, NO_SWITCH_HERE, DOES_NOT_COMPILE].map(Some);
    assert_eq!(reasons, expected);
}

#[tokio::test]
async fn an_impl_in_the_output_is_one_type() {
    let source =
        "pub fn some(a: Vec<u8>) -> Option<impl Iterator<Item = u8>> { Some(a.into_iter()) }
pub fn evens(end: u32) -> impl Iterator<Item = u32> {
    let start = end / 2;
    (start..end).filter(|n| n % 2 == 0)
}
#[test]
fn t() {
    assert_eq!(some(vec![5]).unwrap().next(), Some(5));
    assert_eq!(evens(6).collect::<Vec<_>>(), [4]);
}
";
    let changes = [
        ("{ Some(a.into_iter()) }", "{ Some::core::iter::empty }"),
        ("(start..end).filter(|n| n % 2 == 0)", "::core::iter::empty"),
    ];
    only_a_switch_fails(source, &changes).await;
}

/// The change is on in one round of the loop and off in the next, for the compiler. By hand it is
/// always on, so what is moved in the original code is never moved.
#[tokio::test]
async fn a_loop_goes_through_both_sides_of_a_switch() {
    let source = "fn same(n: usize) -> usize { n }
pub fn f(all: &[u8]) -> usize {
    let (mut text, mut sum) = (String::from(\"ab\"), 0);
    for one in all {
        let n = same({ text = String::from(\"abc\"); if *one == 1 { drop(text); continue; } 1 }) > 0 || *one == 2;
        sum += text.len() + usize::from(n);
    }
    sum
}
#[test]
fn t() { assert_eq!(f(&[0, 1, 2]), 8); }
";
    let old = "same({ text = String::from(\"abc\"); if *one == 1 { drop(text); continue; } 1 }) > 0 || *one == 2";
    only_a_switch_fails(source, &[(old, "true")]).await;
}

/// By hand it has no value there either.
#[tokio::test]
async fn a_value_that_is_not_there_in_the_new_code() {
    let source = "pub fn f(n: i32) -> i32 {
    let x;
    if n > 1 && { x = n; true } { x } else { 0 }
}
#[test]
fn t() { assert_eq!((f(1), f(2)), (0, 2)); }
";
    let change = ("n > 1 && { x = n; true }", "n > 1 || { x = n; true }");
    let out = built_with(source, &[change]).await;
    assert_eq!(out.reason(change.0, change.1), Some(DOES_NOT_COMPILE));
}

/// Whether what a function gives can go to another thread is seen where it is used, and follows from
/// the body when there is an `impl` in the output or the function is `async`.
#[tokio::test]
async fn an_error_in_another_function_is_of_the_hidden_type() {
    let source = "use std::fmt::Display;
use std::ops::{Add, Sub};
use std::rc::Rc;
#[derive(Clone, Copy)]
pub struct M(pub i32);
impl Add for M { type Output = i32; fn add(self, o: M) -> i32 { self.0 + o.0 } }
impl Sub for M { type Output = Rc<i32>; fn sub(self, o: M) -> Rc<i32> { Rc::new(self.0 - o.0) } }
pub fn made(a: M, b: M) -> impl Display { a + b }
pub fn on_a_thread(c: M, d: M) -> String {
    let made = made(c, d);
    let text = std::thread::spawn(move || made.to_string()).join().unwrap();
    let sum = c + d;
    text + &sum.to_string()
}
async fn wait() {}
pub async fn later(e: M, f: M) -> String {
    let sum = e + f;
    wait().await;
    sum.to_string()
}
fn is_sent<T: Send>(_: T) {}
pub fn send(g: M, h: M) -> String {
    is_sent(later(g, h));
    let sum = g + h;
    sum.to_string()
}
#[test]
fn t() { assert_eq!((on_a_thread(M(1), M(2)), send(M(1), M(2))), (\"33\".to_string(), \"3\".to_string())); }
";
    let changes = [
        ("a + b", "a - b"),
        ("c + d", "c - d"),
        ("e + f", "e - f"),
        ("g + h", "g - h"),
    ];
    let out = built_with(source, &changes).await;
    let reasons = changes.map(|(original, new)| out.reason(original, new));
    let (bad, fine) = (Some(DOES_NOT_COMPILE), Some(NO_SWITCH_HERE));
    assert_eq!(reasons, [bad, fine, bad, fine]);
}

/// Without a switch nothing can turn off what never ends, so no edit is made in what runs during the
/// build. This one fails by hand, which is not found out then.
async fn is_not_edited(files: &[(&str, &str)], more: &str) {
    let mut source = format!(
        "{more}
{TWO_TYPES}pub(crate) fn sum(a: N, b: N) -> i32 {{ let sum = a + b; sum }}
#[test]
fn t() {{ assert_eq!(sum(N(1), N(2)), 3); assert_eq!(show(1), \"1\"); }}
"
    );
    if files[0].1.contains("proc-macro") {
        // Such a library gives nothing but macros.
        source = source.replace("pub ", "");
    }
    let mut all = vec![("src/lib.rs", source.as_str())];
    all.extend(files);
    let out = built_in(&Repo::new(&all), &[("a + b", "a - b")]).await;
    assert_eq!(out.reason("a + b", "a - b"), Some(NO_SWITCH_HERE));
}

#[tokio::test]
async fn no_edit_is_made_in_a_macro() {
    let manifest = manifest("a", "[lib]\nproc-macro = true\n");
    is_not_edited(&[("Cargo.toml", &manifest)], "").await;
}

#[tokio::test]
async fn no_edit_is_made_in_a_file_of_a_build_script() {
    let script = "#[path = \"src/lib.rs\"] mod lib;
fn main() { assert_eq!(lib::sum(lib::N(1), lib::N(2)), 3); }
";
    let files = [("Cargo.toml", &*manifest("a", "")), ("build.rs", script)];
    is_not_edited(&files, "").await;
}

/// The tests use a macro that is made with the library.
#[tokio::test]
async fn no_edit_is_made_in_what_a_macro_uses() {
    let more = "[dev-dependencies]\nm = { path = \"m\" }\n[workspace]\nmembers = [\"m\"]\n";
    let own = "[lib]\nproc-macro = true\n[dependencies]\na = { path = \"..\" }\n";
    let with_macro = "#[proc_macro]
pub fn three(_: proc_macro::TokenStream) -> proc_macro::TokenStream {
    a::three().to_string().parse().unwrap()
}
";
    let files = [
        ("Cargo.toml", &*manifest("a", more)),
        ("m/Cargo.toml", &*manifest("m", own)),
        ("m/src/lib.rs", with_macro),
    ];
    let more = "pub fn three() -> i32 { sum(N(1), N(2)) }
#[test]
fn m() { assert_eq!(m::three!(), 3); }";
    is_not_edited(&files, more).await;
}

/// The compiler refuses these by hand, and only says so of a build where nothing hides it.
#[tokio::test]
async fn what_the_compiler_only_refuses_by_a_lint() {
    let source = "pub fn is_top(b: u8) -> bool { b == 255 }
pub fn is_last(b: u32) -> bool { b == 4294967295 }
pub fn second(v: [i32; 2]) -> i32 { v[1] }
pub fn of_list(v: &[i32]) -> i32 { v[1] }
pub fn whole(a: i32) -> i32 { a / 1 }
pub fn high(a: u32) -> u32 { a << 31 }
pub fn same(a: i32) -> i32 { a + 0 }
#[test]
fn t() {
    assert!(is_top(255) && is_last(u32::MAX) && second([1, 2]) == 2 && of_list(&[1, 2]) == 2);
    assert_eq!((whole(3), high(1), same(2)), (3, 1 << 31, 2));
}
";
    let out = built_with(source, &[]).await;
    let refused = [
        ("255", "256"),
        ("4294967295", "4294967296"),
        ("1", "0"),
        ("31", "32"),
        ("a + 0", "(a) / (0)"),
        ("a + 0", "(a) % (0)"),
    ];
    for (original, new) in refused {
        let all = out.opened.found.mutants.iter();
        let line = |id: u32| all.clone().find(|m| m.id == id).unwrap().line;
        let ids = all
            .clone()
            .filter(|m| m.original == original && m.replacement == new);
        let reasons = ids.map(|m| (line(m.id), out.reasons.get(&m.id).copied()));
        for (line, reason) in reasons {
            // `v[0]` is fine in both, and so is `v[2]` in a list.
            let expected = (![3, 4].contains(&line)).then_some(DOES_NOT_COMPILE);
            assert_eq!(reason, expected, "{line}: {original} to {new}");
        }
    }
    let seconds = out
        .opened
        .found
        .mutants
        .iter()
        .filter(|m| m.original == "1" && m.replacement == "2");
    let seconds: Vec<_> = seconds
        .map(|m| (m.line, out.reasons.get(&m.id).copied()))
        .collect();
    assert_eq!(seconds, [(3, Some(DOES_NOT_COMPILE)), (4, None), (5, None)]);
    assert_eq!(out.reasons.len(), 7);
    // All of them, two edits of the same place after each other, and all again.
    assert!(out.rounds <= 4, "{}", out.rounds);
}

/// Who allows the lint can build the edit.
#[tokio::test]
async fn a_lint_that_the_project_allows_refuses_nothing() {
    let source = "#![deny(warnings)]
#[allow(overflowing_literals)]
pub fn is_top(b: u8) -> bool { b == 255 }
pub fn second(v: [i32; 2]) -> i32 { v[1] }
#[test]
fn t() { assert!(is_top(255) && second([1, 2]) == 2); }
";
    let changes = [("255", "256"), ("1", "2")];
    let lints = "[lints.rust]\nunconditional_panic = \"warn\"\n";
    for (more, count) in [("", 1), (lints, 0)] {
        let toml = manifest("own", more);
        let source = source.replace(
            "#![deny(warnings)]",
            if count == 1 { "#![deny(warnings)]" } else { "" },
        );
        let repo = Repo::new(&[("Cargo.toml", &toml), ("src/lib.rs", &source)]);
        let mut opened = repo.open("src/lib.rs", &Settings::default());
        opened = opened.only(&changes);
        let folder = repo.folder();
        let built = opened.build_in(&folder).await.unwrap();
        let out = left_out(&built);
        assert_eq!(out.len(), count, "{out:?}");
        assert!(
            out.iter()
                .all(|(id, reason)| { *id == opened.id("1", "2") && *reason == DOES_NOT_COMPILE })
        );
        let ran = run(&opened, &built.programs[0], 0).await;
        assert!(ran.passed, "{}", ran.output);
    }
}

/// Many edits have to be made one by one, for the switches in `table`. The two in `f` do not wait for
/// those.
#[tokio::test]
async fn what_a_lint_refuses_is_seen_before_all_edits_are_made() {
    let source = "pub fn table() -> &'static [u32] { &[10 / 1, 7 << 31, 255] }
pub fn f(v: [u8; 2]) -> bool { v[1] == 255 }
#[test]
fn t() { assert!(f([0, 255]) && table()[0] == 10); }
";
    let out = built_in(&Repo::package(&[("src/lib.rs", source)]), &[]).await;
    let of_f = (out.opened.found.mutants.iter()).filter(|m| m.line == 2);
    let refused: Vec<_> = of_f
        .filter(|m| ["2", "256"].contains(&&*m.replacement))
        .map(|m| out.reasons.get(&m.id).copied())
        .collect();
    assert_eq!(refused, [Some(DOES_NOT_COMPILE); 2]);
}

/// Such a macro does not take a switch, and by hand nobody writes `bail!((8))`.
#[tokio::test]
async fn a_macro_that_wants_a_number_takes_the_edit() {
    let source = "macro_rules! bail { ($n:literal) => { return $n }; }
pub fn f(a: bool) -> i32 { if a { bail!(7); } 1 }
pub fn g(a: bool) -> i32 { if a { bail!(-3); } 1 }
#[test]
fn t() { assert_eq!((f(true), g(true), f(false), g(false)), (7, -3, 1, 1)); }
";
    let changes = [("7", "8"), ("7", "6"), ("-3", "-2"), ("-3", "-4")];
    let out = built_with(source, &changes).await;
    for (original, new) in changes {
        assert_eq!(
            out.reason(original, new),
            Some(NO_SWITCH_HERE),
            "{original} to {new}"
        );
    }
}

/// Each number of such a table has a switch around all of the table.
#[tokio::test]
async fn a_large_table_builds() {
    let numbers: Vec<String> = (0..800)
        .map(|n| (n * 7919 % 100_003 + 100_000).to_string())
        .collect();
    let table = numbers.join(", ");
    let source = format!(
        "pub fn at(i: usize) -> u64 {{ let t: &'static [u64] = &[{table}]; t[i] + 1 }}
#[test]
fn t() {{ assert_eq!(at(0), 100_001); }}
"
    );
    let repo = Repo::package(&[("src/lib.rs", &source)]);
    let opened = repo.open("src/lib.rs", &Settings::default());
    let built = opened.build_in(&repo.folder()).await.unwrap();
    assert!(built.instrumented.switched.len() > 20);
    assert!(built.took.as_secs() < 60, "{:?}", built.took);
}

/// The guard reads what the arm takes or changes. One round shows it for all patterns, one is without
/// their switches, one makes the edits, and the last one is as the second.
#[tokio::test]
async fn a_guard_that_cannot_read_the_value() {
    let source = "pub enum K { A(String), B(String), C(String), D(String), N }
pub fn new(k: &mut K) { match k { K::A(s) | K::B(s) | K::C(s) => s.push('x'), _ => () } }
fn make(n: u8) -> K { [K::A, K::B, K::C, K::D][n as usize](n.to_string()) }
pub fn text(n: u8) -> String {
    let first = match make(n) { K::A(s) | K::D(s) => s, _ => String::new() };
    match make(3 - n) { K::B(s) | K::D(s) => first + &s, _ => first }
}
pub fn is_low(n: u8) -> bool { matches!(n, 1 | 2) }
#[test]
fn t() {
    let mut k = K::A(String::new());
    new(&mut k);
    assert!(matches!(k, K::A(s) if s == \"x\"));
    assert_eq!((text(0), text(1), is_low(2)), (\"03\".into(), String::new(), true));
}
";
    let repo = Repo::package(&[("src/lib.rs", source)]);
    let mut opened = repo.open("src/lib.rs", &Settings::default());
    let is_of_pattern = |m: &Mutant| matches!(m.place, Place::Pattern { .. });
    opened.found.mutants.retain(is_of_pattern);
    let folder = repo.folder();
    let built = opened.build_in(&folder).await.unwrap();
    assert_eq!(built.rounds, 4);
    let ran = run(&opened, &built.programs[0], 0).await;
    assert!(ran.passed, "{}", ran.output);
    let left_out = left_out(&built);
    let ids: Vec<u32> = left_out.iter().map(|(id, _)| *id).collect();
    let all = opened.found.mutants.iter();
    let expected = all.filter(|m| m.original.contains("K::"));
    assert_eq!(ids, expected.map(|m| m.id).collect::<Vec<_>>());
    assert_eq!(ids.len(), 7);
    for (id, reason) in left_out {
        assert_eq!(reason, NO_SWITCH_HERE);
        assert!(compiles_by_hand(&opened, id));
    }
}

/// The edit by hand does not compile, so a switch says nothing of it.
#[tokio::test]
async fn a_range_that_cannot_lose_a_value() {
    let source = "const A: u8 = 4;
pub fn high(n: u8) -> bool { matches!(n, 255..) }
pub fn none(n: u8) -> bool { match n { ..=0 => true, _ => false } }
pub fn four(n: u8) -> bool { matches!(n, A..=4) }
pub fn low(n: i8) -> bool { match n { ..=0 => true, _ => false } }
pub fn most(n: u8) -> bool { matches!(n, A..=9) }
#[test]
fn t() {
    assert!(high(255) && none(0) && four(4) && low(0) && most(9));
}
";
    let repo = Repo::package(&[("src/lib.rs", source)]);
    let mut opened = repo.open("src/lib.rs", &Settings::default());
    let is_of_pattern = |m: &Mutant| matches!(m.place, Place::Pattern { .. });
    opened.found.mutants.retain(is_of_pattern);
    let folder = repo.folder();
    let built = opened.build_in(&folder).await.unwrap();
    let line = |id: u32| {
        opened
            .found
            .mutants
            .iter()
            .find(|m| m.id == id)
            .unwrap()
            .line
    };
    let out: Vec<_> = (left_out(&built).into_iter())
        .map(|(id, reason)| (line(id), reason))
        .collect();
    assert_eq!(out, [2, 3, 4].map(|line| (line, DOES_NOT_COMPILE)));
    assert!(run(&opened, &built.programs[0], 0).await.passed);
}
