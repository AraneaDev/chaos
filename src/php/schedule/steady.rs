//! Whether tests do the same in every run without a mutant.
//!
//! Every such run comes here, and is compared with the first one that is comparable: the same tests
//! in the same order, so that each has the same ones before it. A test in another selection can
//! rightly do less, because it needs what another test leaves behind, and also more, because no
//! other test has worked out a value for it. And a run in which a test did less says nothing when
//! other workers were busy, since they can have had what it needs.

use super::known::{Did, Key, Known, Shown, Tests};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

/// What the runs without a mutant say together.
#[derive(Debug, Default)]
pub struct Steady {
    /// The first of each that are comparable.
    first: BTreeMap<Tests, Arc<Shown>>,
    /// Those of which there was one more, while nothing else ran.
    repeated: BTreeSet<Tests>,
    /// Tests that did something else in one run than in another, with what they reached themselves
    /// in these.
    unsteady: BTreeMap<Key, BTreeSet<u32>>,
    /// For each test in these groups, whether it made another number of assertions in one run than
    /// in another. That alone can mean two things, see `is_new`.
    other_number: BTreeMap<usize, Vec<bool>>,
    /// For each test in these groups, whether its number of assertions is another one in each run,
    /// so that it says nothing.
    is_new: BTreeMap<usize, Vec<bool>>,
}

impl Steady {
    pub fn new(known: &Known) -> Steady {
        let runs = known.first_runs();
        Steady {
            first: runs
                .map(|(tests, shown)| (known.same(&tests), Arc::new(shown)))
                .collect(),
            ..Steady::default()
        }
    }

    /// Takes in a run of `tests` without a mutant.
    pub fn add(&mut self, known: &Known, tests: &Tests, shown: &Arc<Shown>) {
        let tests = known.same(tests);
        let Some(first) = self.first.get(&tests).cloned() else {
            self.first.insert(tests, Arc::clone(shown));
            return;
        };
        let keys: BTreeSet<&Key> = first.tests.keys().chain(shown.tests.keys()).collect();
        for key in keys {
            self.compare(known, &tests, key, [&first, shown]);
        }
        if !shown.others_ran {
            self.repeated.insert(tests.clone());
            if first.others_ran {
                self.first.insert(tests, Arc::clone(shown));
            }
        }
    }

    fn compare(&mut self, known: &Known, tests: &Tests, key: &Key, runs: [&Arc<Shown>; 2]) {
        let number = known.number(key);
        let of_run = |shown: &Shown| match number {
            Some(number) => known.in_run(number, shown),
            // It waited for a test that was skipped in the first run.
            None => shown.tests.get(key).cloned(),
        };
        let found = runs.map(|shown| of_run(shown));
        let is_asked = match (&tests.methods, &key.0) {
            (Some(methods), Some(name)) => methods.contains(name),
            (Some(_), None) => false,
            (None, _) => true,
        };
        if !is_asked
            || names(key, runs.into_iter())
                .iter()
                .any(|name| known.is_unusable(name))
        {
            return;
        }
        let alone = runs.map(|shown| !shown.others_ran);
        let is_other = match &found {
            // Another first run had more or fewer of them, and that is the one that counts.
            [None, None] if number.is_some() => false,
            [Some(one), Some(other)] if one.len() == other.len() => {
                let pairs = || one.iter().zip(other);
                if let Some(number) = number {
                    let differs = |(one, other): (&Did, &Did)| {
                        one.skipped == other.skipped
                            && ((alone[0] && one.assertions < other.assertions)
                                || (alone[1] && other.assertions < one.assertions))
                    };
                    let all = self.other_number.entry(number).or_default();
                    all.resize(one.len(), false);
                    for (is_other, pair) in all.iter_mut().zip(pairs()) {
                        *is_other |= differs(pair);
                    }
                }
                pairs().any(|(one, other)| {
                    (alone[0] && does_less(one, other)) || (alone[1] && does_less(other, one))
                })
            }
            // There were more of them in one run.
            _ => alone == [true, true],
        };
        if is_other {
            let own = runs.iter().filter_map(|shown| shown.tests.get(key));
            let own = own.flatten().flat_map(|did| &did.own);
            self.unsteady.entry(key.clone()).or_default().extend(own);
        }
    }

    /// Whether these ran a second time while nothing else did.
    pub fn is_repeated(&self, known: &Known, tests: &Tests) -> bool {
        self.repeated.contains(&known.same(tests))
    }

    pub fn is_new(&self, group: usize) -> Option<&[bool]> {
        self.is_new.get(&group).map(Vec::as_slice)
    }

    pub fn set_is_new(&mut self, group: usize, is_new: Vec<bool>) {
        self.is_new.insert(group, is_new);
    }

    /// The groups of which somebody has to look whether their number of assertions is new each time.
    /// Only those that can notice a mutant in `open` matter.
    pub fn in_doubt(&self, known: &Known, open: &BTreeSet<u32>) -> BTreeSet<usize> {
        let other = self.other_number.iter();
        let other = other.filter(|(number, all)| {
            all.contains(&true)
                && !self.is_new.contains_key(number)
                && !self.unsteady.contains_key(known.key(**number))
                && !known.noticed_by(**number).is_disjoint(open)
        });
        other.map(|(number, _)| *number).collect()
    }

    /// The names of the tests that do not do the same in every run, and the mutants that they can
    /// notice. Nobody has looked at the number of assertions of those that can notice none in `open`.
    pub fn unsteady(
        &self,
        known: &Known,
        open: &BTreeSet<u32>,
    ) -> (BTreeSet<String>, BTreeSet<u32>) {
        let (mut found, mut mutants) = (BTreeSet::new(), BTreeSet::new());
        for (key, own) in &self.unsteady {
            found.extend(names(key, self.first.values()));
            mutants.extend(own);
            if let Some(number) = known.number(key) {
                mutants.extend(known.noticed_by(number));
            }
        }
        for (&number, all) in &self.other_number {
            if known.noticed_by(number).is_disjoint(open) {
                continue;
            }
            // It is known by now, or there was no time to look.
            let is_new = self.is_new(number);
            let mut tests = all.iter().enumerate();
            if tests.any(|(at, is_other)| *is_other && !is_new.is_some_and(|all| all[at])) {
                let key = known.key(number);
                found.extend(names(key, self.first.values()));
                mutants.extend(known.noticed_by(number));
            }
        }
        (found, mutants)
    }
}

/// Whether a test did less in a run than in another, apart from the number of assertions.
fn does_less(one: &Did, other: &Did) -> bool {
    (one.skipped && !other.skipped)
        || (one.failed && !other.failed)
        || !other.own.is_subset(&one.own)
}

/// What the report calls these tests: the name of the method, or that of each when there is none.
fn names<'s>(key: &Key, runs: impl Iterator<Item = &'s Arc<Shown>>) -> BTreeSet<String> {
    match &key.0 {
        Some(name) => BTreeSet::from([name.clone()]),
        None => {
            let tests = runs.filter_map(|shown| shown.tests.get(key));
            tests.flatten().map(|did| did.id.clone()).collect()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::known::Usable;
    use super::super::known::tests::{end, test};
    use super::*;
    use crate::php::session::TestResult;

    const FILES: [&str; 2] = ["/A.php", "/B.php"];
    /// The mutants that nothing has noticed.
    const OPEN: [u32; 3] = [1, 2, 9];

    /// The first run has `tests`, and each of `runs` is one more, with whether others ran. Gives
    /// what is unsteady and which groups are in doubt.
    fn look(
        tests: &[TestResult],
        runs: &[(&Tests, &[TestResult], bool)],
    ) -> (Vec<String>, usize, Steady, Known) {
        let run = Usable {
            files: FILES.map(Into::into).to_vec(),
            end: end(tests.to_vec(), &[9]),
            is_whole: true,
        };
        let known = Known::new(&[run], &BTreeSet::new());
        let mut steady = Steady::new(&known);
        for (tests, results, others_ran) in runs {
            let shown = Arc::new(Shown::of(&end(results.to_vec(), &[9]), *others_ran));
            steady.add(&known, tests, &shown);
        }
        let doubt = steady.in_doubt(&known, &OPEN.into()).len();
        let names = steady
            .unsteady(&known, &OPEN.into())
            .0
            .into_iter()
            .collect();
        (names, doubt, steady, known)
    }

    #[test]
    fn a_run_tells_only_about_tests_with_the_same_ones_before_them() {
        let tests = [test("A::one", &[1], 1), test("B::two", &[2], 1)];
        let mut skips = tests.clone();
        skips[1].skipped = true;
        let all = Tests::all_in(&FILES.map(Into::into));
        let only = |files: &[&str], methods: &[&str]| Tests {
            files: files.iter().map(Into::into).collect(),
            methods: Some(methods.iter().map(|m| m.to_string()).collect()),
        };
        let named = only(&FILES, &["B::two", "A::one"]);
        for same in [&all, &named] {
            let (names, _, steady, known) = look(&tests, &[(same, &skips, false)]);
            assert_eq!(names, ["B::two"]);
            let mutants = steady.unsteady(&known, &OPEN.into()).1;
            assert_eq!(
                mutants,
                BTreeSet::from([2, 9]),
                "9 is reached while loading"
            );
            assert!(steady.is_repeated(&known, &all));
        }
        let turned = only(&["/B.php", "/A.php"], &["A::one", "B::two"]);
        let alone = only(&["/B.php"], &["B::two"]);
        for other in [&turned, &alone] {
            let (names, _, steady, known) = look(&tests, &[(other, &skips, false)]);
            assert_eq!(names, [] as [&str; 0]);
            assert!(!steady.is_repeated(&known, &all));
            // Two of these can be compared with each other.
            let two = look(&tests, &[(other, &skips, false), (other, &tests, false)]);
            assert_eq!(two.0, ["B::two"]);
        }
    }

    #[test]
    fn doing_less_beside_other_workers_says_nothing_and_doing_more_does() {
        let full = [test("A::one", &[1], 1), test("B::two", &[2], 1)];
        let all = Tests::all_in(&FILES.map(Into::into));
        let changes: [&dyn Fn(&mut TestResult); 3] = [
            &|test| test.skipped = true,
            &|test| test.own.clear(),
            &|test| test.assertions = 0,
        ];
        for (at, change) in changes.iter().enumerate() {
            let mut less = full.clone();
            change(&mut less[1]);
            // The number waits for a look at whether it is new each time.
            let doubt = usize::from(at == 2);
            for (first, then, others_ran, is_found) in [
                (&full, &less, true, false),
                (&less, &full, true, true),
                (&full, &less, false, true),
                (&less, &full, false, true),
            ] {
                let (names, in_doubt, mut steady, known) = look(first, &[(&all, then, others_ran)]);
                assert_eq!(names.len(), usize::from(is_found), "{at} {others_ran}");
                assert_eq!(in_doubt, if is_found { doubt } else { 0 }, "{at}");
                assert_eq!(steady.is_repeated(&known, &all), !others_ran);
                if in_doubt == 1 {
                    steady.set_is_new(1, vec![true]);
                    assert!(steady.unsteady(&known, &OPEN.into()).0.is_empty());
                    assert!(steady.in_doubt(&known, &OPEN.into()).is_empty());
                }
            }
        }
    }

    #[test]
    fn a_test_that_waited_in_the_first_run_counts_and_one_that_cannot_be_used_does_not() {
        let tests = [test("A::one", &[1], 1), test("B::two", &[2], 1)];
        let mut waits = tests.clone();
        (waits[1].blocked, waits[1].skipped) = (true, true);
        waits[1].own.clear();
        waits[1].reached.clear();
        let all = Tests::all_in(&FILES.map(Into::into));
        let (names, _, steady, known) = look(&waits, &[(&all, &tests, false)]);
        assert_eq!(names, ["B::two"]);
        assert_eq!(steady.unsteady(&known, &OPEN.into()).1, BTreeSet::from([2]));

        let run = Usable {
            files: all.files.clone(),
            end: end(waits.to_vec(), &[]),
            is_whole: false,
        };
        let known = Known::new(&[run], &BTreeSet::from(["B::two".to_string()]));
        let mut steady = Steady::new(&known);
        let shown = Arc::new(Shown::of(&end(tests.to_vec(), &[]), false));
        steady.add(&known, &all, &shown);
        assert!(steady.unsteady(&known, &OPEN.into()).0.is_empty());
    }
}
