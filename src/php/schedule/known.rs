//! Which tests there are, which of them can notice a mutant, and what a run of them says.

use crate::php::session::{End, Job, JobEnd, TestResult};
use crate::schedule::reason;
use crate::schedule::repeats::way_in;
use crate::schedule::trial::speed;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;

/// Tests that run together.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Tests {
    /// In the order in which PHPUnit gets them.
    pub files: Vec<PathBuf>,
    /// Only these, `None` for all in the files.
    pub methods: Option<Vec<String>>,
}

impl Tests {
    pub fn all_in(files: &[PathBuf]) -> Tests {
        Tests {
            files: files.to_vec(),
            methods: None,
        }
    }

    pub fn job(&self, mutant: Option<u32>) -> Job {
        Job {
            mutant,
            files: self.files.clone(),
            methods: self.methods.clone(),
            ..Job::default()
        }
    }
}

/// A run without a mutant whose tests can be used.
#[derive(Debug, Clone)]
pub struct Usable {
    pub files: Vec<PathBuf>,
    pub end: JobEnd,
    /// Every test in `files` can be used, so they can all run without naming each.
    pub is_whole: bool,
    /// Another run of `files` should do the same, with the tests that always fail.
    pub is_repeatable: bool,
}

/// What a test did in a run.
#[derive(Debug, Clone)]
pub struct Did {
    pub id: String,
    /// Or it was incomplete, or it never ran because of a test that it needs.
    pub skipped: bool,
    pub failed: bool,
    /// `None` when that is not always the same.
    pub assertions: Option<u64>,
    /// The mutants that it reached itself, as in `TestResult::own`.
    pub own: BTreeSet<u32>,
}

impl Did {
    fn of(test: &TestResult) -> Did {
        Did {
            id: test.id.clone(),
            skipped: test.skipped || test.blocked,
            failed: !test.passed && !test.blocked,
            assertions: Some(test.assertions),
            own: test.own.iter().copied().collect(),
        }
    }

    /// Adds what the same test did in another run without a mutant.
    fn add(&mut self, other: &Did) {
        self.own.extend(&other.own);
        self.assertions = match (self.skipped, other.skipped) {
            (true, false) => other.assertions,
            (false, true) => self.assertions,
            _ => self
                .assertions
                .filter(|_| self.assertions == other.assertions),
        };
        self.skipped &= other.skipped;
    }

    /// What `other`, the same test in a run with or without this mutant, did less than this one.
    fn less_in(&self, other: &Did, mutant: u32) -> Less {
        Less {
            skipped: other.skipped && !self.skipped,
            not_reached: self.own.contains(&mutant) && !other.own.contains(&mutant),
            asserts: other
                .assertions
                .filter(|_| self.assertions.is_some() && self.assertions != other.assertions),
        }
    }

    /// Whether the test says as much about the mutant in a run `with` it as it would have in this
    /// one, which had no mutant. What it did less can be the work of the mutant itself. That is so
    /// when it does the same less in two runs with it, and not in `without`: a run of the same tests
    /// without a mutant. `is_new` says whether its number of assertions is another one in each run,
    /// `None` when nobody has looked.
    fn answer(&self, with: &[&Did], without: &[&Did], mutant: u32, is_new: Option<bool>) -> Answer {
        let less = |did: &&Did| self.less_in(did, mutant);
        let is_as_known = |did: &&Did| less(did) == Less::default();
        if with.iter().any(is_as_known) {
            return Answer::Given;
        }
        let Some(now) = with.first() else {
            return Answer::Missing;
        };
        // What it means when only the number differs from what it should be.
        let by_number = match is_new {
            Some(true) => None,
            Some(false) => Some(Answer::Missing),
            None => Some(Answer::Unclear),
        };
        if !without.iter().any(is_as_known) {
            let is_only_number = |did: &&Did| less(did).but_number() == Less::default();
            if without.is_empty() || !without.iter().chain(with).all(is_only_number) {
                return Answer::Missing;
            }
            if let Some(answer) = by_number {
                return answer;
            }
        }
        let [_, again] = with else {
            return Answer::Once;
        };
        let (now, again) = (less(now), less(again));
        if now == again {
            Answer::Given
        } else if now.but_number() == again.but_number() {
            by_number.unwrap_or(Answer::Given)
        } else {
            Answer::Missing
        }
    }
}

/// What a test did less in one run than in another.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct Less {
    skipped: bool,
    /// It did not reach the mutant itself.
    not_reached: bool,
    /// How many assertions it made, when that is another number.
    asserts: Option<u64>,
}

impl Less {
    fn but_number(&self) -> Less {
        Less {
            asserts: None,
            ..self.clone()
        }
    }
}

/// Whether tests tell that they do not notice a mutant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Answer {
    Given,
    /// They did less with the mutant and not without it. That can be chance, so it counts when it
    /// comes a second time.
    Once,
    /// The number of assertions decides, and nobody knows yet whether it is new in each run.
    Unclear,
    Missing,
}

/// Which place in `other` each of `tests` has: that of the same id, and for those without one the
/// next that is left, since names of data sets can be new in each run. `None` when there are more
/// or fewer.
fn pairs(tests: &[Did], other: &[Did]) -> Option<Vec<usize>> {
    if tests.len() != other.len() {
        return None;
    }
    let mut places: BTreeMap<&str, VecDeque<usize>> = BTreeMap::new();
    for (place, did) in other.iter().enumerate() {
        places.entry(&did.id).or_default().push_back(place);
    }
    let by_id = tests
        .iter()
        .map(|did| places.get_mut(&*did.id)?.pop_front());
    let by_id: Vec<Option<usize>> = by_id.collect();
    let mut left: Vec<usize> = places.into_values().flatten().collect();
    left.sort_unstable();
    let mut left = left.into_iter();
    by_id
        .into_iter()
        .map(|place| place.or_else(|| left.next()))
        .collect()
}

/// The name of a group, and its file.
pub type Key = (Option<String>, PathBuf);

/// What the tests did in one run.
#[derive(Debug, Default)]
pub struct Shown {
    pub tests: BTreeMap<Key, Vec<Did>>,
    /// The mutants that were reached in it, wherever that was.
    reached: BTreeSet<u32>,
}

impl Shown {
    pub fn of(end: &JobEnd) -> Shown {
        let mut shown = Shown {
            tests: BTreeMap::new(),
            reached: end.reached(),
        };
        for test in &end.tests {
            let key = (test.method.clone(), test.file.clone());
            shown.tests.entry(key).or_default().push(Did::of(test));
        }
        shown
    }
}

/// All data sets of a method, or all tests of a file that have no name to choose them by.
#[derive(Debug, Default)]
struct Group {
    name: Option<String>,
    file: PathBuf,
    /// The first run that has it.
    run: usize,
    tests: Vec<Did>,
    reached: BTreeSet<u32>,
    depends: Vec<String>,
}

/// What the runs without a mutant have told.
#[derive(Debug, Default)]
pub struct Known {
    /// In the order in which they ran.
    groups: Vec<Group>,
    /// The name and the file of each group, and the other way around.
    keys: Vec<Key>,
    places: BTreeMap<Key, usize>,
    /// The names of tests that decide nothing.
    unusable: BTreeSet<String>,
    runs: Vec<Usable>,
    /// Files with tests that cannot be used, or that did not all run.
    not_whole: BTreeSet<PathBuf>,
    /// How long all tests of a file took.
    file_millis: BTreeMap<PathBuf, u64>,
}

impl Known {
    pub fn new(runs: &[Usable], unusable: &BTreeSet<String>) -> Known {
        let mut known = Known {
            runs: runs.to_vec(),
            unusable: unusable.clone(),
            ..Known::default()
        };
        for (run, usable) in runs.iter().enumerate() {
            // It can be in two runs.
            let mut now: BTreeMap<usize, Vec<Did>> = BTreeMap::new();
            if !matches!(usable.end.end, End::Finished { .. }) {
                known.not_whole.extend(usable.files.iter().cloned());
            }
            for test in &usable.end.tests {
                let name = test.method.as_ref().unwrap_or(&test.id);
                if test.blocked || unusable.contains(name) {
                    known.not_whole.insert(test.file.clone());
                    continue;
                }
                *known.file_millis.entry(test.file.clone()).or_default() += test.millis;
                let key = (test.method.clone(), test.file.clone());
                let place = *known.places.entry(key.clone()).or_insert_with(|| {
                    known.keys.push(key);
                    known.groups.push(Group {
                        name: test.method.clone(),
                        file: test.file.clone(),
                        run,
                        depends: test.depends.clone(),
                        ..Group::default()
                    });
                    known.groups.len() - 1
                });
                known.groups[place].reached.extend(&test.reached);
                now.entry(place).or_default().push(Did::of(test));
            }
            for (place, now) in now {
                let tests = &mut known.groups[place].tests;
                match pairs(tests, &now) {
                    Some(places) => {
                        for (did, place) in tests.iter_mut().zip(places) {
                            did.add(&now[place]);
                        }
                    }
                    None => *tests = now,
                }
            }
        }
        known
    }

    /// How many tests can be used.
    pub fn count(&self) -> usize {
        self.groups.iter().map(|group| group.tests.len()).sum()
    }

    /// The numbers of the groups that `tests` has.
    pub fn numbers(&self, tests: &Tests) -> BTreeSet<usize> {
        let groups = self.groups.iter().enumerate();
        let is_in = |(_, group): &(usize, &Group)| is_in(tests, group);
        groups.filter(is_in).map(|(number, _)| number).collect()
    }

    /// How many tests are in these groups.
    pub fn count_of(&self, numbers: &BTreeSet<usize>) -> usize {
        numbers.iter().map(|&n| self.groups[n].tests.len()).sum()
    }

    /// The name to choose a group by.
    pub fn name_of(&self, number: usize) -> Option<&String> {
        self.groups[number].name.as_ref()
    }

    /// What the report calls the tests of a group.
    pub fn names_in(&self, number: usize) -> BTreeSet<String> {
        let group = &self.groups[number];
        match &group.name {
            Some(name) => BTreeSet::from([name.clone()]),
            None => group.tests.iter().map(|did| did.id.clone()).collect(),
        }
    }

    pub fn count_of_groups(&self) -> usize {
        self.groups.len()
    }

    /// The same for all of `tests`.
    pub fn names_of(&self, tests: &Tests) -> BTreeSet<String> {
        let numbers = self.numbers(tests).into_iter();
        numbers.flat_map(|number| self.names_in(number)).collect()
    }

    /// The tests that can notice a mutant.
    pub fn who_can_notice(&self, mutant: u32) -> BTreeSet<String> {
        let numbers = (0..self.groups.len()).filter(|&n| self.noticed_by(n).contains(&mutant));
        numbers.flat_map(|number| self.names_in(number)).collect()
    }

    /// The tests of a group in another run, in the order that they have here. `None` when it does
    /// not have as many.
    pub fn in_run(&self, number: usize, shown: &Shown) -> Option<Vec<Did>> {
        let found = shown.tests.get(&self.keys[number])?;
        let places = pairs(&self.groups[number].tests, found)?;
        Some(places.into_iter().map(|at| found[at].clone()).collect())
    }

    /// Whether the runs `with` this mutant, which PHPUnit has accepted, tell that a group does not
    /// notice it. `without` has the run of the same tests without a mutant. `is_new` says for each
    /// test whether its number of assertions is another one in each run, when that is known.
    pub fn answer(
        &self,
        number: usize,
        mutant: u32,
        with: &[Shown],
        without: &[Arc<Shown>],
        is_new: Option<&[bool]>,
    ) -> Answer {
        let with = with.iter().filter(|shown| shown.reached.contains(&mutant));
        let with: Vec<Vec<Did>> = with.filter_map(|run| self.in_run(number, run)).collect();
        let without = without.iter().filter_map(|run| self.in_run(number, run));
        let without: Vec<Vec<Did>> = without.collect();
        let tests = self.groups[number].tests.iter().enumerate();
        let answers = tests.map(|(at, did)| {
            let with: Vec<&Did> = with.iter().map(|all| &all[at]).collect();
            let without: Vec<&Did> = without.iter().map(|all| &all[at]).collect();
            did.answer(&with, &without, mutant, is_new.map(|all| all[at]))
        });
        answers.max().unwrap_or(Answer::Missing)
    }

    /// The number of a group, `None` when it cannot be used.
    pub fn number(&self, key: &Key) -> Option<usize> {
        self.places.get(key).copied()
    }

    pub fn key(&self, number: usize) -> &Key {
        &self.keys[number]
    }

    pub fn is_unusable(&self, name: &str) -> bool {
        self.unusable.contains(name)
    }

    /// What to run to have the tests of a first run once more, with the same ones before each.
    /// `None` when there is no name to choose them by.
    fn again(&self, run: usize) -> Option<Tests> {
        let usable = &self.runs[run];
        if matches!(usable.end.end, End::Finished { .. }) {
            return Some(Tests::all_in(&usable.files));
        }
        // Those that did not come to their end were the last ones.
        self.named_of(run)
    }

    /// Each first run, as `again` and with what the tests did in it.
    pub fn first_runs(&self) -> impl Iterator<Item = (Tests, Shown)> {
        let runs = self.runs.iter().enumerate();
        runs.filter_map(|(number, run)| Some((self.again(number)?, Shown::of(&run.end))))
    }

    /// The first runs that have a test which can notice one of these mutants, as `again`.
    pub fn first_runs_of(&self, mutants: &BTreeSet<u32>) -> BTreeSet<Tests> {
        let by_groups = self.groups.iter().filter_map(|group| {
            let is_of = !group.reached.is_disjoint(mutants);
            is_of.then_some(group.run)
        });
        let runs = self.runs.iter().enumerate();
        let by_loading = runs.filter_map(|(number, run)| {
            let mut loading = run.end.loading.iter();
            loading.any(|id| mutants.contains(id)).then_some(number)
        });
        let all = by_groups.chain(by_loading);
        all.filter_map(|run| self.again(run)).collect()
    }

    /// The groups that reached a mutant, without those of a run that has reached it outside of a
    /// test. All tests of that run are asked anyway.
    pub fn reached_by(&self, mutant: u32) -> BTreeSet<usize> {
        let groups = self.groups.iter().enumerate();
        let found = groups.filter(|(_, group)| {
            let loading = &self.runs[group.run].end.loading;
            group.reached.contains(&mutant) && !loading.contains(&mutant)
        });
        found.map(|(number, _)| number).collect()
    }

    /// The whole files of all tests that reached any mutant. `None` as in `whole_files`.
    pub fn files_that_reach(&self) -> Option<Tests> {
        let groups = self.groups.iter().enumerate();
        let reaching = groups.filter(|(_, group)| !group.reached.is_empty());
        self.whole_files(&reaching.map(|(number, _)| number).collect())
    }

    /// The mutants that a group can notice.
    pub fn noticed_by(&self, number: usize) -> BTreeSet<u32> {
        let group = &self.groups[number];
        let runs = self.runs.iter();
        let runs = runs.filter(|run| run.files.contains(&group.file));
        let loading = runs.flat_map(|run| &run.end.loading);
        group.reached.iter().chain(loading).copied().collect()
    }

    /// The groups in these runs, as `again`, with a test that was skipped or incomplete.
    pub fn skipped_in(&self, runs: &BTreeSet<Tests>) -> Vec<usize> {
        let is_skipped = |group: &Group| group.tests.iter().any(|did| did.skipped);
        let is_wanted = |group: &Group| self.again(group.run).is_some_and(|t| runs.contains(&t));
        let groups = self.groups.iter().enumerate();
        let found = groups.filter(|(_, group)| is_skipped(group) && is_wanted(group));
        found.map(|(number, _)| number).collect()
    }

    /// The same for every choice of the same tests in the same order.
    pub fn same(&self, tests: &Tests) -> Tests {
        let Some(mut methods) = tests.methods.clone() else {
            return tests.clone();
        };
        let mut groups = self.groups.iter();
        let is_whole = tests
            .files
            .iter()
            .all(|file| !self.not_whole.contains(file))
            && groups.all(|group| !tests.files.contains(&group.file) || is_in(tests, group));
        if is_whole {
            return Tests::all_in(&tests.files);
        }
        methods.sort_unstable();
        methods.dedup();
        Tests {
            files: tests.files.clone(),
            methods: Some(methods),
        }
    }

    /// All tests in the files of these groups, in the order in which they ran first. Without the
    /// files that cannot run as a whole, and `None` when no other is left.
    pub fn whole_files(&self, numbers: &BTreeSet<usize>) -> Option<Tests> {
        let open: BTreeSet<&PathBuf> = numbers.iter().map(|&n| &self.groups[n].file).collect();
        let mut files: Vec<PathBuf> = Vec::new();
        for file in self.runs.iter().flat_map(|run| &run.files) {
            if open.contains(file) && !self.not_whole.contains(file) && !files.contains(file) {
                files.push(file.clone());
            }
        }
        (!files.is_empty()).then(|| Tests::all_in(&files))
    }

    /// These groups, those of each file by themselves.
    pub fn by_file(&self, numbers: &BTreeSet<usize>) -> Vec<BTreeSet<usize>> {
        let mut files: BTreeMap<&PathBuf, BTreeSet<usize>> = BTreeMap::new();
        for &number in numbers {
            let file = &self.groups[number].file;
            files.entry(file).or_default().insert(number);
        }
        files.into_values().collect()
    }

    /// Only the tests of these groups, `None` when there is no name to choose them by.
    pub fn only(&self, numbers: &BTreeSet<usize>) -> Option<Tests> {
        let groups = numbers.iter().map(|&n| &self.groups[n]);
        let named: Vec<&Group> = groups.filter(|group| group.name.is_some()).collect();
        (!named.is_empty()).then(|| self.of(&named))
    }

    /// Every mutant that one of the tests can notice.
    pub fn reached(&self) -> BTreeSet<u32> {
        let by_tests = self.groups.iter().flat_map(|group| &group.reached);
        let loading = self.runs.iter().flat_map(|run| &run.end.loading);
        by_tests.chain(loading).copied().collect()
    }

    /// Whether a run has reached this mutant outside of a test.
    pub fn is_loading(&self, mutant: u32) -> bool {
        let mut runs = self.runs.iter();
        runs.any(|run| run.end.loading.contains(&mutant))
    }

    /// All tests that can notice a mutant, in the order in which to run them: all of a run in which
    /// it was reached outside of a test, and the others that reached it, the quickest file first.
    pub fn for_mutant(&self, mutant: u32) -> Vec<Tests> {
        let is_loading = |run: usize| self.runs[run].end.loading.contains(&mutant);
        let mut all = Vec::new();
        let mut named: Vec<&Group> = Vec::new();
        for (number, run) in self.runs.iter().enumerate().filter(|(n, _)| is_loading(*n)) {
            if run.is_whole {
                all.push(Tests::all_in(&run.files));
            } else {
                named.extend(self.groups.iter().filter(|group| group.run == number));
            }
        }
        let in_whole = |group: &Group| is_loading(group.run);
        let others = self.groups.iter().filter(|group| !in_whole(group));
        named.extend(others.filter(|group| group.reached.contains(&mutant)));
        let (named, unnamed): (Vec<&Group>, Vec<&Group>) =
            named.into_iter().partition(|group| group.name.is_some());
        let mut tests = Vec::new();
        if !named.is_empty() {
            tests.push(self.of(&named));
        }
        // Each of these is a process that PHPUnit starts, so they are slow.
        let unnamed: BTreeSet<&PathBuf> = unnamed.iter().map(|group| &group.file).collect();
        tests.extend(
            unnamed
                .into_iter()
                .map(|file| Tests::all_in(std::slice::from_ref(file))),
        );
        tests.extend(all);
        tests
    }

    /// The tests of a run that have a name and can be used.
    fn named_of(&self, run: usize) -> Option<Tests> {
        let groups = self.groups.iter().enumerate();
        let of_run = groups.filter(|(_, group)| group.run == run);
        self.only(&of_run.map(|(number, _)| number).collect())
    }

    fn of(&self, named: &[&Group]) -> Tests {
        let mut files: Vec<&PathBuf> = Vec::new();
        for group in named {
            if !files.contains(&&group.file) {
                files.push(&group.file);
            }
        }
        files.sort_by_key(|file| speed(self.file_millis.get(*file).copied().unwrap_or(0)));
        let methods = named.iter().filter_map(|group| group.name.clone());
        Tests {
            files: files.into_iter().cloned().collect(),
            methods: Some(methods.collect()),
        }
    }

    fn named<'k>(&'k self, tests: &'k Tests) -> impl Iterator<Item = &'k Group> {
        self.groups.iter().filter(|group| is_in(tests, group))
    }

    /// Half of these each time until one run can take them.
    pub fn split(&self, tests: Tests, fits: &dyn Fn(&Tests) -> bool) -> Vec<Tests> {
        let groups: Vec<&Group> = match &tests.methods {
            Some(_) if !fits(&tests) => self.named(&tests).collect(),
            _ => return vec![tests],
        };
        if groups.len() < 2 {
            return vec![tests];
        }
        let (one, other) = groups.split_at(groups.len() / 2);
        let halves = [self.of(one), self.of(other)];
        (halves.into_iter())
            .flat_map(|half| self.split(half, fits))
            .collect()
    }

    /// Those of `tests` that a defect is about, and all of them when it does not say.
    pub fn suspects(&self, tests: &Tests, defect: &Defect) -> Tests {
        let Some(place) = &defect.place else {
            return tests.clone();
        };
        let class = |name: &str| name.rsplit_once("::").map(|(class, _)| class.to_string());
        let is_about = |name: &String| {
            name == place || class(name).as_ref() == Some(place) || defect.is_of(name)
        };
        let named = self.named(tests);
        let found: Vec<&Group> = named
            .filter(|group| group.name.as_ref().is_some_and(is_about))
            .collect();
        if !found.is_empty() {
            return self.of(&found);
        }
        // It can be one that has no name, and those are the only ones of their run by then.
        tests.clone()
    }

    /// `tests` without `suspects` and what needs them, `None` when nothing is left.
    pub fn without(&self, tests: &Tests, suspects: &Tests) -> Option<Tests> {
        let gone: BTreeSet<&String> = suspects.methods.iter().flatten().collect();
        let left: Vec<&Group> = self
            .named(tests)
            .filter(|group| {
                let name = group.name.as_ref();
                name.is_some_and(|name| self.with_needs(name).is_disjoint(&gone))
            })
            .collect();
        (!gone.is_empty() && !left.is_empty()).then(|| self.of(&left))
    }

    /// This test and all that it needs.
    fn with_needs<'k>(&'k self, name: &'k String) -> BTreeSet<&'k String> {
        let mut found = BTreeSet::new();
        let mut open = vec![name];
        while let Some(name) = open.pop() {
            if !found.insert(name) {
                continue;
            }
            for need in self.depends_of(name) {
                match need.strip_suffix("::class") {
                    Some(class) => open.extend(self.groups.iter().filter_map(|group| {
                        let name = group.name.as_ref()?;
                        (name.rsplit_once("::")?.0 == class).then_some(name)
                    })),
                    None => open.push(need),
                }
            }
        }
        found
    }

    fn depends_of(&self, name: &str) -> &[String] {
        let group = self.groups.iter().find(|g| g.name.as_deref() == Some(name));
        group.map_or(&[], |group| &group.depends)
    }

    /// What a run of `tests` says.
    pub fn said(&self, tests: &Tests, end: &JobEnd) -> Said {
        if let Some(defect) = Defect::of(end) {
            return Said::Defect(defect);
        }
        // One that waits for a test that was skipped has not run, but PHPUnit accepts that.
        let blocked = end.tests.iter().filter(|test| test.blocked);
        let blocked: BTreeSet<&String> = blocked
            .map(|test| test.method.as_ref().unwrap_or(&test.id))
            .collect();
        match &end.end {
            End::Finished { .. }
                if end.stopped_early || !end.not_run.iter().all(|name| blocked.contains(name)) =>
            {
                return Said::Open(reason::NO_RESULT);
            }
            End::Finished { .. } => {}
            _ => return Said::Nothing,
        }
        // Names of data sets can be new in each run, but not how many there are.
        let mut counts: BTreeMap<(Option<&String>, &PathBuf), usize> = BTreeMap::new();
        for test in &end.tests {
            let key = (test.method.as_ref(), &test.file);
            *counts.entry(key).or_default() += 1;
        }
        for group in self.named(tests) {
            let key = (group.name.as_ref(), &group.file);
            if counts.get(&key).copied().unwrap_or(0) != group.tests.len() {
                return Said::Open(reason::OTHER_TESTS);
            }
        }
        let is_known = |test: &TestResult| {
            let mut groups = self.groups.iter();
            test.blocked || groups.any(|g| g.name == test.method && g.file == test.file)
        };
        if tests.methods.is_none() && !end.tests.iter().all(is_known) {
            return Said::Open(reason::OTHER_TESTS);
        }
        Said::Clean
    }
}

/// Whether a group is one of `tests`.
fn is_in(tests: &Tests, group: &Group) -> bool {
    match (&tests.methods, &group.name) {
        (Some(methods), Some(name)) => methods.contains(name),
        (Some(_), None) => false,
        (None, _) => tests.files.contains(&group.file),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Said {
    /// PHPUnit accepts the run, and has told of all of them. What each of them did is up to
    /// `Known::answer`.
    Clean,
    /// Nothing has failed, but the run does not tell that all of them pass.
    Open(&'static str),
    /// It could not be done.
    Nothing,
    Defect(Defect),
}

/// Something by which PHPUnit does not accept a run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Defect {
    /// The test or the class that it is about, when that is known.
    pub place: Option<String>,
    /// There was no end to it.
    pub is_hang: bool,
    /// What PHPUnit says about it, when it does.
    pub message: String,
}

impl Defect {
    fn of(end: &JobEnd) -> Option<Defect> {
        let saying = |place: Option<&String>, is_hang, message: &str| {
            Some(Defect {
                place: place.cloned(),
                is_hang,
                message: message.to_string(),
            })
        };
        let at = |place, is_hang| saying(place, is_hang, "");
        let failed = end.tests.iter().filter(|test| !test.passed);
        // One that is blocked has not failed itself.
        if let Some(test) = failed.min_by_key(|test| test.blocked) {
            return saying(Some(&test.id), false, &test.message);
        }
        if let Some(problem) = end.problems.first() {
            return saying(Some(&problem.place), false, &problem.message);
        }
        let running = end.unfinished.as_ref().and_then(|test| test.id.as_ref());
        match &end.end {
            End::Finished { code: 0 } => None,
            End::Finished { .. } => at(None, false),
            End::Died { .. } => at(running, false),
            End::TimedOut => at(running, true),
            End::Stopped | End::StillRunning { .. } | End::Failed { .. } => None,
        }
    }

    /// Whether it is a data set of this method.
    fn is_of(&self, method: &str) -> bool {
        let rest = self.place.as_ref().and_then(|id| id.strip_prefix(method));
        rest.is_some_and(|rest| rest.starts_with('#'))
    }

    /// The way in which it failed, which is mostly the line of the test.
    pub fn way(&self) -> String {
        way_in(&self.message)
    }

    /// What the report calls it.
    pub fn name(&self) -> String {
        let ended = || "the process of the tests ended".to_string();
        self.place.clone().unwrap_or_else(ended)
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::php::session::{Problem, TestResult, Unfinished};
    use std::time::Duration;

    pub fn test(id: &str, reached: &[u32], millis: u64) -> TestResult {
        let method = id.split('#').next().unwrap().to_string();
        let class = method.split("::").next().unwrap().to_string();
        TestResult {
            id: id.to_string(),
            method: Some(method),
            file: PathBuf::from(format!("/{class}.php")),
            passed: true,
            skipped: false,
            why: String::new(),
            blocked: false,
            issues: vec![],
            message: String::new(),
            gives: vec![],
            only_gives: false,
            millis,
            class_millis: 0,
            depends: vec![],
            reached: reached.to_vec(),
            own: reached.to_vec(),
            assertions: 1,
        }
    }

    pub fn end(tests: Vec<TestResult>, loading: &[u32]) -> JobEnd {
        JobEnd {
            end: End::Finished { code: 0 },
            tests,
            unfinished: None,
            problems: vec![],
            skipped_classes: vec![],
            accepted: vec![],
            loading: loading.to_vec(),
            tokens: vec![],
            outside: None,
            files: vec![],
            not_run: vec![],
            startup_millis: 0,
            lost_process: false,
            lost: vec![],
            stopped_early: false,
            stopped_by: vec![],
            is_empty: false,
            fails_on: vec![],
            output: String::new(),
            starved: Duration::ZERO,
        }
    }

    fn known(tests: Vec<TestResult>, loading: &[u32], is_whole: bool) -> Known {
        let end = end(tests, loading);
        let mut files: Vec<PathBuf> = end.tests.iter().map(|t| t.file.clone()).collect();
        files.dedup();
        let run = Usable {
            files,
            end,
            is_whole,
            is_repeatable: is_whole,
        };
        Known::new(&[run], &BTreeSet::new())
    }

    fn chosen(files: &[&str], methods: &[&str]) -> Tests {
        Tests {
            files: files.iter().map(PathBuf::from).collect(),
            methods: Some(methods.iter().map(|m| m.to_string()).collect()),
        }
    }

    #[test]
    fn a_mutant_gets_the_tests_that_reached_it_with_the_quickest_file_first() {
        let tests = vec![
            test("A::slow", &[1, 2], 20_000),
            test("B::one#x", &[1], 3),
            test("B::one#y", &[], 3),
            test("B::two", &[2], 3),
        ];
        let known = known(tests, &[3], true);
        assert_eq!(
            known.for_mutant(1),
            [chosen(&["/B.php", "/A.php"], &["A::slow", "B::one"])]
        );
        // Its effect can be in any test.
        assert_eq!(known.for_mutant(3), [Tests::all_in(&known.runs[0].files)]);
        assert_eq!(known.for_mutant(4), []);
        assert_eq!(known.reached(), BTreeSet::from([1, 2, 3]));
        assert_eq!(known.count(), 4);
    }

    #[test]
    fn a_test_that_cannot_be_used_is_not_asked() {
        let tests = vec![test("A::one", &[1], 1), test("A::two", &[1], 1)];
        let run = Usable {
            files: vec!["/A.php".into()],
            end: end(tests, &[2]),
            is_whole: false,
            is_repeatable: false,
        };
        let known = Known::new(&[run], &BTreeSet::from(["A::one".to_string()]));
        for mutant in [1, 2] {
            assert_eq!(known.for_mutant(mutant), [chosen(&["/A.php"], &["A::two"])]);
        }
    }

    #[test]
    fn a_defect_tells_what_to_run_alone() {
        let mut last = test("B::last", &[1], 1);
        last.depends = vec!["A::one".to_string()];
        let tests = vec![test("A::one#x", &[1], 1), test("A::two", &[1], 1), last];
        let known = known(tests.clone(), &[], true);
        let all = &known.for_mutant(1)[0];
        let said = |change: &dyn Fn(&mut JobEnd)| {
            let mut end = end(tests.clone(), &[]);
            change(&mut end);
            known.said(all, &end)
        };
        let suspects = |change: &dyn Fn(&mut JobEnd)| match said(change) {
            Said::Defect(defect) => (known.suspects(all, &defect), defect.is_hang),
            other => panic!("{other:?}"),
        };
        assert_eq!(said(&|_| {}), Said::Clean);
        let one = chosen(&["/A.php"], &["A::one"]);
        assert_eq!(suspects(&|end| end.tests[0].passed = false).0, one);
        // What needs it cannot run without it.
        let rest = known.without(all, &one).unwrap();
        assert_eq!(rest, chosen(&["/A.php"], &["A::two"]));
        assert_eq!(known.without(&rest, &rest), None);

        let of_class = suspects(&|end| {
            end.problems.push(Problem {
                place: "A".to_string(),
                message: String::new(),
                is_given: false,
            });
        });
        assert_eq!(of_class.0, chosen(&["/A.php"], &["A::one", "A::two"]));
        let hang = suspects(&|end| {
            end.end = End::TimedOut;
            end.unfinished = Some(Unfinished {
                id: Some("A::two".to_string()),
                reached: vec![],
            });
        });
        assert_eq!(hang, (chosen(&["/A.php"], &["A::two"]), true));
        let status = || "exit status: 3".to_string();
        let died = suspects(&|end| end.end = End::Died { status: status() });
        assert_eq!(died, (all.clone(), false));
    }

    #[test]
    fn a_run_that_does_not_show_all_tests_is_not_clean() {
        let tests = vec![test("A::one#0", &[1], 1), test("A::one#1", &[1], 1)];
        let known = known(tests.clone(), &[], true);
        let all = &known.for_mutant(1)[0];
        let fewer = end(vec![tests[0].clone()], &[]);
        assert_eq!(known.said(all, &fewer), Said::Open(reason::OTHER_TESTS));
        let mut early = end(tests.clone(), &[]);
        early.stopped_early = true;
        assert_eq!(known.said(all, &early), Said::Open(reason::NO_RESULT));
        let mut failed = end(vec![], &[]);
        failed.end = End::Failed {
            reason: String::new(),
        };
        assert_eq!(known.said(all, &failed), Said::Nothing);
        // Another name for a data set is no other test.
        let mut renamed = tests;
        renamed[1].id = "A::one#7".to_string();
        assert_eq!(known.said(all, &end(renamed, &[])), Said::Clean);
        let split = known.split(all.clone(), &|_| false);
        assert_eq!(split, vec![all.clone()]);
    }

    #[test]
    fn a_test_has_answered_when_it_did_the_same_or_the_mutant_is_the_reason() {
        let tests = vec![test("A::one#x", &[1], 1), test("A::one#y", &[], 1)];
        let known = known(tests.clone(), &[], true);
        let run = |change: &dyn Fn(&mut Vec<TestResult>)| {
            let mut tests = tests.clone();
            change(&mut tests);
            end(tests, &[1])
        };
        let ask = |with: &[&JobEnd], without: &[&JobEnd], is_new: Option<&[bool]>| {
            let with: Vec<Shown> = with.iter().map(|end| Shown::of(end)).collect();
            let without = without.iter().map(|end| Arc::new(Shown::of(end)));
            known.answer(0, 1, &with, &without.collect::<Vec<_>>(), is_new)
        };
        let answer =
            |with: &[&JobEnd], without: &[&JobEnd]| ask(with, without, Some(&[false, false]));
        let same = run(&|_| {});
        assert_eq!(answer(&[&same], &[]), Answer::Given);
        let asserts = |count: u64| run(&|tests| tests[0].assertions = count);
        let ways = [
            run(&|tests| tests[1].skipped = true),
            run(&|tests| tests[0].own.clear()),
            // Another data set reached it, so it is not about how many do.
            run(&|tests| {
                tests[0].own.clear();
                tests[1].own = vec![1];
            }),
            asserts(0),
        ];
        for less in &ways {
            assert_eq!(answer(&[less], &[]), Answer::Missing, "{less:?}");
            assert_eq!(answer(&[less], &[less]), Answer::Missing, "{less:?}");
            assert_eq!(answer(&[less], &[&same]), Answer::Once, "{less:?}");
            assert_eq!(answer(&[less, less], &[&same]), Answer::Given, "{less:?}");
            assert_eq!(answer(&[less, &same], &[&same]), Answer::Given, "{less:?}");
        }
        // Each of the two tests has answered in one of the runs.
        assert_eq!(answer(&[&ways[0], &ways[1]], &[&same]), Answer::Given);
        // The same test did less in another way.
        let skips = run(&|tests| tests[0].skipped = true);
        assert_eq!(answer(&[&skips, &ways[1]], &[&same]), Answer::Missing);
        // Another number of assertions in each run, or not.
        let (now, one, other) = (asserts(2), asserts(3), asserts(4));
        let is_new: Option<&[bool]> = Some(&[true, false]);
        for (without, with) in [(&one, &other), (&now, &now), (&same, &other)] {
            let is_as_known = std::ptr::eq(without, &same);
            let first = [Answer::Unclear, Answer::Once][usize::from(is_as_known)];
            assert_eq!(ask(&[&now], &[without], None), first);
            assert_eq!(ask(&[&now], &[without], is_new), Answer::Once);
            assert_eq!(ask(&[&now, with], &[without], is_new), Answer::Given);
            assert_eq!(answer(&[&now, with], &[without]), Answer::Missing);
        }
        assert_eq!(ask(&[&now, &other], &[&same], None), Answer::Unclear);
        assert_eq!(
            ask(&[&now, &ways[1]], &[&one], is_new),
            Answer::Missing,
            "the reach says something all the same"
        );
        // That one is about the other data set.
        let fewer = run(&|tests| tests[1].assertions = 0);
        assert_eq!(ask(&[&fewer], &[&fewer], is_new), Answer::Missing);
        // The names of data sets are new, in the same order.
        let renamed = run(&|tests| {
            tests[0].id = "A::one#1".to_string();
            tests[1].id = "A::one#2".to_string();
        });
        assert_eq!(answer(&[&renamed], &[]), Answer::Given);
        let elsewhere = end(vec![test("B::one", &[1], 1)], &[]);
        assert_eq!(answer(&[&elsewhere], &[]), Answer::Missing);
    }

    #[test]
    fn a_test_that_waits_for_a_skipped_one_is_accepted_and_has_not_answered() {
        let known = known(vec![test("A::one", &[1], 1)], &[], true);
        let all = &known.for_mutant(1)[0];
        let mut blocked = test("A::one", &[], 0);
        (blocked.blocked, blocked.skipped) = (true, true);
        let mut end = end(vec![blocked], &[1]);
        end.not_run = vec!["A::one".to_string()];
        assert_eq!(known.said(all, &end), Said::Clean);
        let shown = Shown::of(&end);
        assert_eq!(known.answer(0, 1, &[shown], &[], None), Answer::Missing);
        end.tests.clear();
        assert_eq!(known.said(all, &end), Said::Open(reason::NO_RESULT));
    }
}
