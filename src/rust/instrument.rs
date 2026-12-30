//! Writes every mutant into one copy of the source, each behind a runtime switch.
//!
//! As for the other languages, the tree only says where text goes: the output is the source
//! itself with text put in, so what was there stays, on the line where it was. Only the word
//! `const` of a function and the words of an `if let` make way for something else.
//!
//! Whether all of it compiles only the compiler knows, since nothing here knows a type. So the
//! output also says which of its bytes belong to which mutant.
//!
//! A pattern cannot hold a switch, and a guard can. So a pattern that takes less stays as it is, and
//! the guard sends away what the changed one would not take. It looks at the value again, which a
//! guard may do before anything is moved out of it. It never does so by another name when the value
//! has one: `ref a @ (..)` holds all of the value, so a closure would take all of it along, and
//! nothing can be moved out of it. A temporary has no name, so there it is the only way.
//!
//! One thing is different with every switch off: what an expression with a switch makes on the way
//! and does not give back, such as the guard of a lock, goes away at the end of that expression and
//! not at the end of the statement.

mod places;

use super::cargo::Edition;
use super::find::splice;
use super::parse::{Parsed, STACK_BYTES, read};
use crate::find::Found;
use crate::mutant::{Gone, Mutant, Mutator, Place, Span};
use crate::stack::on_stack;
use crate::switches::LeftOut;
use places::{Around, Pattern, Places};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

/// What a round of the build has taken out.
#[derive(Debug, Default, Clone)]
pub struct Without {
    pub mutants: BTreeSet<u32>,
    /// Functions, by the offset of their `const` in the original source, that have to keep it.
    pub keep_const: BTreeSet<usize>,
}

/// Bytes of the written source that belong to a change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Piece {
    pub at: Range<usize>,
    pub id: u32,
    /// Otherwise it is what was there, with a switch of this change around it.
    pub is_new_code: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Function {
    /// In the written source, from the first word of the function to the end of its body.
    pub at: Range<usize>,
    /// Where its `const` is in the original source, also when it is taken out of the written one.
    pub const_at: Option<usize>,
    /// Those with a switch in it, without the ones of a function in it.
    pub mutants: Vec<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Instrumented {
    /// Every line of the original is on the line it was on.
    pub source: String,
    /// The mutants that have a switch in `source`, in id order.
    pub switched: Vec<u32>,
    /// The ones that have none, in id order.
    pub left_out: Vec<LeftOut>,
    /// In the order of the written source.
    pub pieces: Vec<Piece>,
    /// All functions with a body, in the order of the source.
    pub functions: Vec<Function>,
    /// It can leave something behind for the next test, see `kept`.
    pub has_statics: bool,
}

const NO_THREAD: &str = "cannot start a thread with enough stack to read the file";
/// A fault of Chaos, since the mutants come from the same source.
const BREAKS_FILE: &str = "the file cannot be read with it";
const NOT_FOUND: &str = "not in the source";
pub(super) const NO_COMPILE: &str = "the code does not compile with it";
/// Then it can be the switch: something goes away at its end, or is moved or gets its first value
/// only when the change is off.
pub(super) const NO_COMPILE_BEHIND: &str =
    "the code does not compile with it, or not with a switch for it";
/// Only the build finds this out.
pub(super) const KEEPS_CONST: &str = "a constant uses this function";
const IN_ASSERT: &str = "a failed assert shows its code";
const TOO_LARGE: &str = "in an assert with too much code in it";
const TOO_LONG_BEHIND: &str = "in the head of something with too much code in it";
const WORKS_ON_COPY: &str = "a switch would change a copy here";

const OLD_LET: &str =
    "before edition 2024 a `let` of a `while` or beside other tests cannot hold a switch";

const TAKES_MORE: &str = "a switch would take more of the value into the `move` closure";

const TOO_OFTEN: &str = "in code that would be there too many times, once for each change in it";

/// Whether a change has no switch for a reason that is in the source alone.
pub(super) fn is_of_source(reason: &str) -> bool {
    let known = [
        IN_ASSERT,
        OLD_LET,
        TAKES_MORE,
        TOO_LARGE,
        TOO_LONG_BEHIND,
        TOO_OFTEN,
        WORKS_ON_COPY,
    ];
    known.contains(&reason)
}

/// The most code of an `assert!` that is written once more for each change in it.
const MAX_ASSERT: usize = 10_000;
/// The most that all changes together write of the same code around them, and of all such code in a
/// file. A copy is one line, and the compiler shows the whole line for each switch in it. So the time
/// for a table goes up with the square of this.
const MAX_COPIES: usize = 250_000;
const MAX_ALL_COPIES: usize = 1_000_000;
/// The same for what the guard of one pattern looks at. That can have far more switches in it than
/// any code has around it.
const MAX_GUARD: usize = 50_000;
/// About what a switch adds to that.
const SWITCH: usize = 60;
/// The value that a pattern looks at, when it has no name of its own.
const SEEN: &str = "chaos_seen";

/// Puts the mutants of `found` into `source`. Both must come from the same `find_mutants` call.
/// Which ones get no switch does not depend on `token`, the number of this build that each switch
/// tells the helper, and on `edition` only for a pattern of a `while let`.
pub fn instrument(
    source: &str,
    found: &Found,
    without: &Without,
    token: u32,
    edition: Edition,
) -> Instrumented {
    let mutants = &found.mutants;
    on_stack(STACK_BYTES, || {
        let parsed = read(source).map_err(|_| BREAKS_FILE)?;
        let writer = Writer {
            source,
            places: Places::of(&parsed.file),
            parsed: &parsed,
            token,
            edition,
        };
        Ok(writer.instrument(mutants, without))
    })
    .unwrap_or(Err(NO_THREAD))
    .unwrap_or_else(|reason| Instrumented {
        source: source.to_string(),
        switched: Vec::new(),
        left_out: (mutants.iter())
            .map(|m| LeftOut { id: m.id, reason })
            .collect(),
        pieces: Vec::new(),
        functions: Vec::new(),
        has_statics: false,
    })
}

/// Text that is put in, and the mutant that it belongs to.
#[derive(Debug, Clone)]
struct New {
    text: String,
    id: Option<u32>,
}

impl New {
    fn of(id: u32, text: String) -> New {
        New { text, id: Some(id) }
    }

    fn plain(text: &str) -> New {
        New {
            text: text.to_string(),
            id: None,
        }
    }
}

/// Text to put around a span.
#[derive(Debug)]
struct Edit {
    span: Span,
    open: Vec<New>,
    close: Vec<New>,
    /// The new text takes the place of what is there.
    replaces: bool,
    /// The mutants whose switch is around what is there.
    ids: Vec<u32>,
    /// The function that this is.
    function: Option<usize>,
    /// It changes the words of what it is around, so all others around the same go around it.
    is_innermost: bool,
}

impl Edit {
    fn new(span: Span) -> Edit {
        Edit {
            span,
            open: Vec::new(),
            close: Vec::new(),
            replaces: false,
            ids: Vec::new(),
            function: None,
            is_innermost: false,
        }
    }

    fn at(at: usize, open: New) -> Edit {
        Edit {
            open: vec![open],
            ..Edit::new(Span { start: at, end: at })
        }
    }

    fn instead_of(span: Span, open: New) -> Edit {
        Edit {
            open: vec![open],
            replaces: true,
            ..Edit::new(span)
        }
    }

    fn around(span: Span, id: u32, open: String, close: String) -> Edit {
        Edit {
            open: vec![New::of(id, open)],
            close: vec![New::of(id, close)],
            ids: vec![id],
            ..Edit::new(span)
        }
    }
}

/// How a mutant is written.
enum Plan {
    /// Instead of the expression `around`: the one that is changed, or one around it.
    Expression { around: Span, code: String },
    /// Text that is the same whatever other mutants there are.
    Edits(Vec<Edit>),
    /// With all others of the pattern that starts here.
    Pattern(usize),
    /// The `if let` whose `let` starts here never matches, and becomes a `match` for that. The
    /// changes of its pattern go into the same one.
    Match(usize),
}

struct Writer<'s> {
    source: &'s str,
    parsed: &'s Parsed,
    places: Places,
    token: u32,
    edition: Edition,
}

impl Writer<'_> {
    fn instrument(&self, mutants: &[Mutant], without: &Without) -> Instrumented {
        let mut functions = vec![Vec::new(); self.places.functions.len()];
        let (mut left_out, mut switched) = (Vec::new(), Vec::new());
        let mut edits = Vec::new();
        let mut switches: BTreeMap<(usize, usize), Vec<(u32, String)>> = BTreeMap::new();
        let mut patterns: BTreeMap<usize, Vec<&Mutant>> = BTreeMap::new();
        let mut as_match: BTreeMap<usize, u32> = BTreeMap::new();
        // The patterns that have a guard now.
        let mut guarded = BTreeSet::new();
        let too_often = self.too_often(mutants);
        for m in mutants {
            let function = self.places.function_of(m.span);
            match self.plan_unless(m, function, without, &too_often) {
                Err(reason) => {
                    left_out.push(LeftOut { id: m.id, reason });
                    continue;
                }
                Ok(Plan::Edits(own)) => {
                    if let Place::MatchCase { guard: None, .. } = m.place {
                        guarded.insert(m.span.start);
                    }
                    edits.extend(own);
                }
                Ok(Plan::Pattern(start)) => patterns.entry(start).or_default().push(m),
                Ok(Plan::Match(start)) => {
                    as_match.insert(start, m.id);
                }
                Ok(Plan::Expression { around, code }) => {
                    let key = (around.start, around.end);
                    switches.entry(key).or_default().push((m.id, code));
                }
            }
            switched.push(m.id);
            if let Some(function) = function {
                functions[function].push(m.id);
            }
        }
        for (start, changes) in &patterns {
            let pattern = &self.places.patterns[start];
            let alone = pattern.r#let.map(|it| it.start);
            if let Some(start) = alone.filter(|_| self.edition != Edition::E2024) {
                let never = as_match.remove(&start);
                edits.extend(self.as_match(start, never, Some((pattern, changes))));
            } else {
                edits.extend(self.narrowed(pattern, changes, guarded.contains(start)));
            }
        }
        for (start, id) in as_match {
            edits.extend(self.as_match(start, Some(id), None));
        }
        edits.extend(
            (switches.into_iter())
                .map(|((start, end), codes)| self.switch(Span { start, end }, codes)),
        );
        for (index, (place, mutants)) in self.places.functions.iter().zip(&functions).enumerate() {
            edits.push(Edit {
                function: Some(index),
                ..Edit::new(place.span)
            });
            // A switch reads what the process was told, which a constant cannot do.
            if let (Some(word), false) = (place.constant, mutants.is_empty()) {
                edits.push(Edit::instead_of(word, New::plain("")));
            }
        }
        let written = write(self.source, edits, functions.len());
        Instrumented {
            source: written.source,
            switched,
            left_out,
            pieces: written.pieces,
            functions: (self.places.functions.iter())
                .zip(functions)
                .zip(written.functions)
                .map(|((place, mutants), at)| Function {
                    at,
                    const_at: place.constant.map(|word| word.start),
                    mutants,
                })
                .collect(),
            has_statics: self.places.has_statics,
        }
    }

    fn plan_unless(
        &self,
        m: &Mutant,
        function: Option<usize>,
        without: &Without,
        too_often: &BTreeSet<u32>,
    ) -> Result<Plan, &'static str> {
        let constant = function.and_then(|function| self.places.functions[function].constant);
        if constant.is_some_and(|word| without.keep_const.contains(&word.start)) {
            return Err(KEEPS_CONST);
        }
        if too_often.contains(&m.id) {
            return Err(TOO_OFTEN);
        }
        if without.mutants.contains(&m.id) {
            let is_part = self.places.can_lose_what_it_gives(m.span);
            return Err(if is_part || self.is_skipped(m) {
                NO_COMPILE_BEHIND
            } else {
                NO_COMPILE
            });
        }
        self.plan(m)
    }

    /// The changes for which there is no room left in `MAX_COPIES`. What a round takes out counts as
    /// well, so that the same ones are left out in each round.
    fn too_often(&self, mutants: &[Mutant]) -> BTreeSet<u32> {
        let (mut of_each, mut of_all) = (BTreeMap::new(), 0);
        let mut left_out = BTreeSet::new();
        // A row of alternatives or a range is written once for all changes in it.
        let (mut of_pattern, mut fits) = (BTreeMap::new(), BTreeMap::new());
        for m in mutants {
            if let Place::Pattern { whole, .. } = m.place
                && self.places.assert_around(m.span).is_none()
                && let Some((part, size)) = self.size_in_guard(m, whole)
            {
                let is_in = *fits.entry(part).or_insert_with(|| {
                    let of_this = of_pattern.entry(whole.start).or_insert(0);
                    let fits = *of_this + size <= MAX_GUARD && of_all + size <= MAX_ALL_COPIES;
                    if fits {
                        *of_this += size;
                        of_all += size;
                    }
                    fits
                });
                if !is_in {
                    left_out.insert(m.id);
                }
                continue;
            }
            let around = match (self.places.assert_around(m.span), m.place) {
                (Some(assert), _) if assert.end - assert.start <= MAX_ASSERT => assert,
                (None, Place::Expression) => match self.places.around(m.span) {
                    Around::At(around) if around != m.span => around,
                    _ => continue,
                },
                _ => continue,
            };
            let size = around.end - around.start;
            let of_this = of_each.entry((around.start, around.end)).or_insert(0);
            if *of_this + size > MAX_COPIES || of_all + size > MAX_ALL_COPIES {
                left_out.insert(m.id);
            } else {
                *of_this += size;
                of_all += size;
            }
        }
        left_out
    }

    /// What part of the guard a change of a pattern is in, and about how much code that is.
    fn size_in_guard(&self, m: &Mutant, whole: Span) -> Option<((usize, usize, bool), usize)> {
        let size = |span: Span| span.end - span.start;
        let shape = &self.places.patterns.get(&whole.start)?.shape;
        let key = |span: Span, is_row| (span.start, span.end, is_row);
        if !is_alternative(m) {
            // Each row around it is there without the alternative that it is in.
            let around = (shape.rows.iter()).filter(|row| row.case_with(m.span).is_some());
            let copies = around.count() + 4;
            return Some((key(m.span, false), copies * size(whole) + 2 * SWITCH));
        }
        let row = (shape.rows.iter()).find(|row| row.cases.contains(&m.span))?;
        let around = size(whole) - size(row.span);
        let of_all: usize = (row.cases.iter())
            .map(|case| 2 * (around + size(*case)) + SWITCH)
            .sum();
        Some((key(row.span, true), of_all))
    }

    /// Whether it leaves a statement out, which is written as `if !on { .. }`.
    fn is_skipped(&self, m: &Mutant) -> bool {
        let is_statement = matches!(m.place, Place::Statement { .. });
        let is_alone = self.places.assert_around(m.span).is_none();
        is_statement && is_alone && m.mutator != Mutator::Condition
    }

    fn on(&self, id: u32) -> String {
        let number = u64::from(self.token) << 32 | u64::from(id);
        format!("::chaos_rt::on({number:#x})")
    }

    fn with(&self, around: Span, change: Span, code: &str) -> String {
        splice(
            self.source,
            &self.parsed.tokens,
            around,
            &[(change, code.to_string())],
        )
    }

    fn plan(&self, m: &Mutant) -> Result<Plan, &'static str> {
        if let Some(assert) = self.places.assert_around(m.span) {
            return self.in_an_assert(m, assert);
        }
        let on = self.on(m.id);
        let edits = match m.place {
            Place::Expression => {
                let around = match self.places.around(m.span) {
                    Around::At(around) => around,
                    Around::TooLong => return Err(TOO_LONG_BEHIND),
                    Around::Copy => return Err(WORKS_ON_COPY),
                };
                let code = if let Some(indexed) = self.places.indexed(m.span)
                    && around == m.span
                {
                    self.shown_to_the_compiler(m, &on, indexed)
                } else if around == m.span {
                    m.code().to_string()
                } else {
                    self.with(around, m.span, &format!("({})", m.code()))
                };
                return Ok(Plan::Expression { around, code });
            }
            Place::Pattern { whole, .. } => {
                let pattern = self.places.patterns.get(&whole.start).ok_or(NOT_FOUND)?;
                let is_old = self.edition != Edition::E2024
                    && (pattern.r#let)
                        .is_some_and(|it| !self.places.if_lets.contains_key(&it.start));
                let is_held = pattern.value.is_some() && self.read_again(pattern).is_none();
                return if is_old {
                    Err(OLD_LET)
                } else if is_held && pattern.is_moved {
                    Err(TAKES_MORE)
                } else {
                    Ok(Plan::Pattern(whole.start))
                };
            }
            Place::Statement { .. } if m.mutator == Mutator::Condition => {
                let is_alone = self.places.if_lets.contains_key(&m.span.start);
                if is_alone && self.edition != Edition::E2024 {
                    return Ok(Plan::Match(m.span.start));
                }
                // Only this edition has a `let` next to other tests.
                let text = format!("!{on} && ");
                vec![Edit::at(m.span.start, New::of(m.id, text))]
            }
            // Of a loop too, so what it goes over is not worked out either.
            Place::Statement { statement } => vec![skipped(statement, m.id, &on)],
            Place::FunctionBody { insert_at } => {
                let text = format!("if {on}{{return {};}}", m.code());
                vec![Edit::at(insert_at, New::of(m.id, text))]
            }
            Place::MatchCase { guard: None, .. } => {
                let text = New::of(m.id, format!(" if !{on}"));
                vec![Edit::at(m.span.end, text)]
            }
            Place::MatchCase {
                guard: Some(guard), ..
            } => {
                // Brackets cannot stand around a `let`, and next to one is no `||`.
                let has_let = self.places.guards_with_let.contains(&guard.start);
                let (open, close) = if has_let { ("", "") } else { ("(", ")") };
                let open = format!("!{on} && {open}");
                vec![Edit::around(guard, m.id, open, close.to_string())]
            }
            _ => return Err(NOT_FOUND),
        };
        Ok(Plan::Edits(edits))
    }

    /// The new index, and the same index in code that never runs. The compiler refuses `a[2]` when
    /// there are only two, and does not see that through a switch. A `match` moves nothing.
    fn shown_to_the_compiler(&self, m: &Mutant, on: &str, indexed: Span) -> String {
        let of = splice(self.source, &self.parsed.tokens, indexed, &[]);
        let code = m.code();
        format!("{{ if !{on} {{ match {of}[({code})] {{ _ => () }} }} {code} }}")
    }

    /// The whole `assert!` once more, since it shows its code when it fails.
    fn in_an_assert(&self, m: &Mutant, around: Span) -> Result<Plan, &'static str> {
        let (span, code) = match m.place {
            _ if around.end - around.start > MAX_ASSERT => return Err(TOO_LARGE),
            Place::Expression => (m.span, format!("({})", m.code())),
            Place::Statement { statement } if m.span == statement => (m.span, m.code().to_string()),
            Place::Pattern { edit, .. } => (edit, m.code().to_string()),
            _ => return Err(IN_ASSERT),
        };
        let code = self.with(around, span, &code);
        Ok(Plan::Expression { around, code })
    }

    /// The switches of a pattern, in its guard. `is_guarded` when it has none in the source and got
    /// one from another change.
    fn narrowed(&self, pattern: &Pattern, changes: &[&Mutant], is_guarded: bool) -> Vec<Edit> {
        let id = changes[0].id;
        let mut tests = self.tests(pattern, changes);
        let (open, close) = self.seen(pattern);
        let mut edits = vec![Edit {
            open: vec![New::of(id, open)],
            close: vec![New::of(id, close)],
            ids: changes.iter().map(|m| m.id).collect(),
            ..Edit::new(pattern.span)
        }];
        let and = |text: &str| New::of(id, text.to_string());
        let put = |at: usize, open: Vec<New>| Edit {
            open,
            ..Edit::new(Span { start: at, end: at })
        };
        edits.push(match (pattern.guard, pattern.r#let) {
            // The own guard comes last, so it runs as often as before.
            (Some((guard, has_let)), _) => {
                // Brackets cannot stand around a `let`.
                let (open, close) = if has_let {
                    (" && ", "")
                } else {
                    (" && (", ")")
                };
                tests.push(and(open));
                Edit {
                    open: tests,
                    close: vec![and(close)],
                    ..Edit::new(guard)
                }
            }
            // A `let` has taken the value apart before the next test, other than an arm.
            (None, Some(r#let)) if self.read_again(pattern).is_some() => {
                tests.push(and(" && "));
                put(r#let.start, tests)
            }
            (None, Some(r#let)) => {
                tests.insert(0, and(" && "));
                put(r#let.end, tests)
            }
            (None, None) => {
                tests.insert(0, and(if is_guarded { " && " } else { " if " }));
                put(pattern.span.end, tests)
            }
        });
        edits
    }

    /// Whether the value still fits, with the switches of what no longer takes it. Only a value that
    /// needs what goes asks for its switch, so a test that has no such value does not reach it.
    fn tests(&self, pattern: &Pattern, changes: &[&Mutant]) -> Vec<New> {
        let first = changes[0].id;
        let value = match self.read_again(pattern) {
            Some(value) => splice(self.source, &self.parsed.tokens, value, &[]),
            None => format!("*{SEEN}"),
        };
        let mut new = Vec::new();
        let mut test = |of: String, arms: Vec<New>| {
            let and = if new.is_empty() { "" } else { " && " };
            new.push(New::of(first, format!("{and}(match {of} {{ ")));
            new.extend(arms);
            new.push(New::of(first, "_ => true })".to_string()));
        };
        for row in &pattern.shape.rows {
            let of_row = |(index, case): (usize, &Span)| {
                let is_it = |m: &&&Mutant| is_alternative(m) && m.span == *case;
                let id = changes.iter().find(is_it)?.id;
                let number = index + 1;
                Some(New::of(
                    id,
                    format!("({number}, {number}) => !{}, ", self.on(id)),
                ))
            };
            let arms: Vec<New> = row.cases.iter().enumerate().filter_map(of_row).collect();
            if arms.is_empty() {
                continue;
            }
            // Which one it fits from the front and from the back. When that is the same one, no
            // other alternative takes it.
            let mut cases: Vec<String> = (row.cases.iter().enumerate())
                .map(|(index, case)| {
                    let case = self.unnamed(pattern, *case);
                    let with_it = self.unnamed_with(pattern, row.span, &case);
                    format!("{with_it} => {}, ", index + 1)
                })
                .collect();
            let from_the_front = cases.concat();
            cases.reverse();
            let of = format!(
                "(match {value} {{ {from_the_front}_ => 0 }}, match {value} {{ {}_ => 0 }})",
                cases.concat()
            );
            test(of, arms);
        }
        for range in &pattern.shape.ranges {
            let mut arms = Vec::new();
            let mut left = Vec::new();
            for m in changes.iter().filter(|m| m.span == range.span) {
                let Place::Pattern { edit, gone, .. } = m.place else {
                    continue;
                };
                let end = match gone {
                    Gone::First => range.first,
                    Gone::Last => range.last,
                    Gone::Alternative => None,
                };
                let Some(end) = end else { continue };
                let end = self.unnamed(pattern, end);
                let taken = self.unnamed_with(pattern, range.span, &end);
                arms.push(New::of(m.id, format!("{taken} => !{}, ", self.on(m.id))));
                // What is left of it, which gives nothing else here. It has the compiler say that a
                // value is too large, or that no value is left, as it does of the edit.
                let rest = self.with(range.span, edit, m.code());
                let rest = self.unnamed_with(pattern, range.span, &rest);
                left.push(New::of(m.id, format!("{rest} => true, ")));
            }
            if arms.is_empty() {
                continue;
            }
            arms.extend(left);
            // What fits without this range stays.
            for row in &pattern.shape.rows {
                let Some(own) = row.case_with(range.span) else {
                    continue;
                };
                let others = row.cases.iter().filter(|case| **case != own);
                let others: Vec<String> = others.map(|it| self.unnamed(pattern, *it)).collect();
                if !others.is_empty() {
                    let others = self.unnamed_with(pattern, row.span, &others.join(" | "));
                    arms.insert(0, New::of(first, format!("{others} => true, ")));
                }
            }
            test(value.clone(), arms);
        }
        new
    }

    /// The value, when the switches can read it once more. From edition 2024 on those of a `let` stand
    /// before it, where the names of the pattern are not there yet.
    fn read_again(&self, pattern: &Pattern) -> Option<Span> {
        let is_before = pattern.r#let.is_some() && self.edition == Edition::E2024;
        (pattern.value).filter(|_| is_before || !pattern.is_hidden)
    }

    /// What goes around a pattern so that its guard can look at a value that cannot be read again.
    fn seen(&self, pattern: &Pattern) -> (String, String) {
        if self.read_again(pattern).is_some() {
            Default::default()
        } else {
            (format!("ref {SEEN} @ ("), ")".to_string())
        }
    }

    /// A part of a pattern that gives nothing a name.
    fn unnamed(&self, pattern: &Pattern, part: Span) -> String {
        let names = pattern.shape.unnamed.iter();
        let inside = names.filter(|(at, _)| part.start <= at.start && at.end <= part.end);
        let edits: Vec<_> = inside.cloned().collect();
        splice(self.source, &self.parsed.tokens, part, &edits)
    }

    /// The whole pattern without names, with `text` in the place of a part.
    fn unnamed_with(&self, pattern: &Pattern, part: Span, text: &str) -> String {
        if part == pattern.span {
            return text.to_string();
        }
        let names = pattern.shape.unnamed.iter();
        let outside = names.filter(|(at, _)| at.end <= part.start || part.end <= at.start);
        let mut edits: Vec<_> = outside.cloned().collect();
        edits.push((part, format!("({text})")));
        splice(self.source, &self.parsed.tokens, pattern.span, &edits)
    }

    /// `if let P = e {} else {}` as `match e { P if !on => {} _ => {} }`, for the `let` that starts
    /// here. Everything that `e` makes goes away as late as before.
    fn as_match(
        &self,
        start: usize,
        never: Option<u32>,
        narrowed: Option<(&Pattern, &[&Mutant])>,
    ) -> Vec<Edit> {
        let parts = &self.places.if_lets[&start];
        let lines = |span: Span| self.source[span.start..span.end].matches('\n').count();
        let head = format!("match{}", "\n".repeat(lines(parts.head)));
        let mut ids: Vec<u32> = never.into_iter().collect();
        let mut guard: Vec<New> = (never.iter())
            .map(|id| New::of(*id, format!("!{}", self.on(*id))))
            .collect();
        let (mut before, mut behind) = Default::default();
        if let Some((pattern, changes)) = narrowed {
            ids.extend(changes.iter().map(|m| m.id));
            if never.is_some() {
                guard.push(New::of(ids[0], " && ".to_string()));
            }
            guard.extend(self.tests(pattern, changes));
            (before, behind) = self.seen(pattern);
        }
        let id = ids[0];
        let pattern = splice(self.source, &self.parsed.tokens, parts.pattern, &[]);
        guard.insert(0, New::of(id, format!("{{{before}{pattern}{behind} if ")));
        guard.push(New::of(id, " => ".to_string()));
        let (open, close) = if parts.is_else { ("{", "}") } else { ("", "") };
        let rest = match parts.else_word {
            Some(_) => format!("}}{close}"),
            None => format!(" _ => {{}}}}{close}"),
        };
        let mut edits = vec![
            Edit {
                is_innermost: true,
                ids,
                ..Edit::around(parts.whole, id, open.to_string(), rest)
            },
            Edit::instead_of(parts.head, New::of(id, head)),
            Edit {
                open: guard,
                ..Edit::new(Span {
                    start: parts.block.start,
                    end: parts.block.start,
                })
            },
        ];
        if let Some(word) = parts.else_word {
            edits.push(Edit::instead_of(word, New::of(id, "_ =>".to_string())));
        }
        edits
    }

    /// The switches of one expression, with the original last.
    fn switch(&self, span: Span, codes: Vec<(u32, String)>) -> Edit {
        let ids = codes.iter().map(|(id, _)| *id).collect();
        let (front, behind_all) = self.places.signs_around(span);
        let mut open = vec![New::plain(&format!("{front}("))];
        for (id, code) in codes {
            let (before, behind) = in_a_block(&code);
            let text = format!("if {}{{{before}{code}{behind}}}", self.on(id));
            open.push(New::of(id, text));
            open.push(New::plain("else "));
        }
        let (before, behind) = in_a_block(&self.source[span.start..span.end]);
        open.push(New::plain(&format!("{{{before}")));
        let close = format!("{behind}}}){behind_all}");
        Edit {
            open,
            close: vec![New::plain(&close)],
            ids,
            ..Edit::new(span)
        }
    }
}

fn is_alternative(m: &Mutant) -> bool {
    let Place::Pattern { gone, .. } = m.place else {
        return false;
    };
    gone == Gone::Alternative
}

fn skipped(statement: Span, id: u32, on: &str) -> Edit {
    Edit::around(statement, id, format!("if !{on}{{"), "}".to_string())
}

/// What goes around an expression that is all there is in a block. One that begins with a block
/// would end there, as in `{ unsafe { a } + b }`. And an attribute can only stand on a statement:
/// all that has one here gives nothing.
fn in_a_block(code: &str) -> (&'static str, &'static str) {
    const BEGINS: [&str; 10] = [
        "{", "'", "async", "const", "for", "if", "loop", "match", "unsafe", "while",
    ];
    if code.starts_with('#') || code.starts_with("//") || code.starts_with("/*") {
        ("", ";")
    } else if BEGINS.iter().any(|word| code.starts_with(word)) {
        ("(", ")")
    } else {
        ("", "")
    }
}

struct Written {
    source: String,
    pieces: Vec<Piece>,
    functions: Vec<Range<usize>>,
}

/// An edit that has begun, and where what it is around starts in the output.
struct Open {
    edit: Edit,
    start: usize,
}

struct Output<'s> {
    source: &'s str,
    /// How much of the source has been written.
    at: usize,
    written: Written,
}

impl Output<'_> {
    fn copy_up_to(&mut self, end: usize) {
        self.written.source.push_str(&self.source[self.at..end]);
        self.at = end;
    }

    fn put(&mut self, parts: &[New]) {
        for New { text, id } in parts {
            let start = self.written.source.len();
            self.written.source.push_str(text);
            if let Some(id) = *id
                && !text.is_empty()
            {
                self.written.pieces.push(Piece {
                    at: start..self.written.source.len(),
                    id,
                    is_new_code: true,
                });
            }
        }
    }

    fn close(&mut self, open: Open) {
        self.copy_up_to(open.edit.span.end);
        let at = open.start..self.written.source.len();
        if let Some(function) = open.edit.function {
            self.written.functions[function] = at.clone();
        }
        self.written
            .pieces
            .extend(open.edit.ids.iter().map(|id| Piece {
                at: at.clone(),
                id: *id,
                is_new_code: false,
            }));
        self.put(&open.edit.close);
    }
}

/// The source with the edits in it.
fn write(source: &str, mut edits: Vec<Edit>, functions: usize) -> Written {
    // What goes in at one place stands in front of all that begins there.
    edits.sort_by_key(|edit| {
        let Span { start, end } = edit.span;
        let is_function = edit.function.is_some();
        (
            start,
            end > start,
            Reverse(end),
            !is_function,
            edit.is_innermost,
        )
    });
    let mut out = Output {
        source,
        at: 0,
        written: Written {
            source: String::with_capacity(source.len() * 4),
            pieces: Vec::new(),
            functions: vec![0..0; functions],
        },
    };
    let mut open: Vec<Open> = Vec::new();
    for edit in edits {
        let span = edit.span;
        while let Some(inner) = open.pop_if(|it| it.edit.span.end <= span.start) {
            out.close(inner);
        }
        out.copy_up_to(span.start);
        out.put(&edit.open);
        if edit.replaces {
            out.at = span.end;
            continue;
        }
        let start = out.written.source.len();
        open.push(Open { edit, start });
    }
    while let Some(inner) = open.pop() {
        out.close(inner);
    }
    out.copy_up_to(source.len());
    out.written
        .pieces
        .sort_by_key(|piece| (piece.at.start, Reverse(piece.at.end)));
    out.written
}

#[cfg(test)]
mod tests;
