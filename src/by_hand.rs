//! A change as somebody would make it by hand: which bytes of the file go, and what comes in their
//! place. A switch puts more around it, so an audit writes something else into its copy.

use crate::mutant::{Mutant, Place, Span};
use crate::project::Language;
use crate::python::find::NEVER_RAISED;
use crate::typescript::starts::{Start, starts};
use std::collections::HashMap;
use std::path::Path;

/// What a change gives on its own in a file with nothing of Chaos in it.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Edit {
    pub span: Span,
    pub text: String,
}

/// A file that changes are written into.
pub(crate) struct Written<'s> {
    source: &'s str,
    language: Language,
    /// Only for TypeScript.
    starts: HashMap<usize, Start>,
}

impl<'s> Written<'s> {
    pub fn new(source: &'s str, language: Language, path: &Path) -> Written<'s> {
        let starts = match language {
            Language::TypeScript => starts(source, path),
            _ => HashMap::new(),
        };
        Written {
            source,
            language,
            starts,
        }
    }

    pub fn edit(&self, m: &Mutant) -> Edit {
        let mut edit = self.without_spaces(m);
        // The code that goes can have kept two words apart, as the `!` in `return!a`.
        let (old, new) = (&self.source[edit.span.start..edit.span.end], &edit.text);
        let before = self.source[..edit.span.start].chars().next_back();
        let after = self.source[edit.span.end..].chars().next();
        // A text right behind a word would be one of another kind in Rust, as `b"a"`.
        let joins = |c: char| is_word(c) || self.language == Language::Rust && c == '"';
        let is_joined = |c: Option<char>| c.is_some_and(is_word);
        let in_front = is_joined(before) && new.starts_with(joins) && !old.starts_with(joins);
        let behind = is_joined(after) && new.ends_with(is_word) && !old.ends_with(is_word);
        if in_front {
            edit.text.insert(0, ' ');
        }
        if behind {
            edit.text.push(' ');
        }
        edit
    }

    fn without_spaces(&self, m: &Mutant) -> Edit {
        let (source, language) = (self.source, self.language);
        let code = m.code();
        let of = |span: Span| &source[span.start..span.end];
        let to = |end: usize| Span {
            start: m.span.start,
            end,
        };
        let (span, text) = match m.place {
            // Nothing is an instance of no type at all.
            Place::Expression if code == NEVER_RAISED => (m.span, "()".to_string()),
            // The tree of Python tells where brackets are needed, and `code` has those already. The
            // other name is only there to keep a warning of Python away.
            Place::Expression if language == Language::Python => {
                (m.span, code.replace("_chaos_rt.itself(", "("))
            }
            Place::Expression => (m.span, self.expression(m.span, code)),
            Place::Pattern { edit, .. } => (edit, code.to_string()),
            // What stands there says that the arm never matches, which is no code.
            Place::MatchCase { guard, colon } if language == Language::Python => {
                // The tree has the brackets around a pattern nowhere.
                let pattern = match guard {
                    Some(guard) => &source[m.span.start..before_guard(source, m.span.end, guard)],
                    None => &source[m.span.start..colon],
                };
                (to(colon), format!("{} if False", pattern.trim_end()))
            }
            Place::MatchCase { guard, .. } if language == Language::Rust => {
                let end = guard.map_or(m.span.end, |guard| guard.end);
                (to(end), format!("{} if false", of(m.span)))
            }
            Place::CaseLabel { subject } => {
                let subject = format!("({})", of(subject));
                (m.span, code.replace("$chaosSubject", &subject))
            }
            Place::CatchBody {
                insert_at,
                variable_at,
            } => {
                let header = match variable_at {
                    Some(at) => format!(
                        "{} $chaosCaught{}",
                        &source[m.span.start..at],
                        &source[at..insert_at]
                    ),
                    None => of(to(insert_at)).to_string(),
                };
                (to(insert_at), format!("{header} {code}"))
            }
            _ => (m.span, code.to_string()),
        };
        Edit { span, text }
    }

    fn expression(&self, span: Span, code: &str) -> String {
        let (before, after) = (&self.source[..span.start], &self.source[span.end..]);
        let in_brackets = || format!("({code})");
        let Some(start) = self.starts.get(&span.start) else {
            return match needs_brackets(before, code, after, self.language) {
                true => in_brackets(),
                false => code.to_string(),
            };
        };
        // Such a word would begin a block or a declaration.
        let is_other = code.starts_with('{')
            || ["function", "class", "async", "let"].contains(&first_word(code));
        let text = match is_other || start.end != span.end && !is_one_piece(code, self.language) {
            true => in_brackets(),
            false => code.to_string(),
        };
        // The line above would go on with this one.
        let goes_on = text.starts_with(['(', '[', '`', '+', '-', '/', '<', '*']);
        match start.is_open && goes_on {
            true => format!(";{text}"),
            false => text,
        }
    }
}

/// Where the `if` of a `case` begins, or what stands in front of it.
fn before_guard(source: &str, from: usize, guard: Span) -> usize {
    let mut is_comment = false;
    let mut signs = source[from..guard.start].char_indices();
    let at = signs.find(|(_, sign)| {
        is_comment = *sign == '#' || is_comment && *sign != '\n';
        !is_comment && *sign == 'i'
    });
    at.map_or(guard.start, |(at, _)| from + at)
}

/// Whether what is around this expression could take a part of it. Too many brackets do no harm.
fn needs_brackets(before: &str, code: &str, after: &str, language: Language) -> bool {
    let (gap, before) = (before, before.trim_end());
    let gap = &gap[before.len()..];
    let after = after.trim_start();
    let line = before.rsplit('\n').next().unwrap_or(before);
    // What stands before it can be the end of a comment.
    let is_known = !(before.ends_with("*/")
        || gap.contains('\n') && (line.contains("//") || line.contains('#')));
    if is_known && is_enclosed(before, code, after, language) {
        return false;
    }
    // `0.a` is no member of a number.
    let is_number = code.starts_with(|c: char| c.is_ascii_digit());
    let is_taken = language != Language::Rust && is_number && after.starts_with('.');
    let is_body = language == Language::TypeScript && code.starts_with('{');
    is_taken || is_body || !is_one_piece(code, language)
}

/// Whether no operator stands in this code, but for inside of brackets and texts. A `?.` counts as
/// one, since it leaves out what comes behind it too.
fn is_one_piece(code: &str, language: Language) -> bool {
    let code = match language {
        Language::Rust => code.replace("::", "."),
        _ => code
            .replace("?->", "?")
            .replace("->", ".")
            .replace("::", "."),
    };
    let (mut depth, mut quote) = (0usize, None);
    let mut signs = code.chars();
    while let Some(sign) = signs.next() {
        match (quote, sign) {
            (Some(_), '\\') => {
                signs.next();
            }
            (Some(open), _) if open == sign => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'' | '`') => quote = Some(sign),
            (None, '(' | '[' | '{') => depth += 1,
            (None, ')' | ']' | '}') => depth = depth.saturating_sub(1),
            (None, _) if depth > 0 => {}
            (None, _) if sign.is_alphanumeric() || "_$.\\#".contains(sign) => {}
            _ => return false,
        }
    }
    depth == 0 && quote.is_none()
}

/// Whether there is nothing beside it that binds.
fn is_enclosed(before: &str, code: &str, after: &str, language: Language) -> bool {
    let is_assigned = before.strip_suffix('=').is_some_and(|before| {
        // Not the end of `==`, `<=` or `..=`.
        !before.ends_with(['=', '!', '<', '>', '.'])
    });
    let is_arrow = before.ends_with("=>");
    // In PHP these bind less than a `=`, a `=>` or a `print`.
    let words = |word| ["and", "or", "xor"].contains(&word);
    let is_loose = language == Language::Php && code.split_whitespace().any(words);
    // `=> {}` would be the body of a function, and `if A {} {` ends too early.
    let is_block = is_arrow && code.starts_with('{')
        || language == Language::Rust && after.starts_with('{') && code.contains('{');
    if is_block {
        return false;
    }
    let is_word = match last_word(before) {
        "return" | "if" | "while" | "match" => true,
        // Elsewhere `in` is an operator.
        "in" => language == Language::Rust,
        _ => false,
    };
    let opens = before.ends_with(['(', '[', '{', ',', ';'])
        || (is_assigned || is_arrow) && !is_loose
        || is_word;
    opens && (after.starts_with([')', ']', '}', ',', ';', '{']) || after.starts_with("=>"))
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$'
}

fn first_word(text: &str) -> &str {
    let rest = text.trim_start_matches(is_word).len();
    &text[..text.len() - rest]
}

fn last_word(text: &str) -> &str {
    &text[text.trim_end_matches(is_word).len()..]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audit::{AuditRequest, Listing};

    /// The file after each change, by what the list says of it.
    fn made(listing: &Listing) -> Vec<(String, String)> {
        let source = &listing.source;
        let written = Written::new(source, listing.language, Path::new(&listing.file));
        let edits = listing.mutants.iter().map(|m| {
            let Edit { span, text } = written.edit(m);
            let after = format!("{}{text}{}", &source[..span.start], &source[span.end..]);
            (m.replacement.clone(), after)
        });
        edits.collect()
    }

    fn list_of(name: &str, source: &str) -> Listing {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        std::fs::create_dir(root.join("src")).unwrap();
        for file in ["pyproject.toml", "chaos.toml"] {
            std::fs::write(root.join(file), "").unwrap();
        }
        let cargo = "[package]\nname = \"a\"\nedition = \"2024\"\n";
        std::fs::write(root.join("Cargo.toml"), cargo).unwrap();
        std::fs::write(root.join("package.json"), "{}").unwrap();
        std::fs::write(root.join("composer.json"), "{}").unwrap();
        let file = root.join("src").join(name);
        std::fs::write(&file, source).unwrap();
        let user = crate::config::UserSettings {
            allowed_folders: vec![root],
            allow_project_commands: true,
            languages_off: vec![],
            host: crate::host::HostCheck::default(),
        };
        let request = AuditRequest {
            file,
            lines: None,
            diff_base: None,
            strings: None,
            max_survivors: None,
            time_limit: None,
            fresh: false,
        };
        crate::audit::list(&request, &user).unwrap()
    }

    fn check(name: &str, source: &str, expected: &[(&str, &str)]) {
        let made = made(&list_of(name, source));
        for (replacement, after) in expected {
            let same = made.iter().filter(|(of, _)| of == replacement);
            let same: Vec<_> = same.map(|(_, after)| after.trim_end()).collect();
            assert!(same.contains(after), "{replacement}: {made:#?}");
        }
    }

    #[test]
    fn a_case_that_never_matches_gets_a_guard() {
        let code = "def f(a, b):\n    match a:\n        case 1:\n            return b\n        case [c] if c > b:\n            return c";
        check(
            "a.py",
            code,
            &[
                (
                    "never matches",
                    &code.replace("case 1:", "case 1 if False:"),
                ),
                ("never matches", &code.replace("if c > b:", "if False:")),
            ],
        );
        let code = "pub fn f(a: u8) -> u8 { match a { 1 => 2, _ => 4 } }";
        check(
            "lib.rs",
            code,
            &[("never matches", &code.replace("1 =>", "1 if false =>"))],
        );
    }

    #[test]
    fn a_pattern_loses_what_the_change_takes_out() {
        let code = "pub fn f(a: u8) -> u8 { match a { 1..=5 | 9 => 2, _ => 4 } }";
        check(
            "lib.rs",
            code,
            &[
                ("without 1..=5", &code.replace("1..=5 |", "")),
                ("without 1", &code.replace("1..=5", "2..=5")),
                ("without 5", &code.replace("1..=5", "1..5")),
                ("without 9", &code.replace("| 9", "")),
            ],
        );
    }

    #[test]
    fn brackets_stand_only_where_something_else_binds() {
        let code = "export const f = (a, b, c) => a || b && c;";
        let made = code.replace("b && c", "(b ?? c)");
        check("a.ts", code, &[("b ?? c", &made)]);
        let code = "export const f = (a, b) => {\n  a()\n  return g(b && a)\n}";
        check(
            "a.ts",
            code,
            &[("b || a", &code.replace("b && a", "b || a"))],
        );
        let code = "<?php\nfunction f($a, $b) { return ($a + 1) * $b; }";
        let made = code.replace("+ 1", "+ (1 + 1)");
        check("a.php", code, &[("1 + 1", &made)]);
        let code = "pub fn f(a: u8, b: u8) -> bool { let c = a > b; c }";
        check(
            "lib.rs",
            code,
            &[("(a) >= (b)", &code.replace("a > b", "(a) >= (b)"))],
        );
    }

    #[test]
    fn a_line_in_typescript_does_not_become_a_call_of_the_one_above() {
        // Each of these can end a statement without a semicolon.
        for above in [
            "const o = {}\n// save it",
            "const f = function () { return 1 }",
            "c() // see it",
            "fetch(\"http://x.nl/\")",
            "c()\n/* a */",
            "'use strict'",
            "c()",
            "if (a) b()\nelse c()",
        ] {
            let code = format!("{above}\na() && b()");
            let made_of = |to: &str| code.replace("a() && b()", to);
            check("a.js", &code, &[("a() || b()", &made_of("a() || b()"))]);
            let code = format!("{above}\na() && b() || c()");
            let made_of = |to: &str| code.replace("a() && b() ||", to);
            check(
                "a.js",
                &code,
                &[("a() ?? b()", &made_of(";(a() ?? b()) ||"))],
            );
        }
        let code = "c();\na() && b() || c()";
        let made = "c();\n(a() ?? b()) || c()";
        check("a.js", code, &[("a() ?? b()", made)]);
        // An empty statement would take the place of this one.
        let code = "if (d)\n  a() && b() || c()";
        let made = "if (d)\n  (a() ?? b()) || c()";
        check("a.js", code, &[("a() ?? b()", made)]);
        // This one goes on.
        let code = "const f = () => d || // e\n  a() && b()";
        let made = "const f = () => d || // e\n  (a() ?? b())";
        check("a.js", code, &[("a() ?? b()", made)]);
    }

    #[test]
    fn a_word_does_not_run_into_the_one_beside_it() {
        let code = "function f(a) { if (a) { return!a } return typeof(a)in b }";
        check(
            "a.js",
            code,
            &[("a", &code.replace("return!a", "return a"))],
        );
        let code = "<?php\nfunction f($a) { return!true; }";
        check("a.php", code, &[("true", &code.replace("!true", " true"))]);
        let code = "pub fn f(a: bool) -> bool { return!a; }";
        check("lib.rs", code, &[("a", &code.replace("!a;", " a;"))]);
    }

    #[test]
    fn the_loose_words_of_php_get_brackets() {
        let code = "<?php\nfunction f($a, $b) { $r = $a || $b; return $r; }";
        let made = code.replace("$a || $b", "($a xor $b)");
        check("a.php", code, &[("$a xor $b", &made)]);
    }

    #[test]
    fn a_handler_of_python_catches_no_type_at_all() {
        for except in ["except", "except*"] {
            let code =
                format!("def f():\n    try:\n        g()\n    {except} A as e:\n        h(e)");
            let made = code.replace("A as", "() as");
            check("a.py", &code, &[("_chaos_rt.NeverRaised", &made)]);
        }
    }

    #[test]
    fn brackets_around_a_pattern_or_a_guard_of_python_stay_whole() {
        let code = "def f(a, b):\n    match a:\n        case (1):\n            return b\n        case ([c]) if (c > b):\n            return c\n        case d if(b):\n            return d";
        check(
            "a.py",
            code,
            &[
                ("never matches", &code.replace("(1):", "(1) if False:")),
                ("never matches", &code.replace("if (c > b):", "if False:")),
                ("never matches", &code.replace("d if(b):", "d if False:")),
            ],
        );
    }

    #[test]
    fn what_stands_beside_an_expression_tells_whether_brackets_are_needed() {
        let ts = |before, code, after| needs_brackets(before, code, after, Language::TypeScript);
        assert!(ts("return a &&\n", "b || c()", "\n"));
        // The body of a function would do nothing at all.
        assert!(ts("(() => ", "{}", ")"));
        assert!(!ts("(() => ", "[]", ")"));
        assert!(ts("if (a in ", "b || c", ")"));
        // Neither of these is what it seems.
        assert!(ts("a && // return\n", "b || c", ")"));
        assert!(ts("a && /* ; */ ", "b || c", ")"));
        // Without them `.c` would be left out as well.
        assert!(ts("(", "a?.b", ".c)"));
        let rust = |before, code, after| needs_brackets(before, code, after, Language::Rust);
        assert!(!rust("for a in ", "b..=c", " {"));
        assert!(!rust("if ", "b || c", " {"));
        assert!(rust("if ", "b == A {}", " {"));
    }

    #[test]
    fn names_of_chaos_do_not_get_into_the_file() {
        let code = "<?php\nfunction f($a) { try { g(); } catch (\\A | \\B $e) { h(); } catch (\\C) { h(); }\n  switch (true) { case $a > 1: return 1; case i(): return 2; } }";
        let made = made(&list_of("a.php", code));
        assert!(
            made.iter()
                .all(|(_, after)| !after.contains("$chaosSubject"))
        );
        check(
            "a.php",
            code,
            &[
                (
                    "catch (\\B $e)",
                    &code.replace("$e) {", "$e) { if ($e instanceof \\A) { throw $e; }"),
                ),
                (
                    "catch (\\C) { throw $chaosCaught; }",
                    &code.replace("(\\C) {", "(\\C $chaosCaught) { throw $chaosCaught;"),
                ),
            ],
        );
    }
}
