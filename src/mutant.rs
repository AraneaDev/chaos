//! Types shared by every step of an audit: what a mutant is and where it sits.

use crate::left_out::{Named, Reach};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The kinds of change Chaos makes.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum Mutator {
    Arithmetic,
    Boundary,
    Equality,
    Logic,
    Condition,
    Boolean,
    Number,
    Assignment,
    Return,
    Call,
    Block,
    Branch,
    Collection,
    String,
    Loop,
    Decorator,
    Exception,
    Sign,
    Chain,
    Regex,
    /// PHP only, as the two below.
    Cast,
    /// A call becomes what it works on.
    Unwrap,
    /// The arms of a `match`.
    Match,
}

/// A byte range in the source text, end exclusive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Span {
    pub start: usize,
    pub end: usize,
}

/// What kind of insertion a mutant needs when a switch is placed in the source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    /// The span is an expression that can be replaced in place.
    Expression,
    /// The span is a whole simple statement: an augmented assignment or a `continue`. In
    /// TypeScript `statement` can also be a block, the `for` whose header is the span, or the
    /// method of a class whose name is the span, which is then a text. In PHP it can be a block,
    /// the `for` whose header is the span, the `try` whose `finally` is the span, or the
    /// `foreach` or `return` whose value is the span and has to stay a reference, so that nothing
    /// can stand around the value itself.
    Statement { statement: Span },
    /// The span is a function body, in TypeScript and PHP with its braces. `insert_at` is where its first replaced statement starts.
    FunctionBody { insert_at: usize },
    /// The span is the pattern of a `match` case. `guard` is the span of its guard, if it
    /// has one, and `colon` is the offset of the colon that ends the case header. In
    /// TypeScript and PHP the span is a whole `case` of a `switch`, without a guard, and in PHP
    /// the colon can be a semicolon.
    MatchCase { guard: Option<Span>, colon: usize },
    /// PHP only. The span is the value of a `case`, and `Mutant::code` uses `$chaosSubject`. That
    /// has to get the value of `subject`, what the `switch` is about, which works it out once:
    /// `switch ($chaosSubject = (subject))`.
    CaseLabel { subject: Span },
    /// PHP only. The span is the header of a `catch`, and `Mutant::code` is a statement that runs
    /// first in its block: it goes in at `insert_at`, right after the opening brace. When the
    /// `catch` names no variable, that code uses `$chaosCaught`, which goes in at `variable_at`,
    /// right after the last type.
    CatchBody {
        insert_at: usize,
        variable_at: Option<usize>,
    },
    /// PHP only. The span is a whole chain that loses the question mark of the `?->` at `arrow`.
    /// A switch goes around what that arrow is on, since PHP can want a reference from the call
    /// at the end of the chain, and has none when anything stands around that call.
    NullSafe { arrow: usize },
    /// Rust only: a pattern that takes less. The span is the alternative or the range that changes.
    /// `whole` is the pattern of the arm or the `let`, without its guard, and the same for all
    /// changes in it. Somebody who makes the change puts `Mutant::code` in the place of `edit`.
    /// `overlaps` is for when another alternative may take some of what goes: then a test can use
    /// such a value without getting to this change.
    Pattern {
        whole: Span,
        edit: Span,
        gone: Gone,
        overlaps: bool,
    },
}

/// What a pattern no longer takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gone {
    /// One side of a `|`.
    Alternative,
    /// The first value of a range.
    First,
    /// The last value of a range.
    Last,
}

/// See `Mutant::compared`.
pub const RAISES: &str = "raises";
pub const FIRST_SIDE: &str = "the first side";
pub const LAST_SIDE: &str = "the last side";

/// What a change does to a test, or to a number beside a comparison.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    Always(bool),
    /// A `!` goes in front of it, or goes away.
    Not,
    /// A `!` for each side of a row.
    SidesNot,
    /// A row of `&&` gets one `||`, or the other way around.
    OtherRow,
    Xor,
    OneMore,
    OneLess,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mutant {
    pub id: u32,
    pub mutator: Mutator,
    /// 1-based.
    pub line: u32,
    /// 1-based, counted in characters.
    pub column: u32,
    /// Dotted path such as `Cart.total`, or `<module>`.
    pub function: String,
    /// The source text of the span, with runs of whitespace as one space.
    pub original: String,
    /// The full replacement text of the span.
    pub replacement: String,
    pub span: Span,
    pub place: Place,
    /// A number that is the default value of a parameter. The function is made while the
    /// file loads when it sits at module or class level.
    pub default_value: bool,
    /// The comparison operator that this changes, and what it becomes: `RAISES` for a change,
    /// also of a calculation or an `async for`, that raises a `TypeError` unless a class with
    /// operators of its own takes it. In PHP also a row or a `?:` of which one side is left:
    /// `FIRST_SIDE` or `LAST_SIDE`.
    pub compared: Option<(&'static str, &'static str)>,
    /// For `covered`, from the finders that say it.
    pub answer: Option<Answer>,
    /// What goes into the file when that is not `replacement` as it is shown.
    pub written: Option<String>,
}

impl Mutant {
    /// The text that a switch puts into the file.
    pub fn code(&self) -> &str {
        self.written.as_deref().unwrap_or(&self.replacement)
    }
}

/// Something Chaos could have mutated but chose not to, so the report can say so.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skipped {
    pub line: u32,
    /// The code that would have changed.
    pub span: Span,
    pub mutator: Mutator,
    pub reason: &'static str,
}

/// What testing a mutant has shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// `test` is the id of the test that failed, or the place that could not be loaded.
    Killed { test: String },
    /// A test, or loading the project, took far longer than without the mutant.
    TimedOut,
    /// Every test that reached it has passed with it active.
    Survived { tests_run: usize },
    /// No test that seems to load the file reached it.
    NotReached,
    /// No test that works notices it, and a test that was left out could: it runs that code, or
    /// failed before it could get there.
    Possible { reach: Reach, tests: Named },
    /// Nothing can be said about it.
    NotMeasured { reason: &'static str },
    /// There was no time for it, or not enough memory.
    NotRun { reason: &'static str },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mutators_serialize_in_lowercase() {
        assert_eq!(
            serde_json::to_string(&Mutator::Arithmetic).unwrap(),
            "\"arithmetic\""
        );
        assert_eq!(
            serde_json::to_string(&Mutator::String).unwrap(),
            "\"string\""
        );
        let back: Mutator = serde_json::from_str("\"branch\"").unwrap();
        assert_eq!(back, Mutator::Branch);
    }
}
