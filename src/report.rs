//! Turns the outcomes of an audit into a score, a text and structured output.
//!
//! Both forms come from the same `Report`, so they never disagree about a number.

mod patterns;
mod rust;

use crate::audit::Listing;
use crate::by_hand::{Edit, Written};
use crate::ignored::{Entry, FILE, IgnoredChange};
use crate::left_out::{Named, Reach, beside_score, why};
use crate::mutant::{
    FIRST_SIDE, LAST_SIDE, Mutant, Mutator, Outcome, Place, RAISES, Skipped, Span,
};
use crate::project::Language;
use crate::rust::build::is_of_build;
use crate::schedule::{Progress, Results, STOPPED_BY_SETTING, reason};
use crate::skips::SkippedTests;
use crate::switches::{LeftOut, NOT_VALID};
use crate::typescript::instrument::BREAKS_FILE;
use crate::verify::{Change, list};
pub(crate) use patterns::UnusedValue;
use patterns::{NAMED, UnusedInPattern, short};
use rust::RustReport;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
use std::ops::RangeInclusive;
use std::path::Path;

/// Worst first: the mutators whose survival says most about the tests come first.
const ORDER: [Mutator; 23] = [
    Mutator::Condition,
    Mutator::Equality,
    Mutator::Boundary,
    Mutator::Logic,
    Mutator::Return,
    Mutator::Block,
    Mutator::Loop,
    Mutator::Exception,
    Mutator::Arithmetic,
    Mutator::Sign,
    Mutator::Chain,
    Mutator::Regex,
    Mutator::Cast,
    Mutator::Unwrap,
    Mutator::Match,
    Mutator::Call,
    Mutator::Decorator,
    Mutator::Assignment,
    Mutator::Branch,
    Mutator::Boolean,
    Mutator::Number,
    Mutator::Collection,
    Mutator::String,
];

/// The one hint for each mutator. Fixed text: nothing here is guessed from the code.
///
/// The tests ran with the change and passed, so all a hint can say is that they do not notice
/// it. They may use the value, check the result and catch every other change at that place.
fn hint(mutator: Mutator) -> &'static str {
    match mutator {
        Mutator::Condition => "No test notices when a `not` goes in front of this condition.",
        Mutator::Equality => "No test notices when this comparison is turned around.",
        Mutator::Boundary => "No test notices what happens exactly on this limit.",
        Mutator::Logic => "No test tells this and, or or not from the changed one.",
        Mutator::Return => "No test tells the value this returns from the changed one.",
        Mutator::Block => "No test notices when this code does not run.",
        Mutator::Arithmetic => "No test tells the result of this calculation from the changed one.",
        Mutator::Call => "No test notices when this call is left out.",
        Mutator::Assignment => "No test tells the value stored here from the changed one.",
        Mutator::Branch => "No test notices when this case never matches.",
        Mutator::Boolean => "No test tells this True or False from its opposite.",
        Mutator::Number => "No test tells this number from the changed one.",
        Mutator::Collection => "No test notices when this collection is empty.",
        Mutator::String => "No test tells this text from the changed one.",
        Mutator::Loop => "No test notices when this loop has nothing to go over.",
        Mutator::Decorator => "No test notices when this decorator is left out.",
        Mutator::Exception => "No test notices when this exception is no longer caught here.",
        Mutator::Sign => "No test tells this value from the changed one.",
        Mutator::Chain => "No test notices when this no longer stops at null or undefined.",
        Mutator::Regex => "No test tells this regular expression from the changed one.",
        Mutator::Cast => "No test notices when this cast is left out.",
        Mutator::Unwrap => "No test notices when this function is left out.",
        Mutator::Match => "No test notices when this arm is never chosen.",
    }
}

/// For a change that mostly raises a `TypeError`. A class can take it after all.
const RAISES_HINT: &str =
    "No test notices this change, which can raise a TypeError that the code around may catch.";

/// The hints for TypeScript that differ, because the code there reads otherwise.
fn typescript_hint(mutant: &Mutant) -> Option<&'static str> {
    let (original, replacement) = (mutant.original.as_str(), mutant.replacement.as_str());
    Some(match mutant.mutator {
        // In a `switch` inside a loop this only leaves the `switch`, and the change does not tell.
        Mutator::Branch if original == "continue" => {
            "No test notices when this `continue` is a `break`."
        }
        Mutator::Condition if replacement == "true" => {
            "No test notices when this condition is always true."
        }
        // One side or all of them can lose their own `!`.
        Mutator::Condition
            if mutant.place == Place::Expression
                && replacement != "false"
                && (replacement.contains('!') || original.contains('!')) =>
        {
            "No test notices when this condition is turned around."
        }
        // The test of a loop that has none becomes one.
        Mutator::Condition => "No test notices when this condition is always false.",
        Mutator::Logic if original.starts_with('!') && original[1..].trim() == replacement => {
            "No test notices when this `!` is left out."
        }
        Mutator::Logic => {
            let count = |text: &str, operator: &str| text.matches(operator).count();
            let mut operators = ["&&", "||", "??"].into_iter();
            if operators.any(|o| count(original, o) != count(replacement, o)) {
                "No test tells this `&&`, `||` or `??` from the changed one."
            } else {
                "No test tells this call from the changed one."
            }
        }
        Mutator::Boolean => "No test tells this true or false from its opposite.",
        Mutator::Collection if matches!(original, "[]" | "{}") || original.ends_with("()") => {
            "No test notices when something is in this collection."
        }
        _ => return None,
    })
}

/// The hints for PHP that differ from those for TypeScript.
fn php_hint(mutant: &Mutant) -> Option<&'static str> {
    let (original, replacement) = (mutant.original.as_str(), mutant.replacement.as_str());
    Some(match mutant.mutator {
        Mutator::Chain => "No test notices when this no longer stops at null.",
        Mutator::Condition => match mutant.compared {
            Some((_, FIRST_SIDE)) => "No test notices when only the first side of this is used.",
            Some((_, LAST_SIDE)) => "No test notices when this condition is always false.",
            _ => return None,
        },
        Mutator::Logic if matches!(original, "min" | "max" | "array_any" | "array_all") => {
            return None;
        }
        Mutator::Logic if !original.starts_with('!') || replacement.starts_with('!') => {
            "No test tells this logic from the changed one."
        }
        Mutator::Collection if !matches!(replacement, "[]" | "array()") => {
            "No test tells this value from the changed one."
        }
        Mutator::Call => "No test notices when this statement is left out.",
        _ => return None,
    })
}

pub(crate) fn hint_in(mutant: &Mutant, language: Language) -> &'static str {
    match language {
        Language::Python => hint_of(mutant),
        Language::Rust => rust::hint(mutant).unwrap_or_else(|| hint_of(mutant)),
        Language::TypeScript => typescript_hint(mutant).unwrap_or_else(|| hint_of(mutant)),
        Language::Php => php_hint(mutant)
            .or_else(|| typescript_hint(mutant))
            .unwrap_or_else(|| hint_of(mutant)),
    }
}

/// The hint for one mutant: the one of its mutator, except for the changes that mean
/// something else than the rest of their mutator.
fn hint_of(mutant: &Mutant) -> &'static str {
    let replacement = mutant.replacement.as_str();
    match (mutant.mutator, mutant.original.as_str()) {
        (Mutator::Condition, _) if replacement == "True" => {
            "No test notices when this condition is always true."
        }
        (Mutator::Condition, _) if replacement == "False" => {
            "No test notices when this condition is always false."
        }
        (Mutator::Collection, _) if replacement.starts_with("{*") => {
            "No test notices when only the keys of this dict are left."
        }
        (Mutator::Collection, _)
            if replacement.starts_with("{+") || replacement.starts_with("{-") =>
        {
            RAISES_HINT
        }
        (Mutator::Logic, "any" | "all") => {
            "No test tells one matching item from all of them being needed."
        }
        (Mutator::Logic, "min" | "max") => "No test tells the smallest from the largest here.",
        // In TypeScript a label can follow.
        (Mutator::Branch | Mutator::Loop, jump) if jump.split(' ').next() == Some("continue") => {
            "No test notices when this loop stops instead of going on with the next item."
        }
        (Mutator::Branch | Mutator::Loop, jump) if jump.split(' ').next() == Some("break") => {
            "No test notices when this loop goes on instead of stopping."
        }
        (Mutator::Number, _) if mutant.default_value => {
            "No test tells this default value from the changed one."
        }
        _ => match mutant.compared {
            Some((_, RAISES)) => RAISES_HINT,
            Some(("<" | ">", "!=") | ("<=" | ">=", "==")) => {
                "No test notices what happens on one of the two sides of this limit."
            }
            // Each differs from the original only for a value on one side.
            Some(("==", ">=") | ("!=", "<")) => {
                "No test notices what happens with a value above the one it is compared with."
            }
            Some(("==", "<=") | ("!=", ">")) => {
                "No test notices what happens with a value below the one it is compared with."
            }
            Some(("==", "is") | ("!=", "is not") | ("is", "==") | ("is not", "!=")) => {
                "No test notices what happens with an equal value that is another object."
            }
            Some(("==", "===") | ("!=", "!==") | ("===", "==") | ("!==", "!=")) => {
                "No test notices what happens with a value of another type that counts as equal."
            }
            Some(("===", "!==") | ("!==", "===")) => hint(mutant.mutator),
            // Those that tell the limit itself are left to the hint of the mutator.
            Some(("==", "!=") | ("!=", "==") | ("is", "is not") | ("is not", "is")) => {
                hint(mutant.mutator)
            }
            Some(("<", "<=") | ("<=", "<") | (">", ">=") | (">=", ">")) => hint(mutant.mutator),
            Some((from, _)) if !from.ends_with("in") => {
                "No test tells this comparison from the changed one."
            }
            _ => hint(mutant.mutator),
        },
    }
}

pub(crate) fn name(mutator: Mutator) -> &'static str {
    match mutator {
        Mutator::Arithmetic => "arithmetic",
        Mutator::Boundary => "boundary",
        Mutator::Equality => "equality",
        Mutator::Logic => "logic",
        Mutator::Condition => "condition",
        Mutator::Boolean => "boolean",
        Mutator::Number => "number",
        Mutator::Assignment => "assignment",
        Mutator::Return => "return",
        Mutator::Call => "call",
        Mutator::Block => "block",
        Mutator::Branch => "branch",
        Mutator::Collection => "collection",
        Mutator::String => "string",
        Mutator::Loop => "loop",
        Mutator::Decorator => "decorator",
        Mutator::Exception => "exception",
        Mutator::Sign => "sign",
        Mutator::Chain => "chain",
        Mutator::Regex => "regex",
        Mutator::Cast => "cast",
        Mutator::Unwrap => "unwrap",
        Mutator::Match => "match",
    }
}

pub(crate) fn rank(mutator: Mutator) -> usize {
    ORDER
        .iter()
        .position(|m| *m == mutator)
        .unwrap_or(ORDER.len())
}

/// Caught divided by caught plus missed, rounded down, so that 100 means nothing was
/// missed. `None` when no outcome counts, which is not the same as 0 or 100.
pub fn score(outcomes: &[Outcome]) -> Option<u8> {
    let mut caught = 0u64;
    let mut missed = 0u64;
    let (mut has_run, mut has_no_start) = (false, false);
    for outcome in outcomes {
        match outcome {
            Outcome::Killed { .. } | Outcome::TimedOut => caught += 1,
            Outcome::Survived { .. } | Outcome::NotReached => missed += 1,
            Outcome::Possible { .. } | Outcome::NotRun { .. } => {}
            Outcome::NotMeasured { reason } => has_no_start |= reason::is_no_start(reason),
        }
        has_run |= !matches!(
            outcome,
            Outcome::NotReached | Outcome::NotMeasured { .. } | Outcome::NotRun { .. }
        );
    }
    if none_started(has_run, has_no_start) {
        return None;
    }
    score_of(caught, missed)
}

/// Whether not one change could be tried because nothing could be started. What no test reaches is
/// then all there is to count, and a score of 0 would blame the tests for what went wrong here.
pub(crate) fn none_started(has_run: bool, has_no_start: bool) -> bool {
    has_no_start && !has_run
}

/// What the score is when all possible weak spots are missed.
fn lowest_score(outcomes: &[Outcome]) -> Option<u8> {
    let missed = |outcome: &Outcome| match outcome {
        Outcome::Possible { .. } => Outcome::NotReached,
        other => other.clone(),
    };
    score(&outcomes.iter().map(missed).collect::<Vec<_>>())
}

pub(crate) fn score_of(caught: u64, missed: u64) -> Option<u8> {
    let scored = caught + missed;
    (scored > 0).then(|| u8::try_from(caught * 100 / scored).unwrap_or(100))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Report {
    /// The id under which this audit is saved, for checking it again. Absent when there was nothing
    /// to test. Also absent when it could not be saved, and only then a note says why.
    pub run: Option<String>,
    /// Relative to the project folder.
    pub file: String,
    /// Absent when nothing could be scored.
    pub score: Option<u8>,
    /// Only there with possible weak spots: the score says nothing about those, so the work is not
    /// finished, whatever the score is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub score_note: Option<String>,
    /// Changes that no test that works notices, while a test that was left out could: it runs that
    /// code, or failed before it could get there. Each can be a real weak spot. They do not count in
    /// the score, and `possible_weak_spots` has every one. Absent when there are none.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub possible: usize,
    /// Every mutant that was found, scored or not. Those in `covered` come on top of it.
    pub mutants: usize,
    /// Changes that were not made, because another one on the same line that was tested shows
    /// the same weak spot.
    pub covered: usize,
    /// The whole audit, from the start.
    pub seconds: u64,
    /// Changes with which a test fails, or the tests do not load or run to their end.
    pub killed: usize,
    /// Changes with which the tests take far longer than without. They count as noticed.
    pub timed_out: usize,
    /// Changes in code that tests run, and that none of them notices.
    pub survived: usize,
    /// Changes in code that no test runs. They count as missed.
    pub not_reached: usize,
    /// Changes that say nothing about the tests, with the reasons.
    pub not_scored: NotScored,
    /// Whether string literals were mutated.
    pub strings: bool,
    /// Set when only the changes that start on these lines were audited, as they were asked for.
    pub lines: Option<Vec<LineRange>>,
    /// Set when only what changed since this commit was audited, as it was given.
    pub diff_base: Option<String>,
    /// With `diff_base`, the lines that changed since then: a change was audited when any of its
    /// lines is one of them. Empty when none changed. Absent when the file is new since then, so
    /// all of it changed. With `lines` as well, a change had to meet both.
    pub changed_lines: Option<Vec<LineRange>>,
    /// Test files that were run for the mutants. For Rust, the test programs.
    pub test_files_used: usize,
    /// Test files that can load the file and were not used.
    pub test_files_left_out: usize,
    /// Test files that do not seem to load the file and were not tried.
    pub test_files_not_tried: usize,
    /// The tests ran, and none of them loads the file.
    pub no_test_loads_file: bool,
    /// The audit stopped before every result was in.
    pub partial: bool,
    /// The partial result is because of the time limit, not of something else.
    pub stopped_at_time_limit: bool,
    pub unreliable_tests: Vec<String>,
    /// Tests that fail without any change to the code. They were left out: repair them, since until
    /// then nobody knows what they would notice. Absent when there are none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failing_tests: Vec<String>,
    /// The test that was running when there was no more time for other test files.
    pub still_running: Option<String>,
    /// How many were used.
    pub workers: usize,
    /// How many the setting `workers` allows, which can be more than there were.
    pub workers_allowed: Option<usize>,
    pub one_worker_reason: Option<String>,
    /// Why there were fewer than `workers_allowed`.
    pub fewer_workers_reason: Option<String>,
    /// For Python: why each mutant that works while loading got a new pytest after all.
    pub warm_off: Option<String>,
    /// For Python: packages that the process for those sessions did not import ahead.
    pub warm_left_out: Vec<String>,
    /// The places with survivors that are shown, worst first. One entry can hold several of
    /// the mutants that `survived` counts.
    pub survivors: Vec<Survivor>,
    /// Entries that are not in `survivors`, because of `max_survivors`.
    pub survivors_hidden: usize,
    /// One entry for each of `possible`, worst first, and never cut. Absent when there are none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub possible_weak_spots: Vec<PossibleWeakSpot>,
    /// At most how many places of each kind the text shows.
    #[serde(skip)]
    pub(crate) most_shown: usize,
    /// For Rust: patterns such as `1 | 2` that a test gets to, with the alternatives or ends of a
    /// range that no test uses. They are among `not_reached` and are no survivors. A pattern in
    /// `survivors` has them there. At most `max_survivors` of them, however many
    /// survivors there are.
    pub unused_in_patterns: Vec<UnusedInPattern>,
    /// Entries that are not in `unused_in_patterns`, because of `max_survivors`.
    pub unused_in_patterns_hidden: usize,
    /// The mutants no test reaches, by line. One entry for each of `not_reached`. They are
    /// not in the text, which only counts them, except for what `unused_in_patterns` has.
    pub not_reached_mutants: Vec<Unreached>,
    /// The changes that `.chaos/ignored.json` sets aside, which were not tested. One for each of
    /// `not_scored.ignored`.
    pub ignored_mutants: Vec<IgnoredChange>,
    /// Entries of `.chaos/ignored.json` for this file that match no change in it any more. Only
    /// known after an audit of the whole file that did not stop early. They stay in the file
    /// until you remove them.
    pub outdated_ignored: Vec<Entry>,
    /// Results that an earlier audit of the same code and tests measured, so they were not tested
    /// again. Each is in `reused_from`.
    pub reused: usize,
    /// For each of `reused`, the number of the change and the run that measured it.
    pub reused_from: Vec<Reused>,
    /// Set when the copy of the project could not be deleted: where it is still.
    pub sandbox_left_behind: Option<String>,
    /// What you should know about the project and its tests, such as a folder that is not copied,
    /// tests that fail without any change, or which config of a workspace was used.
    pub notes: Vec<String>,
    /// Those of `notes` that are about this file and not about the project, for a triage.
    #[serde(skip)]
    pub notes_of_file: Vec<String>,
    /// What one of `notes` says of skipped tests, for a triage to say it once for all of its files.
    #[serde(skip)]
    pub skipped: Option<SkippedTests>,
    /// Its fields are beside the others. They are absent for another language.
    #[serde(flatten, skip_serializing_if = "Option::is_none")]
    pub of_rust: Option<RustReport>,
}

/// A result that was not tested again, and the run that measured it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Reused {
    /// Its number in `run`.
    pub number: u32,
    pub run: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LineRange {
    pub from: u32,
    pub to: u32,
}

impl LineRange {
    pub fn of(range: &RangeInclusive<u32>) -> LineRange {
        LineRange {
            from: *range.start(),
            to: *range.end(),
        }
    }

    /// `12` for one line, `3-5` for more.
    fn short(&self) -> String {
        if self.from == self.to {
            self.from.to_string()
        } else {
            format!("{}-{}", self.from, self.to)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct NotScored {
    pub total: usize,
    /// Set aside in `.chaos/ignored.json`, each with its reason in `ignored_mutants`.
    pub ignored: usize,
    /// Places Chaos found and could not write a switch for.
    pub could_not_be_switched: usize,
    /// Nothing certain can be said, for example because a test file fails before it loads the
    /// audited file.
    pub not_measured: usize,
    /// There was no time or memory left.
    pub not_run: usize,
    /// Why, for each kind and reason.
    pub reasons: Vec<ReasonCount>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct ReasonCount {
    /// `could not be switched`, `not measured` or `not run`.
    pub kind: String,
    pub reason: String,
    pub count: usize,
}

/// One place in the file and one kind of change, with every change there that survived.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Survivor {
    pub line: u32,
    pub function: String,
    pub mutator: Mutator,
    pub original: String,
    /// One for each mutant that survived here.
    pub replacements: Vec<String>,
    /// For each of `replacements` its number in `run`.
    pub numbers: Vec<u32>,
    /// What the tests do not notice. Fewer than `replacements` when changes share a hint.
    pub hints: Vec<String>,
    /// For a pattern in Rust: what no test uses of it. These are among `not_reached`.
    pub unused_values: Vec<UnusedValue>,
    /// Whether the changes leave out a part of a pattern, which can be a long list.
    #[serde(skip)]
    pub(crate) in_pattern: bool,
    /// Only shown when two entries for patterns look the same.
    #[serde(skip)]
    pub(crate) column: u32,
}

impl Survivor {
    /// Says which values of its pattern no test uses, when there are any.
    pub(crate) fn unused_line(&self, has_run: bool) -> Option<String> {
        (!self.unused_values.is_empty())
            .then(|| patterns::unused_line(&self.unused_values, has_run))
    }

    /// The code as the text shows it.
    pub(crate) fn shown(&self) -> String {
        if self.in_pattern {
            short(&self.original)
        } else {
            self.original.clone()
        }
    }

    pub(crate) fn shown_change(&self, replacement: &str) -> String {
        if self.in_pattern {
            short(replacement)
        } else {
            replacement.to_string()
        }
    }
}

/// A change that no test that works notices, and that a test that was left out could.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct PossibleWeakSpot {
    /// Its number in `run`.
    pub number: u32,
    pub line: u32,
    pub function: String,
    pub mutator: Mutator,
    pub original: String,
    pub replacement: String,
    /// Whether tests that work run this code too, and whether the tests that were left out do.
    pub left_out_tests_reach: Reach,
    /// The first tests to repair before it is known whether this is a weak spot.
    pub left_out_tests: Vec<String>,
    /// How many more there are.
    pub left_out_tests_more: usize,
    /// The same in words.
    pub why: String,
}

impl PossibleWeakSpot {
    pub(crate) fn new(mutant: &Mutant, reach: Reach, tests: &Named) -> PossibleWeakSpot {
        PossibleWeakSpot {
            number: mutant.id,
            line: mutant.line,
            function: mutant.function.clone(),
            mutator: mutant.mutator,
            original: mutant.original.clone(),
            replacement: mutant.replacement.clone(),
            left_out_tests_reach: reach,
            left_out_tests: tests.names.clone(),
            left_out_tests_more: tests.more,
            why: why(reach, tests),
        }
    }
}

fn is_zero(count: &usize) -> bool {
    *count == 0
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Unreached {
    /// Its number in `run`.
    pub number: u32,
    pub line: u32,
    pub function: String,
    pub mutator: Mutator,
    pub original: String,
    pub replacement: String,
}

/// How far the work is, as a terminal and an MCP client show it. `done` never goes back.
pub trait ProgressText: Copy + Send + Sync + 'static {
    fn done(&self) -> usize;
    fn total(&self) -> usize;
    fn text(&self) -> String;
    /// The number a client is sent: it grows with every step, and reaches `limit` at the end.
    fn value(&self) -> usize {
        self.done()
    }
    fn limit(&self) -> usize {
        self.total()
    }
}

impl ProgressText for Progress {
    fn done(&self) -> usize {
        self.done
    }

    fn total(&self) -> usize {
        self.total
    }

    fn text(&self) -> String {
        format!("{} of {} mutants done", self.done, self.total)
    }
}

/// What a command prints and a tool sends: as text, or as data with the same numbers.
pub trait Shown: Serialize {
    fn notes(&self) -> &[String];
    fn text(&self) -> String;
    /// An error after part of the work: what is done is shown, and it still counts as failed.
    fn error(&self) -> Option<&str> {
        None
    }
}

impl Shown for Report {
    fn notes(&self) -> &[String] {
        &self.notes
    }

    fn text(&self) -> String {
        Report::text(self)
    }
}

/// What an audit knew when it ended.
pub struct Facts<'a> {
    pub file: String,
    pub source: &'a str,
    pub seconds: u64,
    pub strings: bool,
    pub lines: Option<Vec<LineRange>>,
    pub changed_lines: Option<Vec<LineRange>>,
    pub diff_base: Option<String>,
    pub max_survivors: usize,
    /// The setting `workers`.
    pub workers_allowed: Option<usize>,
    pub mutants: &'a [Mutant],
    pub skipped: &'a [Skipped],
    pub left_out: &'a [LeftOut],
    /// Not tested, because they are set aside.
    pub ignored: Vec<IgnoredChange>,
    /// How many were not made, because another change covers them.
    pub covered: usize,
    /// `None` when there was nothing to test, so no test ran.
    pub results: Option<&'a Results>,
}

impl Report {
    pub fn build(facts: &Facts<'_>) -> Report {
        let empty = BTreeMap::new();
        let outcomes = facts.results.map_or(&empty, |r| &r.outcomes);
        let left_out: BTreeSet<u32> = facts.left_out.iter().map(|l| l.id).collect();
        let mut reasons: BTreeMap<(&str, String), usize> = BTreeMap::new();
        let mut count = |kind: &'static str, reason: &str| {
            *reasons.entry((kind, reason.to_string())).or_default() += 1;
        };
        for skipped in facts.skipped {
            count(SWITCH, skipped.reason);
        }
        for l in facts.left_out {
            count(SWITCH, l.reason);
        }
        let (mut killed, mut timed_out, mut survived, mut not_reached) = (0, 0, 0, 0);
        let mut missed: Vec<&Mutant> = Vec::new();
        let mut unreached: Vec<&Mutant> = Vec::new();
        let mut possible: Vec<PossibleWeakSpot> = Vec::new();
        let by_id: BTreeMap<u32, &Mutant> = facts.mutants.iter().map(|m| (m.id, m)).collect();
        for (id, outcome) in outcomes {
            match outcome {
                Outcome::Killed { .. } => killed += 1,
                Outcome::TimedOut => timed_out += 1,
                Outcome::NotReached => {
                    not_reached += 1;
                    unreached.extend(by_id.get(id));
                }
                Outcome::Survived { .. } => {
                    survived += 1;
                    missed.extend(by_id.get(id));
                }
                Outcome::Possible { reach, tests } => {
                    let mutant = by_id.get(id);
                    possible.extend(mutant.map(|m| PossibleWeakSpot::new(m, *reach, tests)));
                }
                // Already counted from `left_out`, with its own reason.
                Outcome::NotMeasured { .. } if left_out.contains(id) => {}
                Outcome::NotMeasured { reason } => count(NOT_MEASURED, reason),
                Outcome::NotRun { reason } => count(NOT_RUN, reason),
            }
        }
        let all: Vec<Outcome> = outcomes.values().cloned().collect();
        let reasons: Vec<ReasonCount> = reasons
            .into_iter()
            .map(|((kind, reason), count)| ReasonCount {
                kind: kind.to_string(),
                reason,
                count,
            })
            .collect();
        let of_kind = |kind: &str| {
            reasons
                .iter()
                .filter(|r| r.kind == kind)
                .map(|r| r.count)
                .sum()
        };
        let not_scored = NotScored {
            total: reasons.iter().map(|r| r.count).sum::<usize>() + facts.ignored.len(),
            ignored: facts.ignored.len(),
            could_not_be_switched: of_kind(SWITCH),
            not_measured: of_kind(NOT_MEASURED),
            not_run: of_kind(NOT_RUN),
            reasons,
        };
        let mut unused = patterns::unused(facts.mutants, outcomes);
        let mut survivors = entries(missed, facts.source, language_of(&facts.file), &mut unused);
        let survivors_hidden = survivors.len().saturating_sub(facts.max_survivors);
        survivors.truncate(facts.max_survivors);
        // Only those without a survivor are left.
        let mut unused_in_patterns = patterns::entries(&unused, facts.source);
        let unused_in_patterns_hidden =
            unused_in_patterns.len().saturating_sub(facts.max_survivors);
        unused_in_patterns.truncate(facts.max_survivors);
        possible.sort_by_key(|spot| (rank(spot.mutator), spot.line, spot.number));
        unreached.sort_by_key(|m| (m.line, m.column, m.id));
        let not_reached_mutants = unreached
            .iter()
            .map(|m| Unreached {
                number: m.id,
                line: m.line,
                function: m.function.clone(),
                mutator: m.mutator,
                original: m.original.clone(),
                replacement: m.replacement.clone(),
            })
            .collect();
        let results = facts.results;
        let stopped_at_time_limit = results.is_some_and(stopped_at_time_limit);
        Report {
            run: None,
            file: facts.file.clone(),
            score: score(&all),
            score_note: beside_score(possible.len(), score(&all), lowest_score(&all)),
            possible: possible.len(),
            mutants: outcomes.len() + facts.skipped.len() + facts.ignored.len(),
            covered: facts.covered,
            seconds: facts.seconds,
            killed,
            timed_out,
            survived,
            not_reached,
            not_scored,
            strings: facts.strings,
            lines: facts.lines.clone(),
            diff_base: facts.diff_base.clone(),
            changed_lines: facts.changed_lines.clone(),
            test_files_used: results.map_or(0, |r| r.files_used),
            test_files_left_out: results.map_or(0, |r| r.files_left_out),
            test_files_not_tried: results.map_or(0, |r| r.other_files_not_tried),
            no_test_loads_file: results.is_some_and(|r| r.no_test_loads_file),
            partial: results.is_some_and(|r| r.partial),
            stopped_at_time_limit,
            unreliable_tests: results.map_or_else(Vec::new, |r| r.unreliable_tests.clone()),
            failing_tests: results.map_or_else(Vec::new, |r| r.failing_tests.clone()),
            still_running: results.and_then(|r| r.still_running.clone()),
            workers: results.map_or(0, |r| r.workers),
            workers_allowed: facts.workers_allowed,
            one_worker_reason: results.and_then(|r| r.one_worker_reason.map(str::to_string)),
            fewer_workers_reason: results
                .filter(|r| {
                    facts
                        .workers_allowed
                        .is_some_and(|allowed| r.workers < allowed)
                })
                .and_then(|r| r.one_worker_reason.or(r.fewer_workers_reason))
                .map(str::to_string),
            warm_off: results.and_then(|r| r.warm_off.map(str::to_string)),
            warm_left_out: results.map_or_else(Vec::new, |r| r.warm_left_out.clone()),
            survivors,
            survivors_hidden,
            possible_weak_spots: possible,
            most_shown: facts.max_survivors,
            unused_in_patterns,
            unused_in_patterns_hidden,
            not_reached_mutants,
            ignored_mutants: facts.ignored.clone(),
            outdated_ignored: Vec::new(),
            reused: 0,
            reused_from: Vec::new(),
            sandbox_left_behind: None,
            notes: vec![],
            notes_of_file: vec![],
            skipped: None,
            of_rust: (results.and_then(|r| r.of_rust.as_ref()))
                .map(|of| RustReport::new(of, &by_id)),
        }
    }

    /// The text for a person or an agent. Every number in it is in the structured output too.
    pub fn text(&self) -> String {
        let mut out = String::new();
        let score = score_text(self.score, self.possible);
        let run = (self.run.as_ref()).map_or_else(String::new, |id| format!("   run {id}"));
        let _ = writeln!(
            out,
            "{}   {score}   {} mutants   {}s{run}",
            self.file, self.mutants, self.seconds
        );
        // The tests of other packages and those in a browser never run for TypeScript.
        let is_python = language_of(&self.file) == Language::Python;
        let reached = if self.test_files_not_tried > 0 || !is_python {
            "the tests that ran"
        } else {
            "any test"
        };
        let _ = writeln!(
            out,
            "{} caught, {} timed out, {} survived, {} not reached by {reached}",
            self.killed, self.timed_out, self.survived, self.not_reached
        );
        // Before all else: a score of 100 can stand above.
        if let Some(line) = &self.score_note {
            let _ = writeln!(out, "{line}");
        }
        if !self.failing_tests.is_empty() {
            let _ = writeln!(out, "{}", failing(&self.failing_tests));
        }
        self.not_scored_lines(&mut out);
        if self.covered > 0 {
            let _ = writeln!(out, "{}", covered_line(self.covered));
        }
        let outdated = self.outdated_ignored.len();
        if outdated > 0 {
            let (entries, match_, stay) = if outdated == 1 {
                ("entry", "matches", "stays")
            } else {
                ("entries", "match", "stay")
            };
            let _ = writeln!(
                out,
                "{outdated} {entries} in {FILE} {match_} nothing in this file any more, and {stay} there until you remove {}.",
                if outdated == 1 { "it" } else { "them" }
            );
        }
        if let Some(rust) = &self.of_rust {
            rust.lines(&mut out);
        } else if self.test_files_used > 0 || self.test_files_left_out > 0 {
            let _ = write!(out, "Used {}.", files(self.test_files_used));
            if self.test_files_left_out > 0 {
                let more = self.test_files_left_out;
                let _ = write!(out, " {more} more can load this file and were not used.");
            }
            out.push('\n');
        }
        self.extra_lines(&mut out);
        self.survivor_lines(&mut out);
        self.possible_lines(&mut out);
        patterns::lines(
            &self.unused_in_patterns,
            self.unused_in_patterns_hidden,
            self.run.is_some(),
            &mut out,
        );
        if let Some(id) = &self.run
            && self.survived + self.not_reached + self.possible > 0
        {
            let _ = writeln!(out, "\nAfter {}: verify {id}", next_step(self.possible));
        }
        out
    }

    /// The one line that says which part of the file was audited, whenever it was a part.
    fn limit(&self) -> Option<String> {
        let asked = self.lines.as_deref().map(lines_named);
        let Some(base) = &self.diff_base else {
            return asked.map(|asked| format!("Only {asked} {} audited.", were(&self.lines)));
        };
        let changed = |lines: &[LineRange]| {
            let text: Vec<String> = lines.iter().map(LineRange::short).collect();
            text.join(", ")
        };
        Some(match (self.changed_lines.as_deref(), asked) {
            (None, None) => format!("The file is new since {base}, so all of it was audited."),
            (None, Some(asked)) => format!(
                "The file is new since {base}, and only the changes that start on {asked} were audited."
            ),
            (Some([]), None) => format!("No line changed since {base}."),
            (Some([]), Some(asked)) => {
                format!("No line changed since {base}, so nothing on {asked} was audited.")
            }
            (Some(lines), None) => format!(
                "Only the lines changed since {base} were audited: {}.",
                changed(lines)
            ),
            (Some(lines), Some(asked)) => format!(
                "Only the lines changed since {base} were audited: {}, and of those changes only the ones that start on {asked}.",
                changed(lines)
            ),
        })
    }

    fn not_scored_lines(&self, out: &mut String) {
        let n = &self.not_scored;
        let off = if self.strings {
            ""
        } else {
            "String mutations are off."
        };
        if n.total == 0 {
            if !off.is_empty() {
                let _ = writeln!(out, "{off}");
            }
            return;
        }
        let parts: Vec<String> = [
            (n.ignored, "ignored"),
            (n.could_not_be_switched, SWITCH),
            (n.not_measured, NOT_MEASURED),
            (n.not_run, NOT_RUN),
        ]
        .iter()
        .filter(|(count, _)| *count > 0)
        .map(|(count, kind)| format!("{count} {kind}"))
        .collect();
        let _ = write!(out, "{} not scored: {}.", n.total, parts.join(", "));
        if !off.is_empty() {
            let _ = write!(out, " {off}");
        }
        out.push('\n');
        // What is unexpected says why. Places that cannot be switched are routine, a change that
        // breaks the file is a fault of Chaos.
        let fault = |reason: &str| reason == NOT_VALID || reason == BREAKS_FILE;
        let routine = |r: &&ReasonCount| r.kind == SWITCH && !fault(&r.reason);
        for r in n.reasons.iter().filter(|r| !routine(r)) {
            let _ = writeln!(out, "  {} {}: {}", r.count, r.kind, r.reason);
        }
    }

    fn extra_lines(&self, out: &mut String) {
        for note in &self.notes {
            let _ = writeln!(out, "{note}");
        }
        if let Some(path) = &self.sandbox_left_behind {
            let _ = writeln!(out, "{}", copy_is_left(path));
        }
        if let Some(limit) = self.limit() {
            let _ = writeln!(out, "{limit}");
        }
        if self.reused > 0 {
            let n = &self.not_scored;
            // What the build of a Rust project says of a change is no result of the tests.
            let of_build = n.reasons.iter();
            let of_build = of_build.filter(|r| r.kind == NOT_MEASURED && is_of_build(&r.reason));
            let of_build: usize = of_build.map(|r| r.count).sum();
            let results = self.killed
                + self.timed_out
                + self.survived
                + self.not_reached
                + (n.not_measured - of_build)
                + n.not_run;
            let mut runs: Vec<&str> = self.reused_from.iter().map(|r| r.run.as_str()).collect();
            runs.sort_unstable();
            runs.dedup();
            let word = if runs.len() == 1 { "run" } else { "runs" };
            let _ = writeln!(
                out,
                "{} of {results} results come from an earlier audit of the same code and tests. From {word} {}.",
                self.reused,
                runs.join(", ")
            );
        }
        if self.partial {
            let why = if self.stopped_at_time_limit {
                "stopped at the time limit"
            } else {
                "stopped early"
            };
            let not_run = self.not_scored.not_run;
            if not_run > 0 {
                let _ = write!(out, "Partial: {why}, {not_run} mutants not run.");
            } else {
                let _ = write!(out, "Partial: {why}, so some results are not checked.");
            }
            if self.stopped_at_time_limit {
                let _ = write!(out, " {RAISE_THE_LIMIT}");
            }
            out.push('\n');
        }
        if let Some(test) = &self.still_running {
            let what = if self.of_rust.is_some() {
                "tests"
            } else {
                "test files"
            };
            let _ = writeln!(
                out,
                "No time for the other {what}: {test} was still running."
            );
        }
        if self.test_files_not_tried > 0 {
            let (do_not, were) = if self.test_files_not_tried == 1 {
                ("does not", "was")
            } else {
                ("do not", "were")
            };
            let _ = writeln!(
                out,
                "{} that {do_not} seem to load this file {were} not tried.",
                files(self.test_files_not_tried)
            );
        }
        if self.no_test_loads_file {
            let _ = writeln!(out, "{}", no_test_loads(language_of(&self.file)));
        } else if self.killed + self.timed_out == 0
            && self.score.is_some()
            // Then a note has the cause.
            && !(self.notes.iter()).any(|note| note.starts_with(STOPPED_BY_SETTING))
        {
            out.push_str(
                "Nothing was caught. Check that the tests assert something. The setup can be the cause too: tests that do not reach this code, or a copy of the project that lacks a file they need.\n",
            );
        }
        if !self.unreliable_tests.is_empty() {
            let _ = writeln!(out, "{}", unreliable(&self.unreliable_tests));
        }
        let why = (self.fewer_workers_reason.as_ref()).or(self.one_worker_reason.as_ref());
        if let Some(why) = why {
            let of = match self.workers_allowed {
                Some(allowed) if self.workers < allowed => format!(" of at most {allowed}"),
                _ => String::new(),
            };
            let workers = match self.workers {
                1 => "1 worker".to_string(),
                n => format!("{n} workers"),
            };
            let _ = writeln!(out, "Ran on {workers}{of}: {why}.");
        }
        if let Some(why) = &self.warm_off {
            let _ = writeln!(
                out,
                "Started pytest anew for each mutant that works while the file loads: {why}."
            );
        }
        if !self.warm_left_out.is_empty() {
            let _ = writeln!(
                out,
                "Not imported ahead for mutants that work while the file loads, as they start \
                 a thread, keep a file open or need a package that does: {}.",
                self.warm_left_out.join(", ")
            );
        }
        if self.score.is_none() {
            if self.mutants == 0 && self.diff_base.is_some() {
                // Whatever the changed lines have, none of it starts on the asked lines.
                let none_start = (self.changed_lines.as_deref() != Some(&[]))
                    .then_some(self.lines.as_deref())
                    .flatten();
                match none_start {
                    Some(asked) => {
                        let asked = lines_named(asked);
                        let _ = writeln!(out, "No change on the changed lines starts on {asked}.");
                    }
                    None => out.push_str("Nothing to change on the changed lines.\n"),
                }
            } else if self.mutants == 0 {
                out.push_str("No score: there was nothing to test.\n");
            } else if self.not_reached > 0 {
                out.push_str(
                    "No score: no change in code that the tests reach could be tried, for the reasons above.\n",
                );
            } else {
                let _ = writeln!(
                    out,
                    "No score: none of the {} mutants could be scored, for the reasons above.",
                    self.mutants
                );
            }
        }
    }

    /// What the score is when all possible weak spots are missed.
    pub(crate) fn lowest_score(&self) -> Option<u8> {
        let caught = self.killed + self.timed_out;
        let ran = caught + self.survived + self.possible;
        if none_started(ran > 0, self.not_started() > 0) {
            return None;
        }
        let missed = self.survived + self.not_reached + self.possible;
        score_of(caught as u64, missed as u64)
    }

    /// How many changes have no result because nothing could be started for them.
    pub(crate) fn not_started(&self) -> usize {
        let reasons = self.not_scored.reasons.iter();
        let of_start = reasons.filter(|r| r.kind == NOT_MEASURED && reason::is_no_start(&r.reason));
        of_start.map(|r| r.count).sum()
    }

    /// All of them by place, up to as many as survivors are shown. How many more there are is said.
    fn possible_lines(&self, out: &mut String) {
        if self.possible == 0 {
            return;
        }
        let shown = self.possible.min(self.most_shown);
        let changes: Vec<Change> = (self.possible_weak_spots.iter().take(shown))
            .map(Change::possible)
            .collect();
        let title = format!(
            "Possible weak spots, worst first ({shown} of {}). Each is one, unless a test that was left out notices it",
            self.possible
        );
        list(out, &title, &changes);
        if shown == 0 {
            let _ = writeln!(out, "\n{title}.");
        }
        if shown < self.possible {
            let _ = writeln!(
                out,
                " and {} more. Show them with `max_survivors` in chaos.toml, `--max-survivors` or, over MCP, `maxSurvivors`.",
                self.possible - shown
            );
        }
    }

    fn survivor_lines(&self, out: &mut String) {
        if self.survived == 0 {
            return;
        }
        let shown = self.survivors.len();
        let places = shown + self.survivors_hidden;
        let word = if places == 1 { "place" } else { "places" };
        let _ = write!(
            out,
            "\nSurvived, worst first ({shown} of {places} {word}):\n"
        );
        let look = |s: &Survivor| s.in_pattern.then(|| (s.function.clone(), s.shown()));
        let lines = patterns::lines_of(&self.survivors, |s| (s.line, s.column), look);
        let width = |f: fn(&Survivor) -> usize| self.survivors.iter().map(f).max().unwrap_or(0);
        let (w_line, w_fn) = (
            lines.iter().map(String::len).max().unwrap_or(0),
            width(|s| s.function.chars().count()),
        );
        let w_kind = width(|s| name(s.mutator).len());
        for (s, line) in self.survivors.iter().zip(&lines) {
            let start = format!(
                " {line:<w_line$}  {:<w_fn$}   {:<w_kind$}   {}",
                s.function,
                name(s.mutator),
                s.shown()
            );
            // The first change stands behind the original, the others below it.
            let below = " ".repeat(start.chars().count());
            let most = if s.in_pattern { NAMED } else { usize::MAX };
            let changes = s.replacements.iter().zip(&s.numbers).take(most);
            for (index, (replacement, number)) in changes.enumerate() {
                let before = if index == 0 { &start } else { &below };
                let replacement = s.shown_change(replacement);
                let _ = write!(out, "{before}  ->  {replacement}");
                // Without a run there is nothing to use the number for.
                if self.run.is_some() {
                    let _ = write!(out, "   #{number}");
                }
                out.push('\n');
            }
            match s.replacements.len().saturating_sub(most) {
                0 => {}
                1 => {
                    let _ = writeln!(out, "{below}  and 1 other");
                }
                more => {
                    let _ = writeln!(out, "{below}  and {more} others");
                }
            }
            for hint in &s.hints {
                let _ = writeln!(out, "          {hint}");
            }
            if let Some(unused) = s.unused_line(self.run.is_some()) {
                let _ = writeln!(out, "          {unused}");
            }
        }
    }
}

/// Changes that another one on the same line covers.
pub(crate) fn covered_line(n: usize) -> String {
    let (changes, them) = if n == 1 {
        ("change", "it")
    } else {
        ("changes", "them")
    };
    format!("Left out {n} more {changes}, because another change on the same line covers {them}.")
}

/// `line 3`, `lines 3-5` or `lines 2, 7`, for the lines that were asked for.
fn lines_named(lines: &[LineRange]) -> String {
    let text: Vec<String> = lines.iter().map(LineRange::short).collect();
    let word = if let [one] = lines
        && one.from == one.to
    {
        "line"
    } else {
        "lines"
    };
    format!("{word} {}", text.join(", "))
}

fn were(lines: &Option<Vec<LineRange>>) -> &'static str {
    match lines.as_deref() {
        Some([one]) if one.from == one.to => "was",
        _ => "were",
    }
}

pub(crate) const RAISE_THE_LIMIT: &str =
    "Raise it with `time_limit` in chaos.toml, `--time-limit` or, over MCP, `timeLimit`.";

pub(crate) fn stopped_at_time_limit(results: &Results) -> bool {
    let mut not_run = (results.outcomes.values()).filter_map(|outcome| match outcome {
        Outcome::NotRun { reason } => Some(*reason),
        _ => None,
    });
    match not_run.next() {
        // Then what is missing are the last checks, for which there was no time.
        None => results.partial && !results.has_other_reason,
        Some(first) => first == reason::TIME_UP || not_run.any(|r| r == reason::TIME_UP),
    }
}

pub(crate) fn copy_is_left(path: &str) -> String {
    format!(
        "The copy of your project could not be deleted and is still at {path}. Delete it by hand."
    )
}

pub(crate) fn no_test_loads(language: Language) -> &'static str {
    match language {
        Language::Python => "No test loads this file.",
        Language::Rust => "No test runs any code of this file.",
        // Such a process does not have to say anything.
        Language::Php => {
            "No test was seen to load this file. A program that a test starts can have used the \
             original one."
        }
        Language::TypeScript => "None of the tests that ran loads this file.",
    }
}

pub(crate) fn unreliable(tests: &[String]) -> String {
    let (n, names) = (tests.len(), tests.join(", "));
    let word = if n == 1 { "test" } else { "tests" };
    format!("Left out {n} unreliable {word}: {names}")
}

/// How the lines start that `unreliable` and `failing` give, with what comes before a number.
const OF_LEFT_OUT: [(&str, &str); 5] = [
    ("Left out ", " unreliable test"),
    ("Warning: ", " without any change to the code"),
    (SAID_BY_FAILING, ""),
    ("This doc test fails without any change", ""),
    ("These doc tests fail without any change", ""),
];

/// How a note starts with what the test runner says about tests that fail without any change.
pub(crate) const SAID_BY_FAILING: &str = "The tests that fail without any change say: ";

/// Whether a note names tests that an audit left out.
pub(crate) fn is_of_left_out(note: &str) -> bool {
    let is_one = |(start, then): &(&str, &str)| {
        let rest = note.strip_prefix(start);
        rest.is_some_and(|rest| rest.contains(then))
    };
    OF_LEFT_OUT.iter().any(is_one)
}

/// How many failing tests a line names. The structured output has them all.
const FAILING_NAMED: usize = 10;

/// What stands behind the name of a test file when its tests are used and a hook around them fails.
pub(crate) const OF_A_HOOK: &str = " (a hook)";

/// Tests that fail, in one line.
pub(crate) fn failing(all: &[String]) -> String {
    let (hooks, tests): (Vec<String>, Vec<String>) =
        (all.iter().cloned()).partition(|name| name.ends_with(OF_A_HOOK));
    let hooks = (!hooks.is_empty()).then(|| {
        format!(
            "Warning: outside of the tests something fails without any change to the code, so only \
             what the tests notice counts here. Repair it: {}.",
            hooks.join(", ")
        )
    });
    let tests = (!tests.is_empty()).then(|| failing_tests(&tests));
    let lines: Vec<String> = tests.into_iter().chain(hooks).collect();
    lines.join(" ")
}

fn failing_tests(tests: &[String]) -> String {
    let names = tests[..tests.len().min(FAILING_NAMED)].join(", ");
    let more = match tests.len().saturating_sub(FAILING_NAMED) {
        0 => String::new(),
        more => format!(" and {more} more"),
    };
    let (these, they) = match tests.len() {
        1 => ("this test fails".to_string(), "it was left out. Repair it"),
        n => (format!("{n} tests fail"), "they were left out. Repair them"),
    };
    format!(
        "Warning: {these} without any change to the code, so {they}: {names}{more}. What passes in \
         your project can fail here because of what the copy does not have, such as `.git`."
    )
}

/// `score 100, 7 possible weak spots open`
pub(crate) fn score_text(score: Option<u8>, possible: usize) -> String {
    let score = score.map_or_else(|| "no score".to_string(), |s| format!("score {s}"));
    match possible {
        0 => score,
        1 => format!("{score}, 1 possible weak spot open"),
        n => format!("{score}, {n} possible weak spots open"),
    }
}

/// What has to be done before `verify` can say something new.
pub(crate) fn next_step(possible: usize) -> &'static str {
    match possible {
        0 => "adding tests",
        _ => "repairing the tests that were left out, or adding tests",
    }
}

/// A change of `==` or `!=`, strict or not, into one of these.
fn is_one_of(mutant: &Mutant, pair: &[&str; 2]) -> bool {
    mutant.compared.is_some_and(|(_, to)| pair.contains(&to))
}

/// What it says when the changes at one place give both a smaller and a larger value the other
/// answer. In PHP often no other change is left that says it, see `covered`.
fn pair_hint(here: &[&Mutant], language: Language) -> Option<(&'static str, [&'static str; 2])> {
    if !matches!(language, Language::Php | Language::TypeScript) {
        return None;
    }
    let (hint, pair) = match here.iter().find_map(|m| m.compared)?.0 {
        "==" | "===" => (
            "No test notices when this comparison is always true, for a smaller value as well as a larger one.",
            ["<=", ">="],
        ),
        "!=" | "!==" => (
            "No test notices when this comparison is always false, for a smaller value as well as a larger one.",
            ["<", ">"],
        ),
        _ => return None,
    };
    let survived = |to| here.iter().any(|m| is_one_of(m, &[to; 2]));
    pair.into_iter().all(survived).then_some((hint, pair))
}

/// The survivors as entries, worst first: one for each place and mutator. Takes what no test uses
/// of the patterns among them out of `unused`.
fn entries(
    mut missed: Vec<&Mutant>,
    source: &str,
    language: Language,
    unused: &mut BTreeMap<usize, Vec<&Mutant>>,
) -> Vec<Survivor> {
    let place = |m: &Mutant| {
        let Span { start, end } = patterns::place_of(m);
        (
            rank(m.mutator),
            patterns::position_of(m, source).0,
            start,
            end,
        )
    };
    missed.sort_by_cached_key(|m| (place(m), m.id));
    missed
        .chunk_by(|a, b| place(a) == place(b))
        .map(|here| {
            let pair = pair_hint(here, language);
            let mut hints: Vec<String> = Vec::new();
            for hint in (here.iter()).map(|m| match pair {
                Some((hint, pair)) if is_one_of(m, &pair) => hint,
                _ => hint_in(m, language),
            }) {
                if !hints.iter().any(|h| h == hint) {
                    hints.push(hint.to_string());
                }
            }
            let is_match = here[0].mutator == Mutator::Match;
            let unused = is_match.then(|| unused.remove(&patterns::place_of(here[0]).start));
            let unused_values = patterns::values_of(&unused.flatten().unwrap_or_default());
            let in_pattern = !unused_values.is_empty()
                || (here.iter()).any(|m| matches!(m.place, Place::Pattern { .. }));
            let (line, column) = patterns::position_of(here[0], source);
            Survivor {
                line,
                column,
                function: here[0].function.clone(),
                mutator: here[0].mutator,
                original: patterns::original_of(here[0], source),
                replacements: here.iter().map(|m| m.replacement.clone()).collect(),
                numbers: here.iter().map(|m| m.id).collect(),
                hints,
                unused_values,
                in_pattern,
            }
        })
        .collect()
}

/// The text of `chaos audit --list`: every mutant an audit would make, in id order.
pub fn list_text(listing: &Listing) -> String {
    let Listing {
        file,
        mutants,
        skipped,
        left_out,
        ignored,
        covered,
        ..
    } = listing;
    let word = if mutants.len() == 1 {
        "mutant"
    } else {
        "mutants"
    };
    let mut out = format!("{file}   {} {word}, no test run\n", mutants.len());
    let lines: Vec<String> = mutants.iter().map(|m| format!("line {}", m.line)).collect();
    let w_line = lines.iter().map(String::len).max().unwrap_or(0);
    let w_kind = mutants
        .iter()
        .map(|m| name(m.mutator).len())
        .max()
        .unwrap_or(0);
    for (m, line) in mutants.iter().zip(&lines) {
        let _ = writeln!(
            out,
            " {line:<w_line$}  {:<w_kind$}   {}  ->  {}",
            name(m.mutator),
            m.original,
            m.replacement
        );
    }
    if !mutants.is_empty() && Language::of(Path::new(file)) == Some(Language::Rust) {
        let _ = writeln!(
            out,
            "Only a build shows which of these do not compile. An audit counts those but does not test them."
        );
    }
    if !ignored.is_empty() {
        let _ = writeln!(out, "Ignored {}, which {FILE} sets aside:", ignored.len());
        for (m, reason) in ignored {
            let _ = writeln!(
                out,
                " line {}  {}   {}  ->  {}   {reason}",
                m.line,
                name(m.mutator),
                m.original,
                m.replacement
            );
        }
    }
    if !skipped.is_empty() {
        let _ = writeln!(
            out,
            "Skipped {}, which an audit counts but does not make.",
            skipped.len()
        );
    }
    if !left_out.is_empty() {
        let _ = writeln!(
            out,
            "Left out {} that could not be switched.",
            left_out.len()
        );
    }
    if !covered.is_empty() {
        let _ = writeln!(out, "{}", covered_line(covered.len()));
    }
    for fault in [NOT_VALID, BREAKS_FILE] {
        match (left_out.iter())
            .filter(|(_, reason)| *reason == fault)
            .count()
        {
            0 => {}
            count => {
                let _ = writeln!(out, "  {count} {SWITCH}: {fault}");
            }
        }
    }
    out
}

/// A mutant in `--list --json`.
#[derive(Serialize)]
struct Listed<'a> {
    line: u32,
    column: u32,
    /// The bytes of the file that `written` takes the place of, the end not included.
    start: usize,
    end: usize,
    function: &'a str,
    mutator: Mutator,
    original: &'a str,
    replacement: &'a str,
    /// The change as it can stand in the file.
    written: String,
    /// Why an audit would not test it.
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'a str>,
}

#[derive(Serialize)]
struct ListedCovered<'a> {
    #[serde(flatten)]
    change: Listed<'a>,
    /// The change on the same line that an audit tests instead.
    covered_by: Listed<'a>,
}

#[derive(Serialize)]
struct ListedSkip {
    line: u32,
    /// The bytes of the code that an audit leaves as it is.
    start: usize,
    end: usize,
    mutator: Mutator,
    reason: &'static str,
}

/// The same list for a program, with the place of each mutant in the file.
pub fn list_json(listing: &Listing) -> serde_json::Result<String> {
    fn listed<'a>(of: &Written<'_>, m: &'a Mutant, reason: Option<&'a str>) -> Listed<'a> {
        let Edit { span, text } = of.edit(m);
        Listed {
            line: m.line,
            column: m.column,
            start: span.start,
            end: span.end,
            function: &m.function,
            mutator: m.mutator,
            original: &m.original,
            replacement: &m.replacement,
            written: text,
            reason,
        }
    }
    let path = std::path::Path::new(&listing.file);
    let file = Written::new(&listing.source, listing.language, path);
    let skipped = |s: &Skipped| ListedSkip {
        line: s.line,
        start: s.span.start,
        end: s.span.end,
        mutator: s.mutator,
        reason: s.reason,
    };
    serde_json::to_string_pretty(&in_order(serde_json::json!({
        "file": listing.file,
        "mutants": listing.mutants.iter().map(|m| listed(&file, m, None)).collect::<Vec<_>>(),
        "left_out": (listing.left_out.iter())
            .map(|(m, reason)| listed(&file, m, Some(reason)))
            .collect::<Vec<_>>(),
        "skipped": listing.skipped.iter().map(skipped).collect::<Vec<_>>(),
        "ignored": (listing.ignored.iter())
            .map(|(m, reason)| listed(&file, m, Some(reason)))
            .collect::<Vec<_>>(),
        "covered": (listing.covered.iter())
            .map(|(m, by)| ListedCovered { change: listed(&file, m, None), covered_by: listed(&file, by, None) })
            .collect::<Vec<_>>(),
    })))
}

/// A value with the names in every object in the order of the alphabet. `serde_json` does that
/// by itself, unless a crate in the program asks it to keep the order they came in, as one below
/// the parser of PHP does.
pub(crate) fn in_order(mut value: serde_json::Value) -> serde_json::Value {
    value.sort_all_objects();
    value
}

pub(crate) const SWITCH: &str = "could not be switched";
pub(crate) const NOT_MEASURED: &str = "not measured";
pub(crate) const NOT_RUN: &str = "not run";

/// Every file that can be audited says its language in its name.
pub(crate) fn language_of(file: &str) -> Language {
    Language::of(Path::new(file)).unwrap_or(Language::Python)
}

pub(crate) fn files(n: usize) -> String {
    let word = if n == 1 { "test file" } else { "test files" };
    format!("{n} {word}")
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::mutant::{Place, Span};
    use crate::python::find::{FindOptions, find_mutants};
    use crate::switches::NOT_VALID;

    fn killed() -> Outcome {
        Outcome::Killed { test: "t".into() }
    }

    fn survivor(line: u32, mutator: Mutator, original: &str, replacement: &str) -> Survivor {
        Survivor {
            line,
            function: "apply_discount".into(),
            mutator,
            original: original.into(),
            replacements: vec![replacement.into()],
            numbers: vec![line],
            hints: vec![hint(mutator).into()],
            unused_values: Vec::new(),
            in_pattern: false,
            column: 1,
        }
    }

    /// Tests that were all run and all passed show one thing: that they do not notice the change.
    /// They may well use the value, or check the result, and catch another change there.
    #[test]
    fn a_hint_claims_no_more_than_that_the_change_goes_unnoticed() {
        let source = "import a\n@a.b\ndef f(x, y=1):\n    x += 1\n    run(x)\n    if x < y and not x == y or x is y:\n        return -x\n    for i in x:\n        if i:\n            continue\n        break\n    try:\n        t = min(x), any(x), x in y, True\n    except ValueError:\n        u = x - 1, {**x}, [x], 'text'\n    match x:\n        case 1:\n            pass\n    return u\nasync def g(x):\n    async for y in x:\n        pass\n    return x == 1 and 'text'\n";
        let options = FindOptions {
            strings: true,
            ..FindOptions::default()
        };
        let found = find_mutants(source, &options).unwrap();
        let kinds: BTreeSet<Mutator> = found.mutants.iter().map(|m| m.mutator).collect();
        // Only TypeScript and PHP have these.
        let others = [
            Mutator::Chain,
            Mutator::Regex,
            Mutator::Cast,
            Mutator::Unwrap,
            Mutator::Match,
        ];
        assert_eq!(kinds.len() + others.len(), ORDER.len());
        let honest =
            |hint: &str| hint.starts_with("No test notices ") || hint.starts_with("No test tells ");
        for mutator in ORDER {
            assert!(honest(hint(mutator)), "{}", hint(mutator));
        }
        for m in &found.mutants {
            let hint = hint_of(m);
            assert!(honest(hint), "{} -> {}: {hint}", m.original, m.replacement);
        }
    }

    #[test]
    fn a_hint_fits_the_change_that_survived_whatever_else_was_caught() {
        let changed = "No test tells the result of this calculation from the changed one.";
        for (expression, replacement, hint) in [
            // f(3) == 2 checks `x - 1` and leaves this one.
            ("x - 1", "x ^ 1", changed),
            // (1, 2) and (1, 1) catch each of `<=`, `==`, `>` and `>=` and leave this one.
            (
                "a < b",
                "a is not b",
                "No test tells this comparison from the changed one.",
            ),
            (
                "a if b else c",
                "True",
                "No test notices when this condition is always true.",
            ),
            (
                "a if b else c",
                "False",
                "No test notices when this condition is always false.",
            ),
            (
                "a if b else c",
                "not b",
                "No test notices when a `not` goes in front of this condition.",
            ),
            (
                "not a",
                "a",
                "No test tells this and, or or not from the changed one.",
            ),
            (
                "{**a}",
                "{}",
                "No test notices when this collection is empty.",
            ),
            (
                "{**a}",
                "{*a}",
                "No test notices when only the keys of this dict are left.",
            ),
            (
                "{**a}",
                "{+a}",
                "No test notices this change, which can raise a TypeError that the code around may catch.",
            ),
            (
                "a is None",
                "a < None",
                "No test notices this change, which can raise a TypeError that the code around may catch.",
            ),
            (
                "a != None",
                "a < None",
                "No test notices this change, which can raise a TypeError that the code around may catch.",
            ),
            (
                "'%s' % a",
                "'%s' - a",
                "No test notices this change, which can raise a TypeError that the code around may catch.",
            ),
            (
                "None is a",
                "None >= a",
                "No test notices this change, which can raise a TypeError that the code around may catch.",
            ),
            (
                "'%s' % a",
                "'%s' | a",
                "No test notices this change, which can raise a TypeError that the code around may catch.",
            ),
            (
                "'%s' % a",
                "'%s' / a",
                "No test tells the result of this calculation from the changed one.",
            ),
        ] {
            let source = format!("x = {expression}\n");
            let found = find_mutants(&source, &FindOptions::default()).unwrap();
            let mutant = (found.mutants.iter()).find(|m| m.replacement == replacement);
            assert_eq!(hint_of(mutant.unwrap()), hint, "{expression}");
        }
    }

    /// With `no items` the loop has nothing to go over, and a test can catch just that.
    #[test]
    fn an_async_loop_over_a_list_is_about_what_it_raises() {
        let source =
            "async def f(x):\n    async for y in x:\n        pass\n    for z in x:\n        pass\n";
        let found = find_mutants(source, &FindOptions::default()).unwrap();
        let hints: Vec<_> = (found.mutants.iter().filter(|m| m.mutator == Mutator::Loop))
            .map(|m| (m.line, m.replacement.as_str(), hint_of(m)))
            .collect();
        let nothing = "No test notices when this loop has nothing to go over.";
        let raises = "No test notices this change, which can raise a TypeError that the code around may catch.";
        assert_eq!(
            hints,
            [
                (2, "no items", nothing),
                (2, "[]", raises),
                (4, "[]", nothing)
            ]
        );
    }

    /// Chaos writes nothing that Python does not take, so one of these is a fault of Chaos.
    #[test]
    fn a_change_that_broke_the_file_is_named_in_the_text() {
        let mutants: Vec<Mutant> = (1..=3).map(|id| mutant(id, Mutator::Logic, id)).collect();
        let left_out = |id, reason| LeftOut { id, reason };
        let left_out = [
            left_out(1, NOT_VALID),
            left_out(2, NOT_VALID),
            left_out(3, "nested too deeply for Python"),
        ];
        let report = Report::build(&Facts {
            file: "a.py".into(),
            source: "",
            seconds: 1,
            strings: true,
            lines: None,
            diff_base: None,
            changed_lines: None,
            max_survivors: 2,
            workers_allowed: None,
            mutants: &mutants,
            skipped: &[],
            ignored: Vec::new(),
            covered: 0,
            left_out: &left_out,
            results: None,
        });
        let text = report.text();
        assert!(
            text.contains(
                "3 not scored: 3 could not be switched.\n  2 could not be switched: its change is not valid Python here\n"
            ),
            "{text}"
        );
        assert!(!text.contains("nested too deeply"), "{text}");
        let listing = |reason| Listing {
            file: "a.py".into(),
            language: Language::Python,
            source: String::new(),
            mutants: Vec::new(),
            skipped: Vec::new(),
            left_out: vec![(mutants[0].clone(), reason)],
            ignored: Vec::new(),
            covered: Vec::new(),
        };
        let first = "Left out 1 that could not be switched.\n";
        assert!(list_text(&listing(NOT_VALID)).ends_with(&format!(
            "{first}  1 could not be switched: its change is not valid Python here\n"
        )));
        assert!(list_text(&listing("nested too deeply for Python")).ends_with(first));
    }

    #[test]
    fn the_new_changes_have_hints_of_their_own() {
        let with = |mutator, original: &str, default_value| Mutant {
            original: original.into(),
            default_value,
            ..mutant(1, mutator, 1)
        };
        let hints = [
            hint_of(&with(Mutator::Logic, "any", false)),
            hint_of(&with(Mutator::Logic, "all", false)),
            hint_of(&with(Mutator::Logic, "min", false)),
            hint_of(&with(Mutator::Logic, "max", false)),
            hint_of(&with(Mutator::Branch, "continue", false)),
            hint_of(&with(Mutator::Branch, "break", false)),
            hint_of(&with(Mutator::Number, "20", true)),
        ];
        assert_eq!(hints[0], hints[1]);
        assert_eq!(hints[2], hints[3]);
        let mut distinct: Vec<&str> = hints.to_vec();
        distinct.dedup();
        assert_eq!(distinct.len(), 5);
        for plain in [Mutator::Logic, Mutator::Branch, Mutator::Number] {
            let other = hint_of(&with(plain, "x", false));
            assert_eq!(other, hint(plain));
            assert!(!hints.contains(&other));
        }
        assert!(hints.iter().all(|h| !h.contains('\u{2014}')));
    }

    #[test]
    fn a_comparison_without_the_type_has_a_hint_of_its_own() {
        let of = |from, to| {
            hint_of(&Mutant {
                compared: Some((from, to)),
                ..mutant(1, Mutator::Equality, 1)
            })
        };
        assert_eq!(of("===", "!=="), hint(Mutator::Equality));
        assert_eq!(of("===", "=="), of("!=", "!=="));
        assert!(of("==", "===").contains("another type"));
    }

    #[test]
    fn a_limit_that_became_an_equality_has_a_hint_of_its_own() {
        let exact = hint(Mutator::Boundary);
        assert_eq!(hints("a > b", Mutator::Boundary)[0], exact);
        let sides = hints("a > b", Mutator::Boundary)[1];
        assert_ne!(sides, exact);
        // The others differ for nearly every value.
        let other = "No test tells this comparison from the changed one.";
        let all = [&[exact, sides][..], &[other; 5]].concat();
        assert_eq!(hints("a >= b", Mutator::Boundary), all);
        assert_eq!(hints("a == b < c", Mutator::Boundary), all);
        // What a comment in the comparison says does not matter.
        let commented = "(a >  # not a == b\n    b)";
        assert_eq!(hints(commented, Mutator::Boundary), all);
    }

    #[test]
    fn an_equality_that_got_a_side_says_which_value_is_missing() {
        let equal = hint(Mutator::Equality);
        let above = "No test notices what happens with a value above the one it is compared with.";
        let below = "No test notices what happens with a value below the one it is compared with.";
        // `a >= b` and `a < b` differ from the original only when `a` is above `b`.
        let other = "No test tells this comparison from the changed one.";
        let object = "No test notices what happens with an equal value that is another object.";
        let all = [equal, above, below, other, other, object, other];
        assert_eq!(hints("a == b", Mutator::Equality), all);
        assert_eq!(hints("a != b", Mutator::Equality), all);
        let all = [&[equal, object][..], &[other; 5]].concat();
        assert_eq!(hints("a is b", Mutator::Equality), all);
        assert_eq!(hints("a is not b", Mutator::Equality), all);
        assert_eq!(hints("a is None", Mutator::Equality)[0], equal);
    }

    fn hints(expression: &str, mutator: Mutator) -> Vec<&'static str> {
        let source = format!("x = {expression}\n");
        let found = find_mutants(&source, &FindOptions::default()).unwrap();
        let made = found.mutants.iter().filter(|m| m.mutator == mutator);
        made.map(hint_of).collect()
    }

    fn full() -> Report {
        Report {
            run: Some("7f3a2c".into()),
            file: "src/pricing.py".into(),
            possible: 0,
            score_note: None,
            possible_weak_spots: Vec::new(),
            most_shown: 20,
            score: Some(78),
            mutants: 62,
            covered: 0,
            seconds: 21,
            killed: 41,
            timed_out: 2,
            survived: 10,
            not_reached: 2,
            not_scored: NotScored {
                total: 7,
                ignored: 0,
                could_not_be_switched: 7,
                not_measured: 0,
                not_run: 0,
                reasons: vec![ReasonCount {
                    kind: SWITCH.into(),
                    reason: "x".into(),
                    count: 7,
                }],
            },
            strings: false,
            lines: None,
            diff_base: None,
            changed_lines: None,
            test_files_used: 3,
            test_files_left_out: 12,
            test_files_not_tried: 0,
            no_test_loads_file: false,
            partial: false,
            stopped_at_time_limit: false,
            failing_tests: Vec::new(),
            unreliable_tests: Vec::new(),
            still_running: None,
            workers: 1,
            workers_allowed: None,
            one_worker_reason: None,
            fewer_workers_reason: None,
            warm_off: None,
            warm_left_out: Vec::new(),
            survivors: vec![survivor(
                42,
                Mutator::Boundary,
                "total > 100",
                "total >= 100",
            )],
            survivors_hidden: 9,
            unused_in_patterns: Vec::new(),
            unused_in_patterns_hidden: 0,
            not_reached_mutants: Vec::new(),
            ignored_mutants: Vec::new(),
            outdated_ignored: Vec::new(),
            reused: 0,
            reused_from: Vec::new(),
            sandbox_left_behind: None,
            notes: vec![],
            notes_of_file: vec![],
            skipped: None,
            of_rust: None,
        }
    }

    #[test]
    fn the_limit_is_named_short_and_a_new_file_says_so() {
        let range = |from, to| LineRange { from, to };
        let text = |lines: Option<Vec<LineRange>>, base: Option<&str>, changed| {
            let mut report = full();
            (report.lines, report.diff_base, report.changed_lines) =
                (lines, base.map(str::to_string), changed);
            report.limit().unwrap()
        };
        assert_eq!(
            text(Some(vec![range(2, 2)]), None, None),
            "Only line 2 was audited."
        );
        assert_eq!(
            text(Some(vec![range(2, 4)]), None, None),
            "Only lines 2-4 were audited."
        );
        assert_eq!(
            text(Some(vec![range(3, 5)]), Some("HEAD"), None),
            "The file is new since HEAD, and only the changes that start on lines 3-5 were audited."
        );
        assert_eq!(
            text(
                Some(vec![range(4, 4)]),
                Some("HEAD"),
                Some(vec![range(3, 3)])
            ),
            "Only the lines changed since HEAD were audited: 3, and of those changes only the ones that start on line 4."
        );
    }

    #[test]
    fn with_both_limits_and_nothing_chosen_the_text_names_the_asked_lines() {
        let mut report = full();
        (report.mutants, report.score) = (0, None);
        report.diff_base = Some("HEAD".into());
        report.lines = Some(vec![LineRange { from: 4, to: 4 }]);
        report.changed_lines = Some(vec![LineRange { from: 3, to: 3 }]);
        let text = report.text();
        assert!(
            text.contains("\nNo change on the changed lines starts on line 4.\n"),
            "{text}"
        );
        report.lines = None;
        let text = report.text();
        assert!(
            text.contains("\nNothing to change on the changed lines.\n"),
            "{text}"
        );
        // Nothing changed, so the asked lines are not the reason.
        report.lines = Some(vec![LineRange { from: 4, to: 4 }]);
        report.changed_lines = Some(Vec::new());
        let text = report.text();
        assert!(
            text.contains("\nNothing to change on the changed lines.\n"),
            "{text}"
        );
    }

    #[test]
    fn ignored_changes_and_outdated_entries_are_counted_in_the_text() {
        let mut report = full();
        report.not_scored.ignored = 2;
        report.not_scored.total = 9;
        let text = report.text();
        assert!(
            text.contains("\n9 not scored: 2 ignored, 7 could not be switched. "),
            "{text}"
        );
        assert!(!text.contains("ignored.json"), "{text}");
        let entry = Entry {
            file: "src/pricing.py".into(),
            function: "f".into(),
            statement: "x".into(),
            mutator: Mutator::Boundary,
            original: "a".into(),
            replacement: "b".into(),
            occurrence: 1,
            of: 1,
            reason: "why".into(),
        };
        report.outdated_ignored = vec![entry.clone()];
        let one = "1 entry in .chaos/ignored.json matches nothing in this file any more, and stays there until you remove it.\n";
        assert!(report.text().contains(one), "{}", report.text());
        report.outdated_ignored = vec![entry.clone(), entry];
        let two = "2 entries in .chaos/ignored.json match nothing in this file any more, and stay there until you remove them.\n";
        assert!(report.text().contains(two), "{}", report.text());
    }

    #[test]
    fn notes_are_in_the_text_and_the_data() {
        let mut report = full();
        report.notes = vec!["Only /a/b is copied, not /a, because it is /.".into()];
        assert!(
            report.text().contains("Only /a/b is copied, not /a"),
            "{}",
            report.text()
        );
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(
            json["notes"][0],
            "Only /a/b is copied, not /a, because it is /."
        );
    }

    #[test]
    fn reused_results_are_counted_with_their_runs() {
        let mut report = full();
        assert!(!report.text().contains("earlier audit"));
        report.reused = 53;
        let run = |number: u32| Reused {
            number,
            run: if number < 50 { "1b2c3d" } else { "0a0a0a" }.into(),
        };
        report.reused_from = (1..=53).map(run).collect();
        let text = report.text();
        assert!(
            text.contains("\n53 of 55 results come from an earlier audit of the same code and tests. From runs 0a0a0a, 1b2c3d.\n"),
            "{text}"
        );
        report.reused_from.truncate(3);
        report.reused = 3;
        let text = report.text();
        assert!(text.contains(" tests. From run 1b2c3d.\n"), "{text}");
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["reused"], 3);
        assert_eq!(
            json["reused_from"][0],
            serde_json::json!({"number": 1, "run": "1b2c3d"})
        );
    }

    #[test]
    fn a_sandbox_that_stays_is_in_the_text_and_the_data() {
        let mut report = full();
        report.sandbox_left_behind = Some("/cache/chaos/sandboxes/7-ab".into());
        assert!(
            report.text().contains(
                "The copy of your project could not be deleted and is still at /cache/chaos/sandboxes/7-ab."
            ),
            "{}",
            report.text()
        );
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["sandbox_left_behind"], "/cache/chaos/sandboxes/7-ab");
        assert!(!full().text().contains("could not be deleted"));
    }

    #[test]
    fn score_rounds_down() {
        let mut outcomes = vec![killed(); 199];
        outcomes.push(Outcome::Survived { tests_run: 1 });
        assert_eq!(score(&outcomes), Some(99));
        outcomes.pop();
        assert_eq!(score(&outcomes), Some(100));
    }

    #[test]
    fn no_score_without_results() {
        assert_eq!(score(&[]), None);
    }

    #[test]
    fn not_measured_is_not_scored() {
        let outcomes = [
            Outcome::NotMeasured { reason: "r" },
            Outcome::NotRun { reason: "r" },
        ];
        assert_eq!(score(&outcomes), None);
        let with_one = [outcomes[0].clone(), killed(), Outcome::NotReached];
        assert_eq!(score(&with_one), Some(50));
        assert_eq!(score(&[Outcome::TimedOut, Outcome::NotReached]), Some(50));
    }

    #[test]
    fn no_score_when_not_one_change_could_be_tried() {
        for reason in [reason::NO_JOB, reason::NO_SESSION] {
            let mut outcomes = vec![Outcome::NotMeasured { reason }, Outcome::NotReached];
            assert_eq!(score(&outcomes), None);
            assert_eq!(lowest_score(&outcomes), None);
            outcomes.push(Outcome::Survived { tests_run: 1 });
            assert_eq!(score(&outcomes), Some(0));
        }
        assert_eq!(score(&[Outcome::NotReached]), Some(0));
        let other = Outcome::NotMeasured { reason: "r" };
        assert_eq!(score(&[other, Outcome::NotReached]), Some(0));
    }

    #[test]
    fn a_report_says_that_no_change_could_be_tried() {
        let mut report = full();
        (report.killed, report.timed_out, report.survived) = (0, 0, 0);
        report.survivors.clear();
        report.score = None;
        report.not_reached = 4;
        let text = report.text();
        assert!(
            text.contains("No score: no change in code that the tests reach could be tried"),
            "{text}"
        );
        assert!(!text.contains("Nothing was caught."), "{text}");
    }

    #[test]
    fn full_layout() {
        let mut report = full();
        for line in 50..59 {
            report
                .survivors
                .push(survivor(line, Mutator::Number, "1", "2"));
        }
        report.survivors_hidden = 0;
        let mut expected = String::from(
            "\
src/pricing.py   score 78   62 mutants   21s   run 7f3a2c
41 caught, 2 timed out, 10 survived, 2 not reached by any test
7 not scored: 7 could not be switched. String mutations are off.
Used 3 test files. 12 more can load this file and were not used.

Survived, worst first (10 of 10 places):
 line 42  apply_discount   boundary   total > 100  ->  total >= 100   #42
          No test notices what happens exactly on this limit.
",
        );
        for line in 50..59 {
            expected.push_str(&format!(
                " line {line}  apply_discount   number     1  ->  2   #{line}\n          {}\n",
                hint(Mutator::Number)
            ));
        }
        expected.push_str("\nAfter adding tests: verify 7f3a2c\n");
        assert_eq!(report.text(), expected);
    }

    #[test]
    fn partial_line() {
        let mut report = full();
        report.partial = true;
        report.stopped_at_time_limit = true;
        report.not_scored.not_run = 14;
        report.not_scored.total = 21;
        let text = report.text();
        let line = "Partial: stopped at the time limit, 14 mutants not run. Raise it with \
                    `time_limit` in chaos.toml, `--time-limit` or, over MCP, `timeLimit`.\n";
        assert!(text.contains(line), "{text}");

        // Nothing to raise when it was not the time.
        report.stopped_at_time_limit = false;
        assert!(
            report
                .text()
                .contains("Partial: stopped early, 14 mutants not run.\n")
        );
    }

    #[test]
    fn packages_left_out_of_the_waiting_process_take_one_line() {
        let mut report = full();
        assert!(!report.text().contains("imported ahead"));
        report.warm_left_out = vec!["numpy".to_string(), "pandas".to_string()];
        let text = report.text();
        let lines: Vec<&str> = (text.lines())
            .filter(|line| line.contains("imported ahead"))
            .collect();
        assert_eq!(
            lines,
            [
                "Not imported ahead for mutants that work while the file loads, as they start a \
                 thread, keep a file open or need a package that does: numpy, pandas."
            ]
        );
    }

    #[test]
    fn a_waiting_process_that_was_given_up_takes_one_line() {
        let mut report = full();
        assert!(!report.text().contains("anew"));
        report.warm_off = Some("the tests gave other results".to_string());
        let lines: Vec<String> = (report.text().lines())
            .filter(|line| line.contains("anew"))
            .map(str::to_string)
            .collect();
        assert_eq!(
            lines,
            [
                "Started pytest anew for each mutant that works while the file loads: \
              the tests gave other results."
            ]
        );
    }

    #[test]
    fn hidden_survivors_are_counted() {
        let mut report = full();
        report.survived = 34;
        report.survivors = vec![survivor(1, Mutator::Number, "1", "2"); 20];
        report.survivors_hidden = 14;
        assert!(
            report
                .text()
                .contains("Survived, worst first (20 of 34 places):")
        );
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["survivors_hidden"], 14);
        assert_eq!(json["survived"], 34);
    }

    #[test]
    fn claims_no_more_than_was_run() {
        let mut report = full();
        report.test_files_not_tried = 4;
        let text = report.text();
        assert!(text.contains("2 not reached by the tests that ran"));
        assert!(text.contains("4 test files that do not seem to load this file were not tried."));
        report.test_files_not_tried = 1;
        let text = report.text();
        assert!(text.contains("1 test file that does not seem to load this file was not tried."));
        assert!(!text.contains("any test"));
    }

    #[test]
    fn nothing_to_test_has_no_score() {
        let mut report = full();
        report.score = None;
        report.mutants = 0;
        report.survived = 0;
        report.survivors.clear();
        let text = report.text();
        assert!(text.starts_with("src/pricing.py   no score   0 mutants"));
        assert!(text.contains("No score: there was nothing to test."));
        assert!(!text.contains("Survived, worst first"));
    }

    #[test]
    fn mutants_that_could_not_be_scored_are_not_nothing_to_test() {
        let mut report = full();
        report.score = None;
        report.killed = 0;
        report.timed_out = 0;
        report.survived = 0;
        report.not_reached = 0;
        report.survivors.clear();
        let text = report.text();
        assert!(!text.contains("nothing to test"), "{text}");
        assert!(
            text.contains("No score: none of the 62 mutants could be scored"),
            "{text}"
        );
    }

    #[test]
    fn nothing_caught_names_the_setup_as_a_cause() {
        let mut report = full();
        report.killed = 0;
        report.timed_out = 0;
        report.score = Some(0);
        let text = report.text();
        assert!(text.contains("Nothing was caught."), "{text}");
        assert!(text.contains("The setup can be the cause"), "{text}");
    }

    #[test]
    fn a_stop_by_a_setting_is_the_cause_when_nothing_was_caught() {
        let mut report = full();
        report.killed = 0;
        report.timed_out = 0;
        report.score = Some(0);
        let note = format!("{STOPPED_BY_SETTING} T::testA because of `stopOnSkipped`.");
        report.notes = vec![note.clone()];
        let text = report.text();
        assert!(!text.contains("Nothing was caught."), "{text}");
        assert!(text.contains(&note), "{text}");
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["notes"][0], note);
    }

    #[test]
    fn a_partial_result_is_not_always_because_of_the_time() {
        let mut results = Results {
            partial: true,
            ..Results::default()
        };
        assert!(stopped_at_time_limit(&results));
        results.has_other_reason = true;
        assert!(!stopped_at_time_limit(&results));
    }

    fn mutant(id: u32, mutator: Mutator, line: u32) -> Mutant {
        Mutant {
            id,
            mutator,
            line,
            column: 1,
            function: "f".into(),
            original: "a".into(),
            replacement: "b".into(),
            span: Span { start: 0, end: 1 },
            place: Place::Expression,
            default_value: false,
            compared: None,
            answer: None,
            written: None,
        }
    }

    #[test]
    fn build_counts_every_kind_and_orders_survivors() {
        let mutants = [
            mutant(0, Mutator::Number, 1),
            mutant(1, Mutator::Condition, 9),
            mutant(2, Mutator::Condition, 3),
            mutant(3, Mutator::Call, 4),
        ];
        let skipped = [Skipped {
            line: 5,
            span: Span { start: 0, end: 1 },
            mutator: Mutator::Block,
            reason: "shared line",
        }];
        let left_out = [LeftOut {
            id: 3,
            reason: "too deep",
        }];
        let outcomes = BTreeMap::from([
            (0, Outcome::Survived { tests_run: 1 }),
            (1, Outcome::Survived { tests_run: 1 }),
            (2, Outcome::Survived { tests_run: 1 }),
            (3, Outcome::NotMeasured { reason: "too deep" }),
        ]);
        let results = Results {
            outcomes,
            tests_used: 1,
            files_used: 1,
            files_left_out: 0,
            other_files_not_tried: 0,
            failing_tests: Vec::new(),
            unreliable_tests: Vec::new(),
            skips: Default::default(),
            no_test_loads_file: false,
            still_running: None,
            partial: false,
            fewer_workers_reason: None,
            notes_of_file: Vec::new(),
            has_other_reason: false,
            workers: 1,
            one_worker_reason: None,
            confirm_jobs: 0,
            warm_sessions: 0,
            warm_off: None,
            warm_left_out: Vec::new(),
            config_above_unused: false,
            of_rust: None,
        };
        let report = Report::build(&Facts {
            file: "a.py".into(),
            source: "",
            seconds: 1,
            strings: true,
            lines: None,
            diff_base: None,
            changed_lines: None,
            max_survivors: 2,
            workers_allowed: None,
            mutants: &mutants,
            skipped: &skipped,
            ignored: Vec::new(),
            covered: 0,
            left_out: &left_out,
            results: Some(&results),
        });
        assert_eq!(report.mutants, 5);
        assert_eq!(report.not_scored.total, 2);
        assert_eq!(report.not_scored.could_not_be_switched, 2);
        assert_eq!(report.not_scored.not_measured, 0);
        assert_eq!(report.score, Some(0));
        let lines: Vec<u32> = report.survivors.iter().map(|s| s.line).collect();
        assert_eq!(lines, [3, 9]);
        assert_eq!(report.survivors_hidden, 1);
    }

    #[test]
    fn a_full_score_never_stands_alone_beside_possible_weak_spots() {
        let source = "def f(a, b):\n    return a > b\n\ndef g(a):\n    return a > 3\n";
        let judged = |is_open: fn(&Mutant) -> bool, max| {
            let outcome = |m: &Mutant| match is_open(m) {
                true => Outcome::Possible {
                    reach: Reach::Also,
                    tests: Named::of(["test_f"]),
                },
                false => Outcome::Killed { test: "t".into() },
            };
            all_judged(source, max, outcome, &["test_f"])
        };
        let mut report = judged(|m| m.line == 2, 20);
        report.run = Some("7f3a2c".into());
        let count = report.possible;
        assert!(count > 1);
        assert_eq!(report.score, Some(100));
        assert_eq!(report.possible_weak_spots.len(), count);
        assert_eq!(report.not_scored.total, 0);
        let text = report.text();
        let first = text.lines().next().unwrap();
        let beside = format!("score 100, {count} possible weak spots open");
        assert!(first.contains(&beside), "{text}");
        let note = report.score_note.as_ref().unwrap();
        assert!(note.starts_with("Not finished: "), "{note}");
        let killed = report.killed;
        let lowest = format!("it is {}, not 100.", killed * 100 / (killed + count));
        assert!(note.contains(&lowest), "{note}");
        assert!(text.contains(note), "{text}");
        for wanted in [
            "this test fails without any change to the code, so it was left out. Repair it: test_f",
            "Possible weak spots, worst first",
            "A test that was left out runs this code too: test_f.",
            "After repairing the tests that were left out, or adding tests: verify 7f3a2c",
        ] {
            assert!(text.contains(wanted), "no {wanted:?} in {text}");
        }
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["failing_tests"], serde_json::json!(["test_f"]));
        let spot = &json["possible_weak_spots"][0];
        assert_eq!(spot["left_out_tests"], serde_json::json!(["test_f"]));
        assert_eq!(spot["left_out_tests_reach"], "also");

        // Never only a number, and no change is hidden without a word.
        let few = judged(|m| m.line == 2, 1);
        assert_eq!(few.possible_weak_spots.len(), count);
        let more = format!(" and {} more. Show them with", count - 1);
        assert!(few.text().contains(&more), "{}", few.text());
        let none = judged(|m| m.line == 2, 0);
        assert!(none.text().contains(&format!("(0 of {count})")));
        // Nothing at all could be scored.
        let all = judged(|_| true, 20);
        assert_eq!(all.score, None);
        assert!(all.text().contains("no score, "), "{}", all.text());
    }

    #[test]
    fn without_possible_weak_spots_and_failing_tests_nothing_tells_of_them() {
        let report = all_survived("def f(a, b):\n    return a > b\n", 20);
        let json = serde_json::to_value(&report).unwrap();
        for key in [
            "score_note",
            "possible",
            "possible_weak_spots",
            "failing_tests",
        ] {
            assert!(json.get(key).is_none(), "{key}");
        }
        assert!(!report.text().contains("ossible weak"), "{}", report.text());
    }

    #[test]
    fn the_tests_of_a_file_with_a_failing_hook_are_not_left_out() {
        let hook = format!("a.test.ts{OF_A_HOOK}");
        let line = failing(std::slice::from_ref(&hook));
        assert!(!line.contains("left out"), "{line}");
        assert!(is_of_left_out(&line) && line.contains("a.test.ts (a hook)"));
        let both = failing(&[hook, "b.test.ts".into()]);
        assert!(both.contains("so it was left out. Repair it: b.test.ts."));
    }

    #[test]
    fn many_failing_tests_are_counted_after_ten() {
        let names: Vec<String> = (0..12).map(|n| format!("t{n}")).collect();
        let text = failing(&names);
        assert!(text.contains("12 tests fail"), "{text}");
        assert!(text.contains("t9 and 2 more."), "{text}");
    }

    /// The report of an audit of `source` in which every mutant has survived.
    pub(crate) fn all_survived(source: &str, max_survivors: usize) -> Report {
        let survived = |_: &Mutant| Outcome::Survived { tests_run: 1 };
        all_judged(source, max_survivors, survived, &[])
    }

    /// The same with these outcomes, when these tests fail without any change.
    pub(crate) fn all_judged(
        source: &str,
        max_survivors: usize,
        outcome: impl Fn(&Mutant) -> Outcome,
        failing: &[&str],
    ) -> Report {
        let found = find_mutants(source, &FindOptions::default()).unwrap();
        let outcomes = (found.mutants.iter()).map(|m| (m.id, outcome(m))).collect();
        Report::build(&Facts {
            file: "a.py".into(),
            source,
            seconds: 1,
            strings: true,
            lines: None,
            diff_base: None,
            changed_lines: None,
            max_survivors,
            workers_allowed: None,
            mutants: &found.mutants,
            skipped: &found.skipped,
            ignored: Vec::new(),
            covered: 0,
            left_out: &[],
            results: Some(&Results {
                outcomes,
                tests_used: 1,
                files_used: 1,
                files_left_out: 0,
                other_files_not_tried: 0,
                failing_tests: failing.iter().map(|name| name.to_string()).collect(),
                unreliable_tests: Vec::new(),
                skips: Default::default(),
                no_test_loads_file: false,
                still_running: None,
                partial: false,
                fewer_workers_reason: None,
                notes_of_file: Vec::new(),
                has_other_reason: false,
                workers: 1,
                one_worker_reason: None,
                confirm_jobs: 0,
                warm_sessions: 0,
                warm_off: None,
                warm_left_out: Vec::new(),
                config_above_unused: false,
                of_rust: None,
            }),
        })
    }

    #[test]
    fn survivors_of_one_mutator_at_one_place_are_one_entry() {
        let report = all_survived("x = 5 + 5\n", 20);
        let numbers: Vec<&Survivor> = (report.survivors.iter())
            .filter(|s| s.mutator == Mutator::Number)
            .collect();
        // Two numbers on one line are two places, with two changes each.
        assert_eq!(numbers.len(), 2);
        // Only the second one needs brackets: `5 + 5 + 1` is not `5 + (5 + 1)`.
        let shown: Vec<&Vec<String>> = numbers.iter().map(|s| &s.replacements).collect();
        assert_eq!(shown, [&["5 + 1", "5 - 1"], &["(5 + 1)", "(5 - 1)"]]);
        for entry in &numbers {
            assert_eq!(entry.hints, [hint(Mutator::Number)]);
        }
        // Every mutant still counts, one by one.
        let listed: usize = report.survivors.iter().map(|s| s.replacements.len()).sum();
        assert_eq!(report.survived, listed);
        assert_eq!(report.mutants, listed);
        assert!(report.survivors.len() < listed);
        assert_eq!(report.score, Some(0));
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["survivors"][1]["replacements"][1], "5 - 1");
    }

    #[test]
    fn an_entry_puts_each_change_on_its_own_line_and_each_hint_once() {
        let report = all_survived("x = a > b\n", 1);
        assert_eq!(report.survivors_hidden, 0);
        let boundary = &report.survivors[0];
        assert!(boundary.replacements.len() > 1);
        let text = report.text();
        let start = " line 1  <module>   boundary   a > b";
        assert!(text.contains(&format!("{start}  ->  a >= b\n")), "{text}");
        for other in &boundary.replacements[1..] {
            let below = format!("\n{}  ->  {other}\n", " ".repeat(start.len()));
            assert!(text.contains(&below), "{text}");
        }
        for hint in &boundary.hints {
            assert_eq!(text.matches(hint.as_str()).count(), 1, "{text}");
        }
        assert!(text.contains("worst first (1 of 1 place):"), "{text}");
    }

    #[test]
    fn changes_that_another_one_covers_are_counted_once() {
        let mut report = all_survived("x = a == b\n", 5);
        assert!(!report.text().contains("Left out"));
        let mutants = report.mutants;
        for (n, line) in [
            (
                1,
                "Left out 1 more change, because another change on the same line covers it.\n",
            ),
            (
                3,
                "Left out 3 more changes, because another change on the same line covers them.\n",
            ),
        ] {
            report.covered = n;
            assert_eq!(report.text().matches(line).count(), 1);
            let json = serde_json::to_value(&report).unwrap();
            assert_eq!(
                (&json["covered"], &json["mutants"]),
                (&n.into(), &mutants.into())
            );
        }

        let changed = |id, to: &str| Mutant {
            replacement: to.into(),
            ..mutant(id, Mutator::Condition, 4)
        };
        let listing = Listing {
            file: "a.ts".into(),
            language: Language::TypeScript,
            source: " ".repeat(100),
            mutants: vec![changed(1, "true")],
            skipped: Vec::new(),
            left_out: Vec::new(),
            ignored: Vec::new(),
            covered: vec![(changed(2, "!a"), changed(1, "true"))],
        };
        assert!(list_text(&listing).contains("Left out 1 more change, "));
        let json: serde_json::Value = serde_json::from_str(&list_json(&listing).unwrap()).unwrap();
        let covered = &json["covered"][0];
        assert_eq!(covered["replacement"], "!a");
        assert_eq!(covered["covered_by"]["replacement"], "true");
    }

    #[test]
    fn both_limits_that_survive_say_that_no_test_notices_always_true() {
        let hints_of = |from, to: &[&'static str], language| {
            let changes: Vec<Mutant> = (1..)
                .zip(to)
                .map(|(id, to)| Mutant {
                    compared: Some((from, *to)),
                    ..mutant(id, Mutator::Equality, 1)
                })
                .collect();
            let missed = changes.iter().collect();
            entries(missed, "", language, &mut BTreeMap::new())[0]
                .hints
                .clone()
        };
        for language in [Language::Php, Language::TypeScript] {
            for (from, pair, always) in [
                ("===", ["<=", ">="], "always true"),
                ("==", ["<=", ">="], "always true"),
                ("!==", ["<", ">"], "always false"),
                ("!=", ["<", ">"], "always false"),
            ] {
                let both = hints_of(from, &pair, language);
                assert!(both.len() == 1 && both[0].contains(always), "{both:?}");
                for one in pair {
                    assert!(!hints_of(from, &[one], language)[0].contains(always));
                }
            }
            // Another change at the place keeps its own hint.
            assert_eq!(hints_of("===", &["<=", ">=", "=="], language).len(), 2);
        }
        let python = hints_of("==", &["<=", ">="], Language::Python);
        assert!(!python.iter().any(|hint| hint.contains("always true")));
    }

    #[test]
    fn a_list_for_a_program_says_what_is_written_and_where_something_is_skipped() {
        let source = "x = a == 'b'\ny = f'{c + d=}'\n";
        let found = find_mutants(source, &FindOptions::default()).unwrap();
        let listing = Listing {
            file: "a.py".into(),
            language: Language::Python,
            source: source.into(),
            mutants: found.mutants,
            skipped: found.skipped,
            left_out: Vec::new(),
            ignored: Vec::new(),
            covered: Vec::new(),
        };
        let json: serde_json::Value = serde_json::from_str(&list_json(&listing).unwrap()).unwrap();
        let listed = json["mutants"].as_array().unwrap();
        let written = |replacement: &str| {
            let one = listed.iter().find(|m| m["replacement"] == replacement);
            one.unwrap()["written"].clone()
        };
        assert_eq!(written("a is 'b'"), "a is ('b')");
        assert_eq!(written("a != 'b'"), "a != 'b'");
        let skipped = &json["skipped"][0];
        let at = |key: &str| usize::try_from(skipped[key].as_u64().unwrap()).unwrap();
        assert_eq!(&source[at("start")..at("end")], "c + d");
    }

    #[test]
    fn the_limit_on_survivors_counts_entries() {
        let all = all_survived("x = a > 5\n", 20);
        assert_eq!(all.survivors.len(), 2, "the comparison and the number");
        let one = all_survived("x = a > 5\n", 1);
        assert_eq!(one.survivors, all.survivors[..1]);
        assert_eq!((one.survivors_hidden, one.survived), (1, all.survived));
        assert!(one.text().contains("worst first (1 of 2 places):"));
    }

    #[test]
    fn not_reached_mutants_are_listed_by_line_and_not_in_the_text() {
        let mutants = [
            mutant(0, Mutator::Number, 9),
            mutant(1, Mutator::Condition, 3),
            mutant(2, Mutator::Call, 5),
        ];
        let outcomes = BTreeMap::from([
            (0, Outcome::NotReached),
            (1, Outcome::NotReached),
            (2, Outcome::Survived { tests_run: 1 }),
        ]);
        let results = Results {
            outcomes,
            tests_used: 1,
            files_used: 1,
            files_left_out: 0,
            other_files_not_tried: 0,
            failing_tests: Vec::new(),
            unreliable_tests: Vec::new(),
            skips: Default::default(),
            no_test_loads_file: false,
            still_running: None,
            partial: false,
            fewer_workers_reason: None,
            notes_of_file: Vec::new(),
            has_other_reason: false,
            workers: 1,
            one_worker_reason: None,
            confirm_jobs: 0,
            warm_sessions: 0,
            warm_off: None,
            warm_left_out: Vec::new(),
            config_above_unused: false,
            of_rust: None,
        };
        let report = Report::build(&Facts {
            file: "a.py".into(),
            source: "",
            seconds: 1,
            strings: true,
            lines: None,
            diff_base: None,
            changed_lines: None,
            max_survivors: 5,
            workers_allowed: None,
            mutants: &mutants,
            skipped: &[],
            ignored: Vec::new(),
            covered: 0,
            left_out: &[],
            results: Some(&results),
        });
        assert_eq!(report.not_reached, 2);
        let lines: Vec<u32> = report.not_reached_mutants.iter().map(|m| m.line).collect();
        assert_eq!(lines, [3, 9]);
        assert_eq!(report.not_reached_mutants[0].mutator, Mutator::Condition);
        assert_eq!(report.survivors.len(), 1);
        let mut without = report.clone();
        without.not_reached_mutants.clear();
        assert_eq!(report.text(), without.text());
    }

    #[test]
    fn hints_for_typescript_speak_its_language() {
        let source = "const f = (a: boolean, b: string[]) => {\n  if (!a && b.some((x) => x)) g();\n  out: for (const c of b) {\n    switch (c) { case g(): continue; case c: continue out; }\n    break out;\n  }\n  return a ? [] : true;\n};\n";
        let file = Path::new("x.ts");
        let found =
            crate::typescript::find::find_mutants(source, file, &FindOptions::default()).unwrap();
        let hint = |original: &str, replacement: &str| {
            let mut mutants = found.mutants.iter();
            let mutant = mutants.find(|m| m.original == original && m.replacement == replacement);
            hint_in(mutant.unwrap(), Language::TypeScript)
        };
        let test = "!a && b.some((x) => x)";
        assert!(hint(test, "true").contains("always true"));
        assert!(hint(test, "false").contains("always false"));
        assert!(hint(test, "!(!a && b.some((x) => x))").contains("turned around"));
        assert!(hint(test, "a && !b.some((x) => x)").contains("turned around"));
        assert!(hint("a", "!a").contains("turned around"));
        assert!(hint(test, "!a || b.some((x) => x)").contains("`&&`"));
        assert!(hint("b.some((x) => x)", "b.every((x) => x)").contains("this call"));
        assert!(hint("!a", "a").contains("`!` is left out"));
        assert!(hint("true", "false").contains("true or false"));
        assert!(hint("[]", "[\"Changed the item\"]").contains("something is in"));
        // This `break` leaves the `switch`, and not the loop.
        assert!(hint("continue", "break").contains("this `continue` is a `break`"));
        assert!(hint("continue out", "break out").contains("this loop stops"));
        assert!(hint("break out", "continue out").contains("this loop goes on"));
        for mutant in &found.mutants {
            let hint = hint_in(mutant, Language::TypeScript);
            for word in ["True", "False", "`not`", "dict", "and, or"] {
                assert!(!hint.contains(word), "{mutant:?}: {hint}");
            }
        }
    }

    #[test]
    fn hints_for_php_speak_its_language() {
        let source = "<?php\nfunction f($a, $b) {\n  if (!$a && $b?->c() || $a <=> 3) { g(); }\n  \
            $c = $a ?? $b; $d = min(1, $c) . 'x'; foreach ($c as $e) { continue; }\n  \
            $x = [1, 2]; $y = [];\n  return $a == 1 ? trim($d) : (int) $c + match ($a) { 1 => true };\n}\n";
        let file = Path::new("x.php");
        let found = crate::php::find::find_mutants(source, file, &FindOptions::default()).unwrap();
        let hint = |original: &str, replacement: &str| {
            let mut mutants = found.mutants.iter();
            let mutant = mutants.find(|m| m.original == original && m.replacement == replacement);
            let mutant = mutant.unwrap_or_else(|| panic!("{replacement}: {:#?}", found.mutants));
            hint_in(mutant, Language::Php)
        };
        assert!(hint("$b?->c()", "$b->c()").ends_with("stops at null."));
        assert!(hint("!$a", "$a").contains("`!` is left out"));
        assert!(hint("$b?->c()", "!$b?->c()").contains("turned around"));
        assert!(hint("$a ?? $b", "$a").contains("this logic"));
        assert!(hint("[1, 2]", "[]").contains("is empty"));
        assert!(hint("[1, 2]", "[1]").contains("this value"));
        assert!(hint("continue", "break").contains("this loop stops"));
        for mutant in &found.mutants {
            let hint = hint_in(mutant, Language::Php);
            for word in ["True", "False", "`not`", "dict", "undefined", "decorator"] {
                assert!(!hint.contains(word), "{mutant:?}: {hint}");
            }
        }
    }

    #[test]
    fn a_hint_for_php_says_when_only_the_first_side_is_left() {
        let first = "No test notices when only the first side of this is used.";
        let turned = "No test notices when this condition is turned around.";
        let always_false = "No test notices when this condition is always false.";
        for (source, replacement, expected) in [
            ("$x = $a ?: $b;", "$a", first),
            ("$x = !$a ?: $b;", "!$a", first),
            ("$x = ($a) ?: $b;", "$a", first),
            ("$a->save() || $b->fail();", "$a->save()", first),
            ("!$a->save() || $b->fail();", "!$a->save()", first),
            ("$a->save(/* c */) or $b->fail();", "$a->save( )", first),
            ("!$a->save() && $b->fail();", "!$a->save()", first),
            // The other changes of the same places.
            ("$x = $a ?: $b;", "$b", always_false),
            ("$x = !$a ?: $b;", "$b", always_false),
            ("$x = !$a ?: $b;", "!$a ? $b : !$a", turned),
            (
                "!$a->save() || $b->fail() || c();",
                "$a->save() || !$b->fail() || c()",
                turned,
            ),
            ("$x = $a || $b;", "!($a || $b)", turned),
            ("$x = !$a || !$b;", "$a || $b", turned),
            ("$x = !$a || !$b;", "false", always_false),
            ("!$a && $b->fail();", "false", always_false),
        ] {
            let text = format!("<?php\n{source}\n");
            let file = Path::new("x.php");
            let found = crate::php::find::find_mutants(&text, file, &FindOptions::default());
            let mutants = found.unwrap().mutants;
            let mut same = mutants
                .iter()
                .filter(|m| m.mutator == Mutator::Condition && m.replacement == replacement);
            let mutant = same.next();
            let mutant = mutant.unwrap_or_else(|| panic!("{source}: {replacement}: {mutants:#?}"));
            assert_eq!(
                hint_in(mutant, Language::Php),
                expected,
                "{source}: {replacement}"
            );
        }
    }

    #[test]
    fn a_report_on_typescript_claims_no_more_than_what_ran() {
        let found = crate::typescript::find::find_mutants(
            "export const a = () => 1;\n",
            Path::new("x.ts"),
            &FindOptions::default(),
        )
        .unwrap();
        let results = Results {
            outcomes: (found.mutants.iter())
                .map(|m| (m.id, Outcome::NotReached))
                .collect(),
            no_test_loads_file: true,
            ..Results::default()
        };
        let report = Report::build(&Facts {
            file: "src/x.ts".into(),
            source: "",
            seconds: 1,
            strings: false,
            lines: None,
            diff_base: None,
            changed_lines: None,
            max_survivors: 20,
            workers_allowed: None,
            mutants: &found.mutants,
            skipped: &[],
            ignored: Vec::new(),
            covered: 0,
            left_out: &[],
            results: Some(&results),
        });
        let text = report.text();
        assert!(
            text.contains("not reached by the tests that ran\n"),
            "{text}"
        );
        assert!(
            text.contains("None of the tests that ran loads this file."),
            "{text}"
        );
        assert!(!text.contains("pytest"), "{text}");
    }
}
