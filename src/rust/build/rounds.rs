//! Which changes to take out for the errors of a round, and which of them to put back.
//!
//! What the compiler points at is taken out at once. Where that is only a guess, all changes of the
//! switch or of the function go first, so that the rest builds soon. After that they go back in
//! halves until those are found that do not compile.

use super::errors::{Blame, Fault, blame, function_of};
use crate::rust::instrument::{Instrumented, Without};
use std::collections::BTreeSet;

/// In this many rounds only the change that an error names is taken out. After them its whole
/// function goes, because errors come one after the other there.
const EXACT_ROUNDS: usize = 5;
/// With the ones that try what can go back.
pub(super) const MOST_ROUNDS: usize = 15;

#[derive(Debug, Default)]
pub(super) struct Search {
    pub without: Without,
    doubts: Vec<Doubt>,
    /// What the last build that worked was without.
    worked: Option<Without>,
}

/// Changes that were taken out together, one or more of which do not compile.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Doubt {
    /// What can still go back, the next one last.
    waiting: Vec<Part>,
    /// What is back in and has not been built yet.
    tried: Option<Part>,
    /// They are the changes of one expression.
    is_switch: bool,
    has_failed: bool,
    has_worked: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Part {
    ids: Vec<u32>,
    /// The other half of a part that does not build is the next one that waits.
    is_first_half: bool,
    /// Trying it whole is no use, as its other half does build.
    is_known: bool,
}

/// Both halves, the first one last.
fn halves(ids: &[u32]) -> [Part; 2] {
    let (first, second) = ids.split_at(ids.len().div_ceil(2));
    [(second, false), (first, true)].map(|(ids, is_first_half)| Part {
        ids: ids.to_vec(),
        is_first_half,
        is_known: false,
    })
}

impl Search {
    /// Whether something is back in that did not build before.
    pub fn is_trying(&self) -> bool {
        self.doubts.iter().any(|doubt| doubt.tried.is_some())
    }

    pub fn has_built(&mut self) {
        self.worked = Some(self.without.clone());
        for doubt in &mut self.doubts {
            let Some(part) = doubt.tried.take() else {
                continue;
            };
            doubt.has_worked = true;
            if part.is_first_half
                && let Some(other) = doubt.waiting.last_mut()
            {
                other.is_known = true;
            }
        }
    }

    /// Puts something back of each doubt. `false` when nothing is left to try.
    pub fn try_more(&mut self) -> bool {
        for doubt in &mut self.doubts {
            if doubt.tried.is_some() {
                continue;
            }
            while let Some(part) = doubt.waiting.pop() {
                if part.is_known && part.ids.len() > 1 {
                    doubt.waiting.extend(halves(&part.ids));
                    continue;
                }
                for id in &part.ids {
                    self.without.mutants.remove(id);
                }
                doubt.tried = Some(part);
                break;
            }
        }
        self.is_trying()
    }

    /// Back to what the last build that worked was without. The rest stays out.
    pub fn give_up(&mut self) {
        self.doubts.clear();
        if let Some(worked) = &self.worked {
            self.without = worked.clone();
        }
    }

    /// Takes out what the errors are about. `false` when no change explains one of them.
    pub fn has_failed(
        &mut self,
        faults: &BTreeSet<Fault>,
        written: &Instrumented,
        rounds: usize,
    ) -> bool {
        let blamed: Vec<Blame> = faults.iter().filter_map(|f| blame(f, written)).collect();
        let is_trying = self.is_trying();
        let is_exact = is_trying || rounds <= EXACT_ROUNDS;
        let mut sure = BTreeSet::new();
        let mut guessed: Vec<(BTreeSet<u32>, bool)> = vec![];
        for blame in &blamed {
            match blame {
                Blame::Change(id) if is_exact => {
                    sure.insert(*id);
                }
                Blame::Change(id) => {
                    guessed.push((function_of(*id, written).into_iter().collect(), false))
                }
                Blame::Const(functions) => self.without.keep_const.extend(functions),
                Blame::Switch(ids) => guessed.push((ids.iter().copied().collect(), true)),
                Blame::Function(ids) => guessed.push((ids.iter().copied().collect(), false)),
            }
        }
        self.without.mutants.extend(&sure);
        if is_trying {
            self.sort_tried(&sure, &guessed);
            return true;
        }
        // An error can follow from one that is explained in the same function.
        let near: BTreeSet<u32> = (sure.iter())
            .flat_map(|id| function_of(*id, written))
            .collect();
        guessed.retain(|(ids, _)| ids.is_disjoint(&near));
        for (ids, is_switch) in joined(guessed) {
            self.without.mutants.extend(&ids);
            let ids: Vec<u32> = ids.into_iter().collect();
            if ids.len() > 1 {
                self.doubts.push(Doubt {
                    waiting: halves(&ids).to_vec(),
                    tried: None,
                    is_switch,
                    has_failed: false,
                    has_worked: false,
                });
            }
        }
        !blamed.is_empty()
    }

    /// What was tried and is to blame goes out again.
    fn sort_tried(&mut self, sure: &BTreeSet<u32>, guessed: &[(BTreeSet<u32>, bool)]) {
        let is_guilty = |part: &Part| {
            let mut ids = part.ids.iter();
            ids.any(|id| guessed.iter().any(|(guessed, _)| guessed.contains(id)))
        };
        let has_sure = |part: &Part| part.ids.iter().any(|id| sure.contains(id));
        let tried = || self.doubts.iter().filter_map(|doubt| doubt.tried.as_ref());
        // Else an error elsewhere comes from one of them.
        let is_named = tried().any(|part| is_guilty(part) || has_sure(part));
        for doubt in &mut self.doubts {
            let Some(part) = doubt.tried.take() else {
                continue;
            };
            if has_sure(&part) {
                let rest = part.ids.iter().copied();
                let rest: Vec<u32> = rest.filter(|id| !sure.contains(id)).collect();
                self.without.mutants.extend(&part.ids);
                if !rest.is_empty() {
                    doubt.waiting.push(Part {
                        ids: rest,
                        is_first_half: false,
                        is_known: false,
                    });
                }
            } else if is_guilty(&part) || !is_named {
                self.without.mutants.extend(&part.ids);
                let is_open = doubt.is_switch && !doubt.has_worked;
                if is_open && doubt.has_failed {
                    // Neither half builds, so it is the switch and not what is in it.
                    doubt.waiting.clear();
                } else if part.ids.len() > 1 {
                    // For a switch the other half says more than a part of this one.
                    let at = if is_open { 0 } else { doubt.waiting.len() };
                    doubt.waiting.splice(at..at, halves(&part.ids));
                }
                doubt.has_failed = true;
            } else {
                doubt.tried = Some(part);
            }
        }
    }
}

/// Those that have a change in common become one.
fn joined(guessed: Vec<(BTreeSet<u32>, bool)>) -> Vec<(BTreeSet<u32>, bool)> {
    let mut groups: Vec<(BTreeSet<u32>, bool)> = vec![];
    for (mut ids, mut is_switch) in guessed {
        while let Some(at) = groups
            .iter()
            .position(|(other, _)| !other.is_disjoint(&ids))
        {
            let (other, other_is_switch) = groups.swap_remove(at);
            is_switch = is_switch && other_is_switch && other == ids;
            ids.extend(other);
        }
        groups.push((ids, is_switch));
    }
    groups
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rust::instrument::{Function, Piece};

    /// One function with these changes in it, all in one switch when `is_switch`.
    fn written(ids: impl Iterator<Item = u32>, without: &Without, is_switch: bool) -> Instrumented {
        let left: Vec<u32> = ids.filter(|id| !without.mutants.contains(id)).collect();
        let pieces = left.iter().map(|&id| Piece {
            at: 10..20,
            id,
            is_new_code: false,
        });
        Instrumented {
            source: String::new(),
            pieces: pieces.filter(|_| is_switch).collect(),
            functions: vec![Function {
                at: 0..100,
                const_at: None,
                mutants: left.clone(),
            }],
            switched: left,
            left_out: vec![],
            has_statics: false,
        }
    }

    /// What is taken out in the end, and in how many rounds, when the function builds only by
    /// this rule.
    fn search(
        count: u32,
        is_switch: bool,
        builds: impl Fn(&Instrumented) -> bool,
    ) -> (Vec<u32>, usize) {
        let mut search = Search::default();
        let faults = BTreeSet::from([Fault {
            code: "E0502".to_string(),
            message: String::new(),
            main: vec![(12, 13)],
            others: vec![],
            text: String::new(),
        }]);
        for rounds in 1..=50 {
            let written = written(1..=count, &search.without, is_switch);
            if builds(&written) {
                search.has_built();
                if !search.try_more() {
                    return (search.without.mutants.into_iter().collect(), rounds);
                }
            } else {
                let was_trying = search.is_trying();
                assert!(search.has_failed(&faults, &written, rounds));
                if was_trying {
                    search.try_more();
                }
            }
        }
        panic!("it does not end");
    }

    #[test]
    fn those_that_do_not_compile_are_found_by_halves() {
        for culprits in [vec![1], vec![5], vec![8], vec![2, 7], vec![3, 4, 5]] {
            let has_one = |w: &Instrumented| w.switched.iter().any(|id| culprits.contains(id));
            let (out, rounds) = search(8, false, |written| !has_one(written));
            assert_eq!(out, culprits);
            assert!(culprits.len() > 1 || rounds <= 9, "{culprits:?}: {rounds}");
        }
        let (out, rounds) = search(100, false, |w| !w.switched.contains(&70));
        assert_eq!(out, [70]);
        assert!(rounds <= MOST_ROUNDS, "{rounds}");
    }

    #[test]
    fn a_switch_that_does_not_compile_goes_as_a_whole() {
        let (out, rounds) = search(6, true, |written| written.switched.is_empty());
        assert_eq!(out, [1, 2, 3, 4, 5, 6]);
        // With all, with none, each half, and what is left.
        assert_eq!(rounds, 5);
        // One change in it is still found.
        let (out, _) = search(6, true, |written| !written.switched.contains(&2));
        assert_eq!(out, [2]);
        let (out, _) = search(6, true, |written| !written.switched.contains(&5));
        assert_eq!(out, [5]);
    }

    #[test]
    fn what_was_tried_stays_out_when_there_is_no_time() {
        let mut search = Search::default();
        search.without.mutants.extend([1, 2, 3]);
        search.has_built();
        search.doubts.push(Doubt {
            waiting: halves(&[1, 2]).to_vec(),
            tried: None,
            is_switch: false,
            has_failed: false,
            has_worked: false,
        });
        assert!(search.try_more());
        assert_eq!(search.without.mutants, BTreeSet::from([2, 3]));
        search.give_up();
        assert_eq!(search.without.mutants, BTreeSet::from([1, 2, 3]));
        assert!(!search.is_trying() && !search.try_more());
    }

    #[test]
    fn a_guess_waits_for_what_is_sure_in_the_same_function() {
        let mut one = written(1..=4, &Without::default(), false);
        one.pieces.push(Piece {
            at: 30..40,
            id: 3,
            is_new_code: true,
        });
        let at = |place| Fault {
            code: String::new(),
            message: String::new(),
            main: vec![place],
            others: vec![],
            text: String::new(),
        };
        let faults = BTreeSet::from([at((31, 32)), at((50, 51))]);
        let mut search = Search::default();
        assert!(search.has_failed(&faults, &one, 1));
        assert_eq!(search.without.mutants, BTreeSet::from([3]));
        // After some rounds its whole function goes.
        let mut search = Search::default();
        assert!(search.has_failed(&faults, &one, EXACT_ROUNDS + 1));
        assert_eq!(search.without.mutants, BTreeSet::from([1, 2, 3, 4]));
        assert_eq!(search.doubts.len(), 1);
        assert!(!search.has_failed(&BTreeSet::from([at((200, 201))]), &one, 1));
    }
}
