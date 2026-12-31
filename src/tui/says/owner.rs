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

/// The function around a change, as a test sees it.
pub(super) struct Reach {
    /// `Cart.total()`
    pub name: String,
    /// The change is in this function itself, and not in another one inside it.
    pub is_itself: bool,
}

/// What a test calls to get to this change. A function inside another one is out of its reach, so
/// that is the one around it. Absent when that is not sure, and for what no test can call by its
/// name: a constructor, a property, or something private.
pub(super) fn to_call(mutant: &Mutant, around: Around<'_>) -> Option<Reach> {
    let (names, sign) = path(&mutant.function);
    let before = around.source.get(..mutant.span.start)?;
    let mut declared = Vec::new();
    for name in &names {
        let found = declaration(name, before, around);
        // In Rust the type can be in another file than what it does.
        let is_rust_type =
            around.language == Language::Rust && name.starts_with(char::is_uppercase);
        match found {
            Some(found) if !found.is_type => {
                declared.push(name);
                let is_first = declared.len() == 1;
                if !can_be_called(name, &found, before, is_first, around) {
                    return None;
                }
                let name = called(&names[..declared.len()].join(sign))?;
                let is_itself = declared.len() == names.len();
                return Some(Reach { name, is_itself });
            }
            Some(found) if declared.is_empty() && !is_exported(name, &found, around) => {
                return None;
            }
            None if !is_rust_type => return None,
            _ => declared.push(name),
        }
    }
    None
}

/// Where a name gets its meaning.
struct Declared<'a> {
    is_type: bool,
    /// The words in front of it, such as `private static`.
    words: Vec<&'a str>,
    line: usize,
    /// Where the name is over.
    end: usize,
}

/// The last declaration of this name. Only for a line that has nothing else in front of it than
/// what belongs there, so that a comment or a call is none.
fn declaration<'a>(name: &str, before: &str, around: Around<'a>) -> Option<Declared<'a>> {
    const TYPES: [&str; 7] = [
        "class",
        "struct",
        "enum",
        "trait",
        "interface",
        "mod",
        "union",
    ];
    const MORE: [&str; 21] = [
        "pub",
        "const",
        "let",
        "var",
        "async",
        "unsafe",
        "extern",
        "default",
        "export",
        "declare",
        "abstract",
        "final",
        "readonly",
        "static",
        "public",
        "private",
        "protected",
        "override",
        "get",
        "set",
        "accessor",
    ];
    if !is_name(name) {
        return None;
    }
    let all: Vec<usize> = words(before, name).collect();
    all.into_iter().rev().find_map(|at| {
        let source = around.source;
        let line = source[..at]
            .rfind(['\n', ';', '{', '}'])
            .map_or(0, |at| at + 1);
        let front = source[line..at].trim_end_matches([' ', '&', '*']);
        let words: Vec<&str> = front.split_whitespace().collect();
        let word = |word: &&str| word.split('(').next().unwrap_or_default().to_lowercase();
        let is_function = |word: &str| matches!(word, "def" | "fn" | "function");
        let mut plain = words.iter().map(word);
        let fits = plain
            .all(|w| MORE.contains(&w.as_str()) || TYPES.contains(&w.as_str()) || is_function(&w));
        let last = words.last().map(word).unwrap_or_default();
        let is_type = TYPES.contains(&last.as_str());
        let end = at + name.len();
        let is_named = is_type || is_function(&last);
        let holds = around.language == Language::TypeScript && holds_function(&source[end..]);
        (fits && (is_named || holds)).then_some(Declared {
            is_type,
            words,
            line,
            end,
        })
    })
}

/// Whether a method or a function follows its name: `(a) {`, or `= (a) =>`.
fn holds_function(after: &str) -> bool {
    let after = after.trim_start();
    let value = match after.strip_prefix(':') {
        Some(kind) => kind.split_once(" = ").map(|(_, value)| value),
        None => after.strip_prefix('='),
    };
    if let Some(value) = value {
        let value = value.trim_start();
        let value = value.strip_prefix("async").unwrap_or(value).trim_start();
        let next = after_list(value).unwrap_or_else(|| value.trim_start_matches(is_word));
        let is_arrow = next
            .split(['\n', ';', '{'])
            .next()
            .is_some_and(|n| n.contains("=>"));
        return value.starts_with("function") || is_arrow;
    }
    let list = match after.starts_with('<') {
        true => after.find('(').map_or("", |at| &after[at..]),
        false => after,
    };
    // A call can stand alone on a line too, but no body comes after it.
    after_list(list).is_some_and(|next| next.trim_start().starts_with(['{', ':']))
}

/// What comes after the brackets that open here.
fn after_list(code: &str) -> Option<&str> {
    if !code.starts_with('(') {
        return None;
    }
    let ends = code.match_indices(')').map(|(at, _)| at + 1);
    let mut ends =
        ends.filter(|&at| open_brackets(&code[..at]).is_some_and(|open| open.is_empty()));
    ends.next().map(|at| &code[at..])
}

fn can_be_called(
    name: &str,
    declared: &Declared<'_>,
    before: &str,
    is_first: bool,
    around: Around<'_>,
) -> bool {
    let is_special = name == "constructor" || name.starts_with('#') || name.starts_with("__");
    let is_hidden = |word: &&str| {
        let word = word.to_lowercase();
        matches!(
            word.as_str(),
            "private" | "protected" | "get" | "set" | "accessor" | "abstract"
        )
    };
    !is_special
        && !declared.words.iter().any(is_hidden)
        && (!is_first || is_exported(name, declared, around))
        && (around.language != Language::Python || has_plain_decorators(&before[..declared.line]))
}

/// Whether a test can import this. Only in TypeScript that has to be asked for.
fn is_exported(name: &str, declared: &Declared<'_>, around: Around<'_>) -> bool {
    if around.language != Language::TypeScript || declared.words.contains(&"export") {
        return true;
    }
    around.source.lines().any(|line| {
        let line = line.trim();
        let is_list = line.starts_with("export {") || line.starts_with("export default ");
        let is_old = line.starts_with("module.exports") || line.starts_with("exports.");
        (is_list || is_old) && super::code::has_word(line, name)
    })
}

/// A decorator can make anything of a function, such as a property. These leave it a function.
fn has_plain_decorators(above: &str) -> bool {
    const PLAIN: [&str; 7] = [
        "staticmethod",
        "classmethod",
        "cache",
        "cached",
        "lru_cache",
        "wraps",
        "override",
    ];
    let lines = above.lines().rev().map(str::trim);
    let mut decorators = lines.take_while(|line| !line.is_empty() && !line.ends_with(':'));
    decorators.all(|line| match line.strip_prefix('@') {
        Some(it) => {
            let it = it.split('(').next().unwrap_or_default();
            PLAIN.contains(&it.rsplit('.').next().unwrap_or_default().trim())
        }
        // The end of a decorator over several lines, or the code above.
        None => !line.starts_with(')'),
    })
}

/// The name of the function whose body this is. Absent for a callback, which is listed under the
/// function around it.
pub(super) fn body_of(mutant: &Mutant, around: Around<'_>) -> Option<String> {
    let (names, _) = path(&mutant.function);
    let last = names.last().copied().filter(|name| is_name(name))?;
    let name = || Some(format!("{last}()"));
    // Only a function with a name has a body there.
    if matches!(around.language, Language::Python | Language::Rust) {
        return name();
    }
    let before = around.source.get(..mutant.span.start)?;
    let declared = declaration(last, before, around)?;
    let header = &before[declared.end..];
    let is_other = header.contains(';')
        || super::code::has_word(header, "return")
        || header.matches("=>").count() > 1;
    let is_own = !is_other && open_brackets(header).is_some_and(|open| open.is_empty());
    is_own.then(name).flatten()
}

pub fn is_own_body(mutant: &Mutant, around: Around<'_>) -> bool {
    body_of(mutant, around).is_some()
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

/// Whether this is a part of what the function itself gives back, so that a test can see it there.
/// Not in a call, which can do anything with it.
pub(super) fn is_returned(mutant: &Mutant, around: Around<'_>) -> bool {
    let (names, _) = path(&mutant.function);
    let Some(before) = around.source.get(..mutant.span.start) else {
        return false;
    };
    let last = names.last().copied().unwrap_or_default();
    let Some(declared) = declaration(last, before, around) else {
        return false;
    };
    let body = &before[declared.end..];
    let Some(at) = words(body, "return").last() else {
        return false;
    };
    let (above, value) = (&body[..at], &body[at + "return".len()..]);
    let is_grouped = |(at, c): (usize, char)| {
        !"([".contains(c) || !value[..at].ends_with(|c: char| is_word(c) || ")]".contains(c))
    };
    let is_plain = !value.contains(['\n', ';', '{', '}', '#', '"', '\'', '`', '|'])
        && !value.contains("//")
        && value.char_indices().all(is_grouped);
    // A function in between has a `return` of its own.
    let is_inner =
        |word: &str| super::code::has_word(above, word) || super::code::has_word(value, word);
    let has_inner = ["def", "fn", "function", "lambda", "class"]
        .into_iter()
        .any(is_inner);
    let arrows = above.matches("=>").count() + value.matches("=>").count();
    let own_arrow = usize::from(above.trim_start().starts_with('='));
    is_plain && !has_inner && arrows <= own_arrow && !is_comment(above) && !is_in_object(above)
}

/// Whether a value with braces is still open here: its methods have a `return` of their own.
fn is_in_object(before: &str) -> bool {
    let braces = before.match_indices('{').map(|(at, _)| at);
    let mut values = braces.filter(|&at| {
        let front = before[..at].trim_end();
        front.ends_with(['=', '(', ',', '[', '?']) || front.ends_with("return")
    });
    values.any(|at| open_brackets(&before[at..]).is_none_or(|open| !open.is_empty()))
}

/// Whether the line that ends here is a comment.
fn is_comment(before: &str) -> bool {
    let line = before.rsplit('\n').next().unwrap_or_default();
    line.contains("//") || line.contains('#') || line.trim_start().starts_with('*')
}
