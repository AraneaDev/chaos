//! A change in plain words: what can be wrong in the code without a test that notices it, and the
//! test that would. It says nothing that does not follow from the change itself.

use crate::mutant::{Mutant, Mutator, Place, RAISES};
use crate::project::Language;
use crate::report::hint_in;

/// Longer code is not in a sentence. It is next to it anyway.
const MOST: usize = 40;

/// The parts of a sentence, so that the test can say the same with other words around it.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Mistake {
    /// `total > 20` can be `false`.
    Is(String, String),
    /// `this loop` can `stop here`, and a test fails when it `stops here`.
    Does(String, &'static str, &'static str),
    /// Exactly this limit is not tested, and when that is: `total` is exactly `20`.
    Limit(String, Option<(String, String)>),
}

/// Where the change is, for the words around it.
#[derive(Debug, Clone, Copy)]
pub struct Around<'a> {
    pub source: &'a str,
    pub language: Language,
}

/// What this change does, such as `total > 20 can be false`.
pub fn mistake(mutant: &Mutant, language: Language) -> String {
    match mistake_of(mutant, language) {
        Mistake::Is(what, state) => format!("{what} can be {state}"),
        Mistake::Does(what, does, _) => format!("{what} can {does}"),
        Mistake::Limit(limit, _) => format!("exactly {limit} is not tested"),
    }
}

/// `20 -> 21`, on one line.
pub fn change(mutant: &Mutant) -> String {
    let from = on_one_line(&mutant.original);
    let to = without_added_brackets(&from, on_one_line(&mutant.replacement));
    format!("{from} -> {to}")
}

/// The test that notices this change, when tests ran it and still passed.
pub fn test(mutant: &Mutant, around: Around<'_>) -> String {
    let function = called(&mutant.function);
    let so = match &function {
        Some(name) => format!("Call {name} so that"),
        None => "Write a test in which".to_string(),
    };
    let then = what_to_check(mutant, around.source);
    let mistake = mistake_of(mutant, around.language);
    match &mistake {
        Mistake::Is(what, state)
            if mutant.mutator == Mutator::Condition && !what.starts_with("this ") =>
        {
            match state.as_str() {
                "true" => return format!("{so} {what} is false, and {then}."),
                "false" => return format!("{so} {what} is true, and {then}."),
                _ => {}
            }
        }
        Mistake::Limit(_, Some((what, limit))) => {
            return format!("{so} {what} is exactly {limit}, and {then}.");
        }
        _ => {}
    }
    let of = function.map_or_else(String::new, |name| format!(" of {name}"));
    let when = match mistake {
        Mistake::Is(what, state) => format!("{what} is {state}"),
        Mistake::Does(what, _, does) => format!("{what} {does}"),
        Mistake::Limit(limit, _) => format!("something is wrong exactly at {limit}"),
    };
    format!("Write a test{of} that fails when {when}.")
}

/// The test that is missing where none gets.
pub fn first_test(function: &str, line: u32, is_whole: bool) -> String {
    match called(function) {
        Some(name) if is_whole => {
            format!("Write a test that calls {name}, and check what it does. No test runs it now.")
        }
        Some(name) => {
            format!(
                "Write a test that gets to line {line} in {name}, and check what happens there."
            )
        }
        None => format!("Write a test that gets to line {line}, and check what happens there."),
    }
}

/// `shipping()`, when that is a name to call.
pub fn called(function: &str) -> Option<String> {
    let name = function.rsplit('.').next().unwrap_or(function);
    let name = name.rsplit("::").next().unwrap_or(name);
    let is_name = !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || "_$#".contains(c));
    is_name.then(|| format!("{name}()"))
}

/// What a function returns can only be promised where a `return` is next.
fn what_to_check(mutant: &Mutant, source: &str) -> &'static str {
    let returns = |line: &str| {
        let line = line.trim_start().strip_prefix("return");
        line.is_some_and(|rest| !rest.starts_with(|c: char| c.is_alphanumeric() || c == '_'))
    };
    let start = source[..mutant.span.start]
        .rfind('\n')
        .map_or(0, |at| at + 1);
    let after = source[mutant.span.end..].lines().skip(1);
    let next = after
        .map(str::trim)
        .find(|line| !line.is_empty() && *line != "{");
    match returns(&source[start..]) || next.is_some_and(returns) {
        true => "check what it returns",
        false => "check what happens then",
    }
}

fn mistake_of(mutant: &Mutant, language: Language) -> Mistake {
    let from = on_one_line(&mutant.original);
    let to = without_added_brackets(&from, on_one_line(&mutant.replacement));
    let is = |what: &str, state: &str| Mistake::Is(what.to_string(), state.to_string());
    let hint = hint_in(mutant, language);
    let says = |end: &str| hint.trim_end_matches('.').ends_with(end);
    if matches!(mutant.place, Place::FunctionBody { .. }) && mutant.mutator == Mutator::Block {
        return is("the whole body", "left out");
    }
    if says("is always true") {
        return is(&short(&from, "this condition"), "true");
    }
    if says("is always false") {
        return is(&short(&from, "this condition"), "false");
    }
    if says("exactly on this limit") {
        return limit(&from, &to);
    }
    if says("stops instead of going on with the next item") {
        return Mistake::Does("this loop".into(), "stop here", "stops here");
    }
    if says("goes on instead of stopping") {
        return Mistake::Does("this loop".into(), "go on here", "goes on here");
    }
    if says("this loop never runs") || says("this loop has nothing to go over") {
        return is("this loop", "skipped");
    }
    match mutant.mutator {
        Mutator::Block => is("this code", "left out"),
        Mutator::Branch if from.starts_with("finally") => is("this finally", "left out"),
        Mutator::Chain => is("the ? here", "left out"),
        Mutator::Number => is(&short(&from, "this number"), "another number"),
        Mutator::Regex => is(&short(&from, "this pattern"), "another pattern"),
        Mutator::Match if to == format!("without {from}") => {
            is(&short(&from, "this pattern"), "left out")
        }
        Mutator::Match | Mutator::Branch if says("never chosen") || says("never matches") => {
            Mistake::Does("this case".into(), "never match", "never matches")
        }
        Mutator::Exception if says("no longer caught here") => {
            Mistake::Does("this error".into(), "go uncaught", "is not caught here")
        }
        Mutator::Decorator => is(&short(&from, "this decorator"), "left out"),
        Mutator::Collection if says("collection is empty") => {
            is(&short(&from, "this collection"), "empty")
        }
        Mutator::Collection if says("something is in this collection") => {
            is(&short(&from, "this collection"), "filled")
        }
        Mutator::Call if says("is left out") => match only_names(&from) {
            Some(calls) => is(&short(&calls, "this call"), "left out"),
            None => is("this call", "left out"),
        },
        Mutator::Return => returned(&to),
        _ if mutant.compared.is_some_and(|(_, to)| to == RAISES) => {
            Mistake::Does("this".into(), "raise an error", "raises an error")
        }
        _ => differs(&from, &to, mutant.mutator),
    }
}

fn returned(to: &str) -> Mistake {
    let value = to
        .strip_prefix("return")
        .unwrap_or(to)
        .trim()
        .trim_end_matches(';')
        .trim();
    let (does, returns) = match value {
        "" => return Mistake::Does("it".into(), "return nothing", "returns nothing"),
        "None" => ("return None", "returns None"),
        "null" => ("return null", "returns null"),
        "undefined" => ("return undefined", "returns undefined"),
        "0" => ("return 0", "returns 0"),
        "true" | "True" => ("return true", "returns true"),
        "false" | "False" => ("return false", "returns false"),
        "\"\"" | "''" => ("return an empty text", "returns an empty text"),
        "[]" => ("return an empty list", "returns an empty list"),
        _ => ("return something else", "returns something else"),
    };
    Mistake::Does("it".into(), does, returns)
}

/// `total > 20` to `total >= 20` is about exactly 20.
fn limit(from: &str, to: &str) -> Mistake {
    let nowhere = || Mistake::Limit("this limit".into(), None);
    let (from, to) = (parts(from), parts(to));
    let Some(at) = from.iter().zip(&to).position(|(a, b)| a != b) else {
        return nowhere();
    };
    let side = |parts: &[&str]| parts.concat().trim().to_string();
    let (left, right) = (side(&from[..at]), side(&from[at + 1..]));
    let compares = |side: &str| {
        parts(side)
            .iter()
            .any(|p| matches!(*p, "<" | ">" | "<=" | ">="))
    };
    if left.is_empty() || right.is_empty() || compares(&left) || compares(&right) {
        return nowhere();
    }
    let is_value =
        |side: &str| side.starts_with(|c: char| c.is_ascii_digit() || "\"'-".contains(c));
    let (what, limit) = match is_value(&left) && !is_value(&right) {
        true => (right, left),
        false => (left, right),
    };
    let (what, limit) = (short(&what, "this"), short(&limit, "this limit"));
    match limit == "this limit" || what == "this" {
        true => Mistake::Limit(limit, None),
        false => Mistake::Limit(limit.clone(), Some((what, limit))),
    }
}

/// Says only the part that differs, in whole words and signs.
fn differs(from: &str, to: &str, mutator: Mutator) -> Mistake {
    let is = |what: String, state: String| Mistake::Is(what, state);
    let noun = noun(mutator);
    if opposite(from, to) || opposite(to, from) {
        let what = if from.len() < to.len() { from } else { to };
        return is(short(what, "this condition"), "the opposite".into());
    }
    let whole = (from.to_string(), to.to_string());
    let (mut from, mut to) = (parts(from), parts(to));
    let same = from.iter().zip(&to).take_while(|(a, b)| a == b).count();
    let ends = from.iter().rev().zip(to.iter().rev());
    let after = ends.take_while(|(a, b)| a == b).count();
    let after = after.min(from.len().min(to.len()) - same);
    let cut = |parts: &[&str]| parts[same..parts.len() - after].concat().trim().to_string();
    let (mut what, mut state) = (cut(&from), cut(&to));
    if !is_whole(&what) || !is_whole(&state) {
        (what, state) = (from.drain(..).collect(), to.drain(..).collect());
    }
    let of_kind = match mutator {
        _ if state.is_empty() => Some("left out"),
        _ if what.is_empty() && mutator == Mutator::Sign => {
            return is(short(&whole.0, noun), short(&whole.1, "something else"));
        }
        _ if what.is_empty() => {
            return is(short(&state, "something"), "added".into());
        }
        Mutator::String => Some("another text"),
        _ => None,
    };
    // An item goes with the comma after it.
    let what = short(what.trim_matches([',', ' ']), noun);
    match of_kind {
        Some(state) => is(what, state.into()),
        None => is(what, short(&state, "something else")),
    }
}

fn noun(mutator: Mutator) -> &'static str {
    match mutator {
        Mutator::Arithmetic => "this calculation",
        Mutator::Boundary | Mutator::Equality => "this comparison",
        Mutator::Logic | Mutator::Condition => "this condition",
        Mutator::Number => "this number",
        Mutator::Assignment => "this value",
        Mutator::Call | Mutator::Unwrap => "this call",
        Mutator::Branch | Mutator::Match => "this case",
        Mutator::Collection => "this collection",
        Mutator::String => "this text",
        Mutator::Loop => "this loop",
        Mutator::Exception => "this error",
        Mutator::Regex => "this pattern",
        _ => "this",
    }
}

fn opposite(from: &str, to: &str) -> bool {
    let rest = to.strip_prefix("not ").or_else(|| to.strip_prefix('!'));
    rest.is_some_and(|rest| {
        let rest = rest.trim();
        let inner = rest
            .strip_prefix('(')
            .and_then(|rest| rest.strip_suffix(')'));
        rest == from || inner == Some(from)
    })
}

/// Brackets and quotes that open also close.
fn is_whole(code: &str) -> bool {
    let mut open = Vec::new();
    for part in parts(code) {
        match part {
            "(" => open.push(")"),
            "[" => open.push("]"),
            "{" => open.push("}"),
            ")" | "]" | "}" if open.pop() != Some(part) => return false,
            "\"" | "'" | "`" => return false,
            _ => {}
        }
    }
    open.is_empty()
}

/// `a(b).c(d)` is `a().c()`. Absent when there is more to it than names and calls.
fn only_names(code: &str) -> Option<String> {
    let mut names = String::new();
    let mut depth = 0;
    for part in parts(code.trim_end_matches(';')) {
        match part {
            "(" => {
                depth += 1;
                if depth == 1 {
                    names.push_str("()");
                }
            }
            ")" => depth -= 1,
            _ if depth == 0 => names.push_str(part),
            _ => {}
        }
    }
    let is_name = |c: char| c.is_alphanumeric() || "_.$#:->?!\\()".contains(c);
    let is_named = names.starts_with(|c: char| c.is_alphabetic() || "_$\\".contains(c));
    (is_named && names.contains("()") && names.chars().all(is_name)).then_some(names)
}

/// In Rust a change comes with brackets around both sides, `(a) >= (b)` for `a > b`. Without them
/// it is plain again what changed.
fn without_added_brackets(from: &str, to: String) -> String {
    let is_code = |part: &&&str| !matches!(**part, "(" | ")" | " ");
    let (mut all, other) = (parts(from), parts(&to));
    let changed: Vec<usize> = (0..all.len()).filter(|at| is_code(&&all[*at])).collect();
    let other: Vec<&str> = other.iter().filter(is_code).copied().collect();
    if changed.len() != other.len() {
        return to;
    }
    let mut differs = (changed.iter().zip(&other)).filter(|(at, new)| all[**at] != **new);
    match (differs.next(), differs.next()) {
        (Some((at, new)), None) => {
            let (at, new) = (*at, *new);
            all[at] = new;
            all.concat()
        }
        _ => to,
    }
}

fn on_one_line(code: &str) -> String {
    code.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn short(code: &str, noun: &str) -> String {
    match code.chars().count() > MOST {
        true => noun.to_string(),
        false => code.to_string(),
    }
}

/// Words, numbers, texts, spaces and signs.
fn parts(code: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut rest = code;
    while let Some(first) = rest.chars().next() {
        let run = |is_in: &dyn Fn(char) -> bool| rest.find(|c| !is_in(c)).unwrap_or(rest.len());
        let is_word = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
        let end = if first.is_ascii_digit() {
            run(&|c| is_word(c) || c == '.')
        } else if is_word(first) {
            run(&is_word)
        } else if first == ' ' {
            1
        } else if "\"'`".contains(first) {
            text_end(rest, first).unwrap_or(1)
        } else if "=<>!&|+-*/%?^~.:".contains(first) {
            run(&|c| "=<>!&|+-*/%?^~.:".contains(c))
        } else {
            first.len_utf8()
        };
        parts.push(&rest[..end]);
        rest = &rest[end..];
    }
    parts
}

/// Where a text that starts here is over.
fn text_end(code: &str, quote: char) -> Option<usize> {
    let mut is_escaped = false;
    for (at, c) in code.char_indices().skip(1) {
        if c == quote && !is_escaped {
            return Some(at + 1);
        }
        is_escaped = c == '\\' && !is_escaped;
    }
    None
}

#[cfg(test)]
mod tests;
