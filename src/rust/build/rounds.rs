//! Which changes to take out for the errors of a round, and which of them to put back.
//!
//! Until the first build that works all that an error is near to goes out. That is only a
//! suspicion: the compiler often points at one change for the error of another. After that they
//! come back in groups, all functions in the same round, since an error in a body stays in its
//! function. A group that does not build is split, until one change is left. That one is tried with
//! all others of its function out. Only when it fails there it does not compile: an error with
//! others in can come from them, also when it does not name them.

use super::errors::{Blame, Fault, blame, function_of, holds};
use super::names::{ConstNames, Needed};
use super::{DOES_NOT_COMPILE, NO_SWITCH_HERE, NOT_TRIED, NOT_WITH_OTHERS};
use crate::rust::instrument::{Instrumented, Without};
use std::collections::{BTreeMap, BTreeSet};

/// How many builds there are at most.
pub(super) const MOST_ROUNDS: usize = 40;
/// In this many rounds only the change that an error names is taken out. After them its whole
/// function goes, because errors come one after the other there.
const EXACT_ROUNDS: usize = 5;

/// What to do after a round.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Next {
    /// Once more, with what `without` gives now.
    Build,
    /// The last build is the one to use.
    Done,
    /// It also fails without any change.
    Unexplained,
}

/// What can have the same error.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Home {
    /// By the place in `Instrumented::functions`, which is the same in all rounds.
    Function(usize),
    /// A change that is in no function.
    Change(u32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    /// Nothing has been built yet.
    Suspecting,
    /// As `Suspecting`, with every change out.
    Empty,
    /// What was taken out comes back.
    Trying,
    /// The last build, of all that was found good.
    Closing,
    /// That did not build, so it is the one of before that did.
    GoingBack,
}

#[derive(Debug)]
pub(super) struct Search {
    names: ConstNames,
    /// The ones that are written as an expression of their own.
    expressions: BTreeSet<u32>,
    most: usize,
    rounds: usize,
    stage: Stage,
    homes: BTreeMap<Home, Vec<u32>>,
    /// Out until the first build that works. The first ones are named by an error.
    named: BTreeSet<u32>,
    suspects: BTreeSet<u32>,
    /// Functions that a constant needs, and those where only the name says so.
    constant: BTreeSet<usize>,
    perhaps_constant: BTreeSet<usize>,
    /// By function, where its `const` is.
    const_at: BTreeMap<usize, usize>,
    groups: BTreeMap<Home, Group>,
    /// An error named none of the groups, so they are tried one after the other.
    one_by_one: bool,
    splits: usize,
    reasons: BTreeMap<u32, &'static str>,
    /// What the last build that worked was without.
    worked: Option<Without>,
}

/// The changes of a function that are still out.
#[derive(Debug, Default)]
struct Group {
    waiting: Vec<Part>,
    /// Back in, and not in a build that worked yet.
    tried: Option<Part>,
    /// This one is tried with all others of the function out, also the good ones.
    alone: Option<u32>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Part {
    ids: Vec<u32>,
    /// The number of the split that made it. When the other half builds, this one does not.
    half_of: Option<usize>,
    is_known_bad: bool,
    /// One change that has built without the others of its function.
    builds_alone: bool,
}

impl Part {
    fn of(ids: Vec<u32>) -> Part {
        Part {
            ids,
            ..Part::default()
        }
    }

    fn halves(self, number: usize) -> [Part; 2] {
        let (first, second) = self.ids.split_at(self.ids.len().div_ceil(2));
        [first, second].map(|ids| Part {
            ids: ids.to_vec(),
            half_of: Some(number),
            ..Part::default()
        })
    }
}

impl Group {
    fn is_active(&self) -> bool {
        self.tried.is_some() || self.alone.is_some()
    }
}

impl Search {
    /// `written` has every change in it.
    pub fn new(
        written: &Instrumented,
        names: ConstNames,
        expressions: BTreeSet<u32>,
        most: usize,
    ) -> Search {
        let functions = || written.functions.iter().enumerate();
        let mut homes: BTreeMap<Home, Vec<u32>> = functions()
            .filter(|(_, function)| !function.mutants.is_empty())
            .map(|(index, function)| (Home::Function(index), function.mutants.clone()))
            .collect();
        let inside: BTreeSet<u32> = homes.values().flatten().copied().collect();
        let outside = written.switched.iter().filter(|id| !inside.contains(id));
        homes.extend(outside.map(|&id| (Home::Change(id), vec![id])));
        let const_at =
            functions().filter_map(|(index, function)| Some((index, function.const_at?)));
        Search {
            names,
            expressions,
            most,
            rounds: 0,
            stage: Stage::Suspecting,
            homes,
            named: BTreeSet::new(),
            suspects: BTreeSet::new(),
            constant: BTreeSet::new(),
            perhaps_constant: BTreeSet::new(),
            const_at: const_at.collect(),
            groups: BTreeMap::new(),
            one_by_one: false,
            splits: 0,
            reasons: BTreeMap::new(),
            worked: None,
        }
    }

    pub fn rounds(&self) -> usize {
        self.rounds
    }

    /// `None` for one that `instrument` has a reason for, or that can stay.
    pub fn reason(&self, id: u32) -> Option<&'static str> {
        let mut constant = self.constant.iter();
        if constant.any(|&index| self.homes[&Home::Function(index)].contains(&id)) {
            return None;
        }
        self.reasons.get(&id).copied()
    }

    pub fn without(&self) -> Without {
        if self.stage == Stage::GoingBack
            && let Some(worked) = &self.worked
        {
            return worked.clone();
        }
        let mut out: BTreeSet<u32> = self.reasons.keys().copied().collect();
        out.extend(self.named.iter().chain(&self.suspects));
        let mut keep_const = self.constant.clone();
        for (home, group) in &self.groups {
            out.extend(group.waiting.iter().flat_map(|part| &part.ids));
            if let Some(alone) = group.alone {
                out.extend(self.homes[home].iter().filter(|id| **id != alone));
            }
        }
        // Without a change in it the function keeps its `const` anyway.
        let is_back = |index: &usize| {
            let group = self.groups.get(&Home::Function(*index));
            self.stage != Stage::Suspecting && group.is_none_or(Group::is_active)
        };
        let perhaps = self.perhaps_constant.iter();
        keep_const.extend(perhaps.filter(|index| !is_back(index)));
        Without {
            mutants: out,
            keep_const: keep_const
                .iter()
                .map(|index| self.const_at[index])
                .collect(),
        }
    }

    /// After the build of `written`. `faults` are its errors, `None` when it worked. Without time
    /// nothing more is tried.
    pub fn after(
        &mut self,
        faults: Option<&BTreeSet<Fault>>,
        written: &Instrumented,
        has_time: bool,
    ) -> Next {
        self.rounds += 1;
        let built = self.without();
        if faults.is_none() {
            self.worked = Some(built.clone());
        }
        match (self.stage, faults) {
            (Stage::Suspecting, Some(faults)) => {
                if self.rounds >= self.most / 2 || !self.suspect(faults, written) {
                    self.stage = Stage::Empty;
                    self.suspects = self.homes.values().flatten().copied().collect();
                }
                return Next::Build;
            }
            (Stage::Suspecting | Stage::Empty, None) => self.begin_to_try(),
            (Stage::Trying, None) => self.has_built(),
            (Stage::Trying, Some(faults)) => self.has_failed(faults, written),
            (Stage::Closing, Some(_)) => {
                self.stage = Stage::GoingBack;
                for id in self.without().mutants {
                    self.reasons.entry(id).or_insert(NOT_TRIED);
                }
                return Next::Build;
            }
            (Stage::Closing | Stage::GoingBack, None) => return Next::Done,
            (Stage::Empty | Stage::GoingBack, Some(_)) => return Next::Unexplained,
        }
        // One that fails, the one that closes, and the one to go back to.
        if has_time && self.rounds + 3 <= self.most && self.put_back() {
            return Next::Build;
        }
        self.close();
        let rest = self.without();
        let is_same = rest.mutants == built.mutants && rest.keep_const == built.keep_const;
        if faults.is_none() && is_same {
            Next::Done
        } else {
            Next::Build
        }
    }

    // Until the first build that works.

    /// Takes out what the errors are near to. `false` when that is nothing.
    fn suspect(&mut self, faults: &BTreeSet<Fault>, written: &Instrumented) -> bool {
        let is_exact = self.rounds <= EXACT_ROUNDS;
        let (mut named, mut guessed) = (BTreeSet::new(), vec![]);
        let mut has_constant = false;
        for fault in faults {
            match self.names.needed(fault, written) {
                Some(Needed::This(index)) => {
                    has_constant = true;
                    self.constant.insert(index);
                    continue;
                }
                Some(Needed::OneOf(indices)) => {
                    has_constant = true;
                    self.perhaps_constant.extend(indices);
                    continue;
                }
                None => {}
            }
            match blame(fault, written) {
                Some(Blame::Changes(ids)) => named.extend(ids),
                Some(Blame::Switch(ids) | Blame::Function(ids)) => guessed.push(ids),
                None => {}
            }
        }
        // An error can follow from one that is explained in the same function.
        let near: BTreeSet<u32> = (named.iter())
            .flat_map(|id| function_of(*id, written))
            .collect();
        guessed.retain(|ids| ids.iter().all(|id| !near.contains(id)));
        for ids in guessed {
            if is_exact {
                self.suspects.extend(ids);
            } else {
                let all = ids.iter().flat_map(|id| function_of(*id, written));
                self.suspects.extend(all);
            }
        }
        if !is_exact {
            self.suspects.extend(near);
        }
        self.named.extend(named);
        let mut was_in = written.switched.iter();
        has_constant || was_in.any(|id| self.suspects.contains(id) || self.named.contains(id))
    }

    fn begin_to_try(&mut self) {
        self.stage = Stage::Trying;
        for (home, ids) in &self.homes {
            let is_constant = |set: &BTreeSet<usize>| match home {
                Home::Function(index) => set.contains(index),
                Home::Change(_) => false,
            };
            if is_constant(&self.constant) {
                continue;
            }
            let is_all = is_constant(&self.perhaps_constant);
            let (named, rest): (Vec<u32>, Vec<u32>) = (ids.iter())
                .filter(|id| is_all || self.suspects.contains(id) || self.named.contains(id))
                .partition(|id| self.named.contains(id));
            // An error has named each of the first ones, so together they would only fail.
            let mut waiting: Vec<Part> = named.into_iter().map(|id| Part::of(vec![id])).collect();
            if !rest.is_empty() {
                waiting.push(Part::of(rest));
            }
            if !waiting.is_empty() {
                let group = Group {
                    waiting,
                    ..Group::default()
                };
                self.groups.insert(*home, group);
            }
        }
        self.named.clear();
        self.suspects.clear();
    }

    // After it.

    /// Puts a part back in each function. `false` when nothing is left to try.
    fn put_back(&mut self) -> bool {
        self.groups
            .retain(|_, g| g.is_active() || !g.waiting.is_empty());
        let is_unclear = |home: &Home| match home {
            Home::Function(index) => self.perhaps_constant.contains(index),
            Home::Change(_) => false,
        };
        let active = || self.groups.iter().filter(|(_, group)| group.is_active());
        let mut is_any = active().next().is_some();
        // An error of a constant does not tell two of them apart.
        let mut has_unclear = active().any(|(home, _)| is_unclear(home));
        for (home, group) in &mut self.groups {
            if group.is_active() || (self.one_by_one && is_any) || (has_unclear && is_unclear(home))
            {
                continue;
            }
            // The largest, so that little is left when the rounds are used up.
            while let Some(at) = largest(&group.waiting) {
                let part = group.waiting.remove(at);
                if part.is_known_bad && part.ids.len() > 1 {
                    self.splits += 1;
                    group.waiting.extend(part.halves(self.splits));
                    continue;
                }
                match part.ids[..] {
                    [id] if !part.builds_alone && self.homes[home].len() > 1 => {
                        group.alone = Some(id);
                    }
                    _ => group.tried = Some(part),
                }
                is_any = true;
                has_unclear |= is_unclear(home);
                break;
            }
        }
        is_any
    }

    /// What is in now is good, but one that was alone still has to go together with the others.
    fn has_built(&mut self) {
        for (home, group) in &mut self.groups {
            if let (Home::Function(index), true) = (home, group.is_active()) {
                self.perhaps_constant.remove(index);
            }
            if let Some(id) = group.alone.take() {
                group.waiting.push(Part {
                    builds_alone: true,
                    ..Part::of(vec![id])
                });
            } else if let Some(part) = group.tried.take() {
                for other in &mut group.waiting {
                    other.is_known_bad |= part.half_of.is_some() && other.half_of == part.half_of;
                }
            }
        }
    }

    /// Splits what was tried and is to blame, or gives the reason of the one change that it is. What
    /// was in the last build that worked is never to blame.
    fn has_failed(&mut self, faults: &BTreeSet<Fault>, written: &Instrumented) {
        let mut guilty: BTreeMap<Home, Vec<&Fault>> = BTreeMap::new();
        let mut is_explained = false;
        for fault in faults {
            if let Some(needed) = self.names.needed(fault, written) {
                is_explained |= self.is_constant(needed);
            } else if let Some(home) = self.home_of(fault, written) {
                guilty.entry(home).or_default().push(fault);
            }
        }
        // One that turned out to be a constant has no group any more.
        guilty.retain(|home, _| self.groups.get(home).is_some_and(Group::is_active));
        if guilty.is_empty() && !is_explained {
            let active = self.groups.iter().filter(|(_, group)| group.is_active());
            let active: Vec<Home> = active.map(|(home, _)| *home).collect();
            if let [home] = active[..] {
                guilty.insert(home, faults.iter().collect());
            } else {
                self.one_by_one = true;
                for group in self.groups.values_mut() {
                    group.waiting.extend(group.tried.take());
                    let alone = group.alone.take().map(|id| Part::of(vec![id]));
                    group.waiting.extend(alone);
                }
                return;
            }
        }
        self.one_by_one = false;
        for (home, faults) in guilty {
            self.blame_group(home, &faults, written);
        }
    }

    /// Whether this explains an error of a constant.
    fn is_constant(&mut self, needed: Needed) -> bool {
        let indices = match needed {
            Needed::This(index) => vec![index],
            Needed::OneOf(indices) => indices,
        };
        let is_active = |index: &usize| {
            let group = self.groups.get(&Home::Function(*index));
            group.is_some_and(Group::is_active)
        };
        let active: Vec<usize> = indices.into_iter().filter(is_active).collect();
        if let [index] = active[..] {
            self.constant.insert(index);
            self.perhaps_constant.remove(&index);
            self.groups.remove(&Home::Function(index));
        } else {
            for index in &active {
                self.perhaps_constant.insert(*index);
                if let Some(group) = self.groups.get_mut(&Home::Function(*index)) {
                    group.waiting.extend(group.tried.take());
                }
            }
        }
        !active.is_empty()
    }

    /// The smallest function around the error that has something in it that is tried.
    fn home_of(&self, fault: &Fault, written: &Instrumented) -> Option<Home> {
        let is_active = |home: &Home| self.groups.get(home).is_some_and(Group::is_active);
        fault.places().find_map(|place| {
            let functions = written.functions.iter().enumerate();
            let around = functions
                .filter(|(index, f)| holds(&f.at, place) && is_active(&Home::Function(*index)));
            let function = around.min_by_key(|(_, function)| function.at.len());
            let mut pieces = written.pieces.iter();
            function
                .map(|(index, _)| Home::Function(index))
                .or_else(|| {
                    let change = pieces.find(|piece| {
                        holds(&piece.at, place) && is_active(&Home::Change(piece.id))
                    });
                    change.map(|piece| Home::Change(piece.id))
                })
        })
    }

    fn blame_group(&mut self, home: Home, faults: &[&Fault], written: &Instrumented) {
        let Some(group) = self.groups.get_mut(&home) else {
            return;
        };
        let pieces = &written.pieces;
        let in_new_code = faults.iter().flat_map(|fault| fault.in_new_code(pieces));
        let in_new_code: BTreeSet<u32> = in_new_code.collect();
        let alone = group.alone.take();
        let tried = group.tried.take().unwrap_or_default();
        let one = if let [id] = tried.ids[..] {
            Some(id)
        } else {
            None
        };
        if let Some(id) = alone.or(one) {
            let is_of_switch = || faults.iter().any(|fault| fault.is_of_switch(id, pieces));
            // The other one is of another function.
            let has_other = in_new_code.iter().any(|other| *other != id);
            let reason = if tried.builds_alone || has_other {
                NOT_WITH_OTHERS
            } else if self.expressions.contains(&id) && is_of_switch() {
                NO_SWITCH_HERE
            } else {
                DOES_NOT_COMPILE
            };
            self.reasons.insert(id, reason);
            return;
        }
        let tried = tried.ids;
        let near = |ids: &BTreeSet<u32>| -> (Vec<u32>, Vec<u32>) {
            tried.iter().partition(|id| ids.contains(id))
        };
        let (named, rest) = near(&in_new_code);
        if !named.is_empty() {
            group
                .waiting
                .extend(named.into_iter().map(|id| Part::of(vec![id])));
            if !rest.is_empty() {
                group.waiting.push(Part::of(rest));
            }
            return;
        }
        let blamed = faults.iter().filter_map(|fault| blame(fault, written));
        let switches = blamed.filter_map(|blame| match blame {
            Blame::Switch(ids) => Some(ids),
            _ => None,
        });
        let (switch, rest) = near(&switches.flatten().collect());
        if !switch.is_empty() && !rest.is_empty() {
            group.waiting.extend([switch, rest].map(Part::of));
        } else {
            self.splits += 1;
            group.waiting.extend(Part::of(tried).halves(self.splits));
        }
    }

    /// Gives what was not found good a reason.
    fn close(&mut self) {
        self.stage = Stage::Closing;
        for (_, group) in std::mem::take(&mut self.groups) {
            let parts = group.waiting.into_iter().chain(group.tried);
            for id in parts.flat_map(|part| part.ids).chain(group.alone) {
                self.reasons.insert(id, NOT_TRIED);
            }
        }
    }
}

/// The first of the largest ones.
fn largest(waiting: &[Part]) -> Option<usize> {
    let sizes = waiting.iter().enumerate();
    let most = sizes.max_by_key(|(at, part)| (part.ids.len(), std::cmp::Reverse(*at)));
    most.map(|(at, _)| at)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rust::instrument::{Function, Piece};

    /// Each function has 10 000 bytes, and each change 10 in it that are new code.
    fn place_of(function: usize, id: u32) -> std::ops::Range<usize> {
        let start = function * 10_000 + id as usize * 10;
        start..start + 9
    }

    fn written(functions: &[Vec<u32>], without: &Without) -> Instrumented {
        let is_in = |id: &&u32| !without.mutants.contains(id);
        let left = |ids: &[u32]| ids.iter().filter(is_in).copied().collect::<Vec<_>>();
        let functions = functions.iter().enumerate();
        let functions: Vec<Function> = functions
            .map(|(index, ids)| Function {
                at: index * 10_000..(index + 1) * 10_000,
                const_at: None,
                mutants: left(ids),
            })
            .collect();
        let pieces = functions.iter().enumerate().flat_map(|(index, function)| {
            let ids = function.mutants.iter();
            ids.map(move |&id| Piece {
                at: place_of(index, id),
                id,
                is_new_code: true,
            })
        });
        Instrumented {
            source: String::new(),
            pieces: pieces.collect(),
            switched: functions.iter().flat_map(|f| f.mutants.clone()).collect(),
            functions,
            left_out: vec![],
            has_statics: false,
        }
    }

    /// An error with its main place at the end of the function, or in the new code of a change.
    fn error(function: usize, at: Option<u32>) -> Fault {
        let end = (function + 1) * 10_000 - 2;
        let place = at.map_or((end, end + 1), |id| {
            let place = place_of(function, id);
            (place.start, place.end)
        });
        Fault {
            code: "E0502".to_string(),
            main: vec![place],
            ..Fault::default()
        }
    }

    /// The reasons in the end, and the rounds, for a compiler that gives these errors for the
    /// changes that are in.
    fn search(
        functions: &[Vec<u32>],
        most: usize,
        errors: impl Fn(&BTreeSet<u32>) -> Vec<Fault>,
    ) -> (BTreeMap<u32, &'static str>, usize) {
        let all = written(functions, &Without::default());
        let mut search = Search::new(&all, ConstNames::default(), BTreeSet::new(), most);
        loop {
            let written = written(functions, &search.without());
            let is_in: BTreeSet<u32> = written.switched.iter().copied().collect();
            let faults: BTreeSet<Fault> = errors(&is_in).into_iter().collect();
            let faults = (!faults.is_empty()).then_some(faults);
            let next = search.after(faults.as_ref(), &written, true);
            assert!(search.rounds() <= most);
            match next {
                Next::Build => {}
                Next::Unexplained => panic!("unexplained"),
                Next::Done => {
                    // What is used is what was built last, and all else has a reason.
                    assert!(faults.is_none());
                    let out = functions.iter().flatten().filter(|id| !is_in.contains(id));
                    let out = out.map(|id| (*id, search.reason(*id).unwrap()));
                    return (out.collect(), search.rounds());
                }
            }
        }
    }

    fn all_invalid(ids: &[u32]) -> BTreeMap<u32, &'static str> {
        ids.iter().map(|id| (*id, DOES_NOT_COMPILE)).collect()
    }

    #[test]
    fn those_that_do_not_compile_are_found_by_halves() {
        for bad in [vec![1], vec![5], vec![8], vec![2, 7], vec![3, 4, 5]] {
            let errors = |is_in: &BTreeSet<u32>| {
                let has_one = bad.iter().any(|id| is_in.contains(id));
                has_one.then(|| error(0, None)).into_iter().collect()
            };
            let (out, _) = search(&[(1..=8).collect()], MOST_ROUNDS, errors);
            assert_eq!(out, all_invalid(&bad));
        }
        let errors = |is_in: &BTreeSet<u32>| {
            let bad = is_in.contains(&470);
            bad.then(|| error(0, None)).into_iter().collect()
        };
        let (out, rounds) = search(&[(1..=600).collect()], MOST_ROUNDS, errors);
        assert_eq!(out, all_invalid(&[470]));
        // Ten halvings, most with a build of each half.
        assert!(rounds <= 24, "{rounds}");
    }

    #[test]
    fn all_functions_are_searched_in_the_same_rounds() {
        let functions: Vec<Vec<u32>> = (0..20).map(|f| (f * 8 + 1..=f * 8 + 8).collect()).collect();
        let errors = |is_in: &BTreeSet<u32>| {
            let bad = (0..20).filter(|f| is_in.contains(&(f * 8 + 1 + f % 8)));
            bad.map(|f| error(f as usize, None)).collect()
        };
        let (out, rounds) = search(&functions, MOST_ROUNDS, errors);
        assert_eq!(out.len(), 20);
        assert!(rounds <= 12, "{rounds}");
    }

    /// The compiler names change 1, and change 2 is the reason.
    #[test]
    fn an_innocent_change_that_is_named_comes_back() {
        let errors = |is_in: &BTreeSet<u32>| {
            let at = is_in.contains(&1).then_some(1);
            let bad = is_in.contains(&2);
            bad.then(|| error(0, at)).into_iter().collect()
        };
        let (out, _) = search(&[vec![1, 2, 3]], MOST_ROUNDS, errors);
        assert_eq!(out, all_invalid(&[2]));
    }

    #[test]
    fn one_that_fails_only_with_another_is_not_invalid() {
        let errors = |is_in: &BTreeSet<u32>| {
            let bad = is_in.contains(&1) && is_in.contains(&2);
            bad.then(|| error(0, Some(1))).into_iter().collect()
        };
        let (out, _) = search(&[vec![1, 2, 3]], MOST_ROUNDS, errors);
        assert_eq!(out, [(1, NOT_WITH_OTHERS)].into());
    }

    #[test]
    fn an_error_far_from_all_changes_is_looked_for_one_by_one() {
        let functions = [vec![1, 2], vec![3, 4], vec![5, 6]];
        let errors = |is_in: &BTreeSet<u32>| {
            let bad = is_in.contains(&4);
            let far = error(7, None);
            bad.then_some(far).into_iter().collect()
        };
        let (out, _) = search(&functions, MOST_ROUNDS, errors);
        assert_eq!(out, all_invalid(&[4]));
    }

    #[test]
    fn what_was_not_tried_alone_is_not_invalid() {
        let bad = [40, 250, 251, 500];
        let errors = |is_in: &BTreeSet<u32>| {
            let has_one = bad.iter().any(|id| is_in.contains(id));
            has_one.then(|| error(0, None)).into_iter().collect()
        };
        for most in 4..=40 {
            let (out, _) = search(&[(1..=600).collect()], most, errors);
            assert!(bad.iter().all(|id| out.contains_key(id)));
            for (id, reason) in out {
                assert!(bad.contains(&id) || reason == NOT_TRIED, "{most}: {id}");
            }
        }
        // The large halves come first, so what is left at the limit is little.
        let (out, _) = search(&[(1..=600).collect()], 24, errors);
        assert!(out.len() < 100, "{}", out.len());
        let (out, _) = search(&[(1..=600).collect()], 60, errors);
        assert_eq!(out, all_invalid(&bad));
    }

    #[test]
    fn without_time_the_first_build_that_works_is_used() {
        let functions = [vec![1, 2, 3]];
        let all = written(&functions, &Without::default());
        let mut search = Search::new(&all, ConstNames::default(), BTreeSet::new(), 40);
        let faults = BTreeSet::from([error(0, None)]);
        assert_eq!(search.after(Some(&faults), &all, false), Next::Build);
        let rest = written(&functions, &search.without());
        assert_eq!(rest.switched, [0; 0]);
        assert_eq!(search.after(None, &rest, false), Next::Done);
        assert_eq!(search.reason(1), Some(NOT_TRIED));
    }

    #[test]
    fn an_error_without_any_change_is_not_explained() {
        let functions = [vec![1, 2, 3]];
        let mut search = {
            let all = written(&functions, &Without::default());
            Search::new(&all, ConstNames::default(), BTreeSet::new(), 40)
        };
        let faults = BTreeSet::from([error(0, None)]);
        let mut next = Next::Build;
        while next == Next::Build {
            let written = written(&functions, &search.without());
            next = search.after(Some(&faults), &written, true);
        }
        assert_eq!(next, Next::Unexplained);
        assert!(search.rounds() <= 3);
    }
}
