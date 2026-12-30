//! Small functions whose tests leave out one case each: the one that a change is about that covers
//! others. So what covers survives, and the audit still names the line.

use super::sample::{Copy, chaos};
use chaos::covered::covered;
use chaos::find::Found;
use serde_json::Value;
use std::collections::BTreeSet;

/// What survives on the line of a function, of the changes to its test, worked out by hand. Those
/// that are covered stand behind the others.
pub struct Line {
    pub code: &'static str,
    pub survive: &'static [&'static str],
    pub covered: &'static [&'static str],
}

/// The changes of these kinds alone are about the test.
const KINDS: [&str; 5] = ["boundary", "condition", "equality", "logic", "number"];

fn line_of(source: &str, code: &str) -> u32 {
    let at = source.lines().position(|line| line.contains(code));
    at.unwrap_or_else(|| panic!("no {code}")) as u32 + 1
}

fn sorted(all: &[&str]) -> Vec<String> {
    let mut all: Vec<String> = all.iter().map(|text| text.to_string()).collect();
    all.sort();
    all
}

/// `outcomes` has those of all changes, also of the ones that an audit leaves out.
pub fn check_all(found: &Found, outcomes: &[&str], source: &str, lines: &[Line]) {
    let pairs = covered(found, &|_| true);
    let survived: BTreeSet<u32> = (found.mutants.iter().zip(outcomes))
        .filter(|(m, outcome)| {
            assert!(
                ["killed", "survived"].contains(*outcome),
                "{outcome}: {m:?}"
            );
            let kind = serde_json::to_value(m.mutator).unwrap();
            **outcome == "survived" && KINDS.contains(&kind.as_str().unwrap())
        })
        .map(|(m, _)| m.id)
        .collect();
    for line in lines {
        let number = line_of(source, line.code);
        let texts = |is_covered: bool| {
            let mut texts: Vec<String> = (found.mutants.iter())
                .filter(|m| m.line == number && survived.contains(&m.id))
                .filter(|m| pairs.contains_key(&m.id) == is_covered)
                .map(|m| m.replacement.clone())
                .collect();
            texts.sort();
            texts
        };
        assert_eq!(texts(false), sorted(line.survive), "{}", line.code);
        assert_eq!(texts(true), sorted(line.covered), "{}", line.code);
    }
    for (id, by) in pairs {
        assert!(
            !survived.contains(&id) || survived.contains(&by),
            "{id} {by}"
        );
    }
}

fn json(copy: &Copy, args: &[&str]) -> Value {
    let (code, out, err) = chaos(copy, args);
    assert_eq!(code, 0, "{err}");
    serde_json::from_str(&out).unwrap()
}

/// The survivors on a line, each with its number.
fn survivors(report: &Value, line: u64) -> Vec<(String, u64)> {
    let mut found = Vec::new();
    for survivor in report["survivors"].as_array().unwrap() {
        let is_of_test = KINDS.contains(&survivor["mutator"].as_str().unwrap());
        if !is_of_test || survivor["line"] != line {
            continue;
        }
        let texts = survivor["replacements"].as_array().unwrap().iter();
        let numbers = survivor["numbers"].as_array().unwrap().iter();
        found.extend(texts.zip(numbers).map(|(text, number)| {
            let text = text.as_str().unwrap().to_string();
            (text, number.as_u64().unwrap())
        }));
    }
    found.sort();
    found
}

/// The same by the program itself, which leaves the covered ones out and says how many.
pub fn check_program(copy: &Copy, file: &str, found: &Found, source: &str, lines: &[Line]) {
    let args = ["audit", file, "--json", "--max-survivors", "1000"];
    let report = json(copy, &args);
    let count = covered(found, &|_| true).len();
    assert!(count > 0);
    assert_eq!(report["covered"], count, "{report}");
    let made = found.mutants.len() + found.skipped.len() - count;
    assert_eq!(report["mutants"], made, "{report}");
    for line in lines {
        let number = u64::from(line_of(source, line.code));
        let named = survivors(&report, number);
        let texts: Vec<String> = named.iter().map(|(text, _)| text.clone()).collect();
        assert_eq!(texts, sorted(line.survive), "{}", line.code);
        for (text, id) in &named {
            let same = found
                .mutants
                .iter()
                .find(|m| u64::from(m.id) == *id)
                .unwrap();
            assert_eq!(&same.replacement, text, "the numbers are what they were");
        }
    }
    let (_, text, _) = chaos(copy, &["audit", file]);
    let said = format!(
        "Left out {count} more changes, because another change on the same line covers them.\n"
    );
    assert_eq!(text.matches(&said).count(), 1, "{text}");

    let list = json(copy, &["audit", file, "--list", "--json"]);
    let listed = list["covered"].as_array().unwrap();
    assert_eq!(listed.len(), count);
    for change in listed {
        assert_eq!(change["line"], change["covered_by"]["line"], "{change}");
    }

    // One that is ignored covers nothing.
    let line = (lines.iter().find(|line| !line.covered.is_empty())).unwrap();
    let number = u64::from(line_of(source, line.code));
    let ignore = |report: &Value, text: &str| {
        let named = survivors(report, number);
        let id = named.iter().find(|(t, _)| t == text).unwrap().1.to_string();
        let run = report["run"].as_str().unwrap().to_string();
        let (code, _, err) = chaos(copy, &["ignore", "--reason", "no limit", &run, &id]);
        assert_eq!(code, 0, "{err}");
        (run, id)
    };
    let (run, id) = ignore(&report, line.survive[0]);
    let without = json(copy, &args);
    assert_eq!(without["not_scored"]["ignored"], 1, "{without}");
    assert!(without["covered"].as_u64().unwrap() < count as u64);
    // One that was ignored before it was covered is still ignored, and its entry is not outdated.
    ignore(&without, line.covered[0]);
    let (code, _, err) = chaos(copy, &["ignore", "--remove", &run, &id]);
    assert_eq!(code, 0, "{err}");
    let again = json(copy, &args);
    assert_eq!(again["not_scored"]["ignored"], 1, "{again}");
    assert_eq!(again["covered"], count - 1, "{again}");
    assert_eq!(again["outdated_ignored"], serde_json::json!([]));
}
