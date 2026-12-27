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
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Fault {
    pub code: String,
    pub message: String,
    pub main: Vec<(usize, usize)>,
    pub others: Vec<(usize, usize)>,
    /// The error as a person reads it.
    pub text: String,
}

/// A constant needs something that is not a `const fn`.
const NOT_CONST: &str = "E0015";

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

    /// The change whose switch this names. The switches ask a function that is marked as
    /// deprecated, so there is such a warning for each one that was compiled.
    pub fn compiled_switch(
        &self,
        is_changed_file: &dyn Fn(&str) -> bool,
        pieces: &[Piece],
    ) -> Option<u32> {
        if self.code.as_ref()?.code != "deprecated" || !self.message.contains("chaos_rt::on") {
            return None;
        }
        let mut places = vec![];
        for place in &self.spans {
            place.add_to(&mut places, is_changed_file);
        }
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

/// What to take out for an error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Blame {
    /// The error is in what this change puts in.
    Change(u32),
    /// Functions that have to stay `const`, by where the word is in the original source.
    Const(Vec<usize>),
    /// One of these, or all of them together: the changes of one expression.
    Switch(Vec<u32>),
    /// One or more of these: the changes of one function.
    Function(Vec<u32>),
}

/// The change or changes that an error is about, `None` when no change explains it.
pub(super) fn blame(fault: &Fault, written: &Instrumented) -> Option<Blame> {
    if fault.code == NOT_CONST {
        let functions = made_not_const(fault, written);
        if !functions.is_empty() {
            return Some(Blame::Const(functions));
        }
    }
    let all = || fault.main.iter().chain(&fault.others);
    if let Some(id) = all().find_map(|place| new_code_at(&written.pieces, place)) {
        return Some(Blame::Change(id));
    }
    // Such as `&(switch)`, which no longer lives as long as the program.
    let mut main = fault.main.iter();
    if let Some(ids) = main.find_map(|place| only_switch_in(&written.pieces, place)) {
        return Some(Blame::Switch(ids));
    }
    if let Some(ids) = all().find_map(|place| switch_around(&written.pieces, place)) {
        return Some(Blame::Switch(ids));
    }
    let function = all().find_map(|place| function_around(&written.functions, place))?;
    Some(Blame::Function(function.mutants.clone()))
}

/// All changes of the function that a change is in, or the change alone when it is in none.
pub(super) fn function_of(id: u32, written: &Instrumented) -> Vec<u32> {
    let mut functions = written.functions.iter();
    let own = functions.find(|function| function.mutants.contains(&id));
    own.map_or_else(|| vec![id], |function| function.mutants.clone())
}

fn holds(range: &Range<usize>, &(start, end): &(usize, usize)) -> bool {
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

/// The functions that lost their `const` to a switch and that the error can be about. It is told at
/// the place that calls the function, also in another file, and names it.
fn made_not_const(fault: &Fault, written: &Instrumented) -> Vec<usize> {
    let Some(name) = called(&fault.message) else {
        return vec![];
    };
    let functions = written.functions.iter().filter(|function| {
        let text = written.source.get(function.at.clone()).unwrap_or("");
        !function.mutants.is_empty() && name_of(text) == Some(&name)
    });
    functions.filter_map(|function| function.const_at).collect()
}

/// `f` in "cannot call non-const method `S::<T>::f` in constants".
fn called(message: &str) -> Option<String> {
    let path = message.split('`').nth(1)?;
    let mut depth = 0;
    let mut plain = String::new();
    for sign in path.chars() {
        match sign {
            '<' => depth += 1,
            '>' => depth -= 1,
            _ if depth == 0 => plain.push(sign),
            _ => {}
        }
    }
    let mut parts = plain.rsplit("::").filter(|part| !part.is_empty());
    Some(parts.next()?.trim_start_matches("r#").to_string())
}

/// The name of the function that this is the text of.
fn name_of(function: &str) -> Option<&str> {
    let mut words = function
        .split(|sign: char| !(sign.is_alphanumeric() || sign == '_' || sign == '#'))
        .filter(|word| !word.is_empty());
    words.find(|word| *word == "fn")?;
    words.next().map(|name| name.trim_start_matches("r#"))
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
        assert_eq!(blamed(&[(8, 9)], &[(5, 6)]), Some(Blame::Change(2)));
        assert_eq!(blamed(&[(15, 16)], &[(5, 6)]), Some(Blame::Change(1)));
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

    #[test]
    fn the_name_of_a_called_function_is_found_in_every_form() {
        for (message, name) in [
            ("cannot call non-const function `f` in constants", "f"),
            (
                "cannot call non-const function `a::b::f::<i32>` in statics",
                "f",
            ),
            (
                "cannot call non-const method `S::<a::T>::len` in constants",
                "len",
            ),
            (
                "cannot call non-const associated function `<S as T>::new` in constants",
                "new",
            ),
            ("cannot call non-const function `r#in` in constants", "in"),
        ] {
            assert_eq!(called(message).as_deref(), Some(name), "{message}");
        }
        assert_eq!(called("something else"), None);
        assert_eq!(
            name_of("pub(crate) unsafe extern \"C\" fn r#in<T>()"),
            Some("in")
        );
        assert_eq!(name_of(" fn f(){ g() }"), Some("f"));
    }

    #[test]
    fn a_function_with_that_name_keeps_its_const() {
        let source = "        fn f(){ on }        fn f(){}        fn g(){ on }".to_string();
        let function = |at, const_at, mutants| Function {
            at,
            const_at,
            mutants,
        };
        let written = Instrumented {
            functions: vec![
                function(0..20, Some(0), vec![1]),
                function(20..36, Some(18), vec![]),
                function(36..56, Some(30), vec![2]),
            ],
            source,
            ..written()
        };
        let mut error = fault(&[(200, 201)], &[]);
        error.code = NOT_CONST.to_string();
        error.message = "cannot call non-const function `m::f` in constants".to_string();
        assert_eq!(blame(&error, &written), Some(Blame::Const(vec![0])));
        error.message = "cannot call non-const function `h` in constants".to_string();
        assert_eq!(blame(&error, &written), None);
    }
}
