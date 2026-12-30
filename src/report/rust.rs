//! What only the report of an audit of a Rust file has.

use super::name;
use crate::mutant::{Gone, Mutant, Mutator, Place};
use crate::rust::build::DOES_NOT_COMPILE;
use crate::schedule::OfRust;
use schemars::JsonSchema;
use serde::Serialize;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct RustReport {
    /// For Rust: how many tests ran before the changes were tried.
    pub tests_run: usize,
    /// For Rust: the test programs that were built and run, by the name of their target.
    pub test_programs: Vec<String>,
    /// For Rust: how many doc tests ran. They come last, for the changes that no other test noticed.
    pub doc_tests: usize,
    /// For Rust: how many milliseconds each part of the audit took.
    pub phases_ms: Phases,
    /// For Rust: the changes that do not compile, or that the build did not have in it for another
    /// reason. Nothing is known about the tests for these.
    pub not_compiled: Vec<NotCompiled>,
}

/// In milliseconds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Phases {
    /// Building the project with all changes in it.
    pub building: u64,
    /// Every test once, without a change.
    pub first_run: u64,
    /// The tests with the changes.
    pub changes: u64,
}

/// A change without a result, because of the build.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct NotCompiled {
    pub number: u32,
    pub line: u32,
    pub function: String,
    pub mutator: Mutator,
    pub original: String,
    pub replacement: String,
    pub reason: String,
}

impl RustReport {
    pub(super) fn new(of: &OfRust, mutants: &BTreeMap<u32, &Mutant>) -> RustReport {
        let millis = |time: Duration| u64::try_from(time.as_millis()).unwrap_or(u64::MAX);
        let not_compiled = of.not_compiled.iter().filter_map(|left_out| {
            let mutant = mutants.get(&left_out.id)?;
            Some(NotCompiled {
                number: mutant.id,
                line: mutant.line,
                function: mutant.function.clone(),
                mutator: mutant.mutator,
                original: mutant.original.clone(),
                replacement: mutant.replacement.clone(),
                reason: left_out.reason.to_string(),
            })
        });
        RustReport {
            tests_run: of.tests_run,
            test_programs: of.programs.clone(),
            doc_tests: of.doc_tests,
            phases_ms: Phases {
                building: millis(of.building),
                first_run: millis(of.first_run),
                changes: millis(of.changes),
            },
            not_compiled: not_compiled.collect(),
        }
    }

    pub(super) fn lines(&self, out: &mut String) {
        let programs = self.test_programs.len();
        // Without one all results come from an earlier audit.
        if programs > 0 {
            let _ = writeln!(
                out,
                "Ran {} {} in {programs} {}: {}.",
                self.tests_run,
                if self.tests_run == 1 { "test" } else { "tests" },
                if programs == 1 { "program" } else { "programs" },
                self.test_programs.join(", ")
            );
        }
        if self.doc_tests > 0 {
            let tests = if self.doc_tests == 1 { "test" } else { "tests" };
            let _ = writeln!(out, "Ran {} doc {tests}.", self.doc_tests);
        }
        // The others are among what is not measured, with their reason.
        let mut invalid = (self.not_compiled.iter())
            .filter(|change| change.reason == DOES_NOT_COMPILE)
            .peekable();
        if let Some(first) = invalid.peek() {
            let example = format!(
                "{} on line {}: {} -> {}",
                name(first.mutator),
                first.line,
                first.original,
                first.replacement
            );
            let _ = match invalid.count() {
                1 => writeln!(out, "1 change does not compile: {example}"),
                count => writeln!(out, "{count} changes do not compile, such as {example}"),
            };
        }
    }
}

/// The hints for Rust that differ.
pub(super) fn hint(mutant: &Mutant) -> Option<&'static str> {
    let (original, replacement) = (mutant.original.as_str(), mutant.replacement.as_str());
    let has = |name: &str| original.contains(&format!("{name}(")) || original == name;
    Some(match mutant.mutator {
        Mutator::Condition => match replacement {
            "true" => "No test notices when this condition is always true.",
            "false" => "No test notices when this condition is always false.",
            _ => "No test notices when this condition is turned around.",
        },
        Mutator::Loop if replacement == "false" => "No test notices when this loop never runs.",
        Mutator::Loop if replacement.starts_with("break") => {
            "No test notices when this loop stops instead of going on with the next item."
        }
        Mutator::Loop if replacement.starts_with("continue") => {
            "No test notices when this loop goes on instead of stopping."
        }
        Mutator::Match => match mutant.place {
            Place::Pattern {
                gone: Gone::Alternative,
                ..
            } => "No test notices when this alternative is left out.",
            Place::Pattern { .. } => "No test notices when this range is one value shorter.",
            _ => return None,
        },
        Mutator::Boolean => "No test tells this true or false from its opposite.",
        Mutator::Assignment if matches!(replacement, ";" | "()") => {
            "No test notices when this assignment is left out."
        }
        Mutator::Unwrap => match replacement {
            "true" | "false" | "0" | "usize::MAX" => {
                "No test notices when this leaves nothing out."
            }
            _ if replacement.ends_with(")[..]") || replacement.ends_with(").to_owned()") => {
                "No test notices when this call is left out."
            }
            _ => "No test tells this call from the changed one.",
        },
        Mutator::Logic => {
            let count = |text: &str, operator: &str| text.matches(operator).count();
            if ["&&", "||"]
                .iter()
                .any(|o| count(original, o) != count(replacement, o))
            {
                "No test tells this `&&` or `||` from the changed one."
            } else if original.starts_with('!') && !replacement.starts_with('!') {
                "No test notices when this `!` is left out."
            } else if replacement.starts_with('!') && !original.starts_with('!') {
                "No test tells this check from its opposite."
            } else if has("any") || has("all") {
                "No test tells one matching item from all of them being needed."
            } else if has("min") || has("max") {
                "No test tells the smallest from the largest here."
            } else {
                "No test tells this call from the changed one."
            }
        }
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::super::hint_in;
    use crate::find::FindOptions;
    use crate::project::Language;
    use crate::rust::find::find_mutants;

    #[test]
    fn a_hint_says_what_the_change_does() {
        for (code, original, replacement, expected) in [
            ("while a() { b(); }", "a()", "false", "is always false"),
            ("if a > 1 { b(); }", "a > 1", "true", "is always true"),
            ("if a() { b(); }", "a()", "!a()", "is turned around"),
            ("loop { continue; }", "continue", "break", "stops instead"),
            ("loop { break; }", "break", "continue", "goes on instead"),
            ("a = b;", "a = b;", ";", "assignment is left out"),
            ("a += b;", "a += b", "a -= b", "value stored here"),
            ("a();", "a();", ";", "call is left out"),
            ("x = true;", "true", "false", "true or false"),
            ("x = a && b;", "a && b", "(a) || (b)", "`&&` or `||`"),
            ("x = !a;", "!a", "a", "`!` is left out"),
            (
                "x = a.is_empty();",
                "a.is_empty()",
                "!a.is_empty()",
                "from its opposite",
            ),
            ("x = a.any(b);", "a.any(b)", "a.all(b)", "one matching item"),
            (
                "x = a.min(b);",
                "a.min(b)",
                "a.max(b)",
                "smallest from the largest",
            ),
            ("x = a.trim();", "a.trim()", "&(a)[..]", "call is left out"),
            (
                "x = a.to_lowercase();",
                "a.to_lowercase()",
                "(a).to_owned()",
                "call is left out",
            ),
            (
                "x = a.first();",
                "a.first()",
                "a.last()",
                "from the changed one",
            ),
            (
                "x = a.filter(|b| b.c());",
                "b.c()",
                "true",
                "leaves nothing out",
            ),
            ("x = a.take(b);", "b", "usize::MAX", "leaves nothing out"),
            (
                "match a { b => c(), _ => d() }",
                "b",
                "never matches",
                "arm is never chosen",
            ),
            (
                "matches!(a, 1 | 2)",
                "2",
                "without 2",
                "alternative is left out",
            ),
            (
                "matches!(a, 1..=5)",
                "1..=5",
                "without 5",
                "one value shorter",
            ),
        ] {
            let source = format!("fn f() {{ {code} }}");
            let found = find_mutants(&source, &FindOptions::default()).unwrap();
            let is_it = |m: &&crate::mutant::Mutant| {
                m.original.starts_with(original) && m.replacement == replacement
            };
            let Some(mutant) = found.mutants.iter().find(is_it) else {
                panic!("{code}: {:#?}", found.mutants);
            };
            let hint = hint_in(mutant, Language::Rust);
            assert!(hint.contains(expected), "{code}: {hint}");
        }
    }
}
