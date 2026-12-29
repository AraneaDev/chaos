//! Edits that the compiler only refuses by a lint, such as `b == 256` for a `u8`.
//!
//! These lints forbid something unless the project says otherwise, in the source, in `Cargo.toml` or
//! with a flag. The switches need a build with all lints off, or a project that forbids warnings
//! would never build. So there these few are asked for as warnings, which says nothing of what the
//! project allows. Each change with such a warning in its new code is then made as an edit, without a
//! switch and with the levels of the project. Only an error there says that it does not compile.
//!
//! The edits go into one build. A warning is there with all other changes behind a switch, so it does
//! not come from another edit.
//!
//! A lint does not look through a switch: in `a / (if on { 0 } else { 1 })` it sees no zero. See
//! `Places::operands` and `Places::indexes` of `instrument` for what is done about that. What is still
//! missed is judged like any other change: a number that comes to its place by way of a variable, and
//! an index in something that is changed, borrowed, called or indexed again.

use super::errors::Fault;
use crate::rust::instrument::Instrumented;
use std::collections::{BTreeMap, BTreeSet};

pub(super) const LINTS: [&str; 3] = [
    "arithmetic_overflow",
    "overflowing_literals",
    "unconditional_panic",
];

/// A change, and the lint that warned about its new code.
pub(super) type Warning = (u32, &'static str);

#[derive(Debug, Default)]
pub(super) struct Refusals {
    /// With a warning, by which lint, and not made as an edit yet.
    doubted: BTreeMap<u32, BTreeSet<&'static str>>,
    refused: BTreeSet<u32>,
    allowed: BTreeSet<u32>,
    /// No edit can be made, or a build of them failed for a reason that is not in the code.
    is_over: bool,
}

impl Refusals {
    /// Notes the changes that a build has warned about.
    pub fn doubt(&mut self, warnings: BTreeSet<Warning>) {
        for (id, lint) in warnings {
            if !self.refused.contains(&id) && !self.allowed.contains(&id) {
                self.doubted.entry(id).or_default().insert(lint);
            }
        }
    }

    pub fn stop(&mut self) {
        self.is_over = true;
    }

    /// The ones to make as an edit.
    pub fn next(&self) -> BTreeSet<u32> {
        if self.is_over {
            return BTreeSet::new();
        }
        self.doubted()
    }

    /// After the build of `made`, `None` when it worked.
    pub fn after(&mut self, faults: Option<&BTreeSet<Fault>>, made: &Instrumented) {
        if faults.is_some_and(|faults| faults.iter().all(|fault| fault.main.is_empty())) {
            return self.stop();
        }
        for id in &made.switched {
            let Some(lints) = self.doubted.remove(id) else {
                continue;
            };
            // The place is `a[2]`, of which the edit is only the number. Another edit can be in there
            // too. It has the same lint then, at the same level.
            let is_refused = faults.into_iter().flatten().any(|fault| {
                lints.contains(fault.code.as_str()) && fault.has_main_near(*id, &made.pieces)
            });
            let known = if is_refused {
                &mut self.refused
            } else {
                &mut self.allowed
            };
            known.insert(*id);
        }
    }

    pub fn refused(&self) -> &BTreeSet<u32> {
        &self.refused
    }

    pub fn doubted(&self) -> BTreeSet<u32> {
        self.doubted.keys().copied().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rust::instrument::Piece;

    #[test]
    fn only_an_error_of_the_edit_refuses_it() {
        let made = Instrumented {
            source: String::new(),
            switched: vec![1, 2, 3],
            left_out: vec![],
            pieces: (1..=3)
                .map(|id| Piece {
                    at: id as usize * 10..id as usize * 10 + 5,
                    id,
                    is_new_code: true,
                })
                .collect(),
            functions: vec![],
            has_statics: false,
        };
        let fault = |code: &str, at| Fault {
            code: code.to_string(),
            main: vec![(at, at + 1)],
            ..Fault::default()
        };
        let mut refusals = Refusals::default();
        let [overflow, panic] = ["overflowing_literals", "unconditional_panic"];
        refusals.doubt([(1, overflow), (2, overflow), (3, overflow), (4, panic)].into());
        let mut around = fault(panic, 28);
        around.main[0].1 = 36;
        let faults = [fault(overflow, 11), fault("unused_parens", 21), around];
        let faults: BTreeSet<Fault> = faults.into();
        refusals.after(Some(&faults), &made);
        assert_eq!(*refusals.refused(), [1].into());
        // They are known now, and the last one was not in it.
        refusals.doubt([(1, overflow), (2, panic), (3, overflow)].into());
        assert_eq!(refusals.next(), [4].into());
        // The linker.
        refusals.after(Some(&[Fault::default()].into()), &made);
        assert_eq!(refusals.next(), [].into());
        assert_eq!(refusals.doubted(), [4].into());

        let mut refusals = Refusals::default();
        refusals.doubt([(3, panic)].into());
        refusals.after(Some(&faults), &made);
        assert_eq!(*refusals.refused(), [3].into());
    }
}
