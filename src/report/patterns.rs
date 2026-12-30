//! What the report says of a pattern in Rust: all changes in it are one entry, and what no test
//! uses of a pattern that a test does get to is named.

use crate::mutant::{Gone, Mutant, Outcome, Place, Span};
use crate::rust::find::on_one_line;
use schemars::JsonSchema;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

/// How many alternatives the text names in one entry.
pub(super) const NAMED: usize = 5;
/// How much of a pattern the text shows, in characters.
const SHOWN: usize = 60;

const SHOW_MORE: &str = "For the others raise `max_survivors` in chaos.toml, `--max-survivors` or, over MCP, `maxSurvivors`.";

/// A pattern that a test gets to and of which no change survived, with what no test uses of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct UnusedInPattern {
    pub line: u32,
    pub column: u32,
    pub function: String,
    /// The whole pattern.
    pub original: String,
    pub unused_values: Vec<UnusedValue>,
}

/// An alternative of a pattern, or an end of a range in it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct UnusedValue {
    /// The number in `run` of the change that leaves it out.
    pub number: u32,
    pub value: String,
}

/// The code that an entry of the report is about.
pub(super) fn place_of(mutant: &Mutant) -> Span {
    match mutant.place {
        Place::Pattern { whole, .. } => whole,
        _ => mutant.span,
    }
}

/// The line and the column where the code of an entry starts.
pub(super) fn position_of(mutant: &Mutant, source: &str) -> (u32, u32) {
    match mutant.place {
        Place::Pattern { whole, .. } => {
            let before = &source[..whole.start];
            let line = before.rfind('\n').map_or(0, |at| at + 1);
            let after = |count: usize| u32::try_from(count).map_or(u32::MAX, |count| count + 1);
            (
                after(before.matches('\n').count()),
                after(
                    before[line..]
                        .trim_start_matches('\u{feff}')
                        .chars()
                        .count(),
                ),
            )
        }
        _ => (mutant.line, mutant.column),
    }
}

/// The code of an entry, as `Mutant::original` has it.
pub(super) fn original_of(mutant: &Mutant, source: &str) -> String {
    match mutant.place {
        Place::Pattern { whole, .. } => on_one_line(&source[whole.start..whole.end]),
        _ => mutant.original.clone(),
    }
}

/// What no test uses, by where the pattern starts. Only of patterns that a test gets to: for the
/// others there is one test missing, not one for each alternative.
pub(super) fn unused<'a>(
    mutants: &'a [Mutant],
    outcomes: &BTreeMap<u32, Outcome>,
) -> BTreeMap<usize, Vec<&'a Mutant>> {
    let mut reached = BTreeSet::new();
    let mut unused: BTreeMap<usize, Vec<&Mutant>> = BTreeMap::new();
    for mutant in mutants {
        let is_pattern = matches!(mutant.place, Place::Pattern { .. });
        // That an arm never matches stands at its pattern, and only a value that fits gets there.
        if !is_pattern && !matches!(mutant.place, Place::MatchCase { .. }) {
            continue;
        }
        let start = place_of(mutant).start;
        match outcomes.get(&mutant.id) {
            Some(Outcome::Killed { .. } | Outcome::TimedOut | Outcome::Survived { .. }) => {
                reached.insert(start);
            }
            Some(Outcome::NotReached) if is_pattern => {
                unused.entry(start).or_default().push(mutant);
            }
            _ => {}
        }
    }
    unused.retain(|start, _| reached.contains(start));
    for all in unused.values_mut() {
        // A test can use the value of one that overlaps, and nothing here tells.
        all.retain(|m| !matches!(m.place, Place::Pattern { overlaps: true, .. }));
        // Without the whole alternative its parts say nothing more.
        let whole: Vec<(u32, Span)> = (all.iter())
            .filter(|m| is_alternative(m))
            .map(|m| (m.id, m.span))
            .collect();
        all.retain(|m| {
            !(whole.iter()).any(|(id, span)| {
                *id != m.id && span.start <= m.span.start && m.span.end <= span.end
            })
        });
        all.sort_by_key(|m| (m.span.start, m.id));
    }
    unused.retain(|_, all| !all.is_empty());
    unused
}

fn is_alternative(mutant: &Mutant) -> bool {
    matches!(
        mutant.place,
        Place::Pattern {
            gone: Gone::Alternative,
            ..
        }
    )
}

pub(super) fn values_of(unused: &[&Mutant]) -> Vec<UnusedValue> {
    let value = |m: &Mutant| {
        let shown = m.replacement.strip_prefix("without ");
        shown.unwrap_or(&m.replacement).to_string()
    };
    (unused.iter())
        .map(|m| UnusedValue {
            number: m.id,
            value: value(m),
        })
        .collect()
}

/// The entries for the patterns without a survivor, in the order of the file.
pub(super) fn entries(
    unused: &BTreeMap<usize, Vec<&Mutant>>,
    source: &str,
) -> Vec<UnusedInPattern> {
    (unused.values())
        .map(|all| {
            let (line, column) = position_of(all[0], source);
            UnusedInPattern {
                line,
                column,
                function: all[0].function.clone(),
                original: original_of(all[0], source),
                unused_values: values_of(all),
            }
        })
        .collect()
}

/// `"a" (#3)` for the first ones, and how many there are after those.
fn named(values: &[UnusedValue], has_run: bool) -> (Vec<String>, Option<String>) {
    let named = (values.iter().take(NAMED))
        .map(|it| {
            let value = short(&it.value);
            // Without a run there is nothing to use the number for.
            if has_run {
                format!("{value} (#{})", it.number)
            } else {
                value
            }
        })
        .collect();
    let more = match values.len().saturating_sub(NAMED) {
        0 => None,
        1 => Some("1 other".to_string()),
        more => Some(format!("{more} others")),
    };
    (named, more)
}

/// `No test uses "a" (#3), "b" (#4) or 2 others here.`
pub(super) fn unused_line(values: &[UnusedValue], has_run: bool) -> String {
    let (mut named, more) = named(values, has_run);
    named.extend(more);
    let last = named.pop().unwrap_or_default();
    let before = if named.is_empty() {
        String::new()
    } else {
        format!("{} or ", named.join(", "))
    };
    format!("No test uses {before}{last} here.")
}

/// The patterns of which no change survived, each on one line.
pub(super) fn lines(shown: &[UnusedInPattern], hidden: usize, has_run: bool, out: &mut String) {
    let patterns = shown.len() + hidden;
    if patterns == 0 {
        return;
    }
    let word = if patterns == 1 { "pattern" } else { "patterns" };
    let _ = writeln!(
        out,
        "\nValues that no test uses ({} of {patterns} {word}):",
        shown.len()
    );
    let values = |it: &UnusedInPattern| {
        let (named, more) = named(&it.unused_values, false);
        Some((it.function.clone(), named, more))
    };
    let places = lines_of(shown, |it| (it.line, it.column), values);
    let w_line = places.iter().map(String::len).max().unwrap_or(0);
    let w_function = shown.iter().map(|it| it.function.chars().count()).max();
    let w_function = w_function.unwrap_or(0);
    for (it, place) in shown.iter().zip(&places) {
        let (named, more) = named(&it.unused_values, has_run);
        let more = more.map_or_else(String::new, |more| format!(" and {more}"));
        let _ = writeln!(
            out,
            " {place:<w_line$}  {:<w_function$}   {}{more}",
            it.function,
            named.join(", ")
        );
    }
    if hidden > 0 {
        let _ = writeln!(out, " {SHOW_MORE}");
    }
}

/// `line 3` for each entry, and `line 3:9` for those on one line that look the same. `look` is
/// `None` for one that never needs it.
pub(super) fn lines_of<T, L: PartialEq>(
    entries: &[T],
    place: impl Fn(&T) -> (u32, u32),
    look: impl Fn(&T) -> Option<L>,
) -> Vec<String> {
    let looks: Vec<(u32, Option<L>)> = entries.iter().map(|it| (place(it).0, look(it))).collect();
    (entries.iter().zip(&looks))
        .map(|(it, own)| {
            let (line, column) = place(it);
            if own.1.is_some() && looks.iter().filter(|look| *look == own).count() > 1 {
                format!("line {line}:{column}")
            } else {
                format!("line {line}")
            }
        })
        .collect()
}

/// Long code up to the last alternative that fits. A text that is cut keeps its end.
pub(super) fn short(code: &str) -> String {
    let Some((end, _)) = code.char_indices().nth(SHOWN) else {
        return code.to_string();
    };
    let (mut signs, mut cut_text) = (Vec::new(), None);
    let mut at = 0;
    while let Some(sign) = code[at..].chars().next() {
        let (length, close) = text_at(code, at).unwrap_or_else(|| (sign.len_utf8(), String::new()));
        if at < end && end < at + length {
            cut_text = Some(close);
        }
        if code[at..].starts_with(" | ") {
            signs.push(at);
        }
        at += length;
    }
    if let Some(sign) = signs.iter().rfind(|sign| **sign + 3 <= end) {
        return format!("{} | ...", &code[..*sign]);
    }
    let more = if signs.is_empty() { "" } else { " | ..." };
    match cut_text {
        Some(close) => format!("{}...{close}{more}", &code[..end]),
        None => format!("{}...", &code[..end]),
    }
}

/// How long the text or the character is that starts here, and what closes it.
fn text_at(code: &str, at: usize) -> Option<(usize, String)> {
    let inside = code[at..].strip_prefix(['"', '\''])?;
    let close = &code[at..=at];
    let before = code[..at].trim_end_matches('#');
    let hashes = &code[before.len()..at];
    let is_raw = close == "\"" && before.ends_with('r');
    if is_raw {
        let close = format!("\"{hashes}");
        let length = inside.find(&close)? + 1 + close.len();
        return Some((length, close));
    }
    // Without an end so near it is the name of a lifetime.
    let is_character = inside.starts_with('\\') || inside.chars().nth(1) == Some('\'');
    if close == "'" && !is_character {
        return None;
    }
    let mut is_escaped = false;
    let end = inside.find(|c: char| {
        let is_end = !is_escaped && close.starts_with(c);
        is_escaped = !is_escaped && c == '\\';
        is_end
    })?;
    Some((end + 2, close.to_string()))
}

#[cfg(test)]
mod tests {
    use super::super::{Facts, Report};
    use super::*;
    use crate::find::FindOptions;
    use crate::rust::find::find_mutants;
    use crate::schedule::Results;

    /// The report of an audit in which these changes have survived, those are not reached, and a
    /// test notices the others.
    fn report(source: &str, survived: &[&str], not_reached: &[&str], max: usize) -> Report {
        let found = find_mutants(source, &FindOptions::default()).unwrap();
        for change in survived.iter().chain(not_reached) {
            let is_made = found.mutants.iter().any(|m| m.replacement == *change);
            assert!(is_made, "{change} in {:#?}", found.mutants);
        }
        let mut outcomes = BTreeMap::new();
        for m in &found.mutants {
            let change = m.replacement.as_str();
            let outcome = if survived.contains(&change) {
                Outcome::Survived { tests_run: 1 }
            } else if not_reached.contains(&change) {
                Outcome::NotReached
            } else {
                Outcome::Killed { test: "t".into() }
            };
            outcomes.insert(m.id, outcome);
        }
        Report::build(&Facts {
            file: "a.rs".into(),
            source,
            seconds: 1,
            strings: false,
            lines: None,
            diff_base: None,
            changed_lines: None,
            max_survivors: max,
            workers_allowed: None,
            mutants: &found.mutants,
            skipped: &[],
            ignored: Vec::new(),
            covered: 0,
            left_out: &[],
            results: Some(&Results {
                outcomes,
                ..Results::default()
            }),
        })
    }

    /// What the text has from the first entry on.
    fn entries_of(report: &Report) -> String {
        let text = report.text();
        let at = text.find("\n\n").map_or(text.len(), |at| at + 2);
        text[at..].to_string()
    }

    const LIST: &str = "fn f(a: &str) -> u8 {
    match a {
        \"/\"
        | \"c:\" // A drive.
        | \"d:\"
        | \"e:\" => g(),
        _ => h(),
    }
}
";

    #[test]
    fn all_changes_in_a_pattern_are_one_entry() {
        let changes = ["never matches", "without \"/\"", "without \"d:\""];
        let report = report(LIST, &changes, &["without \"c:\"", "without \"e:\""], 20);
        assert_eq!(report.survived, 3);
        assert_eq!(report.not_reached, 2);
        assert_eq!(report.not_reached_mutants.len(), 2);
        assert!(report.unused_in_patterns.is_empty());
        let [entry] = report.survivors.as_slice() else {
            panic!("{:#?}", report.survivors);
        };
        assert_eq!(entry.original, r#""/" | "c:" | "d:" | "e:""#);
        assert_eq!(entry.replacements, changes);
        assert_eq!(entry.unused_values.len(), 2);
        assert_eq!(
            entries_of(&report),
            r#"Survived, worst first (1 of 1 place):
 line 3  f   match   "/" | "c:" | "d:" | "e:"  ->  never matches
                                               ->  without "/"
                                               ->  without "d:"
          No test notices when this arm is never chosen.
          No test notices when this alternative is left out.
          No test uses "c:" or "e:" here.
"#
        );
    }

    #[test]
    fn what_no_test_uses_is_named_without_a_survivor_too() {
        let mut report = report(LIST, &[], &["without \"c:\""], 20);
        let score = report.score;
        assert!(report.survivors.is_empty());
        let expected = |number: &str| {
            format!(
                "Values that no test uses (1 of 1 pattern):
 line 3  f   \"c:\"{number}
"
            )
        };
        assert_eq!(entries_of(&report), expected(""));
        report.run = Some("abc123".into());
        let number = report.not_reached_mutants[0].number;
        let text = entries_of(&report);
        assert!(
            text.starts_with(&expected(&format!(" (#{number})"))),
            "{text}"
        );
        assert_eq!(report.score, score);
    }

    #[test]
    fn an_arm_that_no_test_reaches_is_only_counted() {
        let all = ["\"/\"", "\"c:\"", "\"d:\"", "\"e:\""].map(|it| format!("without {it}"));
        let mut all: Vec<&str> = all.iter().map(String::as_str).collect();
        all.push("never matches");
        let report = report(LIST, &[], &all, 20);
        assert_eq!(report.not_reached, 5);
        assert!(report.unused_in_patterns.is_empty());
        assert_eq!(entries_of(&report), "");
    }

    #[test]
    fn the_middle_of_a_range_gets_to_the_arm_as_well() {
        let source = "fn f(a: u8) -> u8 { match a { 1..=9 => g(), _ => h() } }";
        let report = report(source, &[], &["without 1", "without 9"], 20);
        let text = entries_of(&report);
        assert!(text.contains(" f   1, 9\n"), "{text}");
    }

    #[test]
    fn an_alternative_that_no_test_uses_stands_for_its_parts() {
        let source =
            "fn f(a: A) -> u8 { match a { Some(1 | 2) | None | Some(4..=6) => g(), _ => h() } }";
        let parts = ["without Some(1 | 2)", "without 1", "without 2", "without 4"];
        let report = report(source, &[], &parts, 20);
        assert_eq!(report.not_reached, 4);
        let text = entries_of(&report);
        assert!(text.contains(" f   Some(1 | 2), 4\n"), "{text}");
    }

    #[test]
    fn a_long_list_stays_short() {
        let all: Vec<String> = (10..40).map(|n| format!("\"--option-{n}\"")).collect();
        let source = format!(
            "fn f(a: &str) -> bool {{ matches!(a, {}) }}",
            all.join(" | ")
        );
        let changes: Vec<String> = all.iter().map(|it| format!("without {it}")).collect();
        let changes: Vec<&str> = changes.iter().map(String::as_str).collect();
        let report = report(&source, &changes[1..8], &changes[9..], 20);
        assert_eq!(report.survivors[0].replacements.len(), 7);
        assert_eq!(report.survivors[0].unused_values.len(), 21);
        let text = entries_of(&report);
        let first =
            r#""--option-10" | "--option-11" | "--option-12" | ...  ->  without "--option-11""#;
        assert!(text.contains(first), "{text}");
        assert!(text.contains("->  without \"--option-15\"\n"), "{text}");
        assert!(!text.contains("without \"--option-16\""), "{text}");
        assert!(text.contains("  and 2 others\n"), "{text}");
        assert!(
            text.contains("\"--option-23\" or 16 others here."),
            "{text}"
        );
        assert!(text.lines().all(|line| line.len() < 130), "{text}");
    }

    #[test]
    fn survivors_take_no_room_of_what_no_test_uses() {
        let source = "fn f(a: u8) -> bool { matches!(a, 1 | 2) }
fn g(a: u8) -> bool { matches!(a, 3 | 4) }
fn h(a: u8) -> bool { matches!(a, 5 | 6) }
";
        let of = |max| {
            report(
                source,
                &["without 6"],
                &["without 1", "without 3", "without 5"],
                max,
            )
        };
        let one = of(1);
        assert_eq!((one.survivors.len(), one.survivors_hidden), (1, 0));
        let unused = (one.unused_in_patterns.len(), one.unused_in_patterns_hidden);
        assert_eq!(unused, (1, 1));
        let text = entries_of(&one);
        assert!(text.contains("(1 of 1 place)"), "{text}");
        assert!(
            text.ends_with(
                "
Values that no test uses (1 of 2 patterns):
 line 1  f   1
 For the others raise `max_survivors` in chaos.toml, `--max-survivors` or, over MCP, `maxSurvivors`.
"
            ),
            "{text}"
        );
        assert!(!of(2).text().contains("For the others"));
        let none = of(0);
        assert_eq!(
            (none.survivors_hidden, none.unused_in_patterns_hidden),
            (1, 2)
        );
        assert!(none.text().contains("(0 of 2 patterns)"));
    }

    #[test]
    fn what_can_be_another_alternative_too_is_not_named() {
        let source = "fn f(a: u8) -> bool { matches!(a, 1..=5 | 3..=9) }";
        let report = report(source, &[], &["without 1..=5", "without 1"], 20);
        assert_eq!(report.not_reached, 2);
        let text = entries_of(&report);
        assert!(text.contains(" f   1\n"), "{text}");
        // A constant can be 3.
        let source = "fn f(a: u8) -> bool { matches!(a, X | 3 | 4) }";
        let report = self::report(source, &[], &["without 3"], 20);
        assert_eq!(entries_of(&report), "");
    }

    #[test]
    fn a_long_change_is_cut_too() {
        let long = format!("\"{}\"", "a".repeat(300));
        let source = format!("fn f(a: &str) -> bool {{ matches!(a, \"b\" | {long}) }}");
        let report = report(&source, &[&format!("without {long}")], &[], 20);
        assert_eq!(
            report.survivors[0].replacements,
            [format!("without {long}")]
        );
        let text = entries_of(&report);
        assert!(text.contains("aaa...\"\n"), "{text}");
        assert!(text.lines().all(|line| line.len() < 130), "{text}");
    }

    #[test]
    fn two_that_look_the_same_have_their_column() {
        let source = "fn f(a: u8, b: u8) -> bool { matches!(a, 1 | 2) && matches!(b, 1 | 2) }
fn g(a: u8) -> bool { matches!(a, 1 | 2) }
";
        let report = report(source, &[], &["without 2"], 20);
        let text = entries_of(&report);
        assert!(
            text.ends_with(":\n line 1:42  f   2\n line 1:64  f   2\n line 2     g   2\n"),
            "{text}"
        );
        let report = self::report(source, &["without 2"], &[], 20);
        let text = entries_of(&report);
        for line in [
            " line 1:42  f   match   1 | 2  ->  without 2\n",
            " line 1:64  f   match   1 | 2  ->  without 2\n",
            " line 2     g   match   1 | 2  ->  without 2\n",
        ] {
            assert!(text.contains(line), "{text}");
        }
    }

    #[test]
    fn a_pattern_is_cut_between_two_alternatives() {
        assert_eq!(short("1 | 2"), "1 | 2");
        let long = "é".repeat(SHOWN);
        assert_eq!(short(&long), long);
        assert_eq!(short(&format!("{long}é")), format!("{long}..."));
        assert_eq!(short(&format!("a | {long}")), "a | ...");
        // Not in a text, and that has an end.
        let bar = format!("\"a | {long}\"");
        let cut = format!("\"a | {}...\"", "é".repeat(SHOWN - 5));
        assert_eq!(short(&bar), cut);
        assert_eq!(short(&format!("{bar} | 1")), format!("{cut} | ..."));
        assert_eq!(short(&format!("'|' | '\\'' | {bar}")), "'|' | '\\'' | ...");
        assert_eq!(
            short(&format!("r#\"\" | {long}\"#")),
            format!("r#\"\" | {}...\"#", "é".repeat(SHOWN - 7))
        );
    }
}
