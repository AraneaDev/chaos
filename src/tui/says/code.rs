//! What a sentence has to know of a piece of code, from its text alone. Whoever is not sure gets
//! no answer here.

use super::owner::open_brackets;
use crate::mutant::Mutant;

/// Longer code is not in a sentence. It is next to it anyway.
pub const MOST: usize = 40;

const SIGNS: &str = "=<>!&|+-*/%?^~.:";
const COMPARES: [&str; 11] = [
    "<", ">", "<=", ">=", "==", "!=", "===", "!==", "<>", "<=>", "=",
];
/// Words that join or compare, as signs do elsewhere.
const JOINS: [&str; 9] = [
    "and",
    "or",
    "xor",
    "not",
    "in",
    "is",
    "if",
    "else",
    "instanceof",
];

pub fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$'
}

/// Where this whole word stands.
pub fn words<'a>(code: &'a str, word: &'a str) -> impl Iterator<Item = usize> + 'a {
    let matches = code.match_indices(word);
    matches.map(|(at, _)| at).filter(move |&at| {
        !code[..at].ends_with(is_word) && !code[at + word.len()..].starts_with(is_word)
    })
}

pub fn has_word(code: &str, word: &str) -> bool {
    words(code, word).next().is_some()
}

pub fn on_one_line(code: &str) -> String {
    code.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn short(code: &str, noun: &str) -> String {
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
        let end = if first.is_ascii_digit() {
            run(&|c| is_word(c) || c == '.')
        } else if is_word(first) {
            run(&is_word)
        } else if "\"'`".contains(first) {
            text_end(rest, first).unwrap_or(1)
        } else if SIGNS.contains(first) {
            run(&|c| SIGNS.contains(c))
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

fn is_sign(part: &str) -> bool {
    part.starts_with(|c| SIGNS.contains(c))
}

fn is_joining(part: &str) -> bool {
    is_sign(part) || JOINS.contains(&part)
}

/// Two parts that can stand in the same place: both a sign or joining word, or both a name.
fn are_alike(a: &str, b: &str) -> bool {
    let is_name = |part: &str| {
        !is_joining(part) && part.starts_with(|c| is_word(c) && !char::is_ascii_digit(&c))
    };
    (is_joining(a) && is_joining(b) && (a == "not") == (b == "not")) || (is_name(a) && is_name(b))
}

/// The one part that differs, without looking at spaces and brackets: its place in `from`, and
/// what it becomes.
fn one_other<'a>(from: &[&str], to: &[&'a str]) -> Option<(usize, &'a str)> {
    let is_code = |part: &str| !matches!(part, "(" | ")" | " ");
    let places: Vec<usize> = (0..from.len()).filter(|&at| is_code(from[at])).collect();
    let to: Vec<&str> = to.iter().copied().filter(|part| is_code(part)).collect();
    if places.len() != to.len() {
        return None;
    }
    let mut others = (places.into_iter().zip(to)).filter(|&(at, new)| from[at] != new);
    let one = others.next()?;
    (others.next().is_none() && are_alike(from[one.0], one.1)).then_some(one)
}

/// In Rust a change comes with brackets around both sides, `(a) >= (b)` for `a > b`. Without them
/// it is plain again what changed.
pub fn without_added_brackets(from: &str, to: String) -> String {
    let mut all = parts(from);
    match one_other(&all, &parts(&to)) {
        Some((at, new)) => {
            all[at] = new;
            all.concat()
        }
        None => to,
    }
}

/// `+` and `-`, when that is the whole change and `+` is there once. `is not` is two words, so for
/// a comparison the change itself tells what it was.
pub fn swapped(from: &str, to: &str, compared: Option<(&str, &str)>) -> Option<(String, String)> {
    let old = parts(from);
    let count = |part: &str| old.iter().filter(|other| **other == part).count();
    if let Some((at, new)) = one_other(&old, &parts(to)) {
        let is_part_of_two = matches!(old[at], "is" | "not" | "in") || matches!(new, "is" | "not");
        if !is_part_of_two || !from.contains(" not ") {
            return (count(old[at]) == 1).then(|| (old[at].to_string(), new.to_string()));
        }
    }
    let (was, _) = compared?;
    let was = format!(" {was} ");
    let (left, right) = from.split_once(&was)?;
    let new = to.strip_prefix(left)?.strip_suffix(right)?;
    let is_operator = new.starts_with(' ')
        && new.ends_with(' ')
        && new
            .split(' ')
            .all(|word| word.is_empty() || is_joining(word));
    let is_there_once = !right.contains(&was);
    (is_operator && is_there_once).then(|| (was.trim().to_string(), new.trim().to_string()))
}

/// What is turned around: `a` for `a` and `!a`, either way.
pub fn opposite<'a>(from: &'a str, to: &'a str) -> Option<&'a str> {
    if is_not(to, from) {
        return Some(from);
    }
    is_not(from, to).then_some(to)
}

fn is_not(not: &str, of: &str) -> bool {
    let word = not.strip_prefix("not ");
    let Some(rest) = word.or_else(|| not.strip_prefix('!')) else {
        return false;
    };
    let rest = rest.trim();
    let inner = rest.strip_prefix('(').and_then(|r| r.strip_suffix(')'));
    if inner == Some(of) && open_brackets(of).is_some_and(|open| open.is_empty()) {
        return true;
    }
    // Without brackets `not` holds for all of a comparison, and `!` for one value.
    let is_all = |part: &&str| match word.is_some() {
        true => !matches!(*part, "and" | "or" | "if" | "else"),
        false => {
            matches!(*part, "." | "::" | "->" | "?." | "?->" | "instanceof") || !is_joining(part)
        }
    };
    rest == of && outside(of).iter().all(is_all)
}

/// The parts that are not inside brackets.
fn outside(code: &str) -> Vec<&str> {
    let mut depth = 0;
    let is_outside = |part: &&str| {
        match *part {
            "(" | "[" | "{" => depth += 1,
            ")" | "]" | "}" => depth -= 1,
            _ => return depth == 0,
        }
        false
    };
    parts(code).into_iter().filter(is_outside).collect()
}

/// Whether this can only be true or false.
pub fn is_yes_or_no(code: &str) -> bool {
    let outside = outside(code);
    let compares = |part: &str| {
        (COMPARES[..9].contains(&part)) || matches!(part, "in" | "is" | "not" | "instanceof")
    };
    let mixes = |part: &str| matches!(part, "and" | "or" | "||" | "&&" | "??" | "?" | "?:" | "if");
    let starts = |part: &&str| part.starts_with('!') && !part.starts_with("!=");
    let is_not = outside.first().is_some_and(starts);
    (is_not || outside.iter().any(|part| compares(part))) && !outside.iter().any(|p| mixes(p))
}

/// `total` and `20` for `total > 20` that becomes `total >= 20`: only at exactly 20 these differ.
/// Not for the test of a loop, which mostly gets to its limit in any test.
pub fn limit(from: &str, to: &str, mutant: &Mutant, source: &str) -> Option<(String, String)> {
    let (from, to) = (parts(from), parts(to));
    let (at, new) = one_other(&from, &to)?;
    let is_limit = matches!(
        (from[at], new),
        (">", ">=") | (">=", ">") | ("<", "<=") | ("<=", "<")
    );
    let is_one = |part: &&&str| COMPARES.contains(part) || JOINS.contains(part);
    let joins = |part: &&&str| matches!(**part, "&&" | "||" | "??" | "?" | "?:" | ":" | "=>");
    let others = from.iter().filter(|p| is_one(p) || joins(p)).count();
    if !is_limit || others != 1 || is_test_of_loop(&source[..mutant.span.start]) {
        return None;
    }
    let side = |parts: &[&str]| parts.concat().trim().to_string();
    let (left, right) = (side(&from[..at]), side(&from[at + 1..]));
    let is_value =
        |side: &str| side.starts_with(|c: char| c.is_ascii_digit() || "\"'-".contains(c));
    let (what, limit) = match is_value(&left) && !is_value(&right) {
        true => (right, left),
        false => (left, right),
    };
    let fits = |side: &str| !side.is_empty() && side.chars().count() <= MOST;
    (fits(&what) && fits(&limit)).then_some((what, limit))
}

/// Whether what comes next stands in the header of a loop. Sooner yes than no.
fn is_test_of_loop(before: &str) -> bool {
    ["while", "for"].into_iter().any(|word| {
        let Some(at) = words(before, word).last() else {
            return false;
        };
        let header = &before[at + word.len()..];
        let is_over = header.contains(['{', '}']) || header.contains(":\n");
        let open = open_brackets(header);
        !is_over
            && open.is_some_and(|open| open.iter().all(|c| *c == '('))
            && !(header.contains('\n') && !header.contains('('))
    })
}

/// `66` for `65 + 1`, and `-1` for `0 - 1`.
pub fn worked_out(code: &str) -> Option<String> {
    let inside = code.strip_prefix('(').and_then(|c| c.strip_suffix(')'));
    let code = inside.unwrap_or(code);
    let (number, step) = match code.strip_suffix("+ 1") {
        Some(number) => (number, 1),
        None => (code.strip_suffix("- 1")?, -1),
    };
    let number = number.trim().replace('_', "");
    if let Ok(whole) = number.parse::<i64>() {
        return Some(whole.checked_add(step)?.to_string());
    }
    let is_plain = number.chars().all(|c| c.is_ascii_digit() || c == '.');
    let number: f64 = is_plain.then(|| number.parse().ok())??;
    Some((number + step as f64).to_string())
}

/// `a(b).c(d)` is `a().c()`. Absent when there is more to it than names and calls.
pub fn only_names(code: &str) -> Option<String> {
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
    let is_fine = |c: char| c.is_alphanumeric() || "_.$#:->?!\\()".contains(c);
    let is_named = names.starts_with(|c: char| c.is_alphabetic() || "_$\\".contains(c));
    (is_named && names.contains("()") && names.chars().all(is_fine)).then_some(names)
}

/// `KeyError` for `(KeyError, ValueError)` that becomes `ValueError`.
pub fn left_out_type<'a>(from: &'a str, to: &str) -> Option<&'a str> {
    fn types(code: &str) -> impl Iterator<Item = &str> {
        let is_type = |c: char| is_word(c) || ".\\".contains(c);
        let all = code.split(move |c| !is_type(c));
        all.filter(|name| !name.is_empty() && *name != "catch" && !name.starts_with('$'))
    }
    let kept: Vec<&str> = types(to).collect();
    let mut gone = types(from).filter(|name| !kept.contains(name));
    let first = gone.next()?;
    (gone.next().is_none() && !kept.is_empty() && !to.contains("throw")).then_some(first)
}
