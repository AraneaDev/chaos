//! Finds the places in Python source where a mutant can be made.
//!
//! The walk is a pre-order walk, so a statement or expression emits its own mutants
//! before those of its children. A stable sort by start offset then gives the order
//! "by start position, outer before inner", and ids follow that order.

use super::parse::{NoStack, STACK_BYTES, on_stack};
use crate::mutant::{Mutant, Mutator, Place, RAISES, Skipped, Span};
use ruff_python_ast::comparable::ComparableStmt;
use ruff_python_ast::token::{TokenKind, Tokens};
use ruff_python_ast::visitor::{self, Visitor};
use ruff_python_ast::{
    self as ast, BoolOp, CmpOp, Expr, InterpolatedStringElement, Operator, Stmt, UnaryOp,
};
use ruff_text_size::{Ranged, TextRange, TextSize};
use std::cmp::Reverse;
use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::ops::RangeInclusive;

#[derive(Debug, Clone)]
pub struct FindOptions {
    /// Also mutate string literals. Off by default because most string mutants are noise.
    pub strings: bool,
    /// Mutators that are switched off.
    pub off: Vec<Mutator>,
    /// Keep only mutants that start on these lines.
    pub lines: Option<RangeInclusive<u32>>,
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
            lines: None,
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
}

impl std::fmt::Display for FindError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FindError::Syntax(error) => error.fmt(f),
            FindError::NoStack(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for FindError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub mutants: Vec<Mutant>,
    pub skipped: Vec<Skipped>,
}

pub fn find_mutants(source: &str, options: &FindOptions) -> Result<Found, FindError> {
    find_on_stack(STACK_BYTES, source, options)
}

/// The parser and the walk recurse, so they run where the stack has room for it.
fn find_on_stack(bytes: usize, source: &str, options: &FindOptions) -> Result<Found, FindError> {
    on_stack(bytes, || find_in(source, options))
        .map_err(FindError::NoStack)?
        .map_err(FindError::Syntax)
}

fn find_in(source: &str, options: &FindOptions) -> Result<Found, SyntaxFailure> {
    let parsed = crate::python::parse::parse(source).map_err(|error| SyntaxFailure {
        line: error.line,
        message: error.message,
    })?;
    let mut finder = Finder::new(source, parsed.tokens(), options);
    finder.bound = Bindings::of(parsed.suite());
    finder.visit_body(parsed.suite());
    let mut found = finder.finish();
    put_in_brackets(source, parsed.suite(), &mut found.mutants);
    Ok(found)
}

/// The ranges of all statements, the outer ones first.
struct Statements(Vec<TextRange>);

impl<'a> Visitor<'a> for Statements {
    fn visit_stmt(&mut self, stmt: &'a Stmt) {
        self.0.push(stmt.range());
        visitor::walk_stmt(self, stmt);
    }
}

/// A name, or names with dots: it reads the same wherever it stands.
fn is_a_name(text: &str) -> bool {
    let mut chars = text.chars();
    chars.next().is_some_and(|c| c.is_alphabetic() || c == '_')
        && chars.all(|c| c.is_alphanumeric() || c == '_' || c == '.')
}

/// The replacement is shown as the text that goes into the place of the original, and a
/// switch puts it there in brackets. Typed without them it can be another expression, such as
/// `90 - 1` for the `90` of `90 * 86400`. Then it gets them in the report too.
///
/// This asks the parser, with the statement around the span, and not the rules of
/// precedence, which differ at every place an expression can stand.
fn put_in_brackets(source: &str, suite: &[Stmt], mutants: &mut [Mutant]) {
    let mut statements = Statements(Vec::new());
    statements.visit_body(suite);
    for mutant in mutants {
        let typed = mutant.place == Place::Expression && mutant.written.is_none();
        if !typed || mutant.mutator == Mutator::Call || is_a_name(&mutant.replacement) {
            continue;
        }
        let (start, end) = (mutant.span.start, mutant.span.end);
        let around = statements
            .0
            .iter()
            .filter(|range| range.start().to_usize() <= start && end <= range.end().to_usize())
            .min_by_key(|range| range.len());
        let Some(around) = around else {
            continue;
        };
        if reads_other_than_tested(source, around, mutant) {
            mutant.replacement = format!("({})", mutant.replacement);
        }
    }
}

/// Whether the statement is another one with the replacement typed over the span than with
/// the replacement in brackets. When one of them is not valid Python, nothing is changed.
fn reads_other_than_tested(source: &str, around: &TextRange, mutant: &Mutant) -> bool {
    let (from, to) = (around.start().to_usize(), around.end().to_usize());
    let column = from - source[..from].rfind('\n').map_or(0, |at| at + 1);
    // The first line has the indentation that it had, or an `else` would not match it.
    let head = if column == 0 {
        String::new()
    } else {
        format!("if 1:\n{}", " ".repeat(column))
    };
    let window = |text: &str| {
        let (start, end) = (mutant.span.start, mutant.span.end);
        format!("{head}{}{text}{}\n", &source[from..start], &source[end..to])
    };
    let read = |text: &str| {
        let parsed = crate::python::parse::parse(&window(text)).ok()?;
        let tree: Vec<_> = parsed.suite().iter().map(ComparableStmt::from).collect();
        Some(format!("{tree:?}"))
    };
    match (
        read(&mutant.replacement),
        read(&format!("({})", mutant.replacement)),
    ) {
        (Some(typed), Some(tested)) => typed != tested,
        // It does not parse typed, but does in brackets.
        (None, Some(_)) => true,
        _ => false,
    }
}

const DEBUG_FIELD: &str = "f-string debug field (`{x=}`)";
const SHARED_LINE: &str = "shares its line with other code";
const TOO_DEEP: &str = "nested too deeply for Python";
const LONG_CHAIN: &str = "one of more than 200 operators in a row";
const IN_PATTERN: &str = "inside a match pattern";
const IN_FINALLY: &str =
    "leaves a finally block, where break and continue are a warning from Python 3.14";

/// How many operators around another one still let it have mutants. A switch takes two of the
/// 200 brackets that Python allows, so no switch fits deeper than this. Each mutant holds the
/// whole text of its operator, which adds up in a long chain.
const MAX_OPERATORS: usize = 200;

/// Not made in the arguments of a call that prints or logs: nobody tests those texts.
const NO_TEXT: [Mutator; 1] = [Mutator::String];
/// Not made for the value of `__all__`, where a name more or less says nothing.
const NAMES_ONLY: [Mutator; 4] = [
    Mutator::String,
    Mutator::Collection,
    Mutator::Call,
    Mutator::Assignment,
];

/// The built-in types, whose names say that a `|` between them makes a type.
const TYPES: [&str; 14] = [
    "int",
    "float",
    "complex",
    "bool",
    "str",
    "bytes",
    "bytearray",
    "list",
    "tuple",
    "dict",
    "set",
    "frozenset",
    "type",
    "object",
];

/// What a handler catches once its type is taken away: a class of the runtime that nothing
/// raises. The instrumented file imports the runtime under this name.
const NEVER_RAISED: &str = "_chaos_rt.NeverRaised";

/// The built-in types that are an `Exception`. `KeyboardInterrupt` and the like are not.
const COMMON_EXCEPTIONS: [&str; 51] = [
    "ArithmeticError",
    "AssertionError",
    "AttributeError",
    "BlockingIOError",
    "BrokenPipeError",
    "BufferError",
    "ChildProcessError",
    "ConnectionAbortedError",
    "ConnectionError",
    "ConnectionRefusedError",
    "ConnectionResetError",
    "EOFError",
    "EnvironmentError",
    "ExceptionGroup",
    "FileExistsError",
    "FileNotFoundError",
    "FloatingPointError",
    "IOError",
    "ImportError",
    "IndentationError",
    "IndexError",
    "InterruptedError",
    "IsADirectoryError",
    "KeyError",
    "LookupError",
    "MemoryError",
    "ModuleNotFoundError",
    "NameError",
    "NotADirectoryError",
    "NotImplementedError",
    "OSError",
    "OverflowError",
    "PermissionError",
    "ProcessLookupError",
    "RecursionError",
    "ReferenceError",
    "RuntimeError",
    "StopAsyncIteration",
    "StopIteration",
    "SyntaxError",
    "SystemError",
    "TabError",
    "TimeoutError",
    "TypeError",
    "UnboundLocalError",
    "UnicodeDecodeError",
    "UnicodeEncodeError",
    "UnicodeError",
    "UnicodeTranslateError",
    "ValueError",
    "ZeroDivisionError",
];

/// What an `async for` goes over when it has to run zero times: `[]` cannot be there. Shown
/// as `NO_ITEMS_SHOWN`.
const NO_ITEMS: &str = "_chaos_rt.NO_ITEMS";
const NO_ITEMS_SHOWN: &str = "no items";

/// Gives back what it gets. Only written into the file, never shown.
const ITSELF: &str = "_chaos_rt.itself";

/// The built-ins that a call can swap for their partner.
const PARTNERS: [(&str, &str); 4] = [
    ("any", "all"),
    ("all", "any"),
    ("min", "max"),
    ("max", "min"),
];

/// Which of the two changes of a number are made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Steps {
    up: bool,
    down: bool,
}

const BOTH: Steps = Steps {
    up: true,
    down: true,
};

/// What takes the place of one sign.
struct Signs {
    signs: Vec<&'static str>,
    not: bool,
    nothing: bool,
}

/// The constants that the condition mutator puts in the place of a whole test.
#[derive(Debug, Clone, Copy, Default)]
struct Constants {
    always_true: bool,
    always_false: bool,
}

/// The twelve operators that take each other's place. Not `@`.
const BINARY: [Operator; 12] = [
    Operator::Add,
    Operator::Sub,
    Operator::Mult,
    Operator::Div,
    Operator::FloorDiv,
    Operator::Mod,
    Operator::Pow,
    Operator::RShift,
    Operator::LShift,
    Operator::BitOr,
    Operator::BitAnd,
    Operator::BitXor,
];

/// How tightly an operator binds, as in the table of the Python reference.
fn binds(op: Operator) -> u8 {
    match op {
        Operator::BitOr => 1,
        Operator::BitXor => 2,
        Operator::BitAnd => 3,
        Operator::LShift | Operator::RShift => 4,
        Operator::Add | Operator::Sub => 5,
        Operator::Mult | Operator::Div | Operator::FloorDiv | Operator::Mod | Operator::MatMult => {
            6
        }
        Operator::Pow => 8,
    }
}

/// `-x`, `+x` and `~x`, between `*` and `**`.
const SIGN_BINDS: u8 = 7;
/// Names, calls and everything else that no operator can pull apart.
const ATOM_BINDS: u8 = 9;

/// The same for an operand that has no brackets of its own.
fn expr_binds(expr: &Expr) -> u8 {
    match expr {
        Expr::BinOp(node) => binds(node.op),
        Expr::UnaryOp(_) => SIGN_BINDS,
        _ => ATOM_BINDS,
    }
}

/// What the left operand of `op` has to bind at least, to need no brackets.
fn least_left(op: Operator) -> u8 {
    if op == Operator::Pow {
        ATOM_BINDS
    } else {
        binds(op)
    }
}

fn least_right(op: Operator) -> u8 {
    if op == Operator::Pow {
        SIGN_BINDS
    } else {
        binds(op) + 1
    }
}

/// The place of an operand in the operator expression around it.
#[derive(Debug, Clone, Copy)]
struct Slot {
    /// Of the whole expression around it.
    range: TextRange,
    /// What the operand has to bind at least.
    least: u8,
}

struct LineStarts(Vec<usize>);

fn line_starts(source: &str) -> LineStarts {
    let mut starts = vec![0];
    starts.extend(source.match_indices('\n').map(|(i, _)| i + 1));
    LineStarts(starts)
}

impl LineStarts {
    /// 1-based line of a byte offset.
    fn line_of(&self, offset: usize) -> u32 {
        self.0.partition_point(|&start| start <= offset) as u32
    }
    fn start_of(&self, line: u32) -> usize {
        self.0[line as usize - 1]
    }
}

struct Finder<'a> {
    source: &'a str,
    tokens: &'a Tokens,
    options: &'a FindOptions,
    lines: LineStarts,
    scope: Vec<String>,
    /// What is not mutated at all here: texts in a log, or the list that `__all__` gets.
    quiet: &'static [Mutator],
    /// While set, mutants are recorded as skipped instead.
    skip: Option<&'static str>,
    /// The operator expressions around the one at hand that no bracket separates from it,
    /// the nearest last.
    slots: Vec<Slot>,
    /// Set just before the walk goes to an operand, so that it keeps `slots`.
    to_operand: bool,
    /// How many operators the walk is inside of, brackets or not.
    operators: usize,
    /// Above zero while inside the expression of an f-string field.
    f_string_depth: u32,
    /// What the file binds itself, which is then not the built-in of that name.
    bound: Bindings,
    /// Set just before the walk goes to an `and` that stands in front of an `or`, to the place
    /// of the two together.
    with_or: Option<TextRange>,
    /// True while the walk is in a `finally` block, outside any loop that is inside it.
    in_finally: bool,
    /// True while a default value of a parameter is recorded.
    default_value: bool,
    /// As in `Mutant`, for the comparison at hand.
    compared: Option<(&'static str, &'static str)>,
    mutants: Vec<Mutant>,
    skipped: Vec<Skipped>,
    /// Numbers whose truth alone counts, with the changes that matter: see `truth_only`.
    truth_only: HashMap<TextRange, Steps>,
    /// Of those, the ones that nothing else makes false.
    never_false: HashSet<TextRange>,
}

impl<'a> Finder<'a> {
    fn new(source: &'a str, tokens: &'a Tokens, options: &'a FindOptions) -> Self {
        Finder {
            source,
            tokens,
            options,
            lines: line_starts(source),
            scope: Vec::new(),
            quiet: &[],
            skip: None,
            slots: Vec::new(),
            to_operand: false,
            operators: 0,
            f_string_depth: 0,
            bound: Bindings::default(),
            with_or: None,
            in_finally: false,
            default_value: false,
            compared: None,
            mutants: Vec::new(),
            skipped: Vec::new(),
            truth_only: HashMap::new(),
            never_false: HashSet::new(),
        }
    }

    fn finish(self) -> Found {
        // Two mutants with the same span and replacement are one mutant. The first one
        // in walk order is the outer one, so it wins. The ids of one span follow each other,
        // which the switches count on.
        let mut seen = HashSet::new();
        let mut mutants: Vec<Mutant> = self
            .mutants
            .into_iter()
            .filter(|m| seen.insert((m.span, m.replacement.clone())))
            .collect();
        mutants.sort_by_key(|m| (m.span.start, Reverse(m.span.end)));
        for (index, mutant) in mutants.iter_mut().enumerate() {
            mutant.id = index as u32 + 1;
        }
        Found {
            mutants,
            skipped: self.skipped,
        }
    }

    // Source helpers.

    fn text(&self, range: TextRange) -> &'a str {
        &self.source[range.start().to_usize()..range.end().to_usize()]
    }

    fn wanted(&self, mutator: Mutator, line: u32) -> bool {
        !self.options.off.contains(&mutator)
            && !self.quiet.contains(&mutator)
            && self
                .options
                .lines
                .as_ref()
                .is_none_or(|lines| lines.contains(&line))
    }

    /// The text of `range` with `edits` applied and comments removed. A comment would
    /// swallow the closing parenthesis the replacement is later wrapped in. Python needs no
    /// spaces in `a==b` and does in `a is b`, so words that would run together get one.
    fn splice(&self, range: TextRange, edits: &[(TextRange, String)]) -> String {
        let mut changes: Vec<(TextRange, &str)> =
            edits.iter().map(|(r, text)| (*r, text.as_str())).collect();
        // A comment inside an edited range goes away with the edit, so removing it as
        // well would make two changes overlap.
        changes.extend(
            self.tokens
                .in_range(range)
                .iter()
                .filter(|t| t.kind() == TokenKind::Comment)
                .filter(|t| {
                    !edits
                        .iter()
                        .any(|(r, _)| t.start() < r.end() && r.start() < t.end())
                })
                .map(|t| (t.range(), "")),
        );
        changes.sort_by_key(|(r, _)| (r.start(), r.end()));
        let mut out = String::new();
        let mut at = range.start();
        for (r, text) in changes {
            push_apart(&mut out, self.text(TextRange::new(at, r.start())));
            push_apart(&mut out, text);
            at = r.end();
        }
        push_apart(&mut out, self.text(TextRange::new(at, range.end())));
        out
    }

    /// The range of the operator made of `words` between two operands. Parentheses,
    /// comments and line breaks may sit around and between the words.
    fn operator_between(
        &self,
        from: TextRange,
        to: TextRange,
        words: &[&str],
    ) -> Option<TextRange> {
        let gap = TextRange::new(from.end(), to.start());
        let significant: Vec<(TextRange, &str)> = self
            .tokens
            .in_range(gap)
            .iter()
            .filter(|t| !matches!(t.kind(), TokenKind::Comment | TokenKind::NonLogicalNewline))
            .map(|t| (t.range(), self.text(t.range())))
            .collect();
        significant
            .windows(words.len())
            .find(|window| {
                window
                    .iter()
                    .map(|(_, text)| *text)
                    .eq(words.iter().copied())
            })
            .map(|window| TextRange::new(window[0].0.start(), window[words.len() - 1].0.end()))
    }

    // Recording.

    fn emit(&mut self, mutator: Mutator, range: TextRange, replacement: String) {
        let original = normalise(self.text(range));
        self.emit_full(mutator, range, original, replacement, Place::Expression);
    }

    /// Emits a mutant that is written into the file in another way than it is shown.
    fn emit_written(
        &mut self,
        mutator: Mutator,
        range: TextRange,
        shown: String,
        written: Option<String>,
    ) {
        let before = self.mutants.len();
        self.emit(mutator, range, shown);
        if let Some(mutant) = self.mutants.get_mut(before) {
            mutant.written = written;
        }
    }

    fn emit_full(
        &mut self,
        mutator: Mutator,
        range: TextRange,
        original: String,
        replacement: String,
        place: Place,
    ) {
        let start = range.start().to_usize();
        let line = self.lines.line_of(start);
        if !self.wanted(mutator, line) {
            return;
        }
        if let Some(reason) = self.skip {
            self.skipped.push(Skipped {
                line,
                span: span_of(range),
                mutator,
                reason,
            });
            return;
        }
        if replacement == self.text(range) {
            return;
        }
        let line_start = self.lines.start_of(line);
        let column = self.source[line_start..start].chars().count() as u32 + 1;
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
            span: span_of(range),
            place,
            default_value: self.default_value,
            compared: self.compared,
            written: None,
        });
    }

    fn skip_here(&mut self, mutator: Mutator, range: TextRange, reason: &'static str) {
        let line = self.lines.line_of(range.start().to_usize());
        if self.wanted(mutator, line) {
            self.skipped.push(Skipped {
                line,
                span: span_of(range),
                mutator,
                reason,
            });
        }
    }

    /// Walks without these mutators.
    fn without(&mut self, quiet: &'static [Mutator], walk: impl FnOnce(&mut Self)) {
        let before = self.quiet;
        if before.len() < quiet.len() {
            self.quiet = quiet;
        }
        walk(self);
        self.quiet = before;
    }

    fn while_skipping(&mut self, reason: &'static str, walk: impl FnOnce(&mut Self)) {
        let before = self.skip;
        self.skip.get_or_insert(reason);
        walk(self);
        self.skip = before;
    }

    /// True when other code stands before `offset` on its logical line. Looks at the
    /// previous token, so a backslash continuation counts as the same line.
    fn code_before(&self, offset: usize) -> bool {
        let Some(previous) = self
            .tokens
            .before(TextSize::try_from(offset).unwrap())
            .iter()
            .rev()
            .find(|t| !matches!(t.kind(), TokenKind::Comment | TokenKind::NonLogicalNewline))
        else {
            return false;
        };
        !matches!(
            previous.kind(),
            TokenKind::Newline | TokenKind::Indent | TokenKind::Dedent
        )
    }

    /// True when code, not a comment, follows `offset` on its logical line.
    fn code_after(&self, offset: usize) -> bool {
        let next = self
            .tokens
            .after(TextSize::try_from(offset).unwrap())
            .iter()
            .find(|t| t.kind() != TokenKind::Comment);
        next.is_some_and(|t| !matches!(t.kind(), TokenKind::Newline | TokenKind::EndOfFile))
    }

    /// True when `range` is wrapped in parentheses of its own.
    fn parenthesized(&self, range: TextRange) -> bool {
        let trivia = |t: &&ruff_python_ast::token::Token| {
            !matches!(t.kind(), TokenKind::Comment | TokenKind::NonLogicalNewline)
        };
        let before = self.tokens.before(range.start()).iter().rev().find(trivia);
        let after = self.tokens.after(range.end()).iter().find(trivia);
        matches!(
            (before.map(|t| t.kind()), after.map(|t| t.kind())),
            (Some(TokenKind::Lpar), Some(TokenKind::Rpar))
        )
    }

    // Names that can mean something else in this file.

    /// Whether a handler for `broad` surely runs for everything that `narrow` is for.
    fn also_catches(&self, broad: &Expr, narrow: &Expr) -> bool {
        let built_in = |expr: &Expr| match expr {
            Expr::Name(name) if !self.bound.has(&name.id) => Some(name.id.to_string()),
            Expr::Attribute(node) if is_named(&node.value, "builtins") => {
                Some(node.attr.to_string())
            }
            _ => None,
        };
        let narrow = built_in(narrow);
        match built_in(broad).as_deref() {
            Some("BaseException") => narrow.as_deref() != Some("BaseException"),
            Some("Exception") => narrow.is_some_and(|n| COMMON_EXCEPTIONS.contains(&n.as_str())),
            _ => false,
        }
    }

    /// `int | str` or `list[int] | None` as a value, which is a type and not a calculation. Any
    /// other name can be something with a `|` of its own.
    fn is_union_of_types(&self, node: &ast::ExprBinOp) -> bool {
        node.op == Operator::BitOr && self.is_type(&node.left) && self.is_type(&node.right)
    }

    /// `None` or a built-in type, also with its parameters as in `list[int]`, or a union.
    fn is_type(&self, expr: &Expr) -> bool {
        match expr {
            Expr::NoneLiteral(_) => true,
            Expr::Name(name) => TYPES.contains(&name.id.as_str()) && !self.bound.has(&name.id),
            Expr::Subscript(node) => self.is_type(&node.value),
            Expr::BinOp(node) => self.is_union_of_types(node),
            _ => false,
        }
    }

    /// The `Literal` of `typing`, also as in `typing.Literal`.
    fn is_literal_type(&self, expr: &Expr) -> bool {
        is_named(expr, "Literal") && !(expr.is_name_expr() && self.bound.has("Literal"))
    }

    // Mutators.

    fn condition(&mut self, test: &Expr, only_false: bool) {
        // Only a condition mutator that is on makes a 0 test true or a 1 test false;
        // without it the number is the one mutant that does.
        let on = !self.options.off.contains(&Mutator::Condition);
        let made = Constants {
            always_true: on && !only_false,
            always_false: on,
        };
        self.truth_only(test, made);
        if !only_false {
            self.emit(Mutator::Condition, test.range(), "True".to_string());
        }
        self.emit(Mutator::Condition, test.range(), "False".to_string());
        // Nothing else makes a `while None` or a `while None or a` always run.
        let first = self.first_operand(test);
        let never_runs = only_false && is_constant(first) && !first.is_number_literal_expr();
        self.turned_around(test, never_runs);
    }

    /// The test with a `not` typed in front of it.
    fn turned_around(&mut self, test: &Expr, anyway: bool) {
        if anyway || self.needs_not(test) {
            let text = self.splice(test.range(), &[]);
            let loose = matches!(
                test,
                Expr::BoolOp(_)
                    | Expr::If(_)
                    | Expr::Lambda(_)
                    | Expr::Yield(_)
                    | Expr::YieldFrom(_)
            );
            let named = matches!(test, Expr::Named(_));
            let negated = if named || loose && self.parenthesized(test.range()) {
                format!("not ({text})")
            } else {
                format!("not {text}")
            };
            self.emit(Mutator::Condition, test.range(), negated);
        }
    }

    /// What a `not` typed in front of a test belongs to, when that is no comparison.
    fn first_operand<'e>(&self, test: &'e Expr) -> &'e Expr {
        match test {
            Expr::BoolOp(node) if !self.parenthesized(test.range()) => &node.values[0],
            _ => test,
        }
    }

    /// Whether `not` typed in front of a test changes it in a way that nothing else does. It
    /// tells more than a test that is always true or false: in a loop, values on both sides
    /// can notice each of those and still give the same with every answer turned around.
    /// In front of `a and b` it only goes with `a`.
    fn needs_not(&self, test: &Expr) -> bool {
        let first = self.first_operand(test);
        match first {
            // `logic` takes this `not` away, and two of them are none.
            Expr::UnaryOp(node) if node.op == UnaryOp::Not => false,
            // `equality` turns these around. `!=` is a method of its own and can say something
            // else than `not` and `==`.
            Expr::Compare(node) if node.ops.len() == 1 => {
                !matches!(
                    node.ops[0],
                    CmpOp::Is | CmpOp::IsNot | CmpOp::In | CmpOp::NotIn
                ) || self.options.off.contains(&Mutator::Equality)
            }
            // Python takes no `not lambda: a` without brackets.
            Expr::Lambda(_) => self.parenthesized(first.range()),
            // Always true or always false, as the other two changes are.
            _ => !first.is_literal_expr(),
        }
    }

    fn function_body(&mut self, body: &[Stmt]) {
        let rest = match body.first() {
            Some(first) if is_string_statement(first) => &body[1..],
            _ => body,
        };
        let (Some(first), Some(last)) = (rest.first(), rest.last()) else {
            return;
        };
        if is_trivial_body(rest) {
            return;
        }
        let body_range = TextRange::new(first.start(), last.end());
        let start = first.start().to_usize();
        if self.code_before(start) {
            self.skip_here(Mutator::Block, body_range, SHARED_LINE);
            return;
        }
        let original = format!("{} ...", normalise(self.text(first.range())));
        self.emit_full(
            Mutator::Block,
            body_range,
            original,
            "return None".to_string(),
            Place::FunctionBody { insert_at: start },
        );
    }

    fn aug_assign(&mut self, stmt: &ast::StmtAugAssign) {
        let Some(swap) = (match stmt.op {
            Operator::Add => Some("-="),
            Operator::Sub => Some("+="),
            Operator::Mult => Some("/="),
            Operator::Div | Operator::FloorDiv => Some("*="),
            Operator::BitAnd => Some("|="),
            Operator::BitOr => Some("&="),
            _ => None,
        }) else {
            return;
        };
        let range = stmt.range();
        let start = range.start().to_usize();
        if self.code_before(start) || self.code_after(range.end().to_usize()) {
            self.skip_here(Mutator::Assignment, range, SHARED_LINE);
            return;
        }
        let word = format!("{}=", stmt.op.as_str());
        let Some(op) = self.operator_between(stmt.target.range(), stmt.value.range(), &[&word])
        else {
            return;
        };
        let replacement = self.splice(range, &[(op, swap.to_string())]);
        let span = Span {
            start,
            end: range.end().to_usize(),
        };
        let original = normalise(self.text(range));
        self.emit_full(
            Mutator::Assignment,
            range,
            original,
            replacement,
            Place::Statement { statement: span },
        );
    }

    fn return_value(&mut self, value: &Expr) {
        if matches!(value, Expr::NoneLiteral(_) | Expr::BooleanLiteral(_)) {
            return;
        }
        let replacement = match value {
            Expr::Compare(_) | Expr::BoolOp(_) => {
                format!("not ({})", self.splice(value.range(), &[]))
            }
            _ => "None".to_string(),
        };
        self.emit(Mutator::Return, value.range(), replacement);
    }

    /// Each of the other eleven operators in the place of this one, as if it were typed over
    /// it. An operator that binds tighter or looser can then take other operands:
    /// `a + b * c` becomes `a + b - c`, which takes `b` away from `c`.
    fn bin_op(&mut self, expr: &Expr, node: &ast::ExprBinOp) {
        if node.op == Operator::MatMult || self.is_union_of_types(node) {
            return;
        }
        if self.operators > MAX_OPERATORS {
            self.skip_here(Mutator::Arithmetic, expr.range(), TOO_DEEP);
            return;
        }
        let Some(at) =
            self.operator_between(node.left.range(), node.right.range(), &[node.op.as_str()])
        else {
            return;
        };
        let after_text = node.op == Operator::Mod && is_string_like(&node.left);
        for new in BINARY {
            if new == node.op {
                continue;
            }
            let typed = (at, new.as_str().to_string());
            let loose = |operand: &Expr, least: u8| {
                expr_binds(operand) < least && !self.parenthesized(operand.range())
            };
            let loose_left = loose(&node.left, least_left(new));
            let loose_right = loose(&node.right, least_right(new));
            let torn: Vec<Slot> = (self.slots.iter().rev())
                .take_while(|slot| slot.least > binds(new))
                .copied()
                .collect();
            let range = torn.last().map_or(expr.range(), |slot| slot.range);
            let replacement = self.splice(range, std::slice::from_ref(&typed));
            // After a text `+` and `*` fit some values, and `/` a path. The others raise a
            // TypeError, unless the class of what follows takes a text there.
            let fits = matches!(new, Operator::Add | Operator::Mult | Operator::Div);
            self.compared = (after_text && !fits).then_some(("%", RAISES));
            self.emit(Mutator::Arithmetic, range, replacement);
            self.compared = None;

            // The nearest operator is also made with the operands it had, when those are others.
            let same = torn.is_empty() && !loose_left && !loose_right;
            if same || new != nearest(node.op) {
                continue;
            }
            let mut edits = vec![typed];
            for (operand, loose) in [(&node.left, loose_left), (&node.right, loose_right)] {
                if loose {
                    edits.push((TextRange::empty(operand.start()), "(".to_string()));
                    edits.push((TextRange::empty(operand.end()), ")".to_string()));
                }
            }
            let replacement = self.splice(expr.range(), &edits);
            self.emit(Mutator::Arithmetic, expr.range(), replacement);
        }
    }

    /// Each of the other two signs, `not` and nothing in the place of a sign, as if typed over
    /// it.
    fn sign(&mut self, expr: &Expr, node: &ast::ExprUnaryOp) {
        if self.operators > MAX_OPERATORS {
            self.skip_here(Mutator::Sign, expr.range(), TOO_DEEP);
            return;
        }
        let made = self.signs_to_make(node);
        let at = TextRange::at(expr.start(), TextSize::new(1));
        let typed = |sign: &str| [(at, sign.to_string())];
        for sign in made.signs {
            let replacement = self.splice(expr.range(), &typed(sign));
            self.emit(Mutator::Sign, expr.range(), replacement);
        }
        // `not` binds looser than every operator and comparison, so in front of one it takes
        // all of it. Behind an operator Python does not allow it without brackets.
        let leading = (self.slots.iter()).all(|slot| slot.range.start() == expr.start());
        if let Some(outermost) = self.slots.first().filter(|_| leading) {
            let range = outermost.range;
            let replacement = self.splice(range, &typed("not "));
            self.emit(Mutator::Sign, range, replacement);
        }
        if made.not {
            let replacement = self.splice(expr.range(), &typed("not "));
            self.emit(Mutator::Sign, expr.range(), replacement);
        }
        if made.nothing {
            let replacement = self.splice(node.operand.range(), &[]);
            self.emit(Mutator::Sign, expr.range(), replacement);
        }
    }

    /// Before a number, some of the changes are what `number` does or change nothing.
    fn signs_to_make(&self, node: &ast::ExprUnaryOp) -> Signs {
        let mut made = Signs {
            signs: (["+", "-", "~"].into_iter())
                .filter(|sign| *sign != node.op.as_str())
                .collect(),
            not: true,
            nothing: true,
        };
        let Expr::NumberLiteral(number) = &*node.operand else {
            return made;
        };
        if self.skip.is_some() {
            // Nothing is made here, and the report counts all of them.
            return made;
        }
        let range = node.operand.range();
        if self.truth_only.contains_key(&range) {
            // With any sign it stays true or false, but a float and a complex have no `~`.
            let whole = matches!(number.value, ast::Number::Int(_));
            return Signs {
                signs: if whole { Vec::new() } else { vec!["~"] },
                not: self.never_false.contains(&range),
                nothing: false,
            };
        }
        let by_number = !self.options.off.contains(&Mutator::Number);
        let whole = matches!(number.value, ast::Number::Int(_));
        let zero = whole && is_zero(&number.value);
        // `+5` is `5`, and a whole 0 has no sign.
        made.signs
            .retain(|sign| *sign != "+" && !(zero && *sign == "-"));
        made.nothing = node.op != UnaryOp::UAdd && !(zero && node.op == UnaryOp::USub);
        if by_number && whole && (node.op == UnaryOp::USub || zero) {
            // `~5` is `-(5 + 1)`.
            made.signs.retain(|sign| *sign != "~");
        }
        made
    }

    /// One less than a number below 1 is below 0, and typed in front of `**` its minus then
    /// applies to the power.
    fn small_power(&mut self, expr: &Expr, node: &ast::ExprBinOp) {
        let Expr::NumberLiteral(number) = &*node.left else {
            return;
        };
        let small = match number.value {
            ast::Number::Float(float) => float < 1.0,
            _ => is_zero(&number.value),
        };
        if node.op != Operator::Pow || !small || self.parenthesized(node.left.range()) {
            return;
        }
        let range = node.left.range();
        let power = format!("-(1 - {})", self.text(range));
        let replacement = self.splice(expr.range(), &[(range, power)]);
        self.emit(Mutator::Number, expr.range(), replacement);
    }

    /// Walks to an operand, which keeps the operator expressions around it when it has no
    /// brackets of its own.
    fn visit_operand(&mut self, operand: &'a Expr, slot: Slot) {
        self.slots.push(slot);
        self.operators += 1;
        self.to_operand = true;
        self.visit_expr(operand);
        self.operators -= 1;
        self.slots.pop();
    }

    fn compare(&mut self, expr: &Expr, node: &ast::ExprCompare) {
        if self.operators > MAX_OPERATORS {
            self.skip_here(Mutator::Equality, expr.range(), TOO_DEEP);
            return;
        }
        let mut found = Vec::new();
        for (index, op) in node.ops.iter().enumerate() {
            let (left, right) = (&node.operands[index], &node.operands[index + 1]);
            let words: Vec<&str> = op.as_str().split(' ').collect();
            let Some(at) = self.operator_between(left.range(), right.range(), &words) else {
                continue;
            };
            let mutator = match op {
                CmpOp::Lt | CmpOp::LtE | CmpOp::Gt | CmpOp::GtE => Mutator::Boundary,
                _ => Mutator::Equality,
            };
            let bare = !self.parenthesized(right.range());
            // `not` typed over the sign in `a is -b` makes it `a is not b`.
            if bare && *op == CmpOp::Is && self.text(right.range()).starts_with(['+', '-', '~']) {
                let sign = TextRange::at(right.start(), TextSize::new(1));
                let mut edits = vec![(sign, "not ".to_string())];
                let replacement = self.splice(expr.range(), &edits);
                edits.push((TextRange::empty(sign.end()), format!("{ITSELF}(")));
                edits.push((TextRange::empty(right.end()), ")".to_string()));
                if warns_after_is(left) {
                    edits.push((TextRange::empty(left.start()), format!("{ITSELF}(")));
                    edits.push((TextRange::empty(left.end()), ")".to_string()));
                }
                let written = Some(self.splice(expr.range(), &edits));
                found.push((Mutator::Sign, ("is", "is not"), replacement, written));
            }
            for swap in comparisons_for(*op, right, bare) {
                let mut edits = vec![(at, swap.to_string())];
                let replacement = self.splice(expr.range(), &edits);
                // Python warns about `is` next to a literal, unless it cannot see it.
                if swap.starts_with("is") {
                    for operand in [left, right].into_iter().filter(|e| warns_after_is(e)) {
                        let (start, end) = (operand.start(), operand.end());
                        edits.push((TextRange::empty(start), format!("{ITSELF}(")));
                        edits.push((TextRange::empty(end), ")".to_string()));
                    }
                }
                let written = (edits.len() > 1).then(|| self.splice(expr.range(), &edits));
                let next_to_none = left.is_none_literal_expr() || right.is_none_literal_expr();
                let raises =
                    next_to_none && mutator == Mutator::Equality && swap.contains(['<', '>']);
                let becomes = if raises { RAISES } else { swap };
                found.push((mutator, (op.as_str(), becomes), replacement, written));
            }
        }
        // Among the mutants of one node, the Mutator order decides. The sort is stable,
        // so operators of the same family stay left to right.
        found.sort_by_key(|(mutator, ..)| *mutator);
        for (mutator, compared, replacement, written) in found {
            self.compared = Some(compared);
            self.emit_written(mutator, expr.range(), replacement, written);
            self.compared = None;
        }
    }

    /// `range` is that of the chain, or of the `or` around an `and` that comes first: typed
    /// over, `a and b or c` is the one chain `a or b or c`. As `(a or b) or c` it could ask
    /// `a` twice whether it is true.
    fn bool_op(&mut self, range: TextRange, node: &ast::ExprBoolOp) {
        let (word, swap) = match node.op {
            BoolOp::And => ("and", "or"),
            BoolOp::Or => ("or", "and"),
        };
        let edits: Vec<(TextRange, String)> = node
            .values
            .windows(2)
            .filter_map(|pair| self.operator_between(pair[0].range(), pair[1].range(), &[word]))
            .map(|range| (range, swap.to_string()))
            .collect();
        if edits.len() + 1 != node.values.len() {
            return;
        }
        let replacement = self.splice(range, &edits);
        self.emit(Mutator::Logic, range, replacement);
        if edits.len() > MAX_OPERATORS {
            self.skip_here(Mutator::Logic, node.range(), LONG_CHAIN);
        } else if edits.len() > 1 {
            // As typed, so in `a or b and c` the `and` goes first.
            for edit in &edits {
                let replacement = self.splice(range, std::slice::from_ref(edit));
                self.emit(Mutator::Logic, range, replacement);
            }
        }
    }

    fn string_literal(&mut self, expr: &Expr, node: &ast::ExprStringLiteral) {
        if !self.options.strings {
            return;
        }
        let text = self.text(expr.range());
        // Inside an f-string field the quote must differ from the f-string's own before
        // Python 3.12, so keep the quote the literal already uses.
        let quote = if self.f_string_depth > 0 {
            text.chars()
                .find(|c| matches!(c, '"' | '\''))
                .unwrap_or('"')
        } else {
            '"'
        };
        let replacement = if node.value.to_str().is_empty() {
            format!("{quote}chaos{quote}")
        } else {
            format!("{quote}{quote}")
        };
        self.emit(Mutator::String, expr.range(), replacement);
    }

    fn collection(&mut self, expr: &Expr) {
        let replacement = match expr {
            Expr::List(list) if list.ctx.is_load() && !list.elts.is_empty() => "[]",
            Expr::Dict(dict) if !dict.items.is_empty() => "{}",
            Expr::Set(set) if !set.elts.is_empty() => "set()",
            _ => return,
        };
        self.emit(Mutator::Collection, expr.range(), replacement.to_string());
        // One star less makes it a set of the keys, which looks the same to `in` and `for`. A
        // sign fails with a TypeError, and the code around can catch that.
        if let Expr::Dict(dict) = expr
            && let [item] = dict.items.as_slice()
            && item.key.is_none()
        {
            let value = self.splice(item.value.range(), &[]);
            let value = if self.parenthesized(item.value.range()) {
                format!("({value})")
            } else {
                value
            };
            for typed in ["*", "+", "-"] {
                let inner = format!("{{{typed}{value}}}");
                self.emit(Mutator::Collection, expr.range(), inner);
            }
        }
    }

    /// `any(..)` to `all(..)`, `min(..)` to `max(..)` and back, for the built-ins only.
    fn partner_call(&mut self, call: &ast::ExprCall) {
        let Expr::Name(name) = &*call.func else {
            return;
        };
        let Some((from, to)) = PARTNERS.iter().find(|(from, _)| *from == name.id.as_str()) else {
            return;
        };
        let arguments = &call.arguments;
        // A star or a double star can hold anything, so what the call does is not known.
        let unjudged = arguments.args.iter().any(Expr::is_starred_expr)
            || arguments.keywords.iter().any(|k| k.arg.is_none());
        let shape = if matches!(*from, "any" | "all") {
            arguments.args.len() == 1 && arguments.keywords.is_empty()
        } else {
            !arguments.args.is_empty()
        };
        if self.bound.has(from) || unjudged || !shape {
            return;
        }
        self.emit(Mutator::Logic, call.func.range(), to.to_string());
    }

    /// `break` and `continue`, each into the other.
    fn loop_jump(&mut self, stmt: &Stmt, from: &str, to: &str) {
        let range = stmt.range();
        let (start, end) = (range.start().to_usize(), range.end().to_usize());
        if self.code_before(start) || self.code_after(end) {
            self.skip_here(Mutator::Branch, range, SHARED_LINE);
            return;
        }
        // Python 3.14 warns about both, so the one this would write is one more warning in
        // what the file says on that version.
        if self.in_finally {
            self.skip_here(Mutator::Branch, range, IN_FINALLY);
            return;
        }
        self.emit_full(
            Mutator::Branch,
            range,
            from.to_string(),
            to.to_string(),
            Place::Statement {
                statement: Span { start, end },
            },
        );
    }

    /// The bodies of a loop. A `continue` in them belongs to the loop, not to a `finally`
    /// block around it, but the `else` belongs to what is around the loop.
    fn loop_bodies(&mut self, body: &'a [Stmt], orelse: &'a [Stmt]) {
        let before = std::mem::replace(&mut self.in_finally, false);
        self.visit_body(body);
        self.in_finally = before;
        self.visit_body(orelse);
    }

    /// One more and one less than `expr`, a number that can have a sign. A float so large
    /// that one more is rounded away stays the same, so that is not a change.
    fn number(&mut self, expr: &Expr, steps: Steps) {
        let range = expr.range();
        let number = self.text(range);
        let float = float_of(expr);
        // Where nothing is made, the report still counts both.
        let changes = |by: f64| float.is_none_or(|float| float + by != float);
        let steps = if self.skip.is_some() {
            BOTH
        } else {
            Steps {
                up: steps.up && changes(1.0),
                down: steps.down && changes(-1.0),
            }
        };
        if steps.up {
            self.emit(Mutator::Number, range, format!("{number} + 1"));
        }
        if steps.down {
            self.emit(Mutator::Number, range, format!("{number} - 1"));
        }
    }

    /// Notes the numbers in `test` whose value only counts as true or false, with the
    /// changes that can turn them. One more turns a 0 true, and one less would do the same,
    /// so it is not made. One less turns a 1 false. Any other number stays true. `made` says
    /// for which of the two `condition` already makes what the whole test then always is.
    /// The operands of `and` and `or` count only as true or false here, since the whole
    /// is only tested; elsewhere their value is used.
    fn truth_only(&mut self, test: &Expr, made: Constants) {
        match test {
            Expr::BoolOp(node) => {
                // One false operand makes an `and` false, one true operand an `or` true. A
                // constant also leaves out what runs before that operand, such as the
                // `__bool__` of a name.
                let mut nothing_ran = true;
                for value in &node.values {
                    let made = Constants {
                        always_true: made.always_true && node.op == BoolOp::Or && nothing_ran,
                        always_false: made.always_false && node.op == BoolOp::And && nothing_ran,
                    };
                    self.truth_only(value, made);
                    nothing_ran &= value.is_literal_expr();
                }
            }
            Expr::UnaryOp(node) if node.op == UnaryOp::Not => {
                let made = Constants {
                    always_true: made.always_false,
                    always_false: made.always_true,
                };
                self.truth_only(&node.operand, made);
            }
            Expr::UnaryOp(node)
                if matches!(node.op, UnaryOp::USub | UnaryOp::UAdd)
                    && matches!(&*node.operand, Expr::NumberLiteral(_)) =>
            {
                self.truth_only(&node.operand, made);
            }
            Expr::NumberLiteral(number) => {
                let steps = Steps {
                    up: is_zero(&number.value) && !made.always_true,
                    down: is_one(&number.value) && !made.always_false,
                };
                // The whole test comes first and knows more than a `not` inside it.
                if let Entry::Vacant(entry) = self.truth_only.entry(test.range()) {
                    entry.insert(steps);
                    if !made.always_false && !steps.down {
                        self.never_false.insert(test.range());
                    }
                }
            }
            _ => {}
        }
    }

    /// Leaves a decorator out by putting a function in its place that changes nothing. Every
    /// decorator, also one that all seems to depend on: without `@property` a truth test still
    /// passes, and without `@staticmethod` a call on the class does. Where the file no longer
    /// loads without it, the first test tells.
    fn decorator(&mut self, decorator: &ast::Decorator) {
        self.emit(
            Mutator::Decorator,
            decorator.expression.range(),
            "lambda f: f".to_string(),
        );
    }

    /// Takes the type of an `except` away, or in a tuple one type at a time, so that the
    /// handler no longer runs for it. A bare `except:` has none.
    fn caught(&mut self, caught: &Expr) {
        let Expr::Tuple(tuple) = caught else {
            self.emit(Mutator::Exception, caught.range(), NEVER_RAISED.to_string());
            return;
        };
        for (index, left_out) in tuple.elts.iter().enumerate() {
            let others = || {
                let others = tuple.elts.iter().enumerate();
                others.filter(|(at, _)| *at != index).map(|(_, kept)| kept)
            };
            if others().any(|other| self.also_catches(other, left_out)) {
                continue;
            }
            let rest: Vec<(String, bool)> = others()
                .map(|kept| (self.splice(kept.range(), &[]), kept.is_starred_expr()))
                .collect();
            let replacement = match rest.as_slice() {
                [] => NEVER_RAISED.to_string(),
                [(one, false)] => one.clone(),
                [(one, true)] => format!("({one},)"),
                more => {
                    let more: Vec<&str> = more.iter().map(|(text, _)| text.as_str()).collect();
                    format!("({})", more.join(", "))
                }
            };
            self.emit(Mutator::Exception, caught.range(), replacement);
        }
        // cosmic-ray takes a tuple in brackets of its own for one type.
        if self.parenthesized(caught.range()) {
            self.emit(Mutator::Exception, caught.range(), NEVER_RAISED.to_string());
        }
    }

    fn parameter_default(&mut self, default: &'a Expr) {
        if self.options.number_defaults && is_signed_number(default) {
            self.default_value = true;
            if let Expr::UnaryOp(node) = default {
                self.sign(default, node);
            }
            // A float keeps its minus in front of the change: `-(1.0 - 1)` is -0.0.
            match default {
                Expr::UnaryOp(node) if float_of(default).is_some() => {
                    self.number(&node.operand, BOTH);
                }
                _ => self.number(default, BOTH),
            }
            self.default_value = false;
            return;
        }
        self.visit_expr(default);
    }

    fn expression(&mut self, expr: &'a Expr) {
        match expr {
            Expr::Call(call) => {
                self.partner_call(call);
                self.visit_expr(&call.func);
                let quiet: &[Mutator] = if is_call_on_dunder_all(call) {
                    &NAMES_ONLY
                } else if is_ignored_call(call) {
                    &NO_TEXT
                } else {
                    &[]
                };
                self.without(quiet, |this| this.visit_arguments(&call.arguments));
            }
            Expr::BoolOp(node) => {
                let range = self.with_or.take().unwrap_or(expr.range());
                self.bool_op(range, node);
                let last = node.values.len() - 1;
                for (index, value) in node.values.iter().enumerate() {
                    let and = value.is_bool_op_expr() && !self.parenthesized(value.range());
                    self.with_or = (and && index < last).then_some(expr.range());
                    self.visit_expr(value);
                }
            }
            Expr::BinOp(node) => {
                self.bin_op(expr, node);
                self.small_power(expr, node);
                let slot = |least| Slot {
                    range: expr.range(),
                    least,
                };
                self.visit_operand(&node.left, slot(least_left(node.op)));
                self.visit_operand(&node.right, slot(least_right(node.op)));
            }
            Expr::UnaryOp(node) => {
                if node.op == UnaryOp::Not {
                    self.truth_only(&node.operand, Constants::default());
                    let replacement = self.splice(node.operand.range(), &[]);
                    self.emit(Mutator::Logic, expr.range(), replacement);
                }
                if node.op == UnaryOp::Not {
                    visitor::walk_expr(self, expr);
                } else {
                    self.sign(expr, node);
                    let slot = Slot {
                        range: expr.range(),
                        least: SIGN_BINDS,
                    };
                    self.visit_operand(&node.operand, slot);
                }
            }
            Expr::Compare(node) => {
                self.compare(expr, node);
                for operand in &node.operands {
                    let slot = Slot {
                        range: expr.range(),
                        least: binds(Operator::BitOr),
                    };
                    self.visit_operand(operand, slot);
                }
            }
            Expr::If(node) => {
                self.condition(&node.test, false);
                visitor::walk_expr(self, expr);
            }
            Expr::BooleanLiteral(node) => {
                let replacement = if node.value { "False" } else { "True" };
                self.emit(Mutator::Boolean, expr.range(), replacement.to_string());
            }
            Expr::NumberLiteral(_) => {
                let steps = self.truth_only.get(&expr.range()).copied();
                self.number(expr, steps.unwrap_or(BOTH));
            }
            Expr::StringLiteral(node) => self.string_literal(expr, node),
            Expr::List(_) | Expr::Dict(_) | Expr::Set(_) | Expr::Tuple(_) => {
                self.collection(expr);
                visitor::walk_expr(self, expr);
            }
            // `Literal[1, 2]` is a type, also outside an annotation.
            Expr::Subscript(node) if self.is_literal_type(&node.value) => {}
            _ => visitor::walk_expr(self, expr),
        }
    }
}

impl<'a> Visitor<'a> for Finder<'a> {
    fn visit_stmt(&mut self, stmt: &'a Stmt) {
        match stmt {
            Stmt::FunctionDef(function) => {
                for decorator in &function.decorator_list {
                    self.decorator(decorator);
                    self.visit_decorator(decorator);
                }
                self.visit_parameters(&function.parameters);
                self.scope.push(function.name.id.to_string());
                self.function_body(&function.body);
                let before = std::mem::replace(&mut self.in_finally, false);
                self.visit_body(&function.body);
                self.in_finally = before;
                self.scope.pop();
            }
            Stmt::ClassDef(class) => {
                for decorator in &class.decorator_list {
                    self.decorator(decorator);
                    self.visit_decorator(decorator);
                }
                if let Some(arguments) = &class.arguments {
                    self.visit_arguments(arguments);
                }
                self.scope.push(class.name.id.to_string());
                let before = std::mem::replace(&mut self.in_finally, false);
                self.visit_body(&class.body);
                self.in_finally = before;
                self.scope.pop();
            }
            Stmt::If(node) => {
                if is_type_checking(&node.test) {
                    let negated = format!("not {}", self.splice(node.test.range(), &[]));
                    self.emit(Mutator::Condition, node.test.range(), negated);
                    // Only the else branches are code that runs.
                    for clause in &node.elif_else_clauses {
                        self.visit_elif_else_clause(clause);
                    }
                    return;
                }
                self.condition(&node.test, false);
                visitor::walk_stmt(self, stmt);
            }
            Stmt::While(node) => {
                self.condition(&node.test, true);
                self.visit_expr(&node.test);
                self.loop_bodies(&node.body, &node.orelse);
            }
            Stmt::For(node) => {
                // An empty tuple in an `async for` already fails, and `[]` makes it fail with
                // the name of the other type in its message.
                let in_other_way =
                    node.is_async && matches!(&*node.iter, Expr::Tuple(t) if t.elts.is_empty());
                if !is_empty_sequence(&node.iter) || in_other_way {
                    let range = node.iter.range();
                    if node.is_async && !in_other_way {
                        let (shown, written) = (NO_ITEMS_SHOWN, NO_ITEMS);
                        let (shown, written) = (shown.to_string(), Some(written.to_string()));
                        self.emit_written(Mutator::Loop, range, shown, written);
                    }
                    // In an `async for` this fails with a TypeError, and the code around can
                    // catch that.
                    self.compared = node.is_async.then_some(("async for", RAISES));
                    self.emit(Mutator::Loop, range, "[]".to_string());
                    self.compared = None;
                }
                self.visit_expr(&node.target);
                self.visit_expr(&node.iter);
                self.loop_bodies(&node.body, &node.orelse);
            }
            Stmt::Try(node) => {
                self.visit_body(&node.body);
                for handler in &node.handlers {
                    self.visit_except_handler(handler);
                }
                self.visit_body(&node.orelse);
                let before = std::mem::replace(&mut self.in_finally, true);
                self.visit_body(&node.finalbody);
                self.in_finally = before;
            }
            Stmt::Continue(_) => self.loop_jump(stmt, "continue", "break"),
            Stmt::Break(_) => self.loop_jump(stmt, "break", "continue"),
            Stmt::Return(node) => {
                if let Some(value) = &node.value {
                    self.return_value(value);
                    self.visit_expr(value);
                }
            }
            Stmt::Assign(node) if node.targets.iter().any(is_dunder_all) => {
                self.without(&NAMES_ONLY, |this| this.visit_expr(&node.value));
            }
            Stmt::AnnAssign(node) if is_dunder_all(&node.target) => {
                if let Some(value) = &node.value {
                    self.without(&NAMES_ONLY, |this| this.visit_expr(value));
                }
            }
            // A type alias in the older spelling: its value is a type, like an annotation.
            Stmt::AnnAssign(node) if is_type_alias(&node.annotation) => {}
            Stmt::AugAssign(node) => {
                if is_dunder_all(&node.target) {
                    self.without(&NAMES_ONLY, |this| this.visit_expr(&node.value));
                    return;
                }
                self.aug_assign(node);
                visitor::walk_stmt(self, stmt);
            }
            Stmt::Assert(node) => {
                self.condition(&node.test, false);
                visitor::walk_stmt(self, stmt);
            }
            Stmt::TypeAlias(_) => {}
            Stmt::Expr(node) => {
                // A number by itself is thrown away, so changing it changes nothing, except for a
                // sign that a float does not have.
                if is_string_statement(stmt) || is_signed_number(&node.value) {
                    if let Expr::UnaryOp(signed) = &*node.value {
                        let no_matter = Constants {
                            always_true: true,
                            always_false: true,
                        };
                        self.truth_only(&node.value, no_matter);
                        self.sign(&node.value, signed);
                    }
                    return;
                }
                let call = match &*node.value {
                    Expr::Call(call) => Some(call),
                    Expr::Await(awaited) => match &*awaited.value {
                        Expr::Call(call) => Some(call),
                        _ => None,
                    },
                    _ => None,
                };
                if call.is_some_and(|call| !is_ignored_call(call)) {
                    self.emit(Mutator::Call, node.value.range(), "None".to_string());
                }
                visitor::walk_stmt(self, stmt);
            }
            _ => visitor::walk_stmt(self, stmt),
        }
    }

    fn visit_expr(&mut self, expr: &'a Expr) {
        let operand = std::mem::take(&mut self.to_operand) && !self.parenthesized(expr.range());
        if operand {
            self.expression(expr);
        } else {
            let around = std::mem::take(&mut self.slots);
            self.expression(expr);
            self.slots = around;
        }
    }

    fn visit_parameters(&mut self, parameters: &'a ast::Parameters) {
        let with_defaults = parameters
            .posonlyargs
            .iter()
            .chain(&parameters.args)
            .chain(&parameters.kwonlyargs);
        for parameter in with_defaults {
            self.visit_parameter(&parameter.parameter);
            if let Some(default) = &parameter.default {
                self.parameter_default(default);
            }
        }
        for parameter in parameters.vararg.iter().chain(&parameters.kwarg) {
            self.visit_parameter(parameter);
        }
    }

    fn visit_except_handler(&mut self, handler: &'a ast::ExceptHandler) {
        let ast::ExceptHandler::ExceptHandler(node) = handler;
        if let Some(caught) = &node.type_ {
            self.caught(caught);
        }
        visitor::walk_except_handler(self, handler);
    }

    fn visit_comprehension(&mut self, comprehension: &'a ast::Comprehension) {
        for test in &comprehension.ifs {
            self.condition(test, false);
        }
        visitor::walk_comprehension(self, comprehension);
    }

    fn visit_elif_else_clause(&mut self, clause: &'a ast::ElifElseClause) {
        if let Some(test) = &clause.test {
            self.condition(test, false);
        }
        visitor::walk_elif_else_clause(self, clause);
    }

    fn visit_match_case(&mut self, case: &'a ast::MatchCase) {
        let after_header = case
            .guard
            .as_ref()
            .map_or(case.pattern.end(), |guard| guard.end());
        let colon = self
            .tokens
            .after(after_header)
            .iter()
            .find(|t| t.kind() == TokenKind::Colon)
            .map_or(after_header.to_usize(), |t| t.start().to_usize());
        let guard = case.guard.as_ref().map(|guard| Span {
            start: guard.start().to_usize(),
            end: guard.end().to_usize(),
        });
        self.emit_full(
            Mutator::Branch,
            case.pattern.range(),
            normalise(self.text(case.pattern.range())),
            "never matches".to_string(),
            Place::MatchCase { guard, colon },
        );
        self.while_skipping(IN_PATTERN, |this| this.visit_pattern(&case.pattern));
        if let Some(guard) = &case.guard {
            self.truth_only(guard, Constants::default());
            // That it is never true is what "never matches" does.
            // That does not bind what the pattern binds, so a `not` is made where no number
            // becomes the other one of 0 and 1.
            let first = self.first_operand(guard);
            let turns = matches!(first, Expr::NumberLiteral(number)
                if is_zero(&number.value) || is_one(&number.value));
            self.turned_around(guard, is_constant(first) && !turns);
            self.visit_expr(guard);
        }
        self.visit_body(&case.body);
    }

    fn visit_interpolated_string_element(&mut self, element: &'a InterpolatedStringElement) {
        let InterpolatedStringElement::Interpolation(field) = element else {
            return;
        };
        self.f_string_depth += 1;
        if field.debug_text.is_some() {
            self.while_skipping(DEBUG_FIELD, |this| {
                visitor::walk_interpolated_string_element(this, element)
            });
        } else {
            visitor::walk_interpolated_string_element(self, element);
        }
        self.f_string_depth -= 1;
    }

    // Types are not code that runs, so they are never mutated.
    fn visit_annotation(&mut self, _annotation: &'a Expr) {}
    fn visit_type_params(&mut self, _type_params: &'a ast::TypeParams) {}
}

/// A name such as `Literal`, also as an attribute such as `typing.Literal`.
fn is_named(expr: &Expr, wanted: &str) -> bool {
    match expr {
        Expr::Name(name) => name.id.as_str() == wanted,
        Expr::Attribute(attribute) => attribute.attr.as_str() == wanted,
        _ => false,
    }
}

/// A constant that is no `True` or `False`.
fn is_constant(expr: &Expr) -> bool {
    expr.is_literal_expr() && !expr.is_boolean_literal_expr()
}

fn is_type_alias(annotation: &Expr) -> bool {
    is_named(annotation, "TypeAlias")
}

/// What takes the place of `op`, the changes that tell most first. An ordered comparison has
/// a limit and a side. Tests can use the limit itself and never go past it, so the second
/// change gives up the side: `>=` to `==`. Tests of `==` can use other values on one side
/// only, so each side is let in too.
///
/// Only a `bare` operand on the right, without brackets, leaves some out. cosmic-ray makes them
/// all next to one in brackets.
fn comparisons_for(op: CmpOp, right: &Expr, bare: bool) -> Vec<&'static str> {
    let all = match op {
        CmpOp::Lt => ["<=", "!=", "==", ">", ">=", "is", "is not"],
        CmpOp::LtE => ["<", "==", "!=", ">", ">=", "is", "is not"],
        CmpOp::Gt => [">=", "!=", "==", "<", "<=", "is", "is not"],
        CmpOp::GtE => [">", "==", "!=", "<", "<=", "is", "is not"],
        CmpOp::Eq => ["!=", ">=", "<=", ">", "<", "is", "is not"],
        CmpOp::NotEq => ["==", "<", ">", "<=", ">=", "is not", "is"],
        CmpOp::Is => ["is not", "==", "!=", "<", "<=", ">", ">="],
        CmpOp::IsNot => ["is", "!=", "==", "<", "<=", ">", ">="],
        CmpOp::In => return vec!["not in"],
        CmpOp::NotIn => return vec!["in"],
    };
    if bare && right.is_none_literal_expr() {
        // `a == None` in the place of `a is None` only differs for a class with an `==` of its
        // own, so nearly no test can tell. Both opposites are made, and one order, which mostly
        // raises a TypeError that the code around can catch.
        return match op {
            CmpOp::Eq => vec!["!=", "is not", "<"],
            CmpOp::NotEq => vec!["==", "is", "<"],
            CmpOp::Is => vec!["is not", "!=", "<"],
            CmpOp::IsNot => vec!["is", "==", "<"],
            _ => all[..3].to_vec(),
        };
    }
    // Whether two equal numbers are one object is up to Python, not to the program.
    // With an `is` that was there already, `is not` is as good.
    let by_chance =
        bare && right.is_number_literal_expr() && !matches!(op, CmpOp::Is | CmpOp::IsNot);
    (all.into_iter())
        .filter(|swap| !(by_chance && swap.starts_with("is")))
        .collect()
}

fn span_of(range: TextRange) -> Span {
    Span {
        start: range.start().to_usize(),
        end: range.end().to_usize(),
    }
}

/// Adds `text`, after a space when Python would read the two sides as one word. A quote
/// behind a word can make that word the prefix of a string, and `1.is` reads as a number.
fn push_apart(out: &mut String, text: &str) {
    let word = |c: char| c.is_alphanumeric() || c == '_' || !c.is_ascii();
    let runs_on = out.ends_with(|c| word(c) || c == '.');
    if runs_on && text.starts_with(|c| word(c) || matches!(c, '"' | '\'')) {
        out.push(' ');
    }
    out.push_str(text);
}

/// Whether Python can work out this operand of `is` while it compiles, and then warns about
/// it. Anything but the shapes that cannot be a constant counts.
fn warns_after_is(expr: &Expr) -> bool {
    match expr {
        Expr::Subscript(node) => warns_after_is(&node.value),
        Expr::NoneLiteral(_)
        | Expr::BooleanLiteral(_)
        | Expr::EllipsisLiteral(_)
        | Expr::Name(_)
        | Expr::Attribute(_)
        | Expr::Call(_)
        | Expr::List(_)
        | Expr::Dict(_)
        | Expr::Set(_)
        // Without brackets of its own a `yield` cannot be an argument.
        | Expr::Yield(_)
        | Expr::YieldFrom(_) => false,
        _ => true,
    }
}

/// The value of a float as it is written, with its sign.
fn float_of(expr: &Expr) -> Option<f64> {
    match expr {
        Expr::NumberLiteral(number) => match number.value {
            ast::Number::Float(float) => Some(float),
            _ => None,
        },
        Expr::UnaryOp(node) if node.op == UnaryOp::USub => float_of(&node.operand).map(|f| -f),
        Expr::UnaryOp(node) if node.op == UnaryOp::UAdd => float_of(&node.operand),
        _ => None,
    }
}

fn is_zero(number: &ast::Number) -> bool {
    match number {
        ast::Number::Int(int) => *int == ast::Int::ZERO,
        ast::Number::Float(float) => *float == 0.0,
        ast::Number::Complex { real, imag } => *real == 0.0 && *imag == 0.0,
    }
}

fn is_one(number: &ast::Number) -> bool {
    match number {
        ast::Number::Int(int) => *int == ast::Int::ONE,
        ast::Number::Float(float) => *float == 1.0,
        // Written as `1j`, so never the number 1.
        ast::Number::Complex { .. } => false,
    }
}

/// `[]` or `()`, over which a loop already runs zero times.
fn is_empty_sequence(expr: &Expr) -> bool {
    match expr {
        Expr::List(list) => list.elts.is_empty(),
        Expr::Tuple(tuple) => tuple.elts.is_empty(),
        _ => false,
    }
}

/// A number, with a sign or without.
fn is_signed_number(expr: &Expr) -> bool {
    match expr {
        Expr::NumberLiteral(_) => true,
        Expr::UnaryOp(node) => {
            matches!(node.op, UnaryOp::USub | UnaryOp::UAdd)
                && matches!(&*node.operand, Expr::NumberLiteral(_))
        }
        _ => false,
    }
}

/// The names that a file binds, which no longer mean the built-in of that name.
#[derive(Default)]
struct Bindings {
    names: HashSet<String>,
    /// `from x import *` can bind any name.
    star_import: bool,
}

impl Bindings {
    fn of(suite: &[Stmt]) -> Self {
        let mut bindings = Bindings::default();
        bindings.visit_body(suite);
        bindings
    }

    /// Whether `name` can be another one than the built-in or the one of `typing`.
    fn has(&self, name: &str) -> bool {
        self.star_import || self.names.contains(name)
    }

    fn bind(&mut self, name: &str) {
        self.names.insert(name.to_string());
    }
}

impl<'a> Visitor<'a> for Bindings {
    fn visit_stmt(&mut self, stmt: &'a Stmt) {
        match stmt {
            Stmt::FunctionDef(node) => self.bind(node.name.as_str()),
            Stmt::ClassDef(node) => self.bind(node.name.as_str()),
            Stmt::Import(node) => {
                for alias in &node.names {
                    match &alias.asname {
                        Some(name) => self.bind(name.as_str()),
                        // `import a.b` binds `a`.
                        None => self.bind(alias.name.split('.').next().unwrap_or_default()),
                    }
                }
            }
            // These bind what their names say.
            Stmt::ImportFrom(node)
                if (node.module.as_ref())
                    .is_some_and(|m| matches!(m.as_str(), "typing" | "typing_extensions")) => {}
            Stmt::ImportFrom(node) => {
                for alias in &node.names {
                    if alias.name.as_str() == "*" {
                        self.star_import = true;
                    } else {
                        let bound = alias.asname.as_ref().unwrap_or(&alias.name);
                        self.bind(bound.as_str());
                    }
                }
            }
            Stmt::Global(node) => node.names.iter().for_each(|n| self.bind(n.as_str())),
            Stmt::Nonlocal(node) => node.names.iter().for_each(|n| self.bind(n.as_str())),
            _ => {}
        }
        visitor::walk_stmt(self, stmt);
    }

    fn visit_expr(&mut self, expr: &'a Expr) {
        if let Expr::Name(name) = expr
            && !name.ctx.is_load()
        {
            self.bind(name.id.as_str());
        }
        visitor::walk_expr(self, expr);
    }

    fn visit_parameter(&mut self, parameter: &'a ast::Parameter) {
        self.bind(parameter.name.as_str());
        visitor::walk_parameter(self, parameter);
    }

    fn visit_except_handler(&mut self, handler: &'a ast::ExceptHandler) {
        let ast::ExceptHandler::ExceptHandler(handler_node) = handler;
        if let Some(name) = &handler_node.name {
            self.bind(name.as_str());
        }
        visitor::walk_except_handler(self, handler);
    }

    fn visit_pattern(&mut self, pattern: &'a ast::Pattern) {
        let name = match pattern {
            ast::Pattern::MatchAs(node) => node.name.as_ref(),
            ast::Pattern::MatchStar(node) => node.name.as_ref(),
            ast::Pattern::MatchMapping(node) => node.rest.as_ref(),
            _ => None,
        };
        if let Some(name) = name {
            self.bind(name.as_str());
        }
        visitor::walk_pattern(self, pattern);
    }

    fn visit_type_param(&mut self, type_param: &'a ast::TypeParam) {
        let name = match type_param {
            ast::TypeParam::TypeVar(node) => &node.name,
            ast::TypeParam::TypeVarTuple(node) => &node.name,
            ast::TypeParam::ParamSpec(node) => &node.name,
        };
        self.bind(name.as_str());
        visitor::walk_type_param(self, type_param);
    }
}

/// Runs of whitespace as one space.
fn normalise(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn is_string_like(expr: &Expr) -> bool {
    matches!(
        expr,
        Expr::StringLiteral(_) | Expr::FString(_) | Expr::TString(_) | Expr::BytesLiteral(_)
    )
}

/// The one change of an operator that Chaos makes with and without other operands.
fn nearest(op: Operator) -> Operator {
    match op {
        Operator::Add => Operator::Sub,
        Operator::Sub => Operator::Add,
        Operator::Mult => Operator::Div,
        Operator::LShift => Operator::RShift,
        Operator::RShift => Operator::LShift,
        Operator::BitAnd | Operator::BitXor => Operator::BitOr,
        Operator::BitOr => Operator::BitAnd,
        _ => Operator::Mult,
    }
}

pub(super) fn is_string_statement(stmt: &Stmt) -> bool {
    matches!(stmt, Stmt::Expr(node) if matches!(&*node.value, Expr::StringLiteral(_)))
}

fn is_dunder_all(expr: &Expr) -> bool {
    matches!(expr, Expr::Name(name) if name.id.as_str() == "__all__")
}

/// `__all__.append(..)` and the like.
fn is_call_on_dunder_all(call: &ast::ExprCall) -> bool {
    matches!(&*call.func, Expr::Attribute(attribute) if is_dunder_all(&attribute.value))
}

fn is_type_checking(test: &Expr) -> bool {
    match test {
        Expr::Name(name) => name.id.as_str() == "TYPE_CHECKING",
        Expr::Attribute(attribute) => attribute.attr.as_str() == "TYPE_CHECKING",
        _ => false,
    }
}

/// A body with nothing worth removing: only `pass`, `...`, one `return` or
/// `raise NotImplementedError`.
fn is_trivial_body(body: &[Stmt]) -> bool {
    let [only] = body else {
        return false;
    };
    match only {
        Stmt::Pass(_) | Stmt::Return(_) => true,
        Stmt::Expr(node) => matches!(&*node.value, Expr::EllipsisLiteral(_)),
        Stmt::Raise(node) => node.exc.as_deref().is_some_and(|exc| {
            let raised = match exc {
                Expr::Call(call) => &*call.func,
                other => other,
            };
            matches!(raised, Expr::Name(name) if name.id.as_str() == "NotImplementedError")
        }),
        _ => false,
    }
}

/// `print`, `warnings.warn`, calls on a logger and calls on `__all__`, which are never left
/// out. A logger is the direct receiver only: `self.logger.info` is one,
/// `self.logger.child.info` is not.
fn is_ignored_call(call: &ast::ExprCall) -> bool {
    match &*call.func {
        Expr::Name(name) => name.id.as_str() == "print",
        Expr::Attribute(attribute) => {
            if attribute.attr.as_str() == "warn"
                && matches!(&*attribute.value, Expr::Name(n) if n.id.as_str() == "warnings")
            {
                return true;
            }
            if is_call_on_dunder_all(call) {
                return true;
            }
            let receiver = match &*attribute.value {
                Expr::Name(name) => name.id.as_str(),
                Expr::Attribute(inner) => inner.attr.as_str(),
                _ => return false,
            };
            let receiver = receiver.to_lowercase();
            matches!(receiver.as_str(), "logging" | "log" | "logger")
                || receiver.ends_with("_log")
                || receiver.ends_with("_logger")
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mutant::{Place, Span};
    use Mutator::String as Text;
    use Mutator::{
        Arithmetic, Assignment, Block, Boolean, Boundary, Branch, Call, Collection, Condition,
        Decorator, Equality, Exception, Logic, Loop, Number, Return, Sign,
    };
    use ruff_python_ast::Expr;

    #[test]
    fn no_room_for_a_thread_is_not_a_syntax_error() {
        // A stack of 2^50 bytes cannot be made.
        let error = find_on_stack(1 << 50, "a = 1 + 1\n", &FindOptions::default()).unwrap_err();
        assert_eq!(error, FindError::NoStack(NoStack));
        assert!(!error.to_string().contains("syntax"), "{error}");
    }

    /// The line of the syntax error in `src`.
    fn error_line(src: &str) -> u32 {
        match find(src) {
            Err(FindError::Syntax(error)) => error.line,
            other => panic!("{other:?}"),
        }
    }

    fn find(src: &str) -> Result<Found, FindError> {
        find_mutants(src, &FindOptions::default())
    }
    fn all(src: &str) -> Vec<Mutant> {
        find(src).unwrap().mutants
    }
    fn with_strings(src: &str) -> Vec<Mutant> {
        let options = FindOptions {
            strings: true,
            ..FindOptions::default()
        };
        find_mutants(src, &options).unwrap().mutants
    }
    fn in_lines(src: &str, lines: RangeInclusive<u32>) -> Vec<Mutant> {
        let options = FindOptions {
            lines: Some(lines),
            ..FindOptions::default()
        };
        find_mutants(src, &options).unwrap().mutants
    }
    fn of(src: &str, mutator: Mutator) -> Vec<Mutant> {
        all(src)
            .into_iter()
            .filter(|m| m.mutator == mutator)
            .collect()
    }
    fn none(src: &str, mutator: Mutator) -> bool {
        of(src, mutator).is_empty()
    }
    fn replacements(src: &str, mutator: Mutator) -> Vec<String> {
        of(src, mutator)
            .into_iter()
            .map(|m| m.replacement)
            .collect()
    }
    fn pairs(src: &str, mutator: Mutator) -> Vec<(String, String)> {
        of(src, mutator)
            .into_iter()
            .map(|m| (m.original, m.replacement))
            .collect()
    }
    fn pair(original: &str, replacement: &str) -> (String, String) {
        (original.to_string(), replacement.to_string())
    }
    fn found(src: &str) -> Vec<(u32, Mutator, String, String)> {
        all(src)
            .into_iter()
            .map(|m| (m.line, m.mutator, m.original, m.replacement))
            .collect()
    }
    fn rows(expected: &[(u32, Mutator, &str, &str)]) -> Vec<(u32, Mutator, String, String)> {
        expected
            .iter()
            .map(|(l, m, o, r)| (*l, *m, o.to_string(), r.to_string()))
            .collect()
    }
    fn kinds_on_line(src: &str, line: u32) -> Vec<Mutator> {
        all(src)
            .into_iter()
            .filter(|m| m.line == line)
            .map(|m| m.mutator)
            .collect()
    }
    fn skipped(src: &str) -> Vec<(u32, Mutator)> {
        find(src)
            .unwrap()
            .skipped
            .into_iter()
            .map(|s| (s.line, s.mutator))
            .collect()
    }
    fn function_of(src: &str, mutator: Mutator) -> String {
        of(src, mutator).remove(0).function
    }

    // The tests from the brief.

    #[test]
    fn arithmetic_and_return() {
        assert_eq!(
            found("def f(a, b):\n    x = 1\n    return a + b\n"),
            rows(
                &[
                    (2, Block, "x = 1 ...", "return None"),
                    (2, Number, "1", "1 + 1"),
                    (2, Number, "1", "1 - 1"),
                    (3, Return, "a + b", "None"),
                ]
                .into_iter()
                .chain(BINARY[1..].iter().map(|op| (
                    3,
                    Arithmetic,
                    "a + b",
                    ["a ", op.as_str(), " b"].concat().leak() as &str
                )))
                .collect::<Vec<_>>()
            )
        );
    }
    #[test]
    fn comparison_in_if() {
        // condition true, false and turned around, boundary to the five others, number twice
        assert_eq!(
            kinds_on_line("if a < 3:\n    b()\n", 1),
            [&[Condition; 3][..], &[Boundary; 5], &[Number; 2]].concat()
        );
    }
    #[test]
    fn the_test_of_a_while_is_never_always_true() {
        assert_eq!(
            replacements("while a:\n    b()\n", Condition),
            ["False", "not a"]
        );
    }
    #[test]
    fn string_concat_is_changed_like_any_other_plus() {
        assert_eq!(
            replacements("x = 'a' + b\n", Arithmetic),
            others("'a'", "+", "b")
        );
    }
    #[test]
    fn logger_calls_are_left_alone() {
        assert!(none(
            "self.logger.info('x')\naudit_log.warning('y')\nprint(1)\n",
            Call
        ));
    }
    #[test]
    fn annotations_are_left_alone() {
        assert!(all("def f(a: list[int] = None) -> dict[str, int]: ...\n").is_empty());
    }
    #[test]
    fn strings_need_the_option() {
        assert!(none("x = 'a'\n", Text));
        assert_eq!(with_strings("x = 'a'\n").len(), 1);
    }
    #[test]
    fn debug_fields_are_skipped() {
        assert_eq!(skipped("f'{a + b=}'\n"), [(1, Arithmetic); 11]);
    }
    #[test]
    fn one_line_body_is_skipped() {
        assert_eq!(skipped("def f(x): g(x); h(x)\n"), [(1, Block)]);
    }
    #[test]
    fn lines_filter() {
        let got = in_lines("a = b + c\nd = e + f\n", 2..=2);
        assert_eq!(got.len(), 11);
        assert!(got.iter().all(|m| m.line == 2));
    }
    #[test]
    fn nested_function_names() {
        let src = "class A:\n    def f(self):\n        return b + c\n";
        assert_eq!(function_of(src, Arithmetic), "A.f");
    }
    #[test]
    fn syntax_error_names_the_line() {
        assert_eq!(error_line("a = 1\nb = = 2\n"), 2);
    }

    // Arithmetic and assignment.

    #[test]
    fn every_operator_becomes_each_of_the_others() {
        let all = [
            "+", "-", "*", "/", "//", "%", "**", ">>", "<<", "|", "&", "^",
        ];
        for op in all {
            let others: Vec<_> = (all.iter().filter(|other| **other != op))
                .map(|other| pair(&format!("a {op} b"), &format!("a {other} b")))
                .collect();
            let src = format!("x = a {op} b\n");
            assert_eq!(pairs(&src, Arithmetic), others, "for {op}");
        }
    }
    /// The changes of the one operator between `a` and `b`, in the order they are made.
    fn others(a: &str, op: &str, b: &str) -> Vec<String> {
        BINARY
            .iter()
            .map(|other| other.as_str())
            .filter(|other| *other != op)
            .map(|other| format!("{a} {other} {b}"))
            .collect()
    }
    /// Whether these changes are among the ones made.
    fn has(src: &str, mutator: Mutator, expected: &[(&str, &str)]) {
        let made = pairs(src, mutator);
        for (original, replacement) in expected {
            assert!(
                made.contains(&pair(original, replacement)),
                "no {original} -> {replacement} in {made:?}"
            );
        }
    }
    #[test]
    fn an_operator_typed_over_another_takes_the_operands_that_python_gives_it() {
        // Looser than the operator around it, so the whole expression is what changes.
        let src = "x = a + b * c\n";
        has(
            src,
            Arithmetic,
            &[
                ("a + b * c", "a + b - c"),
                ("a + b * c", "a + b << c"),
                ("b * c", "b / c"),
                ("b * c", "b ** c"),
                ("a + b * c", "a ** b * c"),
            ],
        );
        // Through every operator up to the one that is loose enough, and never out of brackets.
        has(
            "x = a | b + c * -d ** e\n",
            Arithmetic,
            &[
                ("b + c * -d ** e", "b + c * -d - e"),
                ("a | b + c * -d ** e", "a | b + c * -d | e"),
                ("b + c * -d ** e", "b + c * -d >> e"),
            ],
        );
        has(
            "x = a * (b * c)\n",
            Arithmetic,
            &[("b * c", "b - c"), ("a * (b * c)", "a - (b * c)")],
        );
        has(
            "x = a * f(b * c)\n",
            Arithmetic,
            &[("b * c", "b - c"), ("a * f(b * c)", "a - f(b * c)")],
        );
        // `**` groups to the right, and what stands before it needs brackets soonest.
        has(
            "x = a ** b ** c\n",
            Arithmetic,
            &[
                ("a ** b ** c", "a * b ** c"),
                ("a ** b ** c", "a ** b * c"),
                ("b ** c", "(b * c)"),
            ],
        );
        has("x = -a * b\n", Arithmetic, &[("-a * b", "-a ** b")]);
    }
    #[test]
    fn the_nearest_operator_also_keeps_its_operands() {
        assert_eq!(nearest(Operator::BitOr), Operator::BitAnd);
        has(
            "x = a | b | c\n",
            Arithmetic,
            &[("a | b | c", "a | b & c"), ("a | b | c", "(a | b) & c")],
        );
        // Also where it means the same for numbers, as a class decides that itself.
        let both = [("a * b ** c", "a * b * c"), ("b ** c", "(b * c)")];
        has("x = a * b ** c\n", Arithmetic, &both);
        let both = [("-a ** b", "-a * b"), ("a ** b", "(a * b)")];
        has("x = -a ** b\n", Arithmetic, &both);
        let both = [("a | b & c", "a & (b & c)"), ("b & c", "(b | c)")];
        has("x = a | b & c\n", Arithmetic, &both);
    }
    #[test]
    fn a_union_of_types_is_not_a_calculation() {
        for union in [
            "int | str",
            "int | None",
            "None | str",
            "int | list[str] | None",
            "dict[str, int] | bool",
        ] {
            let src = format!("x = {union}\ny = isinstance(z, {union})\n");
            assert!(none(&src, Arithmetic), "{:?}", pairs(&src, Arithmetic));
        }
        for calculation in [
            "int | flag",
            "Color.RED | Color.BLUE",
            "a | b",
            "a[0] | int",
            // A class can have a `|` of its own that takes a None.
            "Text | None",
            "None | a.Text",
        ] {
            let src = format!("x = {calculation}\n");
            assert_eq!(of(&src, Arithmetic).len(), 11, "{calculation}");
        }
        // A parameter can be called `type`, and is no type then.
        let src = "def f(type):\n    return type | None, int | None\n";
        assert_eq!(of(src, Arithmetic).len(), 11);
        assert_eq!(of("from a import *\nx = int | str\n", Arithmetic).len(), 11);
    }
    #[test]
    fn an_operator_too_deep_for_a_switch_has_no_mutants_and_is_counted() {
        let src = format!("x = a{}\n", " + a".repeat(MAX_OPERATORS + 5));
        let found = find(&src).unwrap();
        assert_eq!(found.skipped.len(), 4);
        assert!(found.skipped.iter().all(|s| s.reason == TOO_DEEP));
    }
    #[test]
    fn the_first_change_of_each_operator() {
        let table = [
            ("a + b", "a - b"),
            ("a - b", "a + b"),
            ("a * b", "a / b"),
            ("a / b", "a * b"),
            ("a // b", "a * b"),
            ("a % b", "a * b"),
            ("a ** b", "a * b"),
            ("a & b", "a | b"),
            ("a | b", "a & b"),
            ("a << b", "a >> b"),
            ("a >> b", "a << b"),
        ];
        for (src, want) in table {
            has(&format!("x = {src}\n"), Arithmetic, &[(src, want)]);
        }
    }
    #[test]
    fn operators_without_a_rule_are_left_alone() {
        assert!(none("x = a @ b\nz = -a\n", Arithmetic));
    }
    #[test]
    fn after_a_text_every_operator_is_made() {
        // What follows can have an operator of its own that takes a text.
        for text in ["'%s'", "b'%d'", "f'%{b}'"] {
            assert_eq!(
                replacements(&format!("x = {text} % a\n"), Arithmetic),
                others(text, "%", "a")
            );
        }
        assert_eq!(
            replacements("x = a % '%s'\n", Arithmetic),
            others("a", "%", "'%s'")
        );
    }
    #[test]
    fn operator_between_parenthesized_operands_is_found() {
        assert_eq!(
            replacements("x = (a) + (b)\n", Arithmetic),
            others("(a)", "+", "(b)")
        );
    }
    #[test]
    fn nested_arithmetic_gives_outer_then_inner() {
        let made = pairs("x = a + b * c\n", Arithmetic);
        let at = |original, replacement| {
            let wanted = pair(original, replacement);
            made.iter().position(|p| *p == wanted).unwrap()
        };
        assert!(at("a + b * c", "a - b * c") < at("a + b * c", "a + b - c"));
        assert!(at("a + b * c", "a + b - c") < at("b * c", "b / c"));
    }
    #[test]
    fn augmented_assignment_swaps() {
        let table = [
            ("+=", "-="),
            ("-=", "+="),
            ("*=", "/="),
            ("/=", "*="),
            ("//=", "*="),
            ("&=", "|="),
            ("|=", "&="),
        ];
        for (op, want) in table {
            let src = format!("x {op} y\n");
            assert_eq!(
                pairs(&src, Assignment),
                [pair(&format!("x {op} y"), &format!("x {want} y"))]
            );
        }
        assert!(none("x %= y\nx **= y\nx <<= y\nx @= y\n", Assignment));
    }
    #[test]
    fn augmented_assignment_reports_its_statement() {
        let src = "def f(x):\n    x += 1\n    return x\n";
        let m = of(src, Assignment).remove(0);
        let start = src.find("x += 1").unwrap();
        let span = Span {
            start,
            end: start + 6,
        };
        assert_eq!(m.span, span);
        assert_eq!(m.place, Place::Statement { statement: span });
    }
    #[test]
    fn augmented_assignment_on_a_shared_line_is_skipped() {
        let src = "x = 0\ny = 1; x += 1\nif y: x -= 1\n";
        assert!(none(src, Assignment));
        assert_eq!(skipped(src), [(2, Assignment), (3, Assignment)]);
    }
    #[test]
    fn trailing_comment_does_not_share_the_line() {
        assert_eq!(of("x = 0\nx += 1  # bump\n", Assignment).len(), 1);
    }

    // Comparisons and logic.

    #[test]
    fn every_comparison_becomes_each_of_the_others() {
        // The order in which an entry shows them: first what tells most.
        let table: [(&str, Mutator, [&str; 7]); 8] = [
            ("<", Boundary, ["<=", "!=", "==", ">", ">=", "is", "is not"]),
            ("<=", Boundary, ["<", "==", "!=", ">", ">=", "is", "is not"]),
            (">", Boundary, [">=", "!=", "==", "<", "<=", "is", "is not"]),
            (">=", Boundary, [">", "==", "!=", "<", "<=", "is", "is not"]),
            ("==", Equality, ["!=", ">=", "<=", ">", "<", "is", "is not"]),
            ("!=", Equality, ["==", "<", ">", "<=", ">=", "is not", "is"]),
            ("is", Equality, ["is not", "==", "!=", "<", "<=", ">", ">="]),
            ("is not", Equality, ["is", "!=", "==", "<", "<=", ">", ">="]),
        ];
        for (op, mutator, want) in table {
            for right in [
                "b", "True", "...", "[]", "{1: 2}", "{1}", "'b'", "-1", "(1, 2)",
            ] {
                let original = format!("a {op} {right}");
                let want = want.map(|to| pair(&original, &format!("a {to} {right}")));
                assert_eq!(pairs(&format!("x = {original}\n"), mutator), want);
            }
        }
        assert_eq!(replacements("x = a in b\n", Equality), ["a not in b"]);
        assert_eq!(replacements("x = a not in b\n", Equality), ["a in b"]);
    }
    #[test]
    fn before_none_both_opposites_and_one_order_are_made() {
        for (op, want) in [
            ("==", ["!=", "is not", "<"]),
            ("!=", ["==", "is", "<"]),
            ("is", ["is not", "!=", "<"]),
            ("is not", ["is", "==", "<"]),
        ] {
            assert_eq!(
                replacements(&format!("x = a {op} None\n"), Equality),
                want.map(|to| format!("a {to} None"))
            );
        }
        // An order that is there already raises itself, and these two do not.
        assert_eq!(
            replacements("x = a < None\n", Boundary),
            ["a <= None", "a != None", "a == None"]
        );
        // In a chain it goes by the two operands of the operator itself.
        let chain = replacements("x = a == b == None\n", Equality);
        assert_eq!(chain.len(), 10);
        assert_eq!(
            chain[7..],
            ["a == b != None", "a == b is not None", "a == b < None"]
        );
    }
    #[test]
    fn after_none_and_before_brackets_every_comparison_is_made() {
        // A class decides itself what each of them gives, so none tells of another. Only a bare
        // None or number on the right leaves some out, as in cosmic-ray.
        let all = ["<", "<=", ">", ">=", "==", "!=", "is", "is not"];
        for (left, right) in [
            ("None", "a"),
            ("a", "(None)"),
            ("a", "( # why\n  None)"),
            ("a", "(5)"),
            ("a", "((0.5))"),
        ] {
            for op in all {
                let mutator = if op.contains(['<', '>']) {
                    Boundary
                } else {
                    Equality
                };
                let made = replacements(&format!("x = {left} {op} {right}\n"), mutator);
                let mut made: Vec<_> = (made.iter()).map(|made| made.replace(" \n ", "")).collect();
                let right = right.replace("# why\n  ", "");
                let mut want: Vec<_> = (all.iter().filter(|to| **to != op))
                    .map(|to| format!("{left} {to} {right}"))
                    .collect();
                made.sort();
                want.sort();
                assert_eq!(made, want);
            }
        }
    }
    #[test]
    fn a_comparison_with_a_number_does_not_become_is() {
        assert_eq!(
            replacements("x = a == 5\n", Equality),
            ["a != 5", "a >= 5", "a <= 5", "a > 5", "a < 5"]
        );
        assert_eq!(replacements("x = a < 0.5\n", Boundary).len(), 5);
        // Someone meant this one.
        assert_eq!(replacements("x = a is 5\n", Equality).len(), 7);
    }
    #[test]
    fn is_next_to_a_constant_is_hidden_from_python_which_warns_about_it() {
        let code = |src: &str, shown: &str| -> String {
            let all = all(src);
            let mutant = all.iter().find(|m| m.replacement == shown);
            mutant.unwrap().code().to_string()
        };
        let hidden = "a is _chaos_rt.itself('b')";
        assert_eq!(code("x = a == 'b'\n", "a is 'b'"), hidden);
        assert_eq!(code("x = a == 'b'\n", "a != 'b'"), "a != 'b'");
        let src = "x = (-1) == a < (2, 3)\n";
        assert_eq!(
            code(src, "(-1) is a < (2, 3)"),
            "(_chaos_rt.itself(-1)) is a < (2, 3)"
        );
        let hidden = "(-1) == a is not _chaos_rt.itself((2, 3))";
        assert_eq!(code(src, "(-1) == a is not (2, 3)"), hidden);
        for plain in ["b", "b.c", "f()", "b[0]", "[]", "{}", "{1}", "True", "..."] {
            let shown = format!("a is {plain}");
            assert_eq!(code(&format!("x = a == {plain}\n"), &shown), shown);
        }
    }
    #[test]
    fn two_word_operators_survive_parentheses_and_line_breaks() {
        assert_eq!(
            replacements("x = (a) is   not (b)\n", Equality)[0],
            "(a) is (b)"
        );
        assert_eq!(replacements("x = (a not\n in b)\n", Equality), ["a in b"]);
    }
    #[test]
    fn comparison_chain_changes_one_operator_at_a_time() {
        let changed = |at: usize| {
            ["<=", "!=", "==", ">", ">=", "is", "is not"].map(|to| {
                let ops = if at == 0 { [to, "<"] } else { ["<", to] };
                format!("a {} b {} c", ops[0], ops[1])
            })
        };
        assert_eq!(
            replacements("x = a < b < c\n", Boundary),
            [changed(0), changed(1)].concat()
        );
    }
    #[test]
    fn mixed_chain_mutates_each_family_by_its_own_rule() {
        let boundary = replacements("x = a < b == c\n", Boundary);
        assert_eq!(boundary.len(), 7);
        assert!(
            boundary.iter().all(|r| r.ends_with("b == c")),
            "{boundary:?}"
        );
        let equality = replacements("x = a < b == c\n", Equality);
        assert_eq!(equality.len(), 7);
        assert!(
            equality.iter().all(|r| r.starts_with("a < b")),
            "{equality:?}"
        );
    }
    #[test]
    fn and_or_swap() {
        assert_eq!(replacements("x = a and b\n", Logic), ["a or b"]);
        assert_eq!(replacements("x = a or b\n", Logic), ["a and b"]);
    }
    #[test]
    fn a_chain_of_and_swaps_every_operator_and_each_alone() {
        assert_eq!(
            replacements("x = a and b and c\n", Logic),
            ["a or b or c", "a or b and c", "a and b or c"]
        );
        assert_eq!(
            replacements("x = a or b and c or d\n", Logic),
            [
                "a and b and c and d",
                "a and b and c or d",
                "a or b and c and d",
                "a or b or c or d"
            ]
        );
    }
    #[test]
    fn an_and_in_front_of_an_or_is_changed_together_with_it() {
        // `(a or b) or c` can ask `a` twice whether it is true, and `a or b or c` does not.
        assert_eq!(
            pairs("x = a and b or c\n", Logic),
            [
                pair("a and b or c", "a and b and c"),
                pair("a and b or c", "a or b or c")
            ]
        );
        let src = "x = a and b and c or d\n";
        has(
            src,
            Logic,
            &[
                ("a and b and c or d", "a or b or c or d"),
                ("a and b and c or d", "a or b and c or d"),
                ("a and b and c or d", "a and b or c or d"),
            ],
        );
        // At the end it makes no difference to the result, but `a or b or c` is not the tree
        // that is tested, `a or (b or c)`.
        has("x = a or b and c\n", Logic, &[("b and c", "(b or c)")]);
        has("x = (a and b) or c\n", Logic, &[("a and b", "a or b")]);
        // Each operand is looked into once.
        let src = "x = (d and e) and f(g and h) or c\n";
        let wanted = [("d and e", "d or e"), ("g and h", "g or h")];
        has(src, Logic, &wanted);
        assert_eq!(of(src, Logic).len(), 4);
    }
    #[test]
    fn a_very_long_chain_swaps_only_as_a_whole() {
        let chain = |more: usize| format!("x = a{}\n", " and b".repeat(more));
        assert_eq!(of(&chain(200), Logic).len(), 201);
        assert_eq!(of(&chain(201), Logic).len(), 1);
        assert_eq!(skipped(&chain(201)), [(1, Logic)]);
    }
    #[test]
    fn a_test_is_turned_around_by_a_not_in_front_of_it() {
        for (test, negated) in [
            ("a", "not a"),
            ("f(a)", "not f(a)"),
            ("a < b", "not a < b"),
            ("a == b < c", "not a == b < c"),
            // `==` and `!=` are two methods, so this is not `a != b`.
            ("a == b", "not a == b"),
            ("a != b and c", "not a != b and c"),
            // Only the first one, as it is typed.
            ("a and b", "not a and b"),
            ("a < b or c", "not a < b or c"),
            ("(a == b or c) and d", "not (a == b or c) and d"),
            // All of it, when the brackets are there already.
            ("(a and b)", "not (a and b)"),
            ("(a if b else c)", "not (a if b else c)"),
            ("(a := b)", "not (a := b)"),
        ] {
            for src in [
                format!("if {test}:\n    f()\n"),
                format!("if d:\n    f()\nelif {test}:\n    f()\n"),
                format!("while {test}:\n    f()\n"),
                format!("x = y if {test} else z\n"),
                format!("x = [y for y in z if {test}]\n"),
            ] {
                let made = replacements(&src, Condition);
                assert!(made.iter().any(|r| r == negated), "for {src}: {made:?}");
            }
        }
    }
    #[test]
    fn a_not_in_front_of_a_test_that_another_change_already_makes_is_left_out() {
        for test in [
            "not a",
            "not a and b",
            "a is b",
            "a is None",
            "a in b and c",
            "True",
            "1",
            "'a'",
        ] {
            let made = replacements(&format!("if {test}:\n    f()\n"), Condition);
            assert!(made.iter().all(|r| !r.starts_with("not")), "{made:?}");
        }
        // Then nothing else turns it around.
        let options = FindOptions {
            off: vec![Equality],
            ..FindOptions::default()
        };
        let made = find_mutants("if a is b:\n    f()\n", &options).unwrap();
        assert!(made.mutants.iter().any(|m| m.replacement == "not a is b"));
    }
    #[test]
    fn a_while_that_never_runs_gets_a_not() {
        // Nothing else makes these true. A number and a `False` have mutators of their own.
        for test in ["(lambda: a)", "(lambda: a) or b"] {
            let src = format!("if {test}:\n    f()\n");
            let negated = format!("not {test}");
            assert!(replacements(&src, Condition).contains(&negated));
        }
        assert_eq!(
            replacements("if lambda: a:\n    f()\n", Condition),
            ["True", "False"]
        );
        for test in ["None", "''", "None or a", "'' or a and b", "None and a"] {
            let src = format!("while {test}:\n    f()\n");
            let negated = format!("not {test}");
            assert_eq!(replacements(&src, Condition), ["False", &negated]);
        }
        for test in ["0", "1", "True", "0 or a", "False or a"] {
            let src = format!("while {test}:\n    f()\n");
            assert_eq!(replacements(&src, Condition), ["False"]);
        }
    }
    #[test]
    fn a_check_for_a_type_checker_is_turned_around() {
        // Then what is only for a type checker runs, and the `else` does not.
        for test in ["TYPE_CHECKING", "typing.TYPE_CHECKING"] {
            let src = format!("if {test}:\n    a = 1\nelse:\n    a = 2\n");
            assert_eq!(replacements(&src, Condition), [format!("not {test}")]);
            assert_eq!(replacements(&src, Number), both(&["2"]));
        }
    }
    #[test]
    fn not_is_dropped() {
        assert_eq!(pairs("x = not a\n", Logic), [pair("not a", "a")]);
        assert_eq!(
            replacements("x = not (a or b)\n", Logic),
            ["a or b", "a and b"]
        );
    }

    // Conditions and booleans.

    #[test]
    fn conditions_cover_if_elif_ternary_and_comprehension() {
        let src =
            "if a:\n    pass\nelif b:\n    pass\nx = 1 if c else 2\ny = [i for i in z if i]\n";
        let got = pairs(src, Condition);
        assert_eq!(
            got,
            [
                pair("a", "True"),
                pair("a", "False"),
                pair("a", "not a"),
                pair("b", "True"),
                pair("b", "False"),
                pair("b", "not b"),
                pair("c", "True"),
                pair("c", "False"),
                pair("c", "not c"),
                pair("i", "True"),
                pair("i", "False"),
                pair("i", "not i"),
            ]
        );
    }
    #[test]
    fn a_constant_condition_gets_no_noop_or_duplicate() {
        // Condition True equals the original and Boolean False repeats Condition False.
        let got = all("if True:\n    pass\n");
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].mutator, Condition);
        assert_eq!(got[0].replacement, "False");
    }
    #[test]
    fn booleans_flip() {
        assert_eq!(
            pairs("x = True\ny = False\n", Boolean),
            [pair("True", "False"), pair("False", "True")]
        );
    }

    // Numbers.

    /// Both changes of each number: one more and one less.
    fn both(numbers: &[&str]) -> Vec<String> {
        numbers
            .iter()
            .flat_map(|n| [format!("{n} + 1"), format!("{n} - 1")])
            .collect()
    }
    /// `both`, for numbers that stand in an operation, so that the changes need brackets.
    fn braced(numbers: &[&str]) -> Vec<String> {
        numbers
            .iter()
            .flat_map(|n| [format!("({n} + 1)"), format!("({n} - 1)")])
            .collect()
    }
    /// `both`, with the number itself.
    fn both_pairs(numbers: &[&str]) -> Vec<(String, String)> {
        numbers
            .iter()
            .flat_map(|n| [pair(n, &format!("{n} + 1")), pair(n, &format!("{n} - 1"))])
            .collect()
    }
    #[test]
    fn numbers_inside_comparison_return_or_call() {
        assert_eq!(replacements("if a == 1:\n    pass\n", Number), both(&["1"]));
        assert_eq!(
            replacements("def f():\n    return 5\n", Number),
            both(&["5"])
        );
        assert_eq!(replacements("f(2, k=3.5)\n", Number), both(&["2", "3.5"]));
        assert!(none("return_value = f(a)\n", Number));
    }
    #[test]
    fn numbers_in_assignments() {
        let src = "x = 1\ny = 2 * 3\nz += 4\nw: int = 5\na[6] = b\n";
        assert_eq!(
            replacements(src, Number),
            [both(&["1"]), braced(&["2", "3"]), both(&["4", "5", "6"])].concat()
        );
    }
    #[test]
    fn numbers_in_subscripts_and_slices() {
        // The callee of a call is not an argument, so only the subscript reaches these.
        let src = "items[0].strip()\ndel rows[1:-2:3]\n";
        let mut expected = both_pairs(&["0", "1"]);
        expected.extend(braced(&["2"]).into_iter().map(|r| pair("2", &r)));
        expected.extend(both_pairs(&["3"]));
        assert_eq!(pairs(src, Number), expected);
    }
    #[test]
    fn numbers_in_collection_literals() {
        let src = "for x in [1, (2, 3), {4}, {5: 6}]:\n    pass\n";
        assert_eq!(
            replacements(src, Number),
            both(&["1", "2", "3", "4", "5", "6"])
        );
    }
    #[test]
    fn numbers_in_the_keyword_arguments_of_a_class() {
        assert_eq!(
            replacements("class A(Base, size=3):\n    pass\n", Number),
            both(&["3"])
        );
    }
    #[test]
    fn numbers_everywhere_else_are_mutated() {
        let src = "def f(a):\n    if a % 2:\n        pass\n    while a & 4:\n        a -= 1\n    yield 5\n    g = lambda: 6\n    print(8)\n";
        assert_eq!(
            replacements(src, Number),
            [braced(&["2"]), both(&["4", "1", "5", "6", "8"])].concat()
        );
    }
    #[test]
    fn numbers_whose_truth_alone_counts_are_left_alone() {
        // Any number above 0 stays true with one added, and a 0 that is the whole test of
        // an `if` already becomes true through the condition mutator.
        let src = "while 1:\n    pass\nif 0:\n    pass\nelif 2.5:\n    pass\nx = a if 3 else b\ny = not 4\nif a and (5 or -6):\n    pass\nz = [c for c in d if 7]\nmatch e:\n    case _ if 8:\n        pass\n9\n-10\n";
        assert!(none(src, Number), "{:?}", pairs(src, Number));
    }
    #[test]
    fn a_zero_test_keeps_its_number_when_the_condition_mutator_is_off() {
        let src = "if 0:\n    pass\nx = a if 0 else b\n";
        let options = FindOptions {
            off: vec![Condition],
            ..FindOptions::default()
        };
        let found: Vec<String> = find_mutants(src, &options)
            .unwrap()
            .mutants
            .into_iter()
            .map(|m| m.replacement)
            .collect();
        // One less makes the 0 true as well, which is the same change.
        assert_eq!(found, ["0 + 1", "0 + 1"]);
    }
    #[test]
    fn numbers_whose_truth_counts_and_that_can_turn_false_or_true_are_mutated() {
        // `while 0` gets only the false condition, `a and 0` with a 1 is `a` and not a
        // constant, and a value of `or` or `and` that is used is a value.
        let src = "while 0:\n    pass\ny = not 0\nif a and 0:\n    pass\nx = a or 1\nw = 2 and a\n";
        assert_eq!(
            replacements(src, Number),
            [
                "0 + 1", "0 + 1", "0 + 1", "1 + 1", "1 - 1", "2 + 1", "2 - 1"
            ]
        );
    }
    #[test]
    fn a_one_whose_truth_alone_counts_is_only_lowered() {
        // One more stays true. One less is 0, which is false. `1.0` is a 1 too, `0.5` with
        // one less is -0.5 and stays true.
        let src = "y = not 1\nif a and (b or -1):\n    pass\nif a or 1.0:\n    pass\nif a or 0.5:\n    pass\nmatch e:\n    case _ if 1:\n        pass\n";
        assert_eq!(
            replacements(src, Number),
            ["1 - 1", "(1 - 1)", "1.0 - 1", "1 - 1"]
        );
    }
    #[test]
    fn a_number_that_settles_the_whole_test_is_the_business_of_the_condition_mutator() {
        let numbers = |test: &str, off: &[Mutator]| -> Vec<String> {
            let options = FindOptions {
                off: off.to_vec(),
                ..FindOptions::default()
            };
            let src = format!("if {test}:\n    pass\n");
            let found = find_mutants(&src, &options).unwrap().mutants;
            let numbers = found.into_iter().filter(|m| m.mutator == Number);
            numbers.map(|m| m.replacement).collect()
        };
        // With the other number the whole test is always true or always false.
        for (test, change) in [
            ("not 1", "1 - 1"),
            ("not 0", "0 + 1"),
            ("not not 1", "1 - 1"),
            ("1 and f()", "1 - 1"),
            ("0 or f()", "0 + 1"),
            ("not (1 and a)", "1 - 1"),
            ("5 and (1 and b)", "1 - 1"),
        ] {
            assert!(numbers(test, &[]).is_empty(), "for {test}");
            assert_eq!(numbers(test, &[Condition]), [change], "for {test}");
        }
        // Here it is `a` that decides then, or a call that the constant would leave out.
        for (test, change) in [
            ("a and 0", "0 + 1"),
            ("a or 1", "1 - 1"),
            ("not (a or 1)", "1 - 1"),
            ("a or (b and 1)", "1 - 1"),
            ("f() and 1", "1 - 1"),
            ("f() or 0", "0 + 1"),
            // Also a name: whether it is true is up to its class, which can raise.
            ("a and 1", "1 - 1"),
            ("a or 0", "0 + 1"),
        ] {
            assert_eq!(numbers(test, &[]), [change], "for {test}");
        }
        // `while` gets no condition that is always true.
        assert_eq!(replacements("while a or 0:\n    pass\n", Number), ["0 + 1"]);
        assert_eq!(replacements("while not 1:\n    pass\n", Number), ["1 - 1"]);
        assert!(none("while not 0:\n    pass\n", Number));
    }

    #[test]
    fn a_float_too_large_for_one_more_to_show_is_left_alone() {
        assert!(none("x = 1e20\ny = -1e300\nz = 1e999\n", Number));
        assert!(none("def f(a=-1e20):\n    return a\n", Number));
        // 2 to the power 53: one more is rounded back to it, one less is not.
        assert_eq!(
            replacements("x = 9007199254740992.0\n", Number),
            ["9007199254740992.0 - 1"]
        );
        assert_eq!(
            replacements("def f(a=-9007199254740992.0):\n    return a\n", Number),
            ["(9007199254740992.0 - 1)"]
        );
        // A whole number has no such limit.
        assert_eq!(replacements("x = 100000000000000000000\n", Number).len(), 2);
    }

    #[test]
    fn a_minus_stays_in_front_of_the_changed_float_of_a_default_value() {
        // `-(1.0 - 1)` is -0.0, and `-1.0 + 1` is 0.0.
        assert_eq!(
            replacements("def f(a=-1.0):\n    pass\n", Number),
            ["(1.0 + 1)", "(1.0 - 1)"]
        );
        let whole = replacements("def f(a=-1):\n    pass\n", Number);
        assert_eq!(whole, both(&["-1"]));
    }
    #[test]
    fn a_large_float_in_a_debug_field_is_skipped_like_any_number_there() {
        // The text of the number is what such a field prints.
        for number in ["1e20", "5"] {
            let src = format!("x = f'{{{number}=}}'\n");
            assert_eq!(skipped(&src), [(1, Number); 2], "{number}");
        }
        // Also where only its truth counts.
        let found = skipped("x = f'{a if -1.0 else b=}'\n");
        let count = |of| found.iter().filter(|(_, mutator)| *mutator == of).count();
        assert_eq!((count(Number), count(Sign)), (2, 4));
    }

    #[test]
    fn a_one_that_is_the_whole_test_is_the_business_of_the_condition_mutator() {
        // `condition` makes every whole test false, so a 1 is only lowered when it is off.
        let src = "while 1:\n    pass\nif 1:\n    pass\nelif 1.0:\n    pass\nx = a if -1 else b\nz = [c for c in d if 1]\n";
        assert!(none(src, Number), "{:?}", pairs(src, Number));
        let options = FindOptions {
            off: vec![Condition],
            ..FindOptions::default()
        };
        let found: Vec<String> = find_mutants(src, &options)
            .unwrap()
            .mutants
            .into_iter()
            .filter(|m| m.mutator == Number)
            .map(|m| m.replacement)
            .collect();
        assert_eq!(found, ["1 - 1", "1 - 1", "1.0 - 1", "(1 - 1)", "1 - 1"]);
    }
    #[test]
    fn numbers_in_a_match_pattern_are_skipped_with_a_reason() {
        let src = "match a:\n    case 3:\n        pass\n";
        assert!(none(src, Number));
        assert!(skipped(src).contains(&(2, Number)), "{:?}", skipped(src));
    }
    #[test]
    fn numbers_in_type_expressions_are_never_mutated() {
        let src = "Mode: TypeAlias = Literal[0, 1]\nKind: typing.TypeAlias = int\nM = Literal[2]\nN = typing.Literal[3, 'x']\nx = cast(Literal[4], y)\nz = [5]\n";
        assert_eq!(replacements(src, Number), both(&["5"]));
    }
    #[test]
    fn a_literal_that_the_file_defines_itself_is_no_type() {
        for types in [
            "from typing import Literal\nx = Literal[1]\n",
            "from typing_extensions import Literal\nx = Literal[1]\n",
            "import typing\nx = typing.Literal[1]\n",
        ] {
            assert!(none(types, Number), "{types}");
        }
        let own = "class Literal:\n    pass\nx = Literal[1]\n";
        assert_eq!(replacements(own, Number), both(&["1"]));
    }
    #[test]
    fn numbers_in_annotations_are_never_mutated() {
        let src =
            "x: Annotated[int, 3] = 4\ndef f(a: Literal[1] = g(2)) -> Literal[5]:\n    pass\n";
        assert_eq!(replacements(src, Number), both(&["4", "2"]));
    }
    #[test]
    fn numbers_nested_in_a_return_expression_count() {
        assert_eq!(
            replacements("def f(a):\n    return a * 2\n", Number),
            braced(&["2"])
        );
    }

    // Loops.

    #[test]
    fn a_for_loop_runs_zero_times() {
        let src =
            "for x in items:\n    use(x)\nelse:\n    done()\nfor a, b in pairs(c):\n    pass\n";
        assert_eq!(
            pairs(src, Loop),
            [pair("items", "[]"), pair("pairs(c)", "[]")]
        );
    }
    #[test]
    fn an_async_loop_runs_zero_times_or_fails() {
        let src = "async def f(a):\n    async for x in a:\n        pass\n";
        let got = of(src, Loop);
        let written: Vec<_> = got.iter().map(|m| (&*m.replacement, m.code())).collect();
        // `[]` is not an asynchronous iterable, so that one raises a TypeError.
        assert_eq!(written, [("no items", "_chaos_rt.NO_ITEMS"), ("[]", "[]")]);
        let src = src.replace("in a:", "in []:");
        assert!(none(&src, Loop), "{:?}", of(&src, Loop));
    }
    #[test]
    fn an_async_loop_over_an_empty_tuple_fails_in_another_way_with_a_list() {
        // Both raise a TypeError, whose message names the type. Cosmic-ray makes this one.
        let src = "async def f(a):\n    async for x in ():\n        pass\n";
        let got = of(src, Loop);
        let written: Vec<_> = got.iter().map(|m| (&*m.replacement, m.code())).collect();
        assert_eq!(written, [("[]", "[]")]);
        // Over nothing in a loop that is not async, a tuple and a list are the same.
        let src = "async def f(a):\n    for x in ():\n        pass\n";
        assert!(none(src, Loop), "{:?}", of(src, Loop));
    }
    #[test]
    fn comprehensions_and_empty_loops_are_left_alone() {
        let src = "y = [x for x in items]\nfor z in []:\n    pass\nfor z in ():\n    pass\nfor z in ( ):\n    pass\n";
        assert!(none(src, Loop), "{:?}", of(src, Loop));
    }

    // Decorators.

    #[test]
    fn each_decorator_is_left_out_on_its_own() {
        let src = "@cache\n@app.route('/x')\ndef f():\n    return g()\n@register\nclass A:\n    @retry(3)\n    def m(self):\n        pass\n";
        assert_eq!(
            found(src)
                .into_iter()
                .filter(|(_, m, _, _)| *m == Decorator)
                .collect::<Vec<_>>(),
            rows(&[
                (1, Decorator, "cache", "lambda f: f"),
                (2, Decorator, "app.route('/x')", "lambda f: f"),
                (5, Decorator, "register", "lambda f: f"),
                (7, Decorator, "retry(3)", "lambda f: f"),
            ])
        );
    }
    #[test]
    fn decorators_that_much_depends_on_are_left_out_too() {
        let src = "class A:\n    @property\n    def a(self): pass\n    @staticmethod\n    def b(): pass\n    @classmethod\n    def c(cls): pass\n    @abc.abstractmethod\n    def d(self): pass\n@overload\ndef e(): pass\n@typing.overload\ndef e(): pass\n@dataclass\nclass B: pass\n@dataclasses.dataclass(frozen=True)\nclass C: pass\ndef g(f):\n    @functools.wraps(f)\n    def h(): pass\n    @wraps(f)\n    def i(): pass\n";
        assert_eq!(of(src, Decorator).len(), src.matches('@').count());
    }
    #[test]
    fn decorators_for_type_checkers_and_for_properties_are_left_out_too() {
        let src = "class A:\n    @override\n    def a(self): pass\n    @property\n    def p(self): pass\n    @p.setter\n    def p(self, v): pass\n    @p.getter\n    def p(self): pass\n    @p.deleter\n    def p(self): pass\n    @functools.cached_property\n    def c(self): pass\n    @singledispatchmethod\n    def s(self, x): pass\n@typing.final\nclass B: pass\n@no_type_check\ndef f(): pass\n@type_check_only\ndef g(): pass\n@functools.singledispatch\ndef h(x): pass\n";
        assert_eq!(of(src, Decorator).len(), src.matches('@').count());
    }
    #[test]
    fn what_a_decorator_is_called_with_is_still_mutated() {
        let src = "@retry(times=3)\ndef f():\n    pass\n";
        assert_eq!(replacements(src, Number), both(&["3"]));
        assert_eq!(replacements(src, Decorator), ["lambda f: f"]);
    }

    // Caught exception types.

    fn never() -> &'static str {
        NEVER_RAISED
    }
    #[test]
    fn a_caught_type_is_taken_away_one_at_a_time() {
        let src = "try:\n    f()\nexcept ValueError:\n    pass\nexcept (KeyError, TypeError) as e:\n    pass\nexcept (OSError,):\n    pass\nexcept (A, B, C):\n    pass\nexcept errors.Missing:\n    pass\n";
        assert_eq!(
            pairs(src, Exception),
            [
                pair("ValueError", never()),
                pair("(KeyError, TypeError)", "TypeError"),
                pair("(KeyError, TypeError)", "KeyError"),
                pair("(OSError,)", never()),
                pair("(A, B, C)", "(B, C)"),
                pair("(A, B, C)", "(A, C)"),
                pair("(A, B, C)", "(A, B)"),
                pair("errors.Missing", never()),
            ]
        );
    }
    #[test]
    fn a_tuple_in_brackets_is_also_taken_away_as_a_whole() {
        let src = "try:\n    f()\nexcept ((A, B)):\n    pass\nexcept ((A)):\n    pass\n";
        assert_eq!(
            pairs(src, Exception),
            [
                pair("(A, B)", "B"),
                pair("(A, B)", "A"),
                pair("(A, B)", never()),
                pair("A", never()),
            ]
        );
    }
    #[test]
    fn a_broad_type_is_taken_away_too_and_a_bare_handler_is_left_alone() {
        let src = "try:\n    f()\nexcept Exception:\n    pass\nexcept BaseException as e:\n    pass\nexcept builtins.Exception:\n    pass\nexcept:\n    pass\n";
        assert_eq!(
            pairs(src, Exception),
            [
                pair("Exception", never()),
                pair("BaseException", never()),
                pair("builtins.Exception", never()),
            ]
        );
    }
    #[test]
    fn next_to_a_broad_type_what_it_also_catches_stays() {
        let left = |types: &str| -> Vec<String> {
            let src = format!("try:\n    f()\nexcept ({types}):\n    pass\n");
            replacements(&src, Exception)
        };
        // Every ValueError is an Exception. Nobody knows that of Missing, and a
        // KeyboardInterrupt is none.
        assert_eq!(left("ValueError, Exception"), ["ValueError"]);
        assert_eq!(left("Missing, Exception"), ["Exception", "Missing"]);
        assert_eq!(
            left("KeyboardInterrupt, builtins.Exception"),
            ["builtins.Exception", "KeyboardInterrupt"]
        );
        assert_eq!(left("builtins.ValueError, Exception").len(), 1);
        // What another module calls a TimeoutError can be something else.
        assert_eq!(left("jobs.TimeoutError, Exception").len(), 2);
        assert_eq!(left("ValueError, jobs.BaseException").len(), 2);
        // Everything is a BaseException.
        assert_eq!(left("Missing, BaseException"), ["Missing"]);
        assert_eq!(left("Exception, BaseException"), ["Exception"]);
        // And so can a name that the file has its own meaning for.
        for bound in [
            "class ValueError(BaseException):\n    pass\n",
            "from jobs import Exception\n",
            "from jobs import *\n",
        ] {
            let src = format!("{bound}try:\n    f()\nexcept (ValueError, Exception):\n    pass\n");
            assert_eq!(of(&src, Exception).len(), 2, "{bound}");
        }
    }
    #[test]
    fn a_starred_group_of_types_is_taken_away_as_one() {
        let src =
            "try:\n    f()\nexcept (*errors, KeyError):\n    pass\nexcept (*errors,):\n    pass\n";
        assert_eq!(
            pairs(src, Exception),
            [
                pair("(*errors, KeyError)", "KeyError"),
                pair("(*errors, KeyError)", "(*errors,)"),
                pair("(*errors,)", never()),
            ]
        );
    }
    #[test]
    fn star_handlers_and_handlers_in_functions_are_mutated() {
        let src = "def f():\n    try:\n        g()\n    except* ValueError:\n        pass\n";
        assert_eq!(pairs(src, Exception), [pair("ValueError", never())]);
        assert_eq!(function_of(src, Exception), "f");
    }

    // Signs.

    #[test]
    fn a_sign_becomes_each_other_sign_and_not_and_nothing() {
        for (op, others) in [("-", ["+", "~"]), ("+", ["-", "~"]), ("~", ["+", "-"])] {
            for operand in ["x", "abs(v)", "a[0]", "(end - start)", "x ** y"] {
                let original = format!("{op}{operand}");
                let dropped = operand.trim_start_matches('(').trim_end_matches(')');
                let dropped = if operand.starts_with('(') {
                    dropped
                } else {
                    operand
                };
                let mut expected: Vec<_> = others
                    .iter()
                    .map(|other| pair(&original, &format!("{other}{operand}")))
                    .collect();
                expected.push(pair(&original, &format!("not {operand}")));
                expected.push(pair(&original, dropped));
                assert_eq!(pairs(&format!("y = {original}\n"), Sign), expected);
            }
        }
        assert_eq!(
            replacements("q = -(-x)\n", Sign),
            ["+(-x)", "~(-x)", "not (-x)", "-x", "+x", "~x", "not x", "x"]
        );
    }
    #[test]
    fn not_typed_over_a_sign_takes_all_that_follows() {
        // `not` binds looser than every operator and comparison.
        has(
            "y = -a * b < c\n",
            Sign,
            &[("-a", "(not a)"), ("-a * b < c", "not a * b < c")],
        );
        // It cannot stand behind an operator, and brackets keep it in.
        let src = "y = a * -b < c\nz = (-a) * b\nw = a < -b * c\nv = -f(-a * b, d) and e\n";
        let nots: Vec<_> = (pairs(src, Sign).into_iter())
            .filter(|(_, replacement)| replacement.trim_start_matches('(').starts_with("not"))
            .collect();
        assert_eq!(
            nots,
            [
                pair("-b", "(not b)"),
                pair("-a", "not a"),
                pair("-b", "(not b)"),
                pair("-f(-a * b, d)", "not f(-a * b, d)"),
                pair("-a * b", "not a * b"),
                pair("-a", "(not a)"),
            ]
        );
    }
    #[test]
    fn not_typed_over_a_sign_after_is_makes_it_is_not() {
        let made = |src: &str| -> Vec<(String, String)> {
            (of(src, Sign).iter())
                .filter(|m| m.replacement.contains("is not"))
                .map(|m| (m.replacement.clone(), m.code().to_string()))
                .collect()
        };
        assert_eq!(
            made("x = a is -b * c < d\n"),
            [pair(
                "a is not b * c < d",
                "a is not _chaos_rt.itself(b * c) < d"
            )]
        );
        let constant = pair("a is not 1", "a is not _chaos_rt.itself(1)");
        assert_eq!(made("x = a is-1\n"), [constant]);
        // Not where it is no operator: in brackets, and where that would be two of them.
        for src in [
            "x = a is (-b)\n",
            "x = a is not -b\n",
            "x = a is b - c\n",
            "x = a == -b\n",
        ] {
            assert!(made(src).is_empty(), "{src}");
        }
    }
    #[test]
    fn a_sign_before_a_number_leaves_out_what_number_does() {
        // `~5` is -6, as `-(5 + 1)` is. `+5` is `5`. `not 1` is False, which is no 0 to all.
        assert_eq!(replacements("y = -5\n", Sign), ["not 5", "5"]);
        assert_eq!(replacements("y = -1\n", Sign), ["not 1", "1"]);
        assert_eq!(replacements("y = +1\n", Sign), ["-1", "~1", "not 1"]);
        assert_eq!(replacements("y = ~1\n", Sign), ["-1", "not 1", "1"]);
        assert_eq!(replacements("y = -0\n", Sign), ["not 0"]);
        assert_eq!(replacements("y = -2.5\n", Sign), ["~2.5", "not 2.5", "2.5"]);
        // Nobody else does it then.
        let options = FindOptions {
            off: vec![Number],
            ..FindOptions::default()
        };
        let made = find_mutants("y = -1\n", &options).unwrap().mutants;
        let made: Vec<_> = made.iter().map(|m| m.replacement.as_str()).collect();
        assert_eq!(made, ["~1", "not 1", "1"]);
    }
    #[test]
    fn the_sign_of_a_default_value_is_changed_too() {
        let src = "def f(a=-5, *, b=-c):\n    pass\n";
        assert_eq!(
            pairs(src, Sign)[..2],
            [pair("-5", "not 5"), pair("-5", "5")]
        );
        assert!(of(src, Sign)[..2].iter().all(|m| m.default_value));
        assert_eq!(of(src, Sign).len(), 6);
    }
    #[test]
    fn the_sign_of_a_number_that_is_only_true_or_false_matters_little() {
        // Every other sign keeps it true, and `condition` makes the whole test false.
        assert!(none("if -5:\n    f()\n", Sign));
        // But a float has no `~`, so that one raises.
        assert_eq!(replacements("if -5.0:\n    f()\n", Sign), ["~5.0"]);
        assert_eq!(replacements("-5.0\n-5\n", Sign), ["~5.0"]);
        assert_eq!(
            replacements("if a or +2j:\n    f()\n", Sign),
            ["~2j", "not 2j"]
        );
        assert_eq!(replacements("if a or -5:\n    f()\n", Sign), ["not 5"]);
    }
    #[test]
    fn a_small_number_to_a_power_also_goes_below_zero_as_it_is_typed() {
        // `-1 ** b` is `-(1 ** b)`.
        has("y = 0 ** b\n", Number, &[("0 ** b", "-(1 - 0) ** b")]);
        has("y = 0.5 ** b\n", Number, &[("0.5 ** b", "-(1 - 0.5) ** b")]);
        for src in ["y = 1 ** b\n", "y = (0) ** b\n", "y = 0 * b\n"] {
            assert_eq!(of(src, Number).len(), 2, "{src}");
        }
    }

    // Return, call and block.

    #[test]
    fn return_variants() {
        let src = "def f(a, b):\n    if a:\n        return a < b\n    if b:\n        return a and b\n    return a.x\n";
        assert_eq!(
            replacements(src, Return),
            ["not (a < b)", "not (a and b)", "None"]
        );
    }
    #[test]
    fn return_leaves_none_and_booleans_and_bare_returns() {
        let src = "def f(a):\n    if a:\n        return None\n    if a > 1:\n        return True\n    if a > 2:\n        return False\n    return\n";
        assert!(none(src, Return));
    }
    #[test]
    fn calls_as_statements_and_awaits() {
        let src =
            "async def f(a):\n    a.save()\n    await a.send(1)\n    x = a.load()\n    return x\n";
        assert_eq!(
            pairs(src, Call),
            [pair("a.save()", "None"), pair("await a.send(1)", "None")]
        );
    }
    #[test]
    fn ignored_calls() {
        let src = "import logging, warnings\nlogging.info('a')\nwarnings.warn('b')\nlog.debug('c')\nmy_logger.error('d')\nprint('e')\nrun()\n";
        assert_eq!(pairs(src, Call), [pair("run()", "None")]);
    }
    #[test]
    fn the_arguments_of_an_ignored_call_are_mutated_and_its_texts_are_not() {
        let src =
            "print(a + 1)\nlogger.info('x', b < 2)\nawait log.info(not c)\nwarnings.warn(-d)\n";
        let made = with_strings(src);
        let kinds = |line| -> HashSet<Mutator> {
            let here = made.iter().filter(|m| m.line == line);
            here.map(|m| m.mutator).collect()
        };
        assert_eq!(kinds(1), HashSet::from([Arithmetic, Number]));
        assert_eq!(kinds(2), HashSet::from([Boundary, Number]));
        assert_eq!(kinds(3), HashSet::from([Logic]));
        assert_eq!(kinds(4), HashSet::from([Sign]));
    }
    #[test]
    fn block_empties_a_body_and_keeps_the_docstring() {
        let src = "def f(a):\n    \"\"\"Doc.\"\"\"\n    x = a\n    g(x)\n";
        let m = of(src, Block).remove(0);
        assert_eq!(m.original, "x = a ...");
        assert_eq!(m.replacement, "return None");
        let start = src.find("x = a").unwrap();
        assert_eq!(
            m.span,
            Span {
                start,
                end: src.len() - 1
            }
        );
        assert_eq!(m.place, Place::FunctionBody { insert_at: start });
    }
    #[test]
    fn block_leaves_trivial_bodies_alone() {
        let src = "def a(): pass\ndef b():\n    ...\ndef c(x):\n    return x\ndef d():\n    raise NotImplementedError\ndef e():\n    raise NotImplementedError('later')\ndef f():\n    \"\"\"Only a docstring.\"\"\"\ndef g():\n    return\n";
        assert!(none(src, Block));
        assert!(find(src).unwrap().skipped.is_empty());
    }
    #[test]
    fn block_of_a_method_and_nested_function_names() {
        let src = "class A:\n    def f(self):\n        def g():\n            h()\n            k()\n        g()\n        k()\n";
        let names: Vec<String> = of(src, Block).into_iter().map(|m| m.function).collect();
        assert_eq!(names, ["A.f", "A.f.g"]);
    }
    #[test]
    fn module_level_code_is_in_the_module() {
        assert_eq!(function_of("x = a + b\n", Arithmetic), "<module>");
    }
    #[test]
    fn decorators_and_defaults_belong_to_the_outer_scope() {
        let src = "class A:\n    @d(1 < 2)\n    def f(self, x=1 + 2):\n        pass\n";
        assert_eq!(function_of(src, Boundary), "A");
        assert_eq!(function_of(src, Arithmetic), "A");
    }

    // Match.

    #[test]
    fn match_cases_get_a_branch_mutant() {
        let src = "match x:\n    case 1:\n        a()\n    case n if n > 2:\n        b()\n";
        let got = of(src, Branch);
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].replacement, "never matches");
        assert_eq!(got[0].original, "1");
        let colon = src.find("1:").unwrap() + 1;
        assert_eq!(got[0].place, Place::MatchCase { guard: None, colon });
        let guard_start = src.find("n > 2").unwrap();
        let colon = src.find("2:").unwrap() + 1;
        assert_eq!(
            got[1].place,
            Place::MatchCase {
                guard: Some(Span {
                    start: guard_start,
                    end: guard_start + 5
                }),
                colon
            }
        );
    }
    #[test]
    fn a_guard_is_turned_around_and_nothing_else() {
        for (guard, negated) in [
            ("a", "not a"),
            ("a or b", "not a or b"),
            ("(a or b)", "not (a or b)"),
            ("a < b", "not a < b"),
            ("a == b", "not a == b"),
        ] {
            let src = format!("match x:\n    case [1, *_] if {guard}:\n        pass\n");
            // "never matches" is the same as a guard that is never true.
            assert_eq!(replacements(&src, Condition), [negated], "{src}");
        }
        // "never matches" leaves out what the pattern binds, and these do not.
        for guard in ["5", "None", "'a' and b"] {
            let src = format!("match x:\n    case y if {guard}:\n        pass\n");
            assert_eq!(replacements(&src, Condition), [format!("not {guard}")]);
        }
        // Another change already turns these around.
        for guard in ["a is b", "not a", "1"] {
            let src = format!("match x:\n    case y if {guard}:\n        pass\n");
            assert!(none(&src, Condition), "{src}");
        }
    }
    #[test]
    fn expressions_in_patterns_are_skipped() {
        let src = "match x:\n    case 1 + 2j:\n        pass\n";
        assert!(none(src, Arithmetic));
        // Every change of the operator, and both changes of both numbers.
        let skipped = skipped(src);
        assert_eq!(skipped[..11], [(2, Arithmetic); 11]);
        assert_eq!(skipped[11..], [(2, Number); 4]);
    }

    // Collections and strings.

    #[test]
    fn collections_are_emptied() {
        assert_eq!(
            pairs("a = [1]\nb = {1: 2}\nc = {1}\n", Collection),
            [
                pair("[1]", "[]"),
                pair("{1: 2}", "{}"),
                pair("{1}", "set()")
            ]
        );
    }
    #[test]
    fn some_collections_are_left_alone() {
        let src = "a = []\nb = {}\nc = (1, 2)\nd = [i for i in x]\n[e, f] = x\nfor [g, h] in y:\n    pass\n";
        assert!(none(src, Collection));
    }
    #[test]
    fn strings_empty_and_fill() {
        assert_eq!(pairs("x = 'a'\ny = ''\n", Text).len(), 0);
        let got: Vec<_> = with_strings("x = 'a'\ny = ''\n")
            .into_iter()
            .map(|m| (m.original, m.replacement))
            .collect();
        assert_eq!(got, [pair("'a'", "\"\""), pair("''", "\"chaos\"")]);
    }
    #[test]
    fn docstrings_and_bare_strings_are_never_mutated() {
        let src = "\"\"\"Module.\"\"\"\nclass A:\n    \"\"\"Class.\"\"\"\n    def f(self):\n        \"\"\"Func.\"\"\"\n        return 1\n";
        assert!(with_strings(src).iter().all(|m| m.mutator != Text));
    }
    #[test]
    fn strings_inside_an_f_string_keep_their_quote_style() {
        let got = with_strings("x = f\"{a['k']}\"\n");
        let text: Vec<_> = got.iter().filter(|m| m.mutator == Text).collect();
        assert_eq!(text.len(), 1);
        assert_eq!(text[0].replacement, "''");
    }

    // Things that are never mutated.

    #[test]
    fn untouchable_code() {
        let src = "from typing import TYPE_CHECKING\n__all__ = ['a', 'b']\n__all__ += ['d']\nif TYPE_CHECKING:\n    x = a + b\ny: int\n";
        // Of the check itself only the `not`.
        let made: Vec<_> = all(src).into_iter().map(|m| m.replacement).collect();
        assert_eq!(made, ["not TYPE_CHECKING"]);
    }
    #[test]
    fn what_an_assert_checks_is_code() {
        let src = "assert a + b == 3, c - d\n";
        assert_eq!(
            replacements(src, Condition),
            ["True", "False", "not a + b == 3"]
        );
        assert_eq!(of(src, Arithmetic).len(), 2 * 11);
        assert_eq!(of(src, Equality).len(), 5);
        assert_eq!(
            replacements("assert a\n", Condition),
            ["True", "False", "not a"]
        );
    }
    #[test]
    fn a_main_guard_is_an_if_like_any_other() {
        let src = "if __name__ == '__main__':\n    main(1 + 2)\n";
        assert_eq!(
            replacements(src, Condition),
            ["True", "False", "not __name__ == '__main__'"]
        );
        assert_eq!(of(src, Equality).len(), 7);
        assert_eq!(replacements(src, Call), ["None"]);
        assert_eq!(of(src, Arithmetic).len(), 11);
    }
    #[test]
    fn an_unpacked_dict_also_becomes_a_set_of_its_keys() {
        assert_eq!(
            replacements("x = {**a}\n", Collection),
            ["{}", "{*a}", "{+a}", "{-a}"]
        );
        for src in ["x = {**a, **b}\n", "x = {**a, 'b': 1}\n", "x = f(**a)\n"] {
            let made = replacements(src, Collection);
            assert!(made.iter().all(|r| r == "{}"), "{made:?}");
        }
    }
    #[test]
    fn else_of_a_type_checking_guard_is_still_code() {
        let src = "if TYPE_CHECKING:\n    x = a + b\nelse:\n    y = c + d\n";
        assert_eq!(replacements(src, Arithmetic), others("c", "+", "d"));
    }
    #[test]
    fn annotated_assignment_value_is_mutated_but_not_its_annotation() {
        assert_eq!(
            replacements("x: list[int | str] = a + b\n", Arithmetic),
            others("a", "+", "b")
        );
    }

    // Debug fields and the f-string rule.

    #[test]
    fn ordinary_f_string_fields_are_mutated() {
        assert_eq!(
            replacements("x = f'{a + b}'\n", Arithmetic),
            others("a", "+", "b")
        );
    }

    // Options, ordering, spans.

    #[test]
    fn switched_off_mutators_are_not_found_or_skipped() {
        let options = FindOptions {
            off: vec![Arithmetic],
            ..FindOptions::default()
        };
        let got = find_mutants("x = a + b\nf'{a + b=}'\n", &options).unwrap();
        assert!(got.mutants.is_empty());
        assert!(got.skipped.is_empty());
    }
    #[test]
    fn skipped_lines_follow_the_line_filter() {
        let options = FindOptions {
            lines: Some(2..=2),
            ..FindOptions::default()
        };
        let got = find_mutants("f'{a + b=}'\nf'{a + b=}'\n", &options).unwrap();
        assert_eq!(got.skipped.len(), 11);
        assert!(got.skipped.iter().all(|s| s.line == 2));
    }
    #[test]
    fn ids_start_at_one_and_follow_source_order() {
        let got = all("def f(a, b):\n    if a < b:\n        return a + b\n    return a - b\n");
        let ids: Vec<u32> = got.iter().map(|m| m.id).collect();
        assert_eq!(ids, (1..=got.len() as u32).collect::<Vec<_>>());
        let starts: Vec<usize> = got.iter().map(|m| m.span.start).collect();
        assert!(starts.windows(2).all(|w| w[0] <= w[1]), "{starts:?}");
    }
    #[test]
    fn spans_are_exact_bytes_and_columns_count_characters() {
        let src = "s = 'é'; t = (a  +\n     b)\n";
        let m = of(src, Arithmetic).remove(0);
        assert_eq!(&src[m.span.start..m.span.end], "a  +\n     b");
        assert_eq!(m.original, "a + b");
        assert_eq!((m.line, m.column), (1, 15));
    }
    #[test]
    fn comments_inside_a_span_do_not_reach_the_replacement() {
        let m = of("x = (a +  # why\n     b)\n", Arithmetic).remove(0);
        assert!(!m.replacement.contains('#'), "{}", m.replacement);
        assert_eq!(
            m.replacement.split_whitespace().collect::<Vec<_>>(),
            ["a", "-", "b"]
        );
    }
    #[test]
    fn every_replacement_is_valid_python_in_parentheses() {
        let src = "def f(a, b, c):\n    if a < b <= c and not a:\n        return [a, b] if a else {1: a}\n    x = a is not b\n    return a\n";
        for m in all(src) {
            let wrapped = format!("({})\n", m.replacement);
            if m.replacement == "return None" || m.replacement == "never matches" {
                continue;
            }
            assert!(
                ruff_python_parser::parse_module(&wrapped).is_ok(),
                "{:?} does not parse",
                m.replacement
            );
        }
    }
    /// Whether the file, with the replacement typed over the span, is the same program as the
    /// one that is tested: the original where the replacement goes in brackets.
    fn reads_the_same(src: &str, m: &Mutant) -> bool {
        use ruff_python_ast::comparable::ComparableStmt;
        let put = |text: &str| format!("{}{}{}", &src[..m.span.start], text, &src[m.span.end..]);
        let typed = ruff_python_parser::parse_module(&put(&m.replacement));
        let tested = ruff_python_parser::parse_module(&put(&format!("({})", m.code())));
        let (Ok(typed), Ok(tested)) = (typed, tested) else {
            return false;
        };
        let tree = |parsed: &ruff_python_parser::Parsed<ruff_python_ast::ModModule>| {
            let tree: Vec<_> = parsed.suite().iter().map(ComparableStmt::from).collect();
            format!("{tree:?}")
        };
        tree(&typed) == tree(&tested)
    }

    fn every_expression_that_is_typed_reads_the_same(src: &str) {
        let options = FindOptions {
            strings: true,
            ..FindOptions::default()
        };
        let Ok(found) = find_mutants(src, &options) else {
            return;
        };
        for m in &found.mutants {
            let typed = m.place == Place::Expression && m.written.is_none();
            if typed && m.mutator != Mutator::Call {
                assert!(
                    reads_the_same(src, m),
                    "{} -> {} at {}:{}\n{src}",
                    m.original,
                    m.replacement,
                    m.line,
                    m.column
                );
            }
        }
    }

    #[test]
    fn a_replacement_that_would_be_read_in_another_way_has_brackets() {
        let numbers = replacements("X = 90 * 86400\n", Number);
        assert!(numbers.contains(&"(90 - 1)".to_string()), "{numbers:?}");
        assert!(numbers.contains(&"(86400 + 1)".to_string()), "{numbers:?}");
        // Alone it reads the same, so it has none.
        assert_eq!(replacements("X = 90\n", Number), ["90 + 1", "90 - 1"]);
        let src = "y = a ** 2\nz = -a\nw = a.real\nv = [a, b][0]\nf(a if b else c)\n";
        every_expression_that_is_typed_reads_the_same(src);
    }

    #[test]
    fn what_is_typed_reads_the_same_as_what_is_tested_in_every_kind_of_place() {
        for src in [
            "def f(a, b=1 + 2, *c, d=3, **e):\n    return a * 3 - b ** 2\n",
            "x = a if b else c\ny = not a and b or c\nz = a < b < c\n",
            "x = [i * 2 for i in r if i > 1 and i < 9]\ny = {k: v + 1 for k, v in d.items()}\n",
            "x = a[1:2, ::3]\ny = lambda q=1: q * 2\nz = (yield_ := 5) * 2\n",
            "print(a, *b, c=d + 1, **e)\nf(x for x in y if x > 0)\n",
            "async def f(a):\n    await g(a * 2)\n    async for i in a: pass\n    return -a ** 2\n",
            "x = f'{a * 2}' + f'{b!r:>{w + 1}}'\ny = 1 .real + 2.5.real\n",
            "if a == 1 or b != 2:\n    pass\nelif c > 3:\n    pass\nwhile d < 4: d += 1\n",
            "with open(a + b) as f, g(c) as h:\n    pass\nfor i in range(10 * 2): pass\n",
            "class A(B, metaclass=M):\n    x: int = 5 * 5\n    def m(self) -> int: return self.x ** 2\n",
            "match a:\n    case 1 | 2 if b > 3:\n        pass\n    case [x, y]:\n        pass\n",
            "try:\n    pass\nexcept (A, B) as e:\n    raise C(1 + 2) from e\nassert a == b, 'x' + 'y'\n",
            "x = a; y = b * 2; z = c if d else e\ndel a[0], b\nglobal_ = 1 << 3 | 4 & 5 ^ 6\n",
            "x = 'a' 'b' % c\ny = b'a' + b'b'\nz = a @ b // c % d\nw = ~a + -b\n",
        ] {
            every_expression_that_is_typed_reads_the_same(src);
        }
    }

    #[test]
    fn what_is_typed_reads_the_same_as_what_is_tested_in_the_files_of_the_tests() {
        fn visit(dir: &std::path::Path, files: &mut Vec<std::path::PathBuf>) {
            for entry in std::fs::read_dir(dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    visit(&path, files);
                } else if path.extension().is_some_and(|e| e == "py") {
                    files.push(path);
                }
            }
        }
        let mut files = Vec::new();
        for dir in ["tests", "bench", "src/python"] {
            visit(
                &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(dir),
                &mut files,
            );
        }
        assert!(files.len() > 20, "{}", files.len());
        files.sort();
        for file in files {
            let src = std::fs::read_to_string(&file).unwrap_or_default();
            // Each replacement parses the whole file twice.
            if src.len() <= 6000 {
                every_expression_that_is_typed_reads_the_same(&src);
            }
        }
    }

    #[test]
    fn syntax_error_carries_a_message() {
        let Err(FindError::Syntax(e)) = find("def f(:\n") else {
            panic!("accepted");
        };
        assert_eq!(e.line, 1);
        assert!(!e.message.is_empty());
    }

    // Review round 1.

    #[test]
    fn a_comment_between_the_words_of_an_operator_is_removed() {
        assert_eq!(
            replacements("x = (a not  # why\n  in b)\n", Equality),
            ["a in b"]
        );
        assert_eq!(
            replacements("x = (a is  # why\n  not b)\n", Equality)[0],
            "a is b"
        );
        assert_eq!(
            normalise(&replacements("x = (a and  # why\n  b)\n", Logic)[0]),
            "a or b"
        );
    }

    struct Nodes(Vec<Expr>);
    impl<'a> ruff_python_ast::visitor::Visitor<'a> for Nodes {
        fn visit_expr(&mut self, expr: &'a Expr) {
            self.0.push(expr.clone());
            ruff_python_ast::visitor::walk_expr(self, expr);
        }
    }

    /// The two texts differ in one token, which is an operator in both.
    fn one_operator_typed_over(original: &str, replacement: &str) {
        let words = |text: &str| -> Vec<String> { text.split(' ').map(str::to_string).collect() };
        let (before, after) = (words(original), words(replacement));
        assert_eq!(before.len(), after.len(), "{original} -> {replacement}");
        let changed: Vec<_> = before.iter().zip(&after).filter(|(a, b)| a != b).collect();
        assert_eq!(changed.len(), 1, "{original} -> {replacement}");
        for word in [changed[0].0, changed[0].1] {
            assert!(BINARY.iter().any(|op| op.as_str() == word), "{word}");
        }
    }

    /// Every logic, boundary and equality mutant of `expr` parses to the original node with
    /// only its operator changed. An arithmetic one is what Python reads when only the
    /// operator is typed over.
    fn only_the_operator_changes(expr: &str) {
        use ruff_python_ast::comparable::{ComparableExpr, ComparableStmt};
        use ruff_python_ast::visitor::Visitor;
        let src = format!("x = {expr}\n");
        let module = ruff_python_parser::parse_module(&src).unwrap();
        let mut nodes = Nodes(Vec::new());
        nodes.visit_body(module.suite());
        let mutants: Vec<Mutant> = all(&src)
            .into_iter()
            .filter(|m| matches!(m.mutator, Arithmetic | Logic | Boundary | Equality))
            .collect();
        assert!(!mutants.is_empty(), "no mutants for {expr}");
        for m in mutants {
            let node = nodes
                .0
                .iter()
                .find(|n| n.start().to_usize() == m.span.start && n.end().to_usize() == m.span.end)
                .unwrap_or_else(|| panic!("no node at {:?} for {expr}", m.span));
            if matches!(node, Expr::UnaryOp(_)) && m.mutator != Arithmetic {
                continue; // `not x` to `x` is not an operator swap
            }
            let replaced = ruff_python_parser::parse_expression(&m.replacement)
                .unwrap_or_else(|e| panic!("{} does not parse: {e}", m.replacement))
                .into_expr();
            let expected = match (node, &replaced) {
                (Expr::BinOp(_) | Expr::UnaryOp(_), _) if m.mutator == Arithmetic => {
                    let (before, after) = (&src[..m.span.start], &src[m.span.end..]);
                    let same = |one: &str, other: &str| {
                        let one = ruff_python_parser::parse_module(one).unwrap();
                        let other = ruff_python_parser::parse_module(other).unwrap();
                        let mut pairs = one.suite().iter().zip(other.suite());
                        pairs.all(|(a, b)| ComparableStmt::from(a) == ComparableStmt::from(b))
                    };
                    if same(
                        &format!("{before}{}{after}", m.replacement),
                        &format!("{before}({}){after}", m.replacement),
                    ) && m.replacement.matches('(').count() == m.original.matches('(').count()
                    {
                        one_operator_typed_over(&m.original, &m.replacement);
                        continue;
                    }
                    // Not as typed: the same operands under another operator.
                    let (Expr::BinOp(before), Expr::BinOp(after)) = (node, &replaced) else {
                        panic!("{expr}: {}", m.replacement);
                    };
                    assert_ne!(before.op, after.op, "for {expr}");
                    let mut changed = before.clone();
                    changed.op = after.op;
                    Expr::BinOp(changed)
                }
                (Expr::Compare(before), Expr::Compare(after)) => {
                    assert_eq!(before.ops.len(), after.ops.len());
                    let differing = before
                        .ops
                        .iter()
                        .zip(&after.ops)
                        .filter(|(a, b)| a != b)
                        .count();
                    assert_eq!(differing, 1, "for {expr}: {}", m.replacement);
                    let mut changed = before.clone();
                    changed.ops = after.ops.clone();
                    Expr::Compare(changed)
                }
                (Expr::BoolOp(before), Expr::BoolOp(after)) => {
                    // `or` to `and` may regroup, the result is the same. An `and` in front of
                    // an `or` becomes part of that one.
                    if before.op == after.op {
                        let words = m.original.split(' ').zip(m.replacement.split(' '));
                        let changed: Vec<_> = words.filter(|(a, b)| a != b).collect();
                        assert_eq!(changed, [("and", "or")], "for {expr}");
                    }
                    continue;
                }
                _ => panic!("{expr}: {:?} became {}", m.mutator, m.replacement),
            };
            assert_eq!(
                ComparableExpr::from(&expected),
                ComparableExpr::from(&replaced),
                "grouping changed for {expr}: {}",
                m.replacement
            );
        }
    }

    #[test]
    fn every_arithmetic_swap_changes_only_the_operator() {
        for expr in [
            "a < b < c",
            "a == b < c",
            "(a not in b) == c",
            "a is not b",
            "a and b or c",
            "not a == b",
            "a | b | c | d",
            "(a | b) ^ c | d",
            "a + b",
            "a - b",
            "a * b",
            "a / b",
            "a // b",
            "a % b",
            "a ** b",
            "a & b",
            "a | b",
            "a << b",
            "a >> b",
            "a | b | c",
            "a | b ^ c",
            "a ^ b | c",
            "a & b | c",
            "(a | b) | c",
            "a + b - c",
            "a - (b + c)",
            "a * b / c",
            "a ** b ** c",
            "a % b * c",
            "a << b >> c",
            "a + b * c",
            "a * b + c",
            "a - b - c",
            "a // b * c",
            "a - b + c",
            "a ** -b",
            "-a ** b * c",
            "-a * ~b ** c - d",
            "a ^ b - c | d << e & f",
            "a ** b ** c * d",
            "a * (b + c) ** d",
        ] {
            only_the_operator_changes(expr);
        }
    }

    #[test]
    fn only_a_direct_logger_receiver_is_ignored() {
        let ignored = "self.logger.info(a + 1)\naudit_log.warning(a + 1)\nLOG.info(a + 1)\nlogging.info(a + 1)\nlog.info(a + 1)\nlogger.info(a + 1)\nself.app_logger.debug(a + 1)\n";
        assert!(none(ignored, Call), "{:?}", all(ignored));
        let mutated = "catalog.price(a + b)\ndialog.open()\nself.catalog.items.append(a + b)\nblog.post(a + b)\nself.logger.child.info(a + b)\n";
        assert_eq!(of(mutated, Call).len(), 5);
        assert_eq!(of(mutated, Arithmetic).len(), 4 * 11);
    }

    #[test]
    fn print_and_warn_stay_ignored() {
        assert!(none("print(a + b)\nwarnings.warn(a + b)\n", Call));
    }

    #[test]
    fn only_what_is_worked_out_for_dunder_all_is_mutated() {
        let lists = "__all__ = ['a']\n__all__: list[str] = ['a']\n__all__ += ['a']\n__all__.extend(['a'])\n";
        assert_eq!(with_strings(lists), []);
        for src in [
            "__all__ = ['a'] + b\n",
            "__all__ += ['a'] + b\n",
            "__all__.extend(['a'] + b)\n",
        ] {
            let made = with_strings(src);
            assert!(made.iter().all(|m| m.mutator == Arithmetic), "{made:?}");
            assert_eq!(made.len(), 11);
        }
    }

    #[test]
    fn a_backslash_continuation_still_shares_the_logical_line() {
        let src = "y = 1\nx = 0\nif y: \\\n    x += 1\n";
        assert!(none(src, Assignment));
        assert_eq!(skipped(src), [(4, Assignment)]);
        let src = "def f(x): \\\n    g(x); h(x)\n";
        assert!(none(src, Block));
        assert_eq!(skipped(src), [(2, Block)]);
    }

    #[test]
    fn statements_after_blank_lines_comments_and_dedents_have_their_own_line() {
        let src = "def f(x):\n    if x:\n        x += 1\n\n    # note\n    x -= 1\n";
        assert_eq!(of(src, Assignment).len(), 2);
        assert!(find(src).unwrap().skipped.is_empty());
    }

    #[test]
    fn a_semicolon_after_the_statement_shares_the_line() {
        assert_eq!(skipped("x = 0\nx += 1; y = 2\n"), [(2, Assignment)]);
    }

    #[test]
    fn same_start_orders_outer_first_then_by_mutator_within_a_node() {
        // One comparison node gives Boundary and Equality mutants. The chain lists
        // its operators left to right, but the finder orders them by mutator.
        let order: Vec<Mutator> = all("x = a == b < c\n")
            .into_iter()
            .map(|m| m.mutator)
            .collect();
        assert_eq!(order, [[Boundary; 7], [Equality; 7]].concat());
        // Outer before inner wins over mutator order: Return is declared after Arithmetic.
        let order: Vec<Mutator> = all("def f(a, b):\n    x = a\n    return a + b\n")
            .into_iter()
            .map(|m| m.mutator)
            .collect();
        assert_eq!(order[..2], [Block, Return]);
        assert_eq!(order[2..], [Arithmetic; 11]);
    }

    // any, all, min, max.

    #[test]
    fn any_all_min_max_swap_with_their_partner() {
        let src = "a = any(x)\nb = all(x)\nc = min(x)\nd = max(x, y)\n";
        assert_eq!(
            pairs(src, Logic),
            [
                pair("any", "all"),
                pair("all", "any"),
                pair("min", "max"),
                pair("max", "min")
            ]
        );
    }
    #[test]
    fn a_keyword_does_not_stop_min_and_max() {
        let src = "a = min(x, key=len)\nb = max(x, default=0)\n";
        assert_eq!(pairs(src, Logic), [pair("min", "max"), pair("max", "min")]);
    }
    #[test]
    fn only_the_bare_name_is_swapped() {
        let src = "a = x.min()\nb = np.any(x)\nc = any\nd = f(min)\n";
        assert!(none(src, Logic));
    }
    #[test]
    fn star_arguments_cannot_be_judged() {
        let src = "a = min(*xs)\nb = max(**kw)\nc = any(*xs)\nd = all(x, **kw)\n";
        assert!(none(src, Logic));
    }
    #[test]
    fn a_call_without_arguments_is_left_alone() {
        assert!(none("a = any()\nb = min()\n", Logic));
    }
    #[test]
    fn a_name_bound_in_the_file_is_not_the_built_in() {
        let bound = [
            "def min(a):\n    return a\n",
            "async def max(a):\n    return a\n",
            "class any:\n    pass\n",
            "all = lambda x: x\n",
            "min: int = 3\n",
            "import max\n",
            "import numpy as max\n",
            "from numpy import min\n",
            "from numpy import amin as min\n",
            "def f(any):\n    pass\n",
            "def f(*all):\n    pass\n",
            "def f(**min):\n    pass\n",
            "def f(*, max=1):\n    pass\n",
            "g = lambda min: min\n",
            "for min in xs:\n    pass\n",
            "with open(p) as max:\n    pass\n",
            "y = [any for any in xs]\n",
            "if (all := f()):\n    pass\n",
            "try:\n    pass\nexcept E as min:\n    pass\n",
            "def f():\n    global any\n    any = 1\n",
            "def f():\n    nonlocal all\n",
            "match v:\n    case [min, _]:\n        pass\n",
            "match v:\n    case [_, *max]:\n        pass\n",
            "match v:\n    case {'k': 1, **any}:\n        pass\n",
            "match v:\n    case 1 as all:\n        pass\n",
            "del min\n",
            "def f[min]():\n    pass\n",
            "class A:\n    min = 1\n",
        ];
        for binding in bound {
            // The call of the name that the binding is about.
            let name = ["any", "all", "min", "max"]
                .into_iter()
                .find(|name| binding.contains(name))
                .unwrap();
            let src = format!("{binding}x = {name}(a)\n");
            assert!(none(&src, Logic), "{binding}");
        }
        let star = "from m import *\nx = any(a)\ny = all(a)\nz = min(a)\nw = max(a)\n";
        assert!(none(star, Logic));
    }
    #[test]
    fn binding_one_name_leaves_the_others() {
        let src = "def min(a):\n    return a\nx = max(a)\ny = min(a)\n";
        assert_eq!(pairs(src, Logic), [pair("max", "min")]);
    }

    // continue.

    #[test]
    fn continue_becomes_break() {
        let src = "for i in x:\n    if i:\n        continue\n    f(i)\n";
        let got = of(src, Branch);
        assert_eq!(got.len(), 1);
        assert_eq!(
            (got[0].original.as_str(), got[0].replacement.as_str()),
            ("continue", "break")
        );
        assert_eq!(got[0].line, 3);
        let at = src.find("continue").unwrap();
        let statement = Span {
            start: at,
            end: at + 8,
        };
        assert_eq!(got[0].place, Place::Statement { statement });
        assert_eq!(got[0].span, statement);
    }
    #[test]
    fn continue_in_try_and_in_a_loop_with_else_is_found() {
        let src = "for i in x:\n    try:\n        f(i)\n    except E:\n        continue\nelse:\n    g()\nwhile n:\n    continue\n";
        assert_eq!(
            of(src, Branch).iter().map(|m| m.line).collect::<Vec<_>>(),
            [5, 9]
        );
    }
    #[test]
    fn continue_on_a_shared_line_is_skipped() {
        let src = "for i in x:\n    if i: continue\n    f(i)\n";
        assert!(none(src, Branch));
        assert_eq!(skipped(src), [(2, Branch)]);
        let src = "for i in x:\n    f(i); continue\n";
        assert!(none(src, Branch));
        assert_eq!(skipped(src), [(2, Branch)]);
        let src = "for i in x:\n    continue; f(i)\n";
        assert!(none(src, Branch));
        assert_eq!(skipped(src), [(2, Branch)]);
    }
    #[test]
    fn continue_that_leaves_a_finally_block_is_skipped() {
        // Python 3.14 warns about break and continue that leave a finally block, and
        // an error there would show on a line the mutant added.
        let src = "for i in x:\n    try:\n        f(i)\n    finally:\n        if i:\n            continue\n";
        assert!(none(src, Branch));
        assert_eq!(skipped(src), [(6, Branch)]);
    }
    #[test]
    fn continue_in_a_loop_inside_finally_is_found() {
        let src = "try:\n    f()\nfinally:\n    for i in x:\n        continue\n";
        assert_eq!(of(src, Branch).len(), 1);
        // The else of that loop belongs to the loop around it.
        let src = "for j in y:\n    try:\n        f()\n    finally:\n        for i in x:\n            pass\n        else:\n            continue\n";
        assert!(none(src, Branch));
        assert_eq!(skipped(src), [(8, Branch)]);
        // A function made in a finally block is its own place.
        let src = "for j in y:\n    try:\n        f()\n    finally:\n        def g():\n            for i in x:\n                continue\n";
        assert_eq!(of(src, Branch).len(), 1);
    }
    #[test]
    fn continue_in_try_body_of_a_finally_is_found() {
        let src = "for j in y:\n    try:\n        continue\n    finally:\n        g()\n";
        assert_eq!(of(src, Branch).len(), 1);
    }

    // Number defaults.

    fn with_defaults(src: &str) -> Vec<Mutant> {
        let options = FindOptions {
            number_defaults: true,
            ..FindOptions::default()
        };
        find_mutants(src, &options)
            .unwrap()
            .mutants
            .into_iter()
            .filter(|m| m.mutator == Number)
            .collect()
    }
    fn default_pairs(src: &str) -> Vec<(String, String)> {
        with_defaults(src)
            .into_iter()
            .map(|m| (m.original, m.replacement))
            .collect()
    }
    #[test]
    fn number_defaults_need_the_option() {
        let src = "def f(limit=20, *, k=3):\n    pass\ng = lambda n=5: n\n";
        let options = FindOptions {
            number_defaults: false,
            ..FindOptions::default()
        };
        let without: Vec<Mutant> = find_mutants(src, &options).unwrap().mutants;
        // Every number is mutated either way; only the option marks them as defaults.
        assert_eq!(without.len(), 6);
        assert!(without.iter().all(|m| !m.default_value));
        assert!(with_defaults(src).iter().all(|m| m.default_value));
        assert_eq!(with_defaults(src).len(), 6);
    }
    #[test]
    fn numbers_as_defaults_get_one_added_and_one_taken_off() {
        let src =
            "def f(a, limit=20, ratio=0.5, off=-1, big=1_000, z=0, *, k=3, w=+2):\n    pass\n";
        assert_eq!(
            default_pairs(src),
            both_pairs(&["20", "0.5", "-1", "1_000", "0", "3", "+2"])
        );
        assert!(with_defaults(src).iter().all(|m| m.default_value));
    }
    #[test]
    fn positional_only_and_lambda_defaults_are_found() {
        let src = "def f(a=1, /, b=2):\n    pass\ng = lambda x, y=7, *, z=-2: x\n";
        assert_eq!(default_pairs(src), both_pairs(&["1", "2", "7", "-2"]));
    }
    #[test]
    fn only_a_number_by_itself_is_a_default_mutant() {
        let src =
            "def f(a=None, b=True, c='x', d=1 + 2, e=(3), g=[1], h=len(x), i=-x):\n    pass\n";
        // `(3)` is still the number 3. The numbers of `1 + 2` and `[1]` are numbers in
        // an expression, not a default value by themselves.
        let mut expected = both_pairs(&["1"]);
        expected.extend(braced(&["2"]).into_iter().map(|r| pair("2", &r)));
        expected.extend(both_pairs(&["3", "1"]));
        assert_eq!(default_pairs(src), expected);
        let defaults: Vec<bool> = with_defaults(src).iter().map(|m| m.default_value).collect();
        assert_eq!(
            defaults,
            [false, false, false, false, true, true, false, false]
        );
    }
    #[test]
    fn a_number_in_a_default_call_is_not_a_default_value() {
        // That is an argument, and the number rule for arguments is its own.
        let src = "def f(a=g(5)):\n    pass\n";
        let got = with_defaults(src);
        assert_eq!(got.len(), 2);
        assert!(got.iter().all(|m| !m.default_value));
    }
    #[test]
    fn a_number_that_is_not_a_default_is_not_one() {
        let got = of("def f(a):\n    return a < 3\n", Number);
        assert_eq!(got.len(), 2);
        assert!(got.iter().all(|m| !m.default_value));
    }
    #[test]
    fn number_defaults_follow_the_off_list_and_the_line_filter() {
        let src = "def f(a=1):\n    pass\ndef g(b=2):\n    pass\n";
        let options = FindOptions {
            number_defaults: true,
            off: vec![Number],
            ..FindOptions::default()
        };
        assert!(find_mutants(src, &options).unwrap().mutants.is_empty());
        let options = FindOptions {
            number_defaults: true,
            lines: Some(3..=3),
            ..FindOptions::default()
        };
        let found = find_mutants(src, &options).unwrap().mutants;
        assert_eq!(found.len(), 2);
        assert!(found.iter().all(|m| m.original == "2"));
    }
    #[test]
    fn a_default_in_a_call_argument_lambda_is_changed_as_a_whole() {
        let src = "f(lambda n=-3: n)\n";
        assert_eq!(default_pairs(src), both_pairs(&["-3"]));
    }
    #[test]
    fn number_defaults_belong_to_the_outer_scope() {
        let src = "class A:\n    def f(self, n=4):\n        pass\n";
        assert_eq!(with_defaults(src)[0].function, "A");
    }
}
