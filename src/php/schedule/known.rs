//! Which tests there are, which of them can notice a mutant, and what a run of them says.

use crate::php::session::{End, Job, JobEnd};
use crate::schedule::reason;
use crate::schedule::trial::speed;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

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
            stop_on_defect: false,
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
}

/// All data sets of a method, or all tests of a file that have no name to choose them by.
#[derive(Debug, Default)]
struct Group {
    name: Option<String>,
    file: PathBuf,
    /// The first run that has it.
    run: usize,
    count: usize,
    reached: BTreeSet<u32>,
    depends: Vec<String>,
}

/// What the runs without a mutant have told.
#[derive(Debug, Default)]
pub struct Known {
    /// In the order in which they ran.
    groups: Vec<Group>,
    runs: Vec<Usable>,
    /// Files with tests that cannot be used, or that did not all run.
    not_whole: BTreeSet<PathBuf>,
    /// How long all tests of a file took.
    file_millis: BTreeMap<PathBuf, u64>,
}

impl Known {
    /// `unusable` has the names of tests that decide nothing.
    pub fn new(runs: &[Usable], unusable: &BTreeSet<String>) -> Known {
        let mut known = Known {
            runs: runs.to_vec(),
            ..Known::default()
        };
        let mut places: BTreeMap<(Option<String>, PathBuf), usize> = BTreeMap::new();
        for (run, usable) in runs.iter().enumerate() {
            // It can be in two runs.
            let mut counts: BTreeMap<usize, usize> = BTreeMap::new();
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
                let place = *places.entry(key).or_insert_with(|| {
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
                *counts.entry(place).or_default() += 1;
            }
            for (place, count) in counts {
                known.groups[place].count = count;
            }
        }
        known
    }

    /// How many tests can be used.
    pub fn count(&self) -> usize {
        self.groups.iter().map(|group| group.count).sum()
    }

    /// The same, of these only.
    pub fn count_in(&self, tests: &Tests) -> usize {
        self.named(tests).map(|group| group.count).sum()
    }

    /// The files of those in `tests` that are not in `answered`, in the order in which they ran
    /// first. False when one of them cannot run as a whole. It is then left out.
    pub fn files_without_answer(
        &self,
        tests: &Tests,
        answered: Option<&Tests>,
    ) -> (Vec<PathBuf>, bool) {
        let has_answer = |group: &Group| {
            let methods = answered.and_then(|tests| tests.methods.as_ref());
            let name = group.name.as_ref();
            name.is_some_and(|name| methods.is_some_and(|all| all.contains(name)))
        };
        let open: BTreeSet<&PathBuf> = (self.named(tests))
            .filter(|group| !has_answer(group))
            .map(|group| &group.file)
            .collect();
        let mut files: Vec<PathBuf> = Vec::new();
        for file in self.runs.iter().flat_map(|run| &run.files) {
            if open.contains(file) && !self.not_whole.contains(file) && !files.contains(file) {
                files.push(file.clone());
            }
        }
        let is_all = files.len() == open.len();
        (files, is_all)
    }

    /// Every mutant that one of the tests can notice.
    pub fn reached(&self) -> BTreeSet<u32> {
        let by_tests = self.groups.iter().flat_map(|group| &group.reached);
        let loading = self.runs.iter().flat_map(|run| &run.end.loading);
        by_tests.chain(loading).copied().collect()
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

    /// Every test that was used.
    pub fn all(&self) -> Vec<Tests> {
        let runs = self.runs.iter().enumerate();
        let mut all = Vec::new();
        for (number, run) in runs {
            if run.is_whole {
                all.push(Tests::all_in(&run.files));
                continue;
            }
            let groups = self.groups.iter();
            let named: Vec<&Group> = groups
                .filter(|group| group.run == number && group.name.is_some())
                .collect();
            if !named.is_empty() {
                all.push(self.of(&named));
            }
        }
        all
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
        let is_in = |group: &&Group| match (&tests.methods, &group.name) {
            (Some(methods), Some(name)) => methods.contains(name),
            (Some(_), None) => false,
            (None, _) => tests.files.contains(&group.file),
        };
        self.groups.iter().filter(is_in)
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
        match &end.end {
            End::Finished { .. } if !end.is_clean() => return Said::Open(reason::NO_RESULT),
            End::Finished { .. } => {}
            _ => return Said::Nothing,
        }
        // Names of data sets can be new in each run, but not how many there are.
        let mut counts: BTreeMap<(Option<&String>, &PathBuf), usize> = BTreeMap::new();
        for test in end.tests.iter().filter(|test| !test.blocked) {
            let key = (test.method.as_ref(), &test.file);
            *counts.entry(key).or_default() += 1;
        }
        let mut expected = 0;
        for group in self.named(tests) {
            let key = (group.name.as_ref(), &group.file);
            if counts.get(&key).copied().unwrap_or(0) != group.count {
                return Said::Open(reason::OTHER_TESTS);
            }
            expected += group.count;
        }
        let is_known = |(name, file): &(Option<&String>, &PathBuf)| {
            (self.groups.iter()).any(|g| g.name.as_ref() == *name && g.file == **file)
        };
        if tests.methods.is_none() && !counts.keys().all(is_known) {
            return Said::Open(reason::OTHER_TESTS);
        }
        Said::Clean(expected)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Said {
    /// All of them ran and PHPUnit accepts the run. How many there were.
    Clean(usize),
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
}

impl Defect {
    fn of(end: &JobEnd) -> Option<Defect> {
        let at = |place: Option<&String>, is_hang| {
            let place = place.cloned();
            Some(Defect { place, is_hang })
        };
        let failed = end.tests.iter().filter(|test| !test.passed);
        // One that is blocked has not failed itself.
        if let Some(test) = failed.min_by_key(|test| test.blocked) {
            return at(Some(&test.id), false);
        }
        if let Some(problem) = end.problems.first() {
            return at(Some(&problem.place), false);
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

    /// What the report calls it.
    pub fn name(&self) -> String {
        let ended = || "the process of the tests ended".to_string();
        self.place.clone().unwrap_or_else(ended)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::php::session::{Problem, TestResult, Unfinished};
    use std::time::Duration;

    fn test(id: &str, reached: &[u32], millis: u64) -> TestResult {
        let method = id.split('#').next().unwrap().to_string();
        let class = method.split("::").next().unwrap().to_string();
        TestResult {
            id: id.to_string(),
            method: Some(method),
            file: PathBuf::from(format!("/{class}.php")),
            passed: true,
            skipped: false,
            blocked: false,
            issues: vec![],
            message: String::new(),
            gives: vec![],
            only_gives: false,
            millis,
            class_millis: 0,
            depends: vec![],
            reached: reached.to_vec(),
        }
    }

    fn end(tests: Vec<TestResult>, loading: &[u32]) -> JobEnd {
        JobEnd {
            end: End::Finished { code: 0 },
            tests,
            unfinished: None,
            problems: vec![],
            accepted: vec![],
            loading: loading.to_vec(),
            tokens: vec![],
            outside: None,
            not_run: vec![],
            startup_millis: 0,
            lost_process: false,
            lost: vec![],
            stopped_early: false,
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
        assert_eq!(said(&|_| {}), Said::Clean(3));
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
        assert_eq!(known.said(all, &end(renamed, &[])), Said::Clean(2));
        let split = known.split(all.clone(), &|_| false);
        assert_eq!(split, vec![all.clone()]);
    }
}
