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

use super::errors::{Fault, function_around, holds};
use crate::find::Found;
use crate::mutant::{Mutant, Place};
use crate::rust::cargo::Edition;
use crate::rust::instrument::{Instrumented, Piece, Without, instrument};
use std::collections::BTreeSet;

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
    let replaced = mutants
        .iter()
        .filter(|m| matches!(m.place, Place::Expression | Place::FunctionBody { .. }));
    replaced.map(|m| m.id).collect()
}

/// The source with the edits of these changes, one in each function. `switched` says which are in.
pub(super) fn make(
    source: &str,
    found: &Found,
    ids: &BTreeSet<u32>,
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
            is_apart && (index_of(m).is_none() || index_of(other) != index_of(m))
        });
        if is_free {
            chosen.push(m);
        }
    }
    chosen.sort_by_key(|m| m.span.start);
    // From the back, so that the places in front stay as they are.
    for m in chosen.iter().rev() {
        let code = match m.place {
            Place::Expression => format!("({})", m.code()),
            _ => format!("{{ {} }}", m.code()),
        };
        let (start, end) = (m.span.start, m.span.end);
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

/// The edits that these errors are of. An error names only the function that it is in at its main
/// place, and there is one edit in each.
pub(super) fn failed(faults: &BTreeSet<Fault>, made: &Instrumented) -> BTreeSet<u32> {
    let places = faults.iter().flat_map(|fault| &fault.main);
    let failed = places.filter_map(|place| {
        let own = made.pieces.iter().find(|piece| holds(&piece.at, place));
        let function = || {
            function_around(&made.functions, place)?
                .mutants
                .first()
                .copied()
        };
        own.map(|piece| piece.id).or_else(function)
    });
    failed.collect()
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
        let made = make(source, &found, &ids, 1, Edition::E2021);
        let mut expected = vec![inner[0], outer[0], last[0]];
        expected.sort_unstable();
        let mut switched = made.switched.clone();
        switched.sort_unstable();
        assert_eq!(switched, expected);
        assert!(!made.source.contains("chaos_rt"));
        let fault_at = |text: &str| {
            let at = made.source.find(text).unwrap();
            let fault = Fault {
                main: vec![(at, at + text.len())],
                ..Fault::default()
            };
            failed(&[fault].into(), &made)
        };
        assert_eq!(fault_at("fn inner(b: u8)"), [inner[0]].into());
        assert_eq!(fault_at("(a: u8)"), [outer[0]].into());
        assert_eq!(fault_at("c: u8"), [last[0]].into());
        // A body with an edit of its own in it has to wait for that one.
        let bodies = replaceable(&found.mutants);
        let made = make(source, &found, &bodies, 1, Edition::E2021);
        let mut spans: Vec<_> = (found.mutants.iter())
            .filter(|m| made.switched.contains(&m.id))
            .map(|m| (m.span.start, m.span.end))
            .collect();
        spans.sort_unstable();
        assert!(spans.is_sorted_by(|a, b| a.1 <= b.0), "{spans:?}");
    }
}
