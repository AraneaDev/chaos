//! A change as somebody would make it by hand: which bytes of the file go, and what comes in their
//! place. A switch puts more around it, so an audit writes something else into its copy.

use crate::mutant::{Mutant, Place, Span};
use crate::project::Language;

/// What a change gives on its own in a file with nothing of Chaos in it.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Edit {
    pub span: Span,
    pub text: String,
}

pub(crate) fn edit(source: &str, language: Language, m: &Mutant) -> Edit {
    let code = m.code();
    let of = |span: Span| &source[span.start..span.end];
    let to = |end: usize| Span {
        start: m.span.start,
        end,
    };
    let (span, text) = match m.place {
        // The tree of Python tells where brackets are needed, and `code` has those already. The
        // other name is only there to keep a warning of Python away.
        Place::Expression if language == Language::Python => {
            (m.span, code.replace("_chaos_rt.itself(", "("))
        }
        Place::Expression => {
            let (before, after) = (&source[..m.span.start], &source[m.span.end..]);
            let text = match needs_brackets(before, code, after, language) {
                true => format!("({code})"),
                false => code.to_string(),
            };
            (m.span, text)
        }
        Place::Pattern { edit, .. } => (edit, code.to_string()),
        // What stands there says that the arm never matches, which is no code.
        Place::MatchCase { guard, .. } if matches!(language, Language::Python | Language::Rust) => {
            let never = if language == Language::Python {
                "False"
            } else {
                "false"
            };
            let end = guard.map_or(m.span.end, |guard| guard.end);
            (to(end), format!("{} if {never}", of(m.span)))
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

/// Whether what is around this expression could take a part of it. Too many brackets do no harm.
fn needs_brackets(before: &str, code: &str, after: &str, language: Language) -> bool {
    let before_it = before.trim_end();
    let is_block = language == Language::TypeScript && code.starts_with('{');
    if is_block && before_it.ends_with("=>") {
        // That would be the body of the function.
        return true;
    }
    // Elsewhere `in` is an operator.
    let is_over = language == Language::Rust && last_word(before_it) == "in";
    if is_one_piece(code) || is_enclosed(before_it, is_over, after.trim_start()) {
        return false;
    }
    // With a bracket in front, a line would go on with the call of what the line above ends with.
    let starts_line = before[before_it.len()..].contains('\n');
    !(language == Language::TypeScript && starts_line && ends_a_value(before_it))
}

/// Whether no operator stands in this code, but for inside of brackets and texts.
fn is_one_piece(code: &str) -> bool {
    let code = code.replace("?->", ".").replace("->", ".");
    let code = code.replace("?.", ".").replace("::", ".");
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
fn is_enclosed(before: &str, is_over: bool, after: &str) -> bool {
    let is_assigned = before.strip_suffix('=').is_some_and(|before| {
        // Not the end of `==`, `<=` or `..=`.
        !before.ends_with(['=', '!', '<', '>', '.'])
    });
    let opens = before.ends_with(['(', '[', '{', ',', ';'])
        || before.ends_with("=>")
        || is_assigned
        || is_over
        || ["return", "if", "while", "match"].contains(&last_word(before));
    opens && (after.starts_with([')', ']', '}', ',', ';', '{']) || after.starts_with("=>"))
}

/// Whether a line that ends like this can be whole without a semicolon.
fn ends_a_value(before: &str) -> bool {
    const GO_ON: [&str; 14] = [
        "return",
        "await",
        "typeof",
        "void",
        "delete",
        "new",
        "in",
        "of",
        "instanceof",
        "case",
        "throw",
        "yield",
        "extends",
        "default",
    ];
    let line = before.rsplit('\n').next().unwrap_or(before);
    let word = last_word(before);
    !line.contains("//")
        && !GO_ON.contains(&word)
        && (!word.is_empty() || before.ends_with([')', ']', '"', '\'', '`']))
}

fn last_word(text: &str) -> &str {
    let is_part = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
    let word = text.trim_end_matches(is_part).len();
    &text[word..]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audit::{AuditRequest, Listing};

    /// The file after each change, by what the list says of it.
    fn made(listing: &Listing) -> Vec<(String, String)> {
        let source = &listing.source;
        let edits = listing.mutants.iter().map(|m| {
            let Edit { span, text } = edit(source, listing.language, m);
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
        let needs = |before: &str, code: &str| {
            needs_brackets(before, code, "\nnext()", Language::TypeScript)
        };
        assert!(!needs("a()\n", "b || c()"));
        assert!(needs("return a &&\n", "b || c()"));
        assert!(needs("const a = await\n", "b || c()"));
        assert!(needs("a() && // d\n", "b || c()"));
        // The body of a function would do nothing at all.
        assert!(needs_brackets("(() => ", "{}", ")", Language::TypeScript));
        assert!(!needs_brackets("(() => ", "[]", ")", Language::TypeScript));
        assert!(needs_brackets(
            "if (a in ",
            "b || c",
            ")",
            Language::TypeScript
        ));
        assert!(!needs_brackets("for a in ", "b..=c", " {", Language::Rust));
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
