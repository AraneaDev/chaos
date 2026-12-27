//! Which change an error of the compiler is about, by the place that the error names.
//!
//! The compiler points at one main place and often at others. Most errors have their main place in
//! the text of one change. The rest is a guess: the switch around the place, or the function.

use crate::rust::instrument::{Function, Instrumented, Piece};
use serde::Deserialize;
use std::collections::BTreeSet;
use std::ops::Range;

/// What the compiler says, as cargo passes it on.
#[derive(Debug, Clone, Deserialize)]
pub(super) struct Diagnostic {
    pub message: String,
    pub code: Option<Code>,
    pub level: String,
    pub spans: Vec<Place>,
    #[serde(default)]
    pub children: Vec<Diagnostic>,
    pub rendered: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct Code {
    pub code: String,
}

/// A part of a file, in bytes.
#[derive(Debug, Clone, Deserialize)]
pub(super) struct Place {
    pub file_name: String,
    pub byte_start: usize,
    pub byte_end: usize,
    #[serde(default)]
    pub is_primary: bool,
    /// Where the macro was used that this is the code of.
    pub expansion: Option<Box<Expansion>>,
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct Expansion {
    pub span: Place,
}

/// An error, with only the places that are in the changed file.
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Fault {
    pub code: String,
    pub message: String,
    pub main: Vec<(usize, usize)>,
    pub others: Vec<(usize, usize)>,
    /// The error as a person reads it.
    pub text: String,
}

/// Something does not live long enough: E0515, E0597 and E0716.
const TOO_SHORT: [&str; 3] = ["E0515", "E0597", "E0716"];
const OF_BORROWS: [&str; 8] = [
    "E0381", "E0382", "E0499", "E0502", "E0505", "E0506", "E0597", "E0716",
];

impl Fault {
    /// The main ones first.
    pub fn places(&self) -> impl Iterator<Item = &(usize, usize)> {
        self.main.iter().chain(&self.others)
    }

    /// The changes that have a place in their new code.
    pub fn in_new_code(&self, pieces: &[Piece]) -> BTreeSet<u32> {
        let named = self.places().filter_map(|place| new_code_at(pieces, place));
        named.collect()
    }

    /// Whether every main place is in the new code of this change.
    pub fn is_only_in(&self, id: u32, pieces: &[Piece]) -> bool {
        let mut main = self.main.iter();
        !self.main.is_empty() && main.all(|place| new_code_at(pieces, place) == Some(id))
    }

    /// Whether it is about what is borrowed, moved or not there yet. It is then often told at a
    /// later use, in code that has nothing to do with the reason.
    pub fn is_of_borrows(&self) -> bool {
        OF_BORROWS.contains(&self.code.as_str())
    }

    /// Whether it is the switch of this change that does not compile, and not the change: what was
    /// a constant or lived until the end of the statement ends with the `if` now.
    pub fn is_of_switch(&self, id: u32, pieces: &[Piece]) -> bool {
        let touches = |piece: &Piece, &(start, end): &(usize, usize)| {
            piece.at.start < end && start < piece.at.end
        };
        let own = || pieces.iter().filter(|piece| piece.id == id);
        let on = |place| own().any(|piece| !piece.is_new_code && touches(piece, place));
        TOO_SHORT.contains(&self.code.as_str())
            && (self.main.iter()).all(|place| new_code_at(pieces, place).is_none())
            && self.main.iter().any(on)
    }
}

impl Diagnostic {
    /// `None` when it is no error, or only counts the others.
    pub fn fault(&self, is_changed_file: &dyn Fn(&str) -> bool) -> Option<Fault> {
        if !self.level.starts_with("error") || self.message.starts_with("aborting due to") {
            return None;
        }
        let (mut main, mut others) = (vec![], vec![]);
        for place in &self.spans {
            let list = if place.is_primary {
                &mut main
            } else {
                &mut others
            };
            place.add_to(list, is_changed_file);
        }
        for child in &self.children {
            for place in &child.spans {
                place.add_to(&mut others, is_changed_file);
            }
        }
        Some(Fault {
            code: (self.code.as_ref()).map_or_else(String::new, |code| code.code.clone()),
            message: self.message.clone(),
            main,
            others,
            text: self
                .rendered
                .clone()
                .unwrap_or_else(|| self.message.clone()),
        })
    }

    /// Where a switch is that was compiled. The switches ask a function that is marked as
    /// deprecated, so there is such a warning for each of them.
    pub fn switch_places(&self, is_changed_file: &dyn Fn(&str) -> bool) -> Vec<(usize, usize)> {
        let mut places = vec![];
        let is_deprecated = (self.code.as_ref()).is_some_and(|code| code.code == "deprecated");
        if is_deprecated && self.message.contains("chaos_rt::on") {
            for place in &self.spans {
                place.add_to(&mut places, is_changed_file);
            }
        }
        places
    }

    /// The change whose switch this names.
    pub fn compiled_switch(
        &self,
        is_changed_file: &dyn Fn(&str) -> bool,
        pieces: &[Piece],
    ) -> Option<u32> {
        let places = self.switch_places(is_changed_file);
        places.iter().find_map(|place| new_code_at(pieces, place))
    }
}

impl Place {
    /// Adds it, and where the macros around it are used.
    fn add_to(&self, list: &mut Vec<(usize, usize)>, is_changed_file: &dyn Fn(&str) -> bool) {
        let mut place = Some(self);
        while let Some(this) = place {
            if is_changed_file(&this.file_name) {
                list.push((this.byte_start, this.byte_end));
            }
            place = this.expansion.as_ref().map(|expansion| &expansion.span);
        }
    }
}

/// Whose error it can be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Blame {
    /// The error is in what these changes put in. Another change can still be the reason.
    Changes(BTreeSet<u32>),
    /// The changes of one expression.
    Switch(Vec<u32>),
    /// The changes of one function.
    Function(Vec<u32>),
}

/// `None` when there is no change near the error.
pub(super) fn blame(fault: &Fault, written: &Instrumented) -> Option<Blame> {
    let pieces = &written.pieces;
    for places in [&fault.main, &fault.others] {
        let ids = places.iter().filter_map(|place| new_code_at(pieces, place));
        let ids: BTreeSet<u32> = ids.collect();
        if !ids.is_empty() {
            return Some(Blame::Changes(ids));
        }
    }
    // Such as `&(switch)`, which no longer lives as long as the program.
    let mut main = fault.main.iter();
    if let Some(ids) = main.find_map(|place| only_switch_in(pieces, place)) {
        return Some(Blame::Switch(ids));
    }
    if let Some(ids) = fault
        .places()
        .find_map(|place| switch_around(pieces, place))
    {
        return Some(Blame::Switch(ids));
    }
    let function = (fault.places()).find_map(|place| function_around(&written.functions, place))?;
    Some(Blame::Function(function.mutants.clone()))
}

/// All changes of the function that a change is in, or the change alone when it is in none.
pub(super) fn function_of(id: u32, written: &Instrumented) -> Vec<u32> {
    let mut functions = written.functions.iter();
    let own = functions.find(|function| function.mutants.contains(&id));
    own.map_or_else(|| vec![id], |function| function.mutants.clone())
}

pub(super) fn holds(range: &Range<usize>, &(start, end): &(usize, usize)) -> bool {
    range.start <= start && end <= range.end
}

fn new_code_at(pieces: &[Piece], place: &(usize, usize)) -> Option<u32> {
    let around = pieces
        .iter()
        .filter(|piece| piece.is_new_code && holds(&piece.at, place));
    around.min_by_key(|piece| piece.at.len()).map(|p| p.id)
}

fn switch_around(pieces: &[Piece], place: &(usize, usize)) -> Option<Vec<u32>> {
    let around = || {
        pieces
            .iter()
            .filter(|piece| !piece.is_new_code && holds(&piece.at, place))
    };
    let smallest = &around().min_by_key(|piece| piece.at.len())?.at;
    let ids: BTreeSet<u32> = around()
        .filter(|piece| piece.at == *smallest)
        .map(|piece| piece.id)
        .collect();
    Some(ids.into_iter().collect())
}

/// The changes of the switch in this place, when there is one and no other beside it.
fn only_switch_in(pieces: &[Piece], &(start, end): &(usize, usize)) -> Option<Vec<u32>> {
    let place = start..end;
    let inside = || {
        let switches = pieces.iter().filter(|piece| !piece.is_new_code);
        switches.filter(|piece| holds(&place, &(piece.at.start, piece.at.end)))
    };
    let largest = &inside().max_by_key(|piece| piece.at.len())?.at;
    if !inside().all(|piece| holds(largest, &(piece.at.start, piece.at.end))) {
        return None;
    }
    let ids: BTreeSet<u32> = inside()
        .filter(|piece| piece.at == *largest)
        .map(|piece| piece.id)
        .collect();
    Some(ids.into_iter().collect())
}

/// The smallest one that has changes.
fn function_around<'w>(functions: &'w [Function], place: &(usize, usize)) -> Option<&'w Function> {
    let around = functions
        .iter()
        .filter(|function| !function.mutants.is_empty() && holds(&function.at, place));
    around.min_by_key(|function| function.at.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn piece(at: Range<usize>, id: u32, is_new_code: bool) -> Piece {
        Piece {
            at,
            id,
            is_new_code,
        }
    }

    fn fault(main: &[(usize, usize)], others: &[(usize, usize)]) -> Fault {
        Fault {
            code: "E0308".to_string(),
            message: "mismatched types".to_string(),
            main: main.to_vec(),
            others: others.to_vec(),
            text: String::new(),
        }
    }

    /// A function at 0..100 with a switch of the changes 1 and 2 around 10..40, one of change 3
    /// around 50..60, and a function with change 4 at 70..90 in it.
    fn written() -> Instrumented {
        Instrumented {
            source: " ".repeat(200),
            switched: vec![1, 2, 3, 4],
            left_out: vec![],
            pieces: vec![
                piece(5..8, 1, true),
                piece(8..10, 2, true),
                piece(10..40, 1, false),
                piece(10..40, 2, false),
                piece(50..60, 3, false),
                piece(75..80, 4, true),
            ],
            functions: vec![
                Function {
                    at: 0..100,
                    const_at: None,
                    mutants: vec![1, 2, 3],
                },
                Function {
                    at: 70..90,
                    const_at: None,
                    mutants: vec![4],
                },
            ],
            has_statics: false,
        }
    }

    #[test]
    fn the_first_rule_that_names_a_change_counts() {
        let written = written();
        let blamed = |main: &[_], others: &[_]| blame(&fault(main, others), &written);
        assert_eq!(
            blamed(&[(8, 9)], &[(5, 6)]),
            Some(Blame::Changes([2].into()))
        );
        assert_eq!(
            blamed(&[(15, 16)], &[(5, 6)]),
            Some(Blame::Changes([1].into()))
        );
        assert_eq!(
            blamed(&[(15, 16)], &[(45, 46)]),
            Some(Blame::Switch(vec![1, 2]))
        );
        assert_eq!(blamed(&[(50, 60)], &[]), Some(Blame::Switch(vec![3])));
        assert_eq!(blamed(&[(45, 65)], &[]), Some(Blame::Switch(vec![3])));
        assert_eq!(
            blamed(&[(0, 65)], &[]),
            Some(Blame::Function(vec![1, 2, 3]))
        );
        assert_eq!(
            blamed(&[(45, 46)], &[]),
            Some(Blame::Function(vec![1, 2, 3]))
        );
        assert_eq!(blamed(&[(85, 86)], &[]), Some(Blame::Function(vec![4])));
        assert_eq!(blamed(&[(150, 151)], &[]), None);
        assert_eq!(blamed(&[], &[]), None);
    }

    #[test]
    fn the_switch_is_to_blame_only_when_it_ends_something_too_soon() {
        let written = written();
        let is_of_switch = |code: &str, main: &[_]| {
            let mut fault = fault(main, &[]);
            fault.code = code.to_string();
            fault.is_of_switch(3, &written.pieces)
        };
        assert!(is_of_switch("E0515", &[(49, 60)]));
        assert!(is_of_switch("E0716", &[(52, 53)]));
        assert!(!is_of_switch("E0308", &[(49, 60)]));
        assert!(!is_of_switch("E0515", &[(61, 65)]));
        assert!(!is_of_switch("E0515", &[(8, 9), (49, 60)]));
    }

    #[test]
    fn a_place_in_a_macro_leads_to_where_it_is_used() {
        let json = r#"{"message":"m","code":{"code":"E0308"},"level":"error","rendered":"r",
            "children":[],"spans":[{"file_name":"/std/macros.rs","byte_start":1,"byte_end":2,
            "is_primary":true,"expansion":{"span":{"file_name":"src/a.rs","byte_start":30,
            "byte_end":31,"is_primary":false,"expansion":null}}}]}"#;
        let diagnostic: Diagnostic = serde_json::from_str(json).unwrap();
        let fault = diagnostic.fault(&|file| file == "src/a.rs").unwrap();
        assert_eq!(fault.main, [(30, 31)]);
    }

    #[test]
    fn only_errors_with_something_to_say_are_faults() {
        let diagnostic = |level: &str, message: &str| Diagnostic {
            message: message.to_string(),
            code: None,
            level: level.to_string(),
            spans: vec![],
            children: vec![],
            rendered: None,
        };
        let is_fault = |level, message| diagnostic(level, message).fault(&|_| true).is_some();
        assert!(is_fault("error", "cannot find `x`"));
        assert!(is_fault("error: internal compiler error", "unexpected"));
        assert!(!is_fault("error", "aborting due to 2 previous errors"));
        assert!(!is_fault("warning", "unused"));
        assert!(!is_fault("failure-note", "For more information"));
    }
}
