//! What a test can leave behind for the next one in the same process: a value in a `static`, a
//! variable of the environment, or the current folder.

use super::parse::STACK_BYTES;
use crate::stack::on_stack;
use proc_macro2::{Delimiter, TokenStream, TokenTree};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::str::FromStr;

/// What changes something of the whole process.
const CHANGES: [&str; 3] = ["set_var", "remove_var", "set_current_dir"];
/// A `static` of only these can never change. All other types may hold a lock or a cell.
#[rustfmt::skip]
const FIXED: [&str; 24] = [
    "bool", "char", "str", "u8", "u16", "u32", "u64", "u128", "usize", "i8", "i16", "i32", "i64",
    "i128", "isize", "f32", "f64", "String", "Option", "Vec", "Duration", "fn", "const", "std",
];

/// Whether code can leave something behind in its process. Also in test code, and in the arguments
/// of any macro, such as `lazy_static!`. A `thread_local!` counts too: each test has a thread of its
/// own, but not each has its own threads in a pool.
pub fn keeps_something(code: TokenStream) -> bool {
    let all: Vec<TokenTree> = code.into_iter().collect();
    all.iter().enumerate().any(|(at, token)| match token {
        TokenTree::Group(group) => keeps_something(group.stream()),
        TokenTree::Ident(name) => {
            let (before, after) = (&all[..at], &all[at + 1..]);
            if name == "static" {
                !ends_with(before, '\'') && is_changing_static(after)
            } else {
                CHANGES.iter().any(|change| name == change) && is_function(before, after)
            }
        }
        _ => false,
    })
}

fn ends_with(tokens: &[TokenTree], last: char) -> bool {
    matches!(tokens.last(), Some(TokenTree::Punct(it)) if it.as_char() == last)
}

/// Whether it is called or passed on. A method or a function with that name is another one.
fn is_function(before: &[TokenTree], after: &[TokenTree]) -> bool {
    let is_called = matches!(
        after.first(),
        Some(TokenTree::Group(group)) if group.delimiter() == Delimiter::Parenthesis
    );
    let is_made = matches!(before.last(), Some(TokenTree::Ident(it)) if it == "fn");
    // In the braces of a `use` it has no path.
    let is_passed = ends_with(before, ':')
        && match after.first() {
            None => true,
            Some(next) => matches!(next, TokenTree::Punct(it) if it.as_char() == ','),
        };
    !is_made && !ends_with(before, '.') && (is_called || is_passed)
}

/// `after` is what follows on `static`.
fn is_changing_static(mut after: &[TokenTree]) -> bool {
    let is = |token: &TokenTree, name: &str| matches!(token, TokenTree::Ident(it) if it == name);
    while let [first, rest @ ..] = after {
        if is(first, "mut") {
            return true;
        }
        // The one of `lazy_static!`, and a name that a macro puts in.
        let is_dollar = matches!(first, TokenTree::Punct(it) if it.as_char() == '$');
        if !is(first, "ref") && !is_dollar {
            break;
        }
        after = rest;
    }
    // Not so in a closure.
    let [TokenTree::Ident(_), TokenTree::Punct(colon), of @ ..] = after else {
        return false;
    };
    let is_end =
        |it: &TokenTree| matches!(it, TokenTree::Punct(it) if ['=', ';'].contains(&it.as_char()));
    let end = of.iter().position(is_end).unwrap_or(of.len());
    colon.as_char() == ':' && !is_fixed(&of[..end])
}

fn is_fixed(of: &[TokenTree]) -> bool {
    of.iter().enumerate().all(|(at, token)| match token {
        TokenTree::Ident(name) => {
            ends_with(&of[..at], '\'') || FIXED.iter().any(|fixed| name == fixed)
        }
        TokenTree::Group(group) => {
            let inside: Vec<TokenTree> = group.stream().into_iter().collect();
            let is_length =
                |it: &TokenTree| matches!(it, TokenTree::Punct(it) if it.as_char() == ';');
            let end = inside.iter().position(is_length).unwrap_or(inside.len());
            is_fixed(&inside[..end])
        }
        TokenTree::Punct(_) | TokenTree::Literal(_) => true,
    })
}

/// The first source file in these folders that can leave something behind. Blocking.
pub fn first_that_keeps(folders: &[PathBuf]) -> Option<PathBuf> {
    first_with(folders, text_keeps)
}

/// The first source file in these folders with such a text. Blocking.
pub fn first_with(folders: &[PathBuf], is_it: impl Fn(&str) -> bool) -> Option<PathBuf> {
    let mut done = BTreeSet::new();
    let mut left: Vec<PathBuf> = folders.iter().rev().cloned().collect();
    while let Some(path) = left.pop() {
        if !done.insert(path.clone()) {
            continue;
        }
        let Ok(kind) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if kind.is_dir() {
            let mut inside: Vec<PathBuf> = std::fs::read_dir(&path)
                .into_iter()
                .flatten()
                .filter_map(|entry| Some(entry.ok()?.path()))
                .filter(|path| is_source(path))
                .collect();
            inside.sort_unstable_by(|one, two| two.cmp(one));
            left.append(&mut inside);
        } else if kind.is_file()
            && path.extension().is_some_and(|it| it == "rs")
            && std::fs::read_to_string(&path).is_ok_and(|text| is_it(&text))
        {
            return Some(path);
        }
    }
    None
}

/// Not a folder of a tool, nor what cargo has built.
fn is_source(path: &Path) -> bool {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    !name.starts_with('.') && name != "target"
}

fn text_keeps(text: &str) -> bool {
    // Most files have none of these words, and need no reading.
    if !text.contains("static") && !CHANGES.iter().any(|change| text.contains(change)) {
        return false;
    }
    let keeps = || TokenStream::from_str(text).is_ok_and(keeps_something);
    on_stack(STACK_BYTES, keeps).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    #[test]
    fn what_can_change_is_told_from_what_cannot() {
        for code in [
            "static mut A: u8 = 1;",
            "mod a { static A: AtomicU8 = AtomicU8::new(1); }",
            "fn f() { static A: std::sync::OnceLock<u8> = OnceLock::new(); }",
            "static A: [Mutex<u8>; 2] = [];",
            "static A: Table = Table::new();",
            "thread_local! { static A: Cell<u8> = Cell::new(1); }",
            "lazy_static! { static ref A: Mutex<u8> = Mutex::new(1); }",
            "macro_rules! m { ($a:ident, $b:ty) => { static $a: $b = 1; }; }",
            "#[cfg(test)] mod a { static A: AtomicU8 = AtomicU8::new(1); }",
            "#[test] fn f() { unsafe { std::env::set_var(\"A\", \"b\") } }",
            "fn f() { env::remove_var(\"A\"); }",
            "fn f() { set_current_dir(a).unwrap(); }",
            "fn f() { a.map(std::env::set_current_dir); }",
        ] {
            assert!(text_keeps(code), "{code}");
        }
        for code in [
            "const A: &'static str = \"static mut A: u8\"; // static mut A: u8 = 1;",
            "static A: u8 = 1;",
            "static A: &'static [(&str, Option<fn(u8) -> i64>)] = &[];",
            "static A: [u8; COUNT] = [0; COUNT];",
            "a! { static A }",
            "fn f() { static || a }",
            "use std::env::{set_var, remove_var};",
            "fn f() { context.set_var(1); }",
            "fn set_var(a: u8) {}",
        ] {
            assert!(!text_keeps(code), "{code}");
        }
    }

    #[test]
    fn the_first_file_that_keeps_something_is_found() {
        let folder = TempDir::new().unwrap();
        let root = folder.path().canonicalize().unwrap();
        let keeps = "static A: Mutex<u8> = Mutex::new(1);";
        for (file, text) in [
            ("a/src/lib.rs", "fn f() {}"),
            ("a/src/z.rs", keeps),
            ("a/target/b.rs", keeps),
            ("a/.git/b.rs", keeps),
            ("a/b.txt", keeps),
            ("b/src/lib.rs", keeps),
        ] {
            fs::create_dir_all(root.join(file).parent().unwrap()).unwrap();
            fs::write(root.join(file), text).unwrap();
        }
        let first = |folders: &[&str]| {
            let folders: Vec<PathBuf> = folders.iter().map(|it| root.join(it)).collect();
            let found = first_that_keeps(&folders)?;
            Some(found.strip_prefix(&root).unwrap().to_path_buf())
        };
        let of = |file: &str| Some(PathBuf::from(file));
        assert_eq!(first(&["a", "b"]), of("a/src/z.rs"));
        assert_eq!(first(&["b", "a"]), of("b/src/lib.rs"));
        assert_eq!(
            first(&["a/target/..", "a/src/lib.rs"]),
            of("a/target/../src/z.rs")
        );
        assert_eq!(first(&["none", "a/src/lib.rs"]), None);
    }
}
