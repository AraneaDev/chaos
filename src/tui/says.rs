//! A change in plain words: what can be wrong in the code without a test that notices it, and the
//! test that would. A sentence only says what is sure for this change in this language. Without
//! words of its own a change is told as the old code and the new code.

mod code;
mod owner;

use crate::mutant::{Answer, FIRST_SIDE, LAST_SIDE, Mutant, Mutator, Place, RAISES};
use crate::project::Language;
use crate::report::hint_in;
use code::{MOST, on_one_line, only_names, short, without_added_brackets};

pub use owner::{called, called_among, is_own_body};

/// Where the change is, for the words around it.
#[derive(Debug, Clone, Copy)]
pub struct Around<'a> {
    pub source: &'a str,
    pub language: Language,
}

/// A change, in the three ways that a sentence needs it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Mistake {
    /// `total > 20 can be false`
    says: String,
    /// `when this loop stops here`, behind `a test that fails`.
    fails: String,
    /// `total is exactly 20`: without it no test can notice the change.
    needs: Option<String>,
}

/// What this change does, such as `total > 20 can be false`.
pub fn mistake(mutant: &Mutant, around: Around<'_>) -> String {
    mistake_of(mutant, around).says
}

/// `20 -> 21`, on one line.
pub fn change(mutant: &Mutant) -> String {
    let (from, to) = texts(mutant);
    format!("{from} -> {to}")
}

/// The test that notices this change, when tests ran it and still passed.
pub fn test(mutant: &Mutant, around: Around<'_>) -> String {
    let function = owner::to_call(mutant, around);
    let is_itself = function.as_ref().is_some_and(|it| it.is_itself);
    let function = function.map(|it| it.name);
    let Mistake { fails, needs, .. } = mistake_of(mutant, around);
    let Some(needs) = needs else {
        let of = function.map_or_else(String::new, |name| format!(" of {name}"));
        return format!("Write a test{of} that fails {fails}.");
    };
    let start = match function {
        Some(name) => format!("Call {name} so that"),
        None => "Write a test in which".to_string(),
    };
    let check = match is_itself && owner::is_returned(mutant, around) {
        true => "check what it returns. The mistake has to change that",
        false => "check something that the mistake changes",
    };
    format!("{start} {needs}, and {check}.")
}

/// The test that is missing where none gets.
pub fn first_test(mutant: &Mutant, is_uncalled: bool, around: Around<'_>) -> String {
    let line = mutant.line;
    match owner::to_call(mutant, around) {
        Some(it) if is_uncalled && it.is_itself => {
            let name = it.name;
            format!("Write a test that calls {name}, and check what it does. No test runs it now.")
        }
        Some(it) => {
            let name = it.name;
            format!(
                "Write a test of {name} that gets to line {line}, and check what happens there."
            )
        }
        None => format!("Write a test that gets to line {line}, and check what happens there."),
    }
}

fn texts(mutant: &Mutant) -> (String, String) {
    let from = on_one_line(&mutant.original);
    let to = without_added_brackets(&from, on_one_line(&mutant.replacement));
    (from, to)
}

/// `what` can `does`, and a test fails when it `did`.
fn does(what: &str, does: &str, did: &str) -> Mistake {
    Mistake {
        says: format!("{what} can {does}"),
        fails: format!("when {what} {did}"),
        needs: None,
    }
}

fn left_out(what: &str) -> Mistake {
    does(what, "be left out", "is left out")
}

/// The old code and the new code. Always right, when there is room for both.
fn plain(from: &str, to: &str, noun: &str) -> Mistake {
    let is_short = |code: &str| code.chars().count() <= MOST;
    match is_short(from) && is_short(to) {
        true => does(from, &format!("be {to}"), &format!("becomes {to}")),
        false => Mistake {
            says: format!(
                "{} can be {}",
                short(from, noun),
                short(to, "something else")
            ),
            ..unnamed("")
        },
    }
}

/// For a change that has to be looked at: `THE MISTAKE` shows it.
fn unnamed(says: &str) -> Mistake {
    Mistake {
        says: says.to_string(),
        fails: "with this mistake".to_string(),
        needs: None,
    }
}

fn mistake_of(mutant: &Mutant, around: Around<'_>) -> Mistake {
    let (from, to) = texts(mutant);
    let noun = noun(mutant.mutator);
    if matches!(mutant.place, Place::FunctionBody { .. }) && mutant.mutator == Mutator::Block {
        return body(mutant, &to, around);
    }
    match mutant.compared {
        Some((_, FIRST_SIDE | LAST_SIDE)) => return plain(&from, &to, noun),
        Some((old, RAISES)) => {
            return operator_of(&from, &to, old).unwrap_or_else(|| plain(&from, &to, noun));
        }
        _ => {}
    }
    if let Some(told) = by_kind(mutant, &from, &to, around) {
        return told;
    }
    if mutant.answer == Some(Answer::SidesNot) {
        // In Python one `not` goes in front of it all, which only holds for the first side.
        let sides = match around.language {
            Language::Python => "the first side",
            _ => "each side",
        };
        let sides = format!("{sides} of {}", short(&from, "this condition"));
        return does(&sides, "be the opposite", "becomes the opposite");
    }
    if let Some(what) = code::opposite(&from, &to) {
        let what = short(what, "this condition");
        return does(&what, "be the opposite", "becomes the opposite");
    }
    if let Some((old, new)) = code::swapped(&from, &to, mutant.compared) {
        return does(&old, &format!("be {new}"), &format!("becomes {new}"));
    }
    plain(&from, &to, noun)
}

/// `is can be <`, also for a change that can raise an error.
fn operator_of(from: &str, to: &str, old: &str) -> Option<Mistake> {
    let (old, new) = code::swapped(from, to, Some((old, "")))?;
    Some(does(&old, &format!("be {new}"), &format!("becomes {new}")))
}

/// The kinds that have words of their own.
fn by_kind(mutant: &Mutant, from: &str, to: &str, around: Around<'_>) -> Option<Mistake> {
    let is_block = from.starts_with('{') && to == "{}";
    let is_false = matches!(to, "false" | "False");
    let is_answer = is_false || matches!(to, "true" | "True");
    Some(match mutant.mutator {
        // The arm of a `match (true)`.
        Mutator::Match if is_false => never(from),
        Mutator::Condition | Mutator::Loop | Mutator::Unwrap | Mutator::Boolean if is_answer => {
            always(from, to, around.language)
        }
        Mutator::Block if matches!(to, "{}" | ";" | "") => left_out("this code"),
        Mutator::Branch if is_block => left_out("this code"),
        Mutator::Branch if from.strip_prefix("finally").map(str::trim) == Some(to) => {
            left_out("the word finally")
        }
        Mutator::Loop | Mutator::Branch if is_about_loop(mutant, from, around) => {
            match from.starts_with("continue") {
                true => does("this loop", "stop here", "stops here"),
                false => does("this loop", "go on here", "goes on here"),
            }
        }
        Mutator::Loop if matches!(to, "[]" | "no items") => {
            does("this loop", "be skipped", "is skipped")
        }
        Mutator::Condition if from.starts_with("for ") => {
            does("this loop", "be skipped", "is skipped")
        }
        Mutator::Branch | Mutator::Match => return case(mutant, from, to, around.language),
        Mutator::Boundary => return code::limit(from, to, mutant, around.source).map(exactly),
        Mutator::Number => number(from, to),
        Mutator::String => text(from, to),
        Mutator::Regex => Mistake {
            says: format!("{} can be another pattern", short(from, "this pattern")),
            ..plain(from, to, "this pattern")
        },
        Mutator::Collection => return collection(from, to),
        Mutator::Chain if from.matches('?').count() == 1 && from.replace('?', "") == to => {
            left_out("the ? here")
        }
        Mutator::Return if code::opposite(from, to).is_none() => returned(from, to),
        Mutator::Exception => uncaught(from, to),
        Mutator::Decorator => left_out(&short(&format!("@{from}"), "this decorator")),
        Mutator::Cast if from.starts_with('(') && from.ends_with(to) => {
            left_out(&short(from[..from.len() - to.len()].trim(), "this cast"))
        }
        Mutator::Call | Mutator::Assignment => return statement(from, to),
        _ => return None,
    })
}

/// A jump that is about the loop around it both before and after the change. With a label it is
/// about one further out, and in TypeScript a `break` in a `switch` only leaves that.
fn is_about_loop(mutant: &Mutant, from: &str, around: Around<'_>) -> bool {
    let is_stop = from.starts_with("continue");
    let before = &around.source[..mutant.span.start];
    let can_be_switch =
        around.language == Language::TypeScript && is_stop && code::has_word(before, "switch");
    matches!(from.trim_end_matches(';'), "continue" | "break") && !can_be_switch
}

fn exactly((what, limit): (String, String)) -> Mistake {
    Mistake {
        says: format!("exactly {limit} goes unnoticed"),
        fails: String::new(),
        needs: Some(format!("{what} is exactly {limit}")),
    }
}

/// A condition that has one answer. Only a test in which it would have the other one can notice.
fn always(from: &str, to: &str, language: Language) -> Mistake {
    let is_literal = matches!(from.to_lowercase().as_str(), "true" | "false");
    let what = short(from, "this condition");
    if is_literal {
        return plain(from, to, "this condition");
    }
    let told = plain(&what, &to.to_lowercase(), "this condition");
    if from.starts_with("let ") {
        return told;
    }
    // `items` is not `true` itself in a language that takes anything for a condition.
    let is = match language == Language::Rust || code::is_yes_or_no(from) {
        true => "is",
        false => "counts as",
    };
    let other = to.eq_ignore_ascii_case("false");
    Mistake {
        needs: Some(format!("{what} {is} {other}")),
        ..told
    }
}

fn never(what: &str) -> Mistake {
    let what = short(what, "this pattern");
    does(&what, "never match", "never matches")
}

fn case(mutant: &Mutant, from: &str, to: &str, language: Language) -> Option<Mistake> {
    let is_switch = matches!(language, Language::Php | Language::TypeScript);
    if let Some(gone) = to.strip_prefix("without ") {
        return Some(match gone == from {
            true => left_out(&short(gone, "this pattern")),
            false => {
                let from = short(from, "this range");
                let gone = short(gone, "one value");
                let left = format!("be left out of {from}");
                does(&gone, &left, &format!("is left out of {from}"))
            }
        });
    }
    if to == "never matches" {
        return Some(never(from));
    }
    if is_switch && matches!(mutant.place, Place::MatchCase { .. }) {
        return Some(left_out("the code of this case"));
    }
    if to.starts_with("throw ") {
        return Some(does("this arm", "throw an error", "throws an error"));
    }
    let hint = hint_in(mutant, language);
    let is_never = hint.ends_with("never matches.") || hint.ends_with("never chosen.");
    is_never.then(|| never(from))
}

fn number(from: &str, to: &str) -> Mistake {
    let to = code::worked_out(to).unwrap_or_else(|| to.to_string());
    Mistake {
        says: format!("{} can be another number", short(from, "this number")),
        ..plain(from, &to, "this number")
    }
}

fn text(from: &str, to: &str) -> Mistake {
    let what = short(from, "this text");
    let empty = to.trim_start_matches(['f', 'F', 'r', 'R', 'u', 'U']);
    let becomes = match empty {
        "\"\"" | "''" | "``" => "an empty text".to_string(),
        _ => short(to, "another text"),
    };
    does(&what, "be another text", &format!("becomes {becomes}"))
}

fn collection(from: &str, to: &str) -> Option<Mistake> {
    const EMPTY: [&str; 7] = ["[]", "{}", "()", "set()", "array()", "vec![]", "&[]"];
    let what = short(from, "this collection");
    let is_new = from.starts_with("new ") || from.starts_with("Array(");
    let is_empty = EMPTY.contains(&to) || to.ends_with("::new()") || (is_new && to.ends_with("()"));
    if is_empty {
        return Some(does(&what, "be empty", "becomes empty"));
    }
    let was_empty = EMPTY.contains(&from) || from.ends_with("()");
    was_empty.then(|| does(&what, "be filled", "is not empty at the start"))
}

fn returned(from: &str, to: &str) -> Mistake {
    // A whole small function stands for its value.
    let (what, value) = match to.strip_prefix("() => ") {
        Some(value) if from.contains("=>") => ("this function", value),
        _ => ("this", to),
    };
    let value = value.strip_prefix("return").unwrap_or(value);
    let value = match value.trim().trim_end_matches(';').trim() {
        "" => "nothing",
        "\"\"" | "''" => "an empty text",
        "[]" => "an empty list",
        value => value,
    };
    match value.chars().count() > MOST {
        true => unnamed(&format!("{what} can return something else")),
        false => does(
            what,
            &format!("return {value}"),
            &format!("returns {value}"),
        ),
    }
}

/// A body that does nothing, or gives one fixed value. The function in which it stands can be
/// another one than the test calls, and then it goes by its own name.
fn body(mutant: &Mutant, to: &str, around: Around<'_>) -> Mistake {
    let name = owner::body_of(mutant, around);
    let is_called = owner::to_call(mutant, around).is_some_and(|it| it.is_itself);
    let inside = to.trim_start_matches('{').trim_end_matches('}').trim();
    let is_python = around.language == Language::Python;
    let gives = match inside {
        "" | "()" => None,
        // Without a `yield` this is no generator any more.
        "return None" if is_python && !code::has_word(text_of(mutant, around), "yield") => None,
        _ => Some(inside.strip_prefix("return ").unwrap_or(inside)),
    };
    let Some(value) = gives else {
        return left_out(&match name {
            Some(_) if is_called => "the whole body".to_string(),
            Some(name) => format!("the body of {name}"),
            None => "the body of this function".to_string(),
        });
    };
    let what = match name {
        Some(_) if is_called => "it".to_string(),
        Some(name) => name,
        None => "this function".to_string(),
    };
    match value.chars().count() > MOST {
        true => unnamed(&format!("{what} can always return one fixed value")),
        false => does(
            &what,
            &format!("always return {value}"),
            &format!("always returns {value}"),
        ),
    }
}

fn text_of<'a>(mutant: &Mutant, around: Around<'a>) -> &'a str {
    around
        .source
        .get(mutant.span.start..mutant.span.end)
        .unwrap_or("")
}

/// Of several types that are caught, the one that is not any more.
fn uncaught(from: &str, to: &str) -> Mistake {
    let left_out = code::left_out_type(from, to);
    let what = left_out.map_or_else(|| "this error".to_string(), |it| short(it, "this error"));
    does(&what, "go uncaught", "is not caught here")
}

/// A statement that goes, or a call without a value.
fn statement(from: &str, to: &str) -> Option<Mistake> {
    let from = from.trim_end_matches(';').trim_end();
    let names = only_names(from).map(|calls| short(&calls, "this call"));
    match to {
        ";" | "" | "()" | "None" | "null" => Some(left_out(&match names {
            Some(names) => names,
            None if from.starts_with("throw ") => "this throw".to_string(),
            None => short(from, "this statement"),
        })),
        "undefined" => {
            let what = names.unwrap_or_else(|| short(from, "this call"));
            Some(does(&what, "be undefined", "becomes undefined"))
        }
        _ => None,
    }
}

fn noun(mutator: Mutator) -> &'static str {
    match mutator {
        Mutator::Arithmetic => "this calculation",
        Mutator::Boundary | Mutator::Equality => "this comparison",
        Mutator::Logic | Mutator::Condition => "this condition",
        Mutator::Number => "this number",
        Mutator::Assignment => "this statement",
        Mutator::Call | Mutator::Unwrap => "this call",
        Mutator::Branch | Mutator::Match => "this case",
        Mutator::Collection => "this collection",
        Mutator::String => "this text",
        Mutator::Loop => "this loop",
        Mutator::Exception => "this error",
        Mutator::Regex => "this pattern",
        _ => "this code",
    }
}

#[cfg(test)]
mod tests;
