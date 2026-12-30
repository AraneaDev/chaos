//! Finds the places in PHP source where a mutant can be made.
//!
//! The walk is a pre-order walk, so a node emits its own mutants before those of its children, as
//! in `python::find`. What a function gives back is the exception: that is only known at its end.
//! Each family of mutators has its own file, and `walk` goes from node to node. A replacement of
//! an expression is shown without brackets around the whole, so whoever writes it into a file puts
//! them there.

mod blocks;
mod calls;
mod conditions;
mod functions;
mod harmful;
mod literals;
mod operators;
mod regexes;
mod returns;
#[cfg(test)]
mod testing;
mod walk;

use super::parse::{Arena, STACK_BYTES, before_opening_tag, parse, span_of};
use crate::covered::{Harmful, Kind, Repeated, Side, Test, Values};
use crate::find::{FindError, FindOptions, Found, LineStarts, line_starts, normalise, numbered};
use crate::mutant::{Answer, FIRST_SIDE, LAST_SIDE, Mutant, Mutator, Place, Skipped, Span};
use crate::stack::on_stack;
use blocks::Around;
use conditions::{Role, Steps};
use mago_syntax::cst::*;
use returns::Running;
use std::collections::{HashMap, HashSet};
use std::path::Path;

/// `path` says nothing that matters here: all PHP is read the same way.
pub fn find_mutants(source: &str, _path: &Path, options: &FindOptions) -> Result<Found, FindError> {
    on_stack(STACK_BYTES, || find_in(source, options)).map_err(|_| FindError::NoThread)?
}

fn find_in(source: &str, options: &FindOptions) -> Result<Found, FindError> {
    let arena = Arena::new();
    let parsed = parse(&arena, source)?;
    let mut finder = Finder::new(source, parsed.comments, options);
    finder.own_functions = functions::own_functions(parsed.program.statements.nodes);
    let repeated;
    (finder.harmful, repeated) = finder.harmful_in(parsed.program);
    finder.statements(parsed.program.statements.nodes);
    Ok(Found {
        mutants: numbered(finder.mutants),
        skipped: finder.skipped,
        tests: finder.tests,
        repeated,
    })
}

const LONG_CHAIN: &str = "one of more than 200 operators or calls in a row";
const CONSTANT: &str = "PHP reads it before a switch can work";
const DECLARATION: &str = "a declaration cannot hold a switch";

/// How many operators and calls around another one still let it have mutants. Each mutant
/// holds the whole text of its operator, which adds up in a long chain.
const MAX_OPERATORS: usize = 200;

/// A byte order mark is no part of the first line.
const BOM: &str = "\u{feff}";

/// The chain that the walk is in, such as `$a?->b->c()`.
#[derive(Debug, Clone, Copy)]
struct Chain {
    /// What is replaced when a part of it changes the whole of it.
    whole: Span,
    ends: ChainEnd,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChainEnd {
    /// With a call, which can give back a reference.
    Call,
    /// With a property or an item.
    Value,
    /// Inside a text, where a switch can only go around all of the text.
    Text,
}

struct Finder<'t> {
    source: &'t str,
    comments: Vec<Span>,
    options: &'t FindOptions,
    lines: LineStarts,
    /// The line and the offset of the last mutant, and the characters before it on that line. A
    /// line can hold a whole file, so they are not counted anew for each mutant.
    column: (u32, usize, usize),
    scope: Vec<String>,
    /// Functions that the file declares or imports under a name of their own, in lower case.
    own_functions: HashSet<String>,
    /// How many operators and calls the walk is inside of, brackets or not.
    operators: usize,
    /// Set just before the walk goes to an expression.
    role: Role,
    /// The loops and switches around, the nearest last, and `goes_on` for each of them.
    around: Vec<(Around, bool)>,
    /// Whether something can still run in this function when the statement at hand is done.
    goes_on: bool,
    /// The functions around, the nearest last.
    running: Vec<Running<'t>>,
    /// Whether the walk is in code that PHP works out while it reads the file, or only once.
    /// Nothing there is changed, and what would have been is noted.
    constant: bool,
    noted: HashSet<(Span, Mutator)>,
    /// The whole chain that the walk is inside of: a `?->` in it skips all that follows, so a
    /// switch goes around all of it. In a text with a chain in it, that is the text.
    chain: Option<Chain>,
    /// Of the numbers whose truth alone counts, by where they start, the changes that matter.
    truth_only: HashMap<usize, Steps>,
    /// As in `Mutant`, for the comparison at hand.
    compared: Option<(&'static str, &'static str)>,
    /// As in `Mutant`, for the next one.
    answer: Option<Answer>,
    /// Set just before the walk goes to a side of a row.
    side: Option<Side>,
    harmful: Harmful,
    tests: Vec<Test>,
    mutants: Vec<Mutant>,
    skipped: Vec<Skipped>,
}

impl<'t> Finder<'t> {
    fn new(source: &'t str, comments: Vec<Span>, options: &'t FindOptions) -> Self {
        Finder {
            source,
            comments,
            options,
            lines: line_starts(source),
            column: (0, 0, 0),
            scope: Vec::new(),
            own_functions: HashSet::new(),
            operators: 0,
            role: Role::Value,
            around: Vec::new(),
            goes_on: false,
            running: Vec::new(),
            constant: false,
            noted: HashSet::new(),
            chain: None,
            truth_only: HashMap::new(),
            compared: None,
            answer: None,
            side: None,
            harmful: Harmful::default(),
            tests: Vec::new(),
            mutants: Vec::new(),
            skipped: Vec::new(),
        }
    }

    // Source helpers.

    fn text(&self, range: Span) -> &'t str {
        &self.source[range.start..range.end]
    }

    /// The text of an expression without the brackets around it and without comments.
    fn bare(&self, expr: &Expression<'_>) -> String {
        self.splice(span_of(expr.unparenthesized()), &[])
    }

    /// The text of `range` with `edits` applied and comments removed.
    fn splice(&self, range: Span, edits: &[(Span, String)]) -> String {
        let range = self.behind_void(range);
        let behind = |edit: &Span| Span {
            start: edit.start.max(range.start),
            end: edit.end.max(range.start),
        };
        let mut changes: Vec<(Span, &str)> = (edits.iter())
            .map(|(r, text)| (behind(r), text.as_str()))
            .collect();
        let first = self.comments.partition_point(|c| c.start < range.start);
        changes.extend(
            (self.comments[first..].iter())
                .take_while(|c| c.end <= range.end)
                .filter(|c| {
                    !edits
                        .iter()
                        .any(|(r, _)| c.start < r.end && r.start < c.end)
                })
                .map(|c| (*c, self.instead_of_comment(*c))),
        );
        changes.sort_by_key(|(r, _)| (r.start, r.end));
        let mut out = String::new();
        let mut at = range.start;
        for (r, text) in changes {
            out.push_str(&self.source[at..r.start]);
            out.push_str(text);
            at = r.end;
        }
        out.push_str(&self.source[at..range.end]);
        out
    }

    /// `range` without the `(void)` that it starts with. For PHP that is part of the statement and
    /// not of the first operand behind it, so changes start behind it.
    fn behind_void(&self, range: Span) -> Span {
        let blanks = |text: &'t str| text.trim_start_matches([' ', '\t']);
        let behind = (self.text(range).strip_prefix('('))
            .map(blanks)
            .and_then(|rest| rest.split_at_checked("void".len()))
            .filter(|(void, _)| void.eq_ignore_ascii_case("void"))
            .and_then(|(_, rest)| blanks(rest).strip_prefix(')'));
        let Some(mut rest) = behind.map(str::trim_start) else {
            return range;
        };
        let start = |rest: &str| range.end - rest.len();
        let first = self.comments.partition_point(|c| c.start < start(rest));
        for comment in &self.comments[first..] {
            if comment.start != start(rest) {
                break;
            }
            rest = self.source[comment.end..range.end].trim_start();
        }
        Span {
            start: start(rest),
            ..range
        }
    }

    /// A comment keeps what stands around it apart.
    fn instead_of_comment(&self, comment: Span) -> &'static str {
        let before = self.source[..comment.start].ends_with(char::is_whitespace);
        let after = self.source[comment.end..].starts_with(char::is_whitespace);
        if before || after { "" } else { " " }
    }

    /// The part of a statement before a closing tag and what else stands between them.
    fn without_tag(&self, statement: Span) -> Span {
        let start = statement.start;
        let text = |end: usize| self.source[start..end].trim_end();
        let mut all = text(statement.end);
        if let Some(before) = before_opening_tag(all).or_else(|| all.strip_suffix("<?=")) {
            all = before.trim_end().trim_end_matches(';').trim_end();
        }
        let Some(before) = all.strip_suffix("?>") else {
            return statement;
        };
        let mut end = start + before.trim_end().len();
        while let Some(comment) = (self.comments.iter().rev())
            .find(|c| c.end <= statement.end && c.start < end && c.end >= end && c.start > start)
        {
            end = start + text(comment.start).len();
        }
        Span { start, end }
    }

    // Recording.

    /// Whether a chain is too long for mutants at this place, which is then noted.
    fn too_long(&mut self, mutator: Mutator, range: Span) -> bool {
        let long = self.operators > MAX_OPERATORS;
        if long && self.wanted(mutator) {
            self.skip(mutator, range, LONG_CHAIN);
        }
        long
    }

    fn wanted(&self, mutator: Mutator) -> bool {
        !self.options.off.contains(&mutator)
    }

    fn skip(&mut self, mutator: Mutator, span: Span, reason: &'static str) {
        self.skipped.push(Skipped {
            line: self.lines.line_of(span.start),
            span,
            mutator,
            reason,
        });
    }

    /// The column of an offset on this line, from 1.
    fn column_of(&mut self, at: usize, line: u32) -> u32 {
        let mut line_start = self.lines.start_of(line);
        if line_start == 0 && self.source.starts_with(BOM) {
            line_start = BOM.len().min(at);
        }
        let count = |from: usize, to: usize| self.source[from..to].chars().count();
        let (last_line, last, before) = self.column;
        let before = if last_line != line || (at < last && at - line_start < last - at) {
            count(line_start, at)
        } else if at < last {
            before - count(at, last)
        } else {
            before + count(last, at)
        };
        self.column = (line, at, before);
        before as u32 + 1
    }

    fn emit(&mut self, mutator: Mutator, range: Span, replacement: String) {
        self.emit_at(mutator, range, replacement, Place::Expression);
    }

    /// As `emit`, for a change that does this to a test.
    fn emit_as(&mut self, answer: Answer, mutator: Mutator, range: Span, replacement: String) {
        self.answer = Some(answer);
        self.emit(mutator, range, replacement);
    }

    fn emit_at(&mut self, mutator: Mutator, range: Span, replacement: String, place: Place) {
        let range = match place {
            Place::Expression => self.behind_void(range),
            _ => range,
        };
        let original = normalise(self.text(range));
        self.emit_full(mutator, range, original, replacement, None, place);
    }

    /// `replacement` is what the report shows, and `written` what goes into the file when that
    /// is something else.
    fn emit_full(
        &mut self,
        mutator: Mutator,
        range: Span,
        original: String,
        replacement: String,
        written: Option<String>,
        place: Place,
    ) {
        let range = match place {
            Place::Expression => self.behind_void(range),
            _ => range,
        };
        let answer = self.answer.take();
        if !self.wanted(mutator) || replacement == self.text(range) {
            return;
        }
        if self.constant {
            if self.noted.insert((range, mutator)) {
                self.skip(mutator, range, CONSTANT);
            }
            return;
        }
        let line = self.lines.line_of(range.start);
        let column = self.column_of(range.start, line);
        self.mutants.push(Mutant {
            id: 0,
            mutator,
            line,
            column,
            function: if self.scope.is_empty() {
                "<module>".to_string()
            } else {
                self.scope.join(".")
            },
            original,
            replacement,
            span: range,
            place,
            default_value: false,
            compared: self.compared,
            answer,
            written,
        });
    }
}

fn is_text(expr: &Expression<'_>) -> bool {
    expr.unparenthesized().is_string_literal()
}

fn name_of(name: &LocalIdentifier<'_>) -> String {
    String::from_utf8_lossy(name.value).into_owned()
}

#[cfg(test)]
mod tests;
