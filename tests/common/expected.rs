//! The `expected.toml` of a sample project: every mutant of the audited files with its
//! outcome, and every place that was left out with the reason.
//!
//! ```toml
//! [[mutant]]
//! file = "price.py"
//! line = 2
//! mutator = "arithmetic"
//! replacement = "a - b"
//! outcome = "killed"       # killed, survived, not_reached, timed_out, not_measured, not_run
//! reason = "..."           # only with not_measured and not_run
//!
//! [[skipped]]
//! file = "price.py"
//! line = 9
//! mutator = "return"
//! reason = "..."
//! ```
//!
//! A run that gives a mutant that is not listed, or misses one that is, or gives another
//! outcome, fails and prints the difference as rows that can be pasted into the file.

use chaos::mutant::{Mutant, Outcome, Skipped};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MutantRow {
    pub file: String,
    pub line: u32,
    pub mutator: String,
    pub replacement: String,
    pub outcome: String,
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SkippedRow {
    pub file: String,
    pub line: u32,
    pub mutator: String,
    pub reason: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rows {
    #[serde(default)]
    pub mutant: Vec<MutantRow>,
    #[serde(default)]
    pub skipped: Vec<SkippedRow>,
}

fn mutator_name(mutator: chaos::mutant::Mutator) -> String {
    serde_json::to_value(mutator)
        .unwrap()
        .as_str()
        .unwrap()
        .to_string()
}

/// The outcome as it is written in `expected.toml`, with its reason when it has one.
pub fn outcome_words(outcome: &Outcome) -> (&'static str, Option<String>) {
    match outcome {
        Outcome::Killed { .. } => ("killed", None),
        Outcome::TimedOut => ("timed_out", None),
        Outcome::Survived { .. } => ("survived", None),
        Outcome::NotReached => ("not_reached", None),
        Outcome::Possible { reach, .. } => {
            let reach = serde_json::to_value(reach).unwrap();
            ("possible", Some(reach.as_str().unwrap().to_string()))
        }
        Outcome::NotMeasured { reason } => ("not_measured", Some(reason.to_string())),
        Outcome::NotRun { reason } => ("not_run", Some(reason.to_string())),
    }
}

/// What an audit of `file` gave, in the shape of `expected.toml`.
pub fn rows_of(
    file: &str,
    mutants: &[Mutant],
    outcomes: &BTreeMap<u32, Outcome>,
    skipped: &[Skipped],
) -> Rows {
    Rows {
        mutant: mutants
            .iter()
            .map(|m| {
                let (outcome, reason) = outcome_words(&outcomes[&m.id]);
                MutantRow {
                    file: file.to_string(),
                    line: m.line,
                    mutator: mutator_name(m.mutator),
                    replacement: m.replacement.clone(),
                    outcome: outcome.to_string(),
                    reason,
                }
            })
            .collect(),
        skipped: skipped
            .iter()
            .map(|s| SkippedRow {
                file: file.to_string(),
                line: s.line,
                mutator: mutator_name(s.mutator),
                reason: s.reason.to_string(),
            })
            .collect(),
    }
}

fn quoted(text: &str) -> String {
    serde_json::to_string(text).unwrap()
}

impl MutantRow {
    pub fn toml(&self) -> String {
        let mut out = format!(
            "[[mutant]]\nfile = {}\nline = {}\nmutator = {}\nreplacement = {}\noutcome = {}\n",
            quoted(&self.file),
            self.line,
            quoted(&self.mutator),
            quoted(&self.replacement),
            quoted(&self.outcome)
        );
        if let Some(reason) = &self.reason {
            out.push_str(&format!("reason = {}\n", quoted(reason)));
        }
        out
    }
}

impl SkippedRow {
    pub fn toml(&self) -> String {
        format!(
            "[[skipped]]\nfile = {}\nline = {}\nmutator = {}\nreason = {}\n",
            quoted(&self.file),
            self.line,
            quoted(&self.mutator),
            quoted(&self.reason)
        )
    }
}

impl Rows {
    pub fn from_file(path: &Path) -> Rows {
        let text = std::fs::read_to_string(path)
            .unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
        toml::from_str(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
    }

    /// Only the rows of one file.
    pub fn of_file(mut self, file: &str) -> Rows {
        self.mutant.retain(|row| row.file == file);
        self.skipped.retain(|row| row.file == file);
        self
    }

    /// The same rows, as rows of another file.
    pub fn renamed(mut self, file: &str) -> Rows {
        for row in &mut self.mutant {
            row.file = file.to_string();
        }
        for row in &mut self.skipped {
            row.file = file.to_string();
        }
        self
    }

    /// The text of the file, for pasting.
    pub fn toml(&self) -> String {
        let mut rows = self.mutant.clone();
        rows.sort();
        let mut skipped = self.skipped.clone();
        skipped.sort();
        let parts: Vec<String> = rows
            .iter()
            .map(MutantRow::toml)
            .chain(skipped.iter().map(SkippedRow::toml))
            .collect();
        parts.join("\n")
    }

    /// `Err` with the difference when the two are not the same set of rows.
    pub fn compare(&self, actual: &Rows) -> Result<(), String> {
        if self.mutant.is_empty() && self.skipped.is_empty() {
            return Err("expected.toml has no rows at all for this file".to_string());
        }
        fn split<T: Ord + Clone>(want: &[T], got: &[T]) -> (Vec<T>, Vec<T>) {
            let mut want = want.to_vec();
            let mut got = got.to_vec();
            want.sort();
            got.sort();
            let mut missing = Vec::new();
            let mut extra = Vec::new();
            // Both are sorted, so one pass finds what is only in one of them.
            let (mut w, mut g) = (0, 0);
            while w < want.len() || g < got.len() {
                match (want.get(w), got.get(g)) {
                    (Some(a), Some(b)) if a == b => {
                        w += 1;
                        g += 1;
                    }
                    (Some(a), Some(b)) if a < b => {
                        missing.push(a.clone());
                        w += 1;
                    }
                    (Some(_), Some(b)) => {
                        extra.push(b.clone());
                        g += 1;
                    }
                    (Some(a), None) => {
                        missing.push(a.clone());
                        w += 1;
                    }
                    (None, Some(b)) => {
                        extra.push(b.clone());
                        g += 1;
                    }
                    (None, None) => unreachable!(),
                }
            }
            (missing, extra)
        }
        let (missing, extra) = split(&self.mutant, &actual.mutant);
        let (missing_skipped, extra_skipped) = split(&self.skipped, &actual.skipped);
        if missing.is_empty()
            && extra.is_empty()
            && missing_skipped.is_empty()
            && extra_skipped.is_empty()
        {
            return Ok(());
        }
        let mut out = String::from("the run differs from expected.toml\n");
        let mut section = |title: &str, texts: Vec<String>| {
            if !texts.is_empty() {
                out.push_str(&format!("\n--- {title} ({}):\n", texts.len()));
                out.push_str(&texts.join("\n"));
            }
        };
        section(
            "expected but not given",
            missing.iter().map(MutantRow::toml).collect(),
        );
        section(
            "given but not expected",
            extra.iter().map(MutantRow::toml).collect(),
        );
        section(
            "skipped places expected but not given",
            missing_skipped.iter().map(SkippedRow::toml).collect(),
        );
        section(
            "skipped places given but not expected",
            extra_skipped.iter().map(SkippedRow::toml).collect(),
        );
        Err(out)
    }
}
