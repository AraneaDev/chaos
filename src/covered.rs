//! Which changes need not be made: those that another change on the same line covers.
//!
//! A change is covered by one that gives another answer in fewer cases, and the same answer as it
//! in all of those. What the tests let live of the first they mostly let live of the second too,
//! so the second alone says that the line has a weak spot. This is decided for each place, with
//! the changes that are really made there, never for a kind of change.

use crate::find::Found;
use crate::mutant::{Answer, Mutant, Mutator, Span};
use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap};

/// A comparison, a row of `&&` or `||`, or something else of which only counts whether it is true.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Test {
    /// Without the brackets around it, as the span of its changes.
    pub span: Span,
    pub kind: Kind,
    /// The row that this is a side of, by its place in `Found::tests`, which is before this one.
    pub side_of: Option<Side>,
    /// Whether it is true or false, or stands where nothing else about it counts. In JavaScript
    /// `a && b` can also give `a`, and a test can tell `undefined` from `false`.
    pub is_boolean: bool,
    /// Whether leaving it out leaves out nothing but its answer, as far as the text shows.
    pub is_harmless: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Side {
    pub row: usize,
    pub is_last: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    Comparison {
        /// Its operator, as `Mutant::compared` names it.
        operator: &'static str,
        values: Values,
        /// A whole number that stands on the left and on the right.
        numbers: [Option<Span>; 2],
    },
    And,
    Or,
    Other,
}

/// What can stand on the two sides of a comparison, as far as that decides what covers what.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Values {
    /// Two values that are the same are never smaller or larger than each other.
    Php,
    /// One of them is a number as it is written. An object beside it gives a warning, which many
    /// projects raise, but not for `===`.
    PhpNumber,
    /// One of them is a text or a boolean as it is written. That can be compared with anything.
    PhpLiteral,
    /// `undefined` is the same as itself without an order, and two dates of the same time have an
    /// order that says equal while `==` does not.
    JavaScript,
    /// One of them is a number, a text or a boolean as it is written, so never `undefined`.
    JavaScriptLiteral,
    /// Any two objects. A class can have `<` and no `<=`, or an order and no `==`.
    Python,
    /// One of them is `None`, `True`, `False` or `...`, which are equal to themselves.
    PythonConstant,
    /// One of them is a number or a text as it is written, or what `len` gives. A class or a
    /// mock that has `>` with those and no `>=` is too rare to ask for.
    PythonLiteral,
    /// Any two values. What an order calls the same place does not have to be equal.
    Rust,
    /// One of them is written out, or what `len` gives.
    RustLiteral,
}

impl Values {
    fn is_python(self) -> bool {
        matches!(
            self,
            Values::Python | Values::PythonConstant | Values::PythonLiteral
        )
    }
}

/// The code in a file that does more than give a value: leaving it out can be noticed.
#[derive(Default)]
pub struct Harmful(Vec<Span>);

impl Harmful {
    pub fn new(mut found: Vec<Span>) -> Harmful {
        found.sort_unstable_by_key(|range| range.start);
        Harmful(found)
    }

    pub fn is_in(&self, range: Span) -> bool {
        let first = self.0.partition_point(|it| it.start < range.start);
        (self.0[first..].iter())
            .take_while(|it| it.start < range.end)
            .any(|it| it.end <= range.end)
    }
}

/// The code that one call can run more than once, as far as it shows in the code itself: what is in
/// a loop, and a function that is written out inside another one or in a call.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Repeated(Vec<Span>);

impl Repeated {
    pub fn new(mut found: Vec<Span>) -> Repeated {
        found.sort_unstable_by_key(|range| (range.start, Reverse(range.end)));
        // Of those in each other only the outer one is needed.
        let mut end = 0;
        found.retain(|range| {
            let is_outer = range.end > end;
            end = end.max(range.end);
            is_outer
        });
        Repeated(found)
    }

    fn holds(&self, range: Span) -> bool {
        let after = self.0.partition_point(|it| it.start <= range.start);
        after > 0 && range.end <= self.0[after - 1].end
    }
}

/// The cases that two values can be in, one bit each.
type Cases = u16;
const BELOW: Cases = 1;
const SAME: Cases = 1 << 1;
const ABOVE: Cases = 1 << 2;
/// Equal, but of another type: `==` and not `===`.
const EQUAL: Cases = 1 << 3;
/// Not equal, and without an order.
const APART: Cases = 1 << 4;
/// Not equal, but `<=` and `>=` hold: `null` and `0`, or two dates.
const LEVEL: Cases = 1 << 5;
/// The same, but without an order: `undefined`.
const SAME_APART: Cases = 1 << 6;
/// Equal and of another type, but without an order: `null` and `undefined`.
const EQUAL_APART: Cases = 1 << 7;
/// One object that is not equal to itself: `nan is nan`, in Python.
const SAME_UNEQUAL: Cases = 1 << 8;
const ANY: Cases = (1 << 9) - 1;

impl Values {
    fn cases(self) -> Cases {
        match self {
            Values::Php | Values::PhpNumber | Values::PhpLiteral => {
                BELOW | SAME | ABOVE | EQUAL | APART
            }
            Values::Rust => BELOW | SAME | ABOVE | APART | LEVEL,
            Values::RustLiteral => BELOW | SAME | ABOVE | APART,
            Values::Python => ANY,
            Values::JavaScript | Values::PythonConstant => ANY & !SAME_UNEQUAL,
            Values::JavaScriptLiteral | Values::PythonLiteral => {
                ANY & !(SAME_APART | EQUAL_APART | SAME_UNEQUAL)
            }
        }
    }
}

/// The cases in which this operator says yes.
fn holds(operator: &str) -> Option<Cases> {
    let same = SAME | SAME_APART;
    let equal = same | EQUAL | EQUAL_APART;
    Some(match operator {
        "<" => BELOW,
        "<=" => BELOW | SAME | EQUAL | LEVEL,
        ">" => ABOVE,
        ">=" => ABOVE | SAME | EQUAL | LEVEL,
        "==" => equal,
        "!=" => !equal,
        "===" => same,
        "!==" => !same,
        "is" => same | SAME_UNEQUAL,
        "is not" => !(same | SAME_UNEQUAL),
        _ => return None,
    })
}

/// Only a value of another type tells these apart. Most of the time there is none, so this change
/// survives good tests too, and would hide what else survives.
fn only_drops_the_type(from: &str, to: &str) -> bool {
    matches!(
        (from, to),
        ("===" | "is", "==")
            | ("==", "===" | "is")
            | ("!==" | "is not", "!=")
            | ("!=", "!==" | "is not")
    )
}

/// Whether `to` can raise with values that `from` gives an answer for. A test that catches that
/// does not look at the answer, so then `to` covers nothing.
///
/// `===` never raises. In JavaScript `==` does for an object without a prototype, and an order for
/// a symbol as well. In PHP two objects that hold each other end the program, with both. In Python
/// nearly each operator is a method of its own, so only a constant is sure to work.
/// No other change has to be asked this. A constant works out less than the code does. And where a
/// side with another answer has the next one worked out, what it covers does that too.
fn can_raise_more(from: &str, to: &str, values: Values) -> bool {
    let step = |operator: &str| match operator {
        "===" | "!==" | "is" | "is not" => 0,
        "==" | "!=" => 1,
        _ => 2,
    };
    match values {
        Values::PhpLiteral | Values::RustLiteral => false,
        // All orders are one trait, and `==` is another one.
        Values::Rust => step(from) == 2 && step(to) == 1,
        Values::PhpNumber => step(from) == 0 && step(to) > 0,
        Values::Python | Values::PythonConstant => true,
        Values::Php | Values::JavaScript | Values::JavaScriptLiteral | Values::PythonLiteral => {
            step(to) > step(from)
        }
    }
}

/// The cases in which `to` gives another answer than `from`, which says yes in `says`.
fn differs(from: &str, to: &str, says: Cases, values: Values) -> Option<Cases> {
    let is_order = |operator: &str| matches!(operator, "<" | "<=" | ">" | ">=");
    // Python raises where another language says that there is no order.
    let raises = if values.is_python() && is_order(to) && !is_order(from) {
        SAME_APART | EQUAL_APART
    } else {
        0
    };
    Some(holds(to)? ^ says | raises)
}

/// The covered changes of `found`, each with the one that covers it. That one is on the same line,
/// `can_cover` and not covered itself.
pub fn covered(found: &Found, can_cover: &dyn Fn(u32) -> bool) -> BTreeMap<u32, u32> {
    if found.tests.is_empty() {
        return BTreeMap::new();
    }
    let places = Places::new(found);
    let mut covers = Covers {
        candidates: HashMap::new(),
        lines: found.mutants.iter().map(|m| (m.id, m.line)).collect(),
        can_cover,
        known: HashMap::new(),
    };
    for test in 0..found.tests.len() {
        places.add_candidates(test, &mut covers.candidates);
        if found.repeated.holds(found.tests[test].span) {
            for turned in places.turned_around(test) {
                covers.candidates.remove(&turned);
            }
        }
    }
    (found.mutants.iter())
        .filter_map(|m| Some((m.id, covers.of(m.id)?)))
        .collect()
}

/// What could cover each change, whether that change is made or not.
struct Covers<'a> {
    candidates: HashMap<u32, Vec<u32>>,
    lines: HashMap<u32, u32>,
    can_cover: &'a dyn Fn(u32) -> bool,
    known: HashMap<u32, Option<u32>>,
}

impl Covers<'_> {
    /// What covers what covers a change covers that change as well. No change covers itself in
    /// the end, because each one has another answer in fewer cases than what it covers.
    fn of(&mut self, id: u32) -> Option<u32> {
        if let Some(known) = self.known.get(&id) {
            return *known;
        }
        let candidates = self.candidates.remove(&id).unwrap_or_default();
        let cover = candidates.into_iter().find_map(|candidate| {
            let cover = match self.of(candidate) {
                Some(cover) => cover,
                None if (self.can_cover)(candidate) => candidate,
                None => return None,
            };
            (self.lines[&cover] == self.lines[&id]).then_some(cover)
        });
        self.known.insert(id, cover);
        cover
    }
}

struct Places<'a> {
    tests: &'a [Test],
    mutants: HashMap<Span, Vec<&'a Mutant>>,
    /// Of a row, its last side.
    last: HashMap<usize, usize>,
}

impl<'a> Places<'a> {
    fn new(found: &'a Found) -> Places<'a> {
        let mut mutants: HashMap<Span, Vec<&Mutant>> = HashMap::new();
        for mutant in &found.mutants {
            mutants.entry(mutant.span).or_default().push(mutant);
        }
        let last = (found.tests.iter().enumerate())
            .filter_map(|(index, test)| {
                Some((test.side_of.filter(|side| side.is_last)?.row, index))
            })
            .collect();
        Places {
            tests: &found.tests,
            mutants,
            last,
        }
    }

    fn at(&self, span: Span) -> impl Iterator<Item = &'a Mutant> {
        self.mutants.get(&span).into_iter().flatten().copied()
    }

    /// The change that makes this test always `value`.
    fn always(&self, test: usize, value: bool) -> Option<u32> {
        self.at(self.tests[test].span)
            .find(|m| m.answer == Some(Answer::Always(value)))
            .map(|m| m.id)
    }

    /// The same, when that leaves out nothing but an answer that is true or false.
    fn always_safely(&self, test: usize, value: bool) -> Option<u32> {
        let Test {
            is_boolean,
            is_harmless,
            ..
        } = self.tests[test];
        self.always(test, value)
            .filter(|_| is_boolean && is_harmless)
    }

    /// The rows around this test that give `value` when it does not say what it said: a row of
    /// `&&` that is true has no side that is false. Goes on through a row in a row of the same.
    fn rows_around(&self, test: usize) -> Vec<(bool, u32)> {
        let mut found = Vec::new();
        let mut inner = test;
        while let Some(side) = self.tests[inner].side_of {
            let is_and = self.tests[side.row].kind == Kind::And;
            if inner != test && (self.tests[inner].kind == Kind::And) != is_and {
                break;
            }
            found.extend((self.always_safely(side.row, !is_and)).map(|id| (!is_and, id)));
            inner = side.row;
        }
        found
    }

    fn add_candidates(&self, test: usize, candidates: &mut HashMap<u32, Vec<u32>>) {
        match self.tests[test].kind {
            Kind::Comparison {
                operator,
                values,
                numbers,
            } => self.of_comparison(test, operator, values, numbers, candidates),
            Kind::And => self.of_row(test, false, candidates),
            Kind::Or => self.of_row(test, true, candidates),
            Kind::Other => {
                let mine = self.around_and_own(test);
                for turned in self.with_answer(test, Answer::Not) {
                    candidates.insert(turned, mine.clone());
                }
            }
        }
    }

    fn with_answer(&self, test: usize, answer: Answer) -> impl Iterator<Item = u32> {
        self.at(self.tests[test].span)
            .filter(move |m| m.answer == Some(answer))
            .map(|m| m.id)
    }

    /// The changes that give the other answer where the code gives the one, and the one where it
    /// gives the other. Asked twice, two of those can cancel out: of `a` and `b` one is an `a`, and
    /// one is no `a`.
    fn turned_around(&self, test: usize) -> impl Iterator<Item = u32> {
        self.at(self.tests[test].span)
            .filter(|m| match m.answer {
                Some(answer) => matches!(answer, Answer::Not | Answer::SidesNot | Answer::Xor),
                None => m.compared.is_some_and(|(from, to)| is_opposite(from, to)),
            })
            .map(|m| m.id)
    }

    /// What covers a test that is turned around: any change of its answer.
    fn around_and_own(&self, test: usize) -> Vec<u32> {
        let own = [false, true].map(|value| self.always_safely(test, value));
        let around = self.rows_around(test).into_iter().map(|(_, id)| id);
        own.into_iter().flatten().chain(around).collect()
    }

    /// `decides` is the answer of a side that decides the row: false for `&&`.
    fn of_row(&self, test: usize, decides: bool, candidates: &mut HashMap<u32, Vec<u32>>) {
        // Where all sides say the other thing, these all say `decides`.
        let mut whole: Vec<u32> = self.always_safely(test, decides).into_iter().collect();
        let around = self.rows_around(test).into_iter();
        whole.extend(
            around
                .filter(|(value, _)| *value == decides)
                .map(|(_, id)| id),
        );
        // `a xor b` is also true for `a || b`, but not where both are.
        let xor = (!decides).then_some(Answer::Xor);
        for answer in [Some(Answer::SidesNot), xor].into_iter().flatten() {
            for id in self.with_answer(test, answer) {
                candidates.insert(id, whole.clone());
            }
        }
        // Where only the last side decides, these say what the row says without it.
        let last = (self.last.get(&test))
            .filter(|_| self.tests[test].is_harmless && self.tests[test].is_boolean)
            .and_then(|last| self.always_safely(*last, !decides));
        for answer in [Answer::Always(!decides), Answer::OtherRow] {
            for id in self.with_answer(test, answer) {
                candidates.insert(id, last.into_iter().collect());
            }
        }
        for id in self.with_answer(test, Answer::Not) {
            candidates.insert(id, self.around_and_own(test));
        }
    }

    fn of_comparison(
        &self,
        test: usize,
        operator: &'static str,
        values: Values,
        numbers: [Option<Span>; 2],
        candidates: &mut HashMap<u32, Vec<u32>>,
    ) {
        let Some(says) = holds(operator) else {
            return;
        };
        let always = |value: bool| if value { !says } else { says };
        let is_harmless = self.tests[test].is_harmless;
        // The cases in which each has another answer than the code, those of the fewest first.
        let mut covers: Vec<(Cases, u32)> = Vec::new();
        let mut all: Vec<(Cases, u32)> = Vec::new();
        for m in self.at(self.tests[test].span) {
            let (cases, can_cover) = match (m.answer, m.compared) {
                (Some(Answer::Always(value)), _) => (always(value), is_harmless),
                (Some(Answer::Not), _) => (Cases::MAX, false),
                // `a is -b` to `a is not b` is about another value.
                (None, Some((from, to))) if from == operator && m.mutator != Mutator::Sign => {
                    match differs(from, to, says, values) {
                        Some(cases) if !only_drops_the_type(from, to) => {
                            (cases, !can_raise_more(from, to, values))
                        }
                        _ => continue,
                    }
                }
                _ => continue,
            };
            let cases = cases & values.cases();
            all.push((cases, m.id));
            if can_cover {
                covers.push((cases, m.id));
            }
        }
        let around = self.rows_around(test).into_iter();
        covers.extend(around.map(|(value, id)| (always(value) & values.cases(), id)));
        for (span, is_left) in numbers.into_iter().zip([true, false]) {
            for m in span.into_iter().flat_map(|span| self.at(span)) {
                let step = m
                    .answer
                    .and_then(|step| beside(operator, values, is_left, step));
                all.extend(step.map(|cases| (cases & values.cases(), m.id)));
            }
        }
        covers.sort_by_key(|(cases, id)| (cases.count_ones(), *id));
        for (cases, id) in all {
            // Of two that differ in the same cases the first one stays.
            let covers = (covers.iter())
                .filter(|(fewer, cover)| fewer & !cases == 0 && (*fewer != cases || *cover < id))
                .map(|(_, cover)| *cover)
                .collect();
            candidates.insert(id, covers);
        }
    }
}

/// Whether the one is `not` the other, apart from what has no order and from what is equal and of
/// another type: `===` and `!=` agree on the last.
fn is_opposite(from: &str, to: &str) -> bool {
    match from {
        "==" | "===" | "is" => ["!=", "!==", "is not"].contains(&to),
        "!=" | "!==" | "is not" => ["==", "===", "is"].contains(&to),
        "<" => to == ">=",
        ">=" => to == "<",
        ">" => to == "<=",
        "<=" => to == ">",
        _ => false,
    }
}

/// The cases in which one more or one less than a whole number beside `operator` surely changes
/// the answer. It does so for the next number too, which no other change here is about.
fn beside(operator: &str, values: Values, is_left: bool, step: Answer) -> Option<Cases> {
    let less = match step {
        Answer::OneMore => false,
        Answer::OneLess => true,
        _ => return None,
    };
    match operator {
        "===" | "!==" => Some(SAME),
        "==" | "!=" if values.is_python() || values == Values::RustLiteral => Some(SAME | EQUAL),
        "<" | ">=" if less == is_left => Some(SAME | EQUAL | LEVEL),
        ">" | "<=" if less != is_left => Some(SAME | EQUAL | LEVEL),
        _ => None,
    }
}

#[cfg(test)]
mod tests;
