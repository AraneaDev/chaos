//! Whose code a change is in, and what a test can call to get there.

use super::Around;
use super::code::{is_word, words};
use crate::mutant::Mutant;
use crate::project::Language;
use std::collections::HashSet;

/// `total()`, or `Cart.total()` when something else in `all` is a `total` too.
pub fn called_among(function: &str, all: &HashSet<&str>) -> Option<String> {
    let last = |function: &str| path(function).0.last().map(|name| name.to_string());
    let name = last(function).filter(|name| is_name(name))?;
    let same = all
        .iter()
        .filter(|other| last(other).as_ref() == Some(&name));
    match same.count() {
        0 | 1 => Some(format!("{name}()")),
        _ => called(function),
    }
}

/// `Cart.total()`, because more classes can have a `total`. For a heading: a test cannot always
/// call it.
pub fn called(function: &str) -> Option<String> {
    let (names, sign) = path(function);
    let last = names.last()?;
    let are_names = names.iter().all(|name| is_name(name));
    match names.len() {
        _ if !is_name(last) => None,
        1 => Some(format!("{last}()")),
        _ if !are_names => Some(format!("{last}()")),
        many => Some(format!("{}{sign}{last}()", names[many - 2])),
    }
}

fn is_name(name: &str) -> bool {
    !name.is_empty() && name.chars().all(|c| is_word(c) || c == '#')
}

fn path(function: &str) -> (Vec<&str>, &'static str) {
    match function.contains("::") {
        true => (function.split("::").collect(), "::"),
        false => (function.split('.').collect(), "."),
    }
}

/// What a test calls for a change in `function`. A function inside another one is out of its
/// reach, so that is the one around it. Absent when that is not sure.
pub fn to_call(function: &str, around: Around<'_>) -> Option<String> {
    let (names, sign) = path(function);
    if !names.iter().all(|name| is_name(name)) {
        return None;
    }
    let last = names[names.len() - 1];
    if is_type(last, around) && !is_function(last, around) {
        return None;
    }
    let inner = names[..names.len() - 1]
        .iter()
        .position(|name| !is_type(name, around));
    let names = match inner {
        None => &names[..],
        Some(at) if is_function(names[at], around) => &names[..=at],
        Some(_) => return None,
    };
    called(&names.join(sign))
}

fn follows(name: &str, around: Around<'_>, before: &[&str]) -> bool {
    words(around.source, name).any(|at| {
        let line = around.source[..at].trim_end_matches([' ', '&', '*']);
        before.iter().any(|word| {
            let rest = line.strip_suffix(word);
            rest.is_some_and(|rest| !rest.ends_with(is_word))
        })
    })
}

fn is_type(name: &str, around: Around<'_>) -> bool {
    let kinds = [
        "class",
        "struct",
        "enum",
        "trait",
        "interface",
        "mod",
        "union",
    ];
    // In Rust the type can be in another file than what it does.
    let is_rust = around.language == Language::Rust;
    (is_rust && name.starts_with(char::is_uppercase)) || follows(name, around, &kinds)
}

fn is_function(name: &str, around: Around<'_>) -> bool {
    follows(name, around, &["def", "fn", "function"])
}

/// Whether this is the body of the function that the change is listed under. A callback without a
/// name is listed under the function around it.
pub fn is_own_body(mutant: &Mutant, around: Around<'_>) -> bool {
    if matches!(around.language, Language::Python | Language::Rust) {
        return true;
    }
    let (names, _) = path(&mutant.function);
    let Some(before) = around.source.get(..mutant.span.start) else {
        return false;
    };
    let name = names.last().copied().unwrap_or_default();
    let Some(at) = is_name(name).then(|| words(before, name).last()).flatten() else {
        return false;
    };
    let header = &before[at + name.len()..];
    let is_other = header.contains(';') || super::code::has_word(header, "return");
    !is_other && open_brackets(header).is_some_and(|open| open.is_empty())
}

/// The brackets that are still open at the end, when none closes that did not open.
pub(super) fn open_brackets(code: &str) -> Option<Vec<char>> {
    let mut open = Vec::new();
    for c in code.chars() {
        match c {
            '(' | '[' | '{' => open.push(c),
            ')' if open.pop() != Some('(') => return None,
            ']' if open.pop() != Some('[') => return None,
            '}' if open.pop() != Some('{') => return None,
            _ => {}
        }
    }
    Some(open)
}

/// What a function returns can only be promised where a `return` is next.
pub fn returns_next(mutant: &Mutant, source: &str) -> bool {
    let returns = |line: &str| {
        let line = line.trim_start().strip_prefix("return");
        line.is_some_and(|rest| !rest.starts_with(is_word))
    };
    let start = source[..mutant.span.start]
        .rfind('\n')
        .map_or(0, |at| at + 1);
    let after = source[mutant.span.end..].lines().skip(1);
    let next = after
        .map(str::trim)
        .find(|line| !line.is_empty() && *line != "{");
    returns(&source[start..]) || next.is_some_and(returns)
}
