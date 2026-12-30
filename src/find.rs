//! What finding mutants has in common for every language.

use crate::covered::{Repeated, Test};
use crate::mutant::{Mutant, Mutator, Skipped};
use crate::stack::NoStack;
use std::cmp::Reverse;
use std::collections::HashSet;

#[derive(Debug, Clone)]
pub struct FindOptions {
    /// Also mutate string literals. Off by default because most string mutants are noise.
    pub strings: bool,
    /// Mutators that are switched off.
    pub off: Vec<Mutator>,
    /// Marks a number that is the default value of a parameter as such, so the report
    /// can say so. Every number is mutated either way.
    pub number_defaults: bool,
}

impl Default for FindOptions {
    /// What an audit uses when nothing is set.
    fn default() -> Self {
        FindOptions {
            strings: false,
            off: Vec::new(),
            number_defaults: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyntaxFailure {
    pub line: u32,
    pub message: String,
}

impl std::fmt::Display for SyntaxFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "syntax error on line {}: {}", self.line, self.message)
    }
}

impl std::error::Error for SyntaxFailure {}

/// Why there are no mutants for a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FindError {
    Syntax(SyntaxFailure),
    /// Says nothing about the file: this machine has no room for the thread that reads it.
    NoStack(NoStack),
    /// The same, for a file that is not Python.
    NoThread,
}

impl std::fmt::Display for FindError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FindError::Syntax(error) => error.fmt(f),
            FindError::NoStack(error) => error.fmt(f),
            FindError::NoThread => {
                write!(
                    f,
                    "cannot start a thread with enough stack to read the file"
                )
            }
        }
    }
}

impl std::error::Error for FindError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub mutants: Vec<Mutant>,
    pub skipped: Vec<Skipped>,
    /// For `covered`: each after the row that it is a side of.
    pub tests: Vec<Test>,
    pub repeated: Repeated,
}

pub(crate) struct LineStarts(Vec<usize>);

pub(crate) fn line_starts(source: &str) -> LineStarts {
    let mut starts = vec![0];
    starts.extend(source.match_indices('\n').map(|(i, _)| i + 1));
    LineStarts(starts)
}

impl LineStarts {
    /// 1-based line of a byte offset.
    pub(crate) fn line_of(&self, offset: usize) -> u32 {
        self.0.partition_point(|&start| start <= offset) as u32
    }
    pub(crate) fn start_of(&self, line: u32) -> usize {
        self.0[line as usize - 1]
    }
}

/// The mutants in the order of the report, each with its id. Takes them in walk order.
pub(crate) fn numbered(mutants: Vec<Mutant>) -> Vec<Mutant> {
    // Two mutants with the same span and replacement are one mutant. The first one
    // in walk order is the outer one, so it wins. The ids of one span follow each other,
    // which the switches count on.
    let mut seen = HashSet::new();
    let mut mutants: Vec<Mutant> = mutants
        .into_iter()
        .filter(|m| seen.insert((m.span, m.replacement.clone())))
        .collect();
    mutants.sort_by_key(|m| (m.span.start, Reverse(m.span.end)));
    for (index, mutant) in mutants.iter_mut().enumerate() {
        mutant.id = index as u32 + 1;
    }
    mutants
}

/// Runs of whitespace as one space.
pub(crate) fn normalise(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}
