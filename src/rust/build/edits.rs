//! Whether a change does not compile, or only the switch for it does not.
//!
//! A change that fails with all others of its function out has failed as a switch. Somebody who
//! makes the edit has no switch. The compiler reads the new code of a switch before the old code, so
//! a type error with its main place in the new code is there by hand too. All other errors can be of
//! the switch:
//!
//! - The new code and the old code are not of one type: after a `let` without a type, in an argument
//!   of any type, in what a closure or an `async` block gives, and behind an `impl` in the output of
//!   a function. The error is then in the old code.
//! - Both sides of a switch borrow, also when only one can run, and an arm that is left out still
//!   borrows in its pattern. What lived until the end of the statement ends with the switch.
//! - In a loop one time can go through the new code and the next one through the old code. So
//!   something can be moved, or have no value yet, on a path that the edit does not have.
//! - A constant cannot ask whether a change is on, and a switch gives a value where the code around
//!   it may want a place, as in `&a[..n]`. No change is made there now.
//!
//! None of these says whether the edit compiles. For `let sum = a - b;` that follows from what is
//! done with `sum`. So the edit is made and compiled, for one change of each function at a time.
//! Patterns that take less have nothing to do with each other, so of those there can be more.
//! Nothing can turn an edit off, so none is made in what runs during a build, such as a macro.

use super::errors::{Fault, function_around};
use crate::find::Found;
use crate::mutant::{Mutant, Place, Span};
use crate::rust::cargo::Edition;
use crate::rust::instrument::{Instrumented, Piece, Without, instrument};
use std::collections::{BTreeMap, BTreeSet};

/// Errors that can be of the switch, also with their main place in the new code: of a constant, of
/// a value where a place was, and of what is borrowed, moved or not there yet.
const OF_SWITCHES: [&str; 22] = [
    "E0015", "E0161", "E0373", "E0381", "E0382", "E0499", "E0502", "E0503", "E0505", "E0506",
    "E0507", "E0508", "E0509", "E0510", "E0515", "E0521", "E0597", "E0626", "E0700", "E0712",
    "E0713", "E0716",
];
/// This one of borrows has no code.
const LIFETIME: &str = "lifetime may not live long enough";

/// Whether one of these errors, of a build with only this change in its function, is there for the
/// edit too.
pub(super) fn is_of_new_code(faults: &[&Fault], id: u32, pieces: &[Piece]) -> bool {
    faults.iter().any(|fault| {
        let can_be_of_switch =
            OF_SWITCHES.contains(&&*fault.code) || fault.message.contains(LIFETIME);
        !can_be_of_switch && fault.has_main_in(id, pieces)
    })
}

/// The changes that can be made without a switch by putting their code in the place of the old.
pub(super) fn replaceable(mutants: &[Mutant]) -> BTreeSet<u32> {
    let replaced = mutants.iter().filter(|m| {
        matches!(
            m.place,
            Place::Expression | Place::FunctionBody { .. } | Place::Pattern { .. }
        )
    });
    replaced.map(|m| m.id).collect()
}

/// Whether the new code is a literal that needs no brackets here. Somebody who makes the edit writes
/// none, and a macro that wants a literal does not take them.
fn is_plain(source: &str, m: &Mutant) -> bool {
    let code = m.code();
    if syn::parse_str::<syn::Lit>(code).is_err() {
        return false;
    }
    let (before, after) = (&source[..m.span.start], &source[m.span.end..]);
    if code.starts_with('-') {
        // Another sign, or a method on it, would take it in another way.
        before.trim_end().ends_with(['(', '[', '{', ','])
            && after.trim_start().starts_with([')', ']', '}', ',', ';'])
    } else {
        // `return-1` is no `return0`.
        let is_of_word = |c: char| c.is_alphanumeric() || c == '_';
        !before.ends_with(is_of_word) && !after.starts_with(is_of_word) && !code.ends_with('.')
    }
}

/// The changes of a pattern, with the place of that. It cannot lose two alternatives at once.
pub(super) fn patterns(mutants: &[Mutant]) -> BTreeMap<u32, usize> {
    let all = mutants.iter().filter_map(|m| Some((m.id, pattern_of(m)?)));
    all.collect()
}

fn pattern_of(m: &Mutant) -> Option<usize> {
    match m.place {
        Place::Pattern { whole, .. } => Some(whole.start),
        _ => None,
    }
}

/// The source with the edits of these changes, one in each function or `all` that are not in each
/// other's place. `switched` says which are in.
pub(super) fn make(
    source: &str,
    found: &Found,
    ids: &BTreeSet<u32>,
    all: bool,
    token: u32,
    edition: Edition,
) -> Instrumented {
    let without = Without {
        mutants: found.mutants.iter().map(|m| m.id).collect(),
        ..Without::default()
    };
    let mut made = instrument(source, found, &without, token, edition);
    // By its number, to find the function that a change is in.
    let mut functions = made.functions.clone();
    for (index, function) in functions.iter_mut().enumerate() {
        function.mutants = u32::try_from(index).into_iter().collect();
    }
    let index_of = |m: &Mutant| {
        let around = function_around(&functions, &(m.span.start, m.span.end))?;
        Some(around.mutants[0] as usize)
    };
    let mut chosen: Vec<&Mutant> = vec![];
    for m in found.mutants.iter().filter(|m| ids.contains(&m.id)) {
        let is_free = (chosen.iter()).all(|other| {
            let is_apart = other.span.end <= m.span.start || m.span.end <= other.span.start;
            let is_free = match (pattern_of(m), pattern_of(other)) {
                (Some(own), Some(other)) => own != other,
                _ => all || index_of(m).is_none() || index_of(other) != index_of(m),
            };
            is_apart && is_free
        });
        if is_free {
            chosen.push(m);
        }
    }
    chosen.sort_by_key(|m| m.span.start);
    // From the back, so that the places in front stay as they are.
    for m in chosen.iter().rev() {
        let code = match m.place {
            Place::Expression if is_plain(source, m) => m.code().to_string(),
            Place::Expression => format!("({})", m.code()),
            Place::Pattern { .. } => m.code().to_string(),
            _ => format!("{{ {} }}", m.code()),
        };
        let Span { start, end } = match m.place {
            Place::Pattern { edit, .. } => edit,
            _ => m.span,
        };
        made.source.replace_range(start..end, &code);
        let moved = |at: usize| {
            if at >= end {
                at - (end - start) + code.len()
            } else {
                at.min(start + code.len())
            }
        };
        for piece in &mut made.pieces {
            piece.at = moved(piece.at.start)..moved(piece.at.end);
        }
        made.pieces.push(Piece {
            at: start..start + code.len(),
            id: m.id,
            is_new_code: true,
        });
        for function in &mut made.functions {
            function.at = moved(function.at.start)..moved(function.at.end);
        }
        if let Some(index) = index_of(m) {
            made.functions[index].mutants.push(m.id);
        }
    }
    made.switched = chosen.iter().map(|m| m.id).collect();
    made.left_out.clear();
    made
}

/// The changes whose switch does not compile, and whose edit was not made yet.
///
/// An edit can give an error in another function, such as when what is behind an `impl` can no longer
/// go to another thread. One that can do so is made alone, since others can also hide that error.
/// The other edits go together. Then an error is only believed in the new code of an edit. For any
/// other error the edit that is nearest to it is made alone.
#[derive(Debug, Default)]
pub(super) struct Edits {
    unsure: BTreeSet<u32>,
    alone: Option<u32>,
    /// What was unsure when a build of edits failed for a reason that is not in the code.
    given_up: BTreeSet<u32>,
}

impl Edits {
    pub fn add(&mut self, id: u32) {
        self.unsure.insert(id);
    }

    pub fn clear(&mut self) {
        *self = Edits::default();
    }

    /// Those of which another build of the same files can still show that the edit fails too.
    /// `is_late` when there was no time for what is left.
    pub fn unseen(&self, is_late: bool) -> BTreeSet<u32> {
        let left = self.unsure.iter().filter(|_| is_late);
        left.chain(&self.given_up).copied().collect()
    }

    /// What to make now, for `make`, which can leave some for later. `leaking` are those of
    /// `proof::leaking`.
    pub fn next(&self, leaking: &BTreeSet<u32>) -> BTreeSet<u32> {
        if let Some(id) = self.alone {
            return [id].into();
        }
        let together: BTreeSet<u32> = self.unsure.difference(leaking).copied().collect();
        if together.is_empty() {
            self.unsure.first().copied().into_iter().collect()
        } else {
            together
        }
    }

    /// After the build of `made`, `None` when it worked. Gives the changes that do not compile.
    pub fn after(
        &mut self,
        faults: Option<&BTreeSet<Fault>>,
        made: &Instrumented,
    ) -> BTreeSet<u32> {
        self.alone = None;
        let tried = &made.switched;
        let Some(faults) = faults else {
            self.unsure.retain(|id| !tried.contains(id));
            return BTreeSet::new();
        };
        // The linker and cargo itself can fail too, without a code or a place.
        let faults = || {
            let is_of_code = |fault: &&Fault| !fault.code.is_empty() || !fault.main.is_empty();
            faults.iter().filter(is_of_code)
        };
        if faults().next().is_none() {
            self.given_up = std::mem::take(&mut self.unsure);
            return BTreeSet::new();
        }
        let failed: BTreeSet<u32> = if let [id] = tried[..] {
            // Wherever the error is: nothing else has changed.
            [id].into()
        } else {
            let in_new_code = |id: &&u32| faults().any(|f| f.has_main_in(**id, &made.pieces));
            tried.iter().filter(in_new_code).copied().collect()
        };
        if failed.is_empty() {
            let mut places = faults().flat_map(|fault| &fault.main);
            let near = places.find_map(|place| {
                let function = function_around(&made.functions, place)?;
                function.mutants.first().copied()
            });
            self.alone = near.or_else(|| tried.first().copied());
        }
        self.unsure.retain(|id| !failed.contains(id));
        failed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::find::FindOptions;
    use crate::rust::find::find_mutants;

    fn is_of_one(code: &str, message: &str, at: usize) -> bool {
        let pieces = [(0..40, false), (10..20, true)].map(|(at, is_new_code)| Piece {
            at,
            id: 1,
            is_new_code,
        });
        let fault = Fault {
            code: code.to_string(),
            message: message.to_string(),
            main: vec![(at, at + 2)],
            ..Fault::default()
        };
        is_of_new_code(&[&fault], 1, &pieces)
    }

    #[test]
    fn only_a_type_error_in_the_new_code_is_there_by_hand_for_sure() {
        assert!(is_of_one("E0308", "", 12));
        assert!(!is_of_one("E0308", "", 30));
        assert!(!is_of_one("E0308", "", 50));
        for code in ["E0499", "E0382", "E0515", "E0015", "E0508"] {
            assert!(!is_of_one(code, "", 12), "{code}");
        }
        assert!(!is_of_one("", LIFETIME, 12));
    }

    #[test]
    fn one_edit_is_made_in_each_function() {
        let source = "fn f(a: u8) -> u8 {
    fn inner(b: u8) -> u8 { b - 5 }
    inner(a) + 6
}
const fn last(c: u8) -> u8 { c * 7 }";
        let found = find_mutants(source, &FindOptions::default()).unwrap();
        let all = |original: &str| {
            let own = found.mutants.iter().filter(|m| m.original == original);
            own.map(|m| m.id).collect::<Vec<_>>()
        };
        let (inner, outer, last) = (all("b - 5"), all("inner(a) + 6"), all("c * 7"));
        let ids = [&inner[..], &outer, &last].concat().into_iter().collect();
        let made = make(source, &found, &ids, false, 1, Edition::E2021);
        let mut expected = vec![inner[0], outer[0], last[0]];
        expected.sort_unstable();
        let mut switched = made.switched.clone();
        switched.sort_unstable();
        assert_eq!(switched, expected);
        assert!(!made.source.contains("chaos_rt"));
        let edits = || Edits {
            unsure: made.switched.iter().copied().collect(),
            alone: None,
            ..Edits::default()
        };
        let after = |made: &Instrumented, code: &str, text: &str| {
            let at = made.source.find(text).unwrap();
            let fault = Fault {
                code: code.to_string(),
                main: vec![(at, at + text.len())],
                ..Fault::default()
            };
            let mut edits = edits();
            let failed = edits.after(Some(&[fault].into()), made);
            (failed, edits.next(&BTreeSet::new()))
        };
        let rest = |id: u32| -> BTreeSet<u32> {
            made.switched
                .iter()
                .copied()
                .filter(|it| *it != id)
                .collect()
        };
        // In the new code it is sure, and elsewhere in the function that one is tried alone.
        let mut pieces = made.pieces.iter();
        let piece = pieces.find(|it| it.id == outer[0] && it.is_new_code);
        let new_code = made.source[piece.unwrap().at.clone()].to_string();
        assert_eq!(
            after(&made, "E0308", &new_code),
            ([outer[0]].into(), rest(outer[0]))
        );
        for (text, id) in [
            ("fn inner(b: u8)", inner[0]),
            ("(a: u8)", outer[0]),
            ("c: u8", last[0]),
        ] {
            assert_eq!(
                after(&made, "E0308", text),
                ([].into(), [id].into()),
                "{text}"
            );
        }
        // Alone it is the reason of every error.
        let alone = make(source, &found, &[last[0]].into(), false, 1, Edition::E2021);
        assert_eq!(
            after(&alone, "E0277", "(a: u8)"),
            ([last[0]].into(), rest(last[0]))
        );
        let mut edits = edits();
        assert_eq!(edits.next(&[outer[0]].into()), rest(outer[0]));
        // Without a place in the code it says nothing.
        assert_eq!(
            edits.after(Some(&[Fault::default()].into()), &alone),
            BTreeSet::new()
        );
        assert_eq!(edits.next(&BTreeSet::new()), BTreeSet::new());
        // A body with an edit of its own in it has to wait for that one.
        let bodies = replaceable(&found.mutants);
        let made = make(source, &found, &bodies, false, 1, Edition::E2021);
        let mut spans: Vec<_> = (found.mutants.iter())
            .filter(|m| made.switched.contains(&m.id))
            .map(|m| (m.span.start, m.span.end))
            .collect();
        spans.sort_unstable();
        assert!(spans.is_sorted_by(|a, b| a.1 <= b.0), "{spans:?}");
    }

    /// A macro can want a literal, and `(8)` is none.
    #[test]
    fn a_literal_gets_no_brackets_unless_they_matter() {
        let edited = |around: &str, original: &str, new: &str| {
            let source = format!("fn f() {{ {around}; }}");
            let found = find_mutants(&source, &FindOptions::default()).unwrap();
            let mut all = found.mutants.iter();
            let m = all.find(|m| m.original == original && m.code() == new);
            let id = m.unwrap_or_else(|| panic!("{around}: {new}")).id;
            let made = make(&source, &found, &[id].into(), false, 1, Edition::E2021);
            let end = made.source.rfind(';').unwrap();
            made.source[9..end].to_string()
        };
        for (source, original, new, expected) in [
            ("bail!(7)", "7", "8", "bail!(8)"),
            ("bail!(-7)", "-7", "-8", "bail!(-8)"),
            ("a(b, -7 )", "-7", "-8", "a(b, -8 )"),
            ("a(-1)", "-1", "0", "a(0)"),
            ("a(b == c)", "b == c", "true", "a(true)"),
            ("a(1.max(b))", "1", "2", "a(2.max(b))"),
            ("a(b - 1)", "1", "2", "a(b - 2)"),
            ("a(b - -1)", "-1", "-2", "a(b - (-2))"),
            ("a(- -1)", "-1", "-2", "a(- (-2))"),
            ("a((-1).abs())", "-1", "-2", "a((-2).abs())"),
            ("return-1", "-1", "0", "return(0)"),
            ("a(b * c)", "b * c", "(b) + (c)", "a(((b) + (c)))"),
        ] {
            assert_eq!(edited(source, original, new), expected, "{source}");
        }
    }
}
