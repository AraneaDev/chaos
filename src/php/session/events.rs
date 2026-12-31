//! What a run writes down: one JSON value on a line, with empty lines in between.
//!
//! The helper writes these in every process that loads the audited file:
//!
//! - `{"event": "loaded", "token"}`, once for each process.
//! - `{"event": "reached", "id"}`, once for each mutant and test. With `"lost": true` the process
//!   did not know its run, and so had no mutant on. With `"loading": true` the audited file was
//!   being loaded, for the first test that needs it, and a mutant that the test then reaches by
//!   itself comes once more. With `"once": true` too, that was in the process of PHPUnit, where
//!   any other test could have been the first.
//! - `{"event": "lost"}` when such a process starts.
//!
//! The extension writes these, only in the process of PHPUnit itself:
//!
//! - `ready` with `fails_on`, `started` before the first test, `aborted` with `by` when PHPUnit stops early,
//!   `outside` with the files that were loaded from outside of the copy, and `finished` with the
//!   exit `code`.
//! - `files` with every file that was loaded, when the run was asked for them. A process that PHPUnit
//!   starts writes this too.
//! - `process` when PHPUnit starts a process of its own. That one writes `process_outside` when it
//!   ends, once or twice, as `outside`.
//! - `class` and `class_end` around the tests of a class, with the `millis` that were not of a test.
//! - `class_skipped` for a class that skips itself before its first test. Its tests are not told.
//! - `test` and `test_end` around a test. When PHPUnit runs a test in a process of its own, `child`
//!   comes first, then what that process reaches, and only then these two.
//! - `problem` for a failure that is not of a test, such as in `setUpBeforeClass`.

use super::known::Dependencies;
use crate::skips::SkippedGroup;
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

#[derive(Debug, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
enum Event {
    Loaded {
        token: String,
    },
    Reached {
        id: u32,
        #[serde(default)]
        lost: bool,
        #[serde(default)]
        loading: bool,
        #[serde(default)]
        once: bool,
    },
    Lost,
    Ready {
        fails_on: Vec<String>,
    },
    Started,
    Aborted {
        #[serde(default)]
        by: Vec<String>,
    },
    Outside {
        files: Vec<PathBuf>,
    },
    Files {
        files: Vec<PathBuf>,
    },
    Finished {
        code: i32,
    },
    Process,
    ProcessOutside {
        files: Vec<PathBuf>,
    },
    Class,
    ClassEnd {
        millis: u64,
    },
    ClassSkipped(SkippedGroup),
    Child,
    Test {
        id: String,
        method: Option<String>,
        file: PathBuf,
        #[serde(default)]
        depends: Vec<String>,
    },
    TestEnd {
        passed: bool,
        skipped: bool,
        #[serde(default)]
        why: String,
        blocked: bool,
        issues: Vec<String>,
        message: String,
        #[serde(default)]
        gives: Vec<String>,
        #[serde(default)]
        only_gives: bool,
        millis: u64,
        #[serde(default)]
        assertions: u64,
    },
    Problem {
        place: String,
        message: String,
        #[serde(default)]
        is_given: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestResult {
    /// As PHPUnit names it: `App\PriceTest::testTotal`, with `#` and the name of the data set
    /// behind it when there is one. The path for a test in a `.phpt` file.
    pub id: String,
    /// The id without a data set, which is what `Job::methods` takes. `None` for a `.phpt` file and
    /// for a name that is not UTF-8: these only run with their whole file.
    pub method: Option<String>,
    /// The file of its class, in the original project.
    pub file: PathBuf,
    /// Whether PHPUnit with the settings of the project would accept a run with only this test. So
    /// a risky test or one with a warning has passed, unless the settings say something else.
    pub passed: bool,
    /// It was skipped or marked as incomplete. That is a pass too, unless the settings say
    /// something else.
    pub skipped: bool,
    /// Why, when it was.
    pub why: String,
    /// It never ran, because a test that it needs has not passed or did not run. Then `skipped` is
    /// true as well, and `passed` says nothing about the test itself.
    pub blocked: bool,
    /// What PHPUnit found besides failures, whether that counts or not: `risky`, `warning`,
    /// `notice`, `deprecation`, `skipped`, `incomplete`, `phpunit_warning` and so on.
    pub issues: Vec<String>,
    /// Why it has not passed, empty when it has.
    pub message: String,
    /// The deprecations and notices by which PHPUnit does not accept it, each with its kind before
    /// it. The project can have them all the time: `Session::know` makes a test pass that has
    /// nothing else against it.
    pub gives: Vec<String>,
    /// It has failed by nothing but `gives`.
    pub only_gives: bool,
    /// How long it took itself. `Session::millis` gives the time of a run.
    pub millis: u64,
    /// What its class took beside its tests, as in `setUpBeforeClass`. Each test of it has this.
    pub class_millis: u64,
    /// The tests that it names in `#[Depends]` or an attribute like it, as in `method`. A name that
    /// ends in `::class` stands for all tests of that class.
    pub depends: Vec<String>,
    /// The mutants it reached, also through the fixture of its class, in processes that it started
    /// and in the tests that it needs, directly or not. In id order. Nothing when it is `blocked`.
    pub reached: Vec<u32>,
    /// Those of `reached` that belong to this test. The others were only reached because it was the
    /// first in the process that needed the audited file.
    pub own: Vec<u32>,
    /// How many assertions PHPUnit has counted, 0 when it was skipped before it began.
    pub assertions: u64,
}

/// A failure that is not of one test.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    /// The class, or the test that could not be made, or `PHPUnit`.
    pub place: String,
    pub message: String,
    /// The message is a deprecation or a notice, as in `TestResult::gives`.
    pub is_given: bool,
}

/// The test that was running when the process ended.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Unfinished {
    /// `None` when PHPUnit had not told which one: it had a process of its own, or it was not a
    /// test but the fixture of a class.
    pub id: Option<String>,
    pub reached: Vec<u32>,
}

/// All that was written down in one run.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Events {
    pub ready: bool,
    pub started: bool,
    pub aborted: bool,
    /// The settings that can have done that.
    pub aborted_by: Vec<String>,
    /// The tests are over, and PHPUnit only has to tell about them.
    pub done: bool,
    pub code: Option<i32>,
    pub fails_on: Vec<String>,
    pub tests: Vec<TestResult>,
    pub unfinished: Option<Unfinished>,
    pub problems: Vec<Problem>,
    pub skipped_classes: Vec<SkippedGroup>,
    pub loading: BTreeSet<u32>,
    pub tokens: BTreeSet<String>,
    /// `None` as long as a process did not tell.
    pub outside: Option<Vec<PathBuf>>,
    /// All that were loaded, when the run was asked to tell these.
    pub files: BTreeSet<PathBuf>,
    pub lost_process: bool,
    pub lost: BTreeSet<u32>,
}

/// The tests of one class.
struct Class {
    /// Where they begin in `Events::tests`.
    from: usize,
    /// What was reached while none of them ran, as by `setUpBeforeClass`.
    shared: Reach,
}

/// A test that has not ended.
struct Running {
    test: TestResult,
    reached: Reach,
}

/// Mutants, each with whether it belongs to the test, as in `TestResult::own`.
#[derive(Debug, Clone, Default)]
struct Reach(BTreeMap<u32, bool>);

impl Reach {
    fn insert(&mut self, id: u32, is_own: bool) {
        *self.0.entry(id).or_default() |= is_own;
    }

    fn extend(&mut self, other: &Reach) {
        for (&id, &is_own) in &other.0 {
            self.insert(id, is_own);
        }
    }

    fn of(test: &TestResult) -> Reach {
        let mut all = Reach::default();
        test.reached.iter().for_each(|&id| all.insert(id, false));
        test.own.iter().for_each(|&id| all.insert(id, true));
        all
    }

    fn give_to(&self, test: &mut TestResult) {
        test.reached = self.0.keys().copied().collect();
        let own = self.0.iter().filter(|(_, is_own)| **is_own);
        test.own = own.map(|(&id, _)| id).collect();
    }
}

#[derive(Default)]
struct Reader {
    events: Events,
    class: Option<Class>,
    running: Option<Running>,
    /// What the process for the next test has reached.
    child: Option<Reach>,
    /// The files from outside that the processes of PHPUnit have told so far.
    outside: BTreeSet<PathBuf>,
    /// A process has started and not told its files.
    waits: bool,
    /// One never did.
    is_silent: bool,
}

impl TestResult {
    /// What another test calls it in `depends`, also when it has no method to choose it by.
    fn name(&self) -> &str {
        let id = self.id.split_once('#').map_or(&*self.id, |(name, _)| name);
        self.method.as_deref().unwrap_or(id)
    }
}

impl Events {
    pub fn read(text: &[u8]) -> Events {
        let mut reader = Reader::default();
        for line in text.split(|byte| *byte == b'\n').filter(|l| !l.is_empty()) {
            match serde_json::from_slice(line) {
                Ok(event) => reader.take(event),
                // The process was killed while it wrote. What it had to say is not known.
                Err(_) => reader.events.lost_process = true,
            }
        }
        reader.end()
    }
}

impl Reader {
    fn take(&mut self, event: Event) {
        let events = &mut self.events;
        match event {
            Event::Loaded { token } => {
                events.tokens.insert(token);
            }
            Event::Reached {
                id,
                lost,
                loading,
                once,
            } => {
                if lost {
                    events.lost.insert(id);
                }
                if loading {
                    events.loading.insert(id);
                }
                match self.place() {
                    Some(place) => place.insert(id, !(loading && once)),
                    None => {
                        self.events.loading.insert(id);
                    }
                }
            }
            Event::Lost => events.lost_process = true,
            Event::Ready { fails_on } => {
                events.ready = true;
                events.fails_on = fails_on;
            }
            Event::Started => events.started = true,
            Event::Aborted { by } => {
                events.aborted = true;
                events.aborted_by = by;
            }
            Event::Outside { files } => {
                events.done = true;
                self.outside.extend(files);
                if !self.is_silent && !self.waits {
                    events.outside = Some(self.outside.iter().cloned().collect());
                }
            }
            Event::Process => {
                self.is_silent |= self.waits;
                self.waits = true;
            }
            Event::ProcessOutside { files } => {
                self.waits = false;
                self.outside.extend(files);
            }
            Event::Files { files } => events.files.extend(files),
            Event::Finished { code } => events.code = Some(code),
            Event::Class => {
                self.end_class(0);
                self.class = Some(Class {
                    from: self.events.tests.len(),
                    shared: Reach::default(),
                });
            }
            Event::ClassEnd { millis } => self.end_class(millis),
            Event::ClassSkipped(class) => events.skipped_classes.push(class),
            Event::Child => self.child = Some(Reach::default()),
            Event::Test {
                id,
                method,
                file,
                depends,
            } => self.start(id, method, file, depends),
            Event::TestEnd {
                passed,
                skipped,
                why,
                blocked,
                issues,
                message,
                gives,
                only_gives,
                millis,
                assertions,
            } => {
                let Some(Running { mut test, reached }) = self.running.take() else {
                    return;
                };
                // When it ran before, it can have failed by something else then.
                test.only_gives = (test.passed || test.only_gives) && (passed || only_gives);
                test.passed &= passed;
                test.only_gives &= !test.passed;
                test.gives.extend(gives);
                test.skipped = skipped;
                test.why = why;
                test.blocked = blocked;
                test.issues = issues;
                if test.message.is_empty() {
                    test.message = message;
                }
                test.millis += millis;
                test.assertions = assertions;
                reached.give_to(&mut test);
                self.events.tests.push(test);
            }
            Event::Problem {
                place,
                message,
                is_given,
            } => events.problems.push(Problem {
                place,
                message,
                is_given,
            }),
        }
    }

    /// Where a mutant belongs that is reached now, `None` when that is no test and no class.
    fn place(&mut self) -> Option<&mut Reach> {
        if let Some(running) = &mut self.running {
            Some(&mut running.reached)
        } else if let Some(child) = &mut self.child {
            Some(child)
        } else {
            self.class.as_mut().map(|class| &mut class.shared)
        }
    }

    fn start(&mut self, id: String, method: Option<String>, file: PathBuf, depends: Vec<String>) {
        let mut reached = self.child.take().unwrap_or_default();
        // PHPUnit 13 can run a test that fails once more.
        let from = self.class.as_ref().map_or(0, |class| class.from);
        let tests = &mut self.events.tests;
        let again = tests.len() > from && tests.last().is_some_and(|last| last.id == id);
        let test = match tests.pop_if(|_| again) {
            Some(before) => {
                reached.extend(&Reach::of(&before));
                before
            }
            None => TestResult {
                id,
                method,
                file,
                passed: true,
                skipped: false,
                why: String::new(),
                blocked: false,
                issues: Vec::new(),
                message: String::new(),
                gives: Vec::new(),
                only_gives: false,
                millis: 0,
                class_millis: 0,
                depends,
                reached: Vec::new(),
                own: Vec::new(),
                assertions: 0,
            },
        };
        self.running = Some(Running { test, reached });
    }

    /// Every test of a class can depend on what its fixture did.
    fn end_class(&mut self, millis: u64) {
        let child = self.child.take().unwrap_or_default();
        let Some(mut class) = self.class.take() else {
            self.events.loading.extend(child.0.keys());
            return;
        };
        class.shared.extend(&child);
        let tests = &mut self.events.tests[class.from..];
        if tests.iter().all(|test| test.blocked) {
            self.events.loading.extend(class.shared.0.keys());
            return;
        }
        for test in tests {
            test.class_millis = millis;
            // It never runs, so it cannot tell anything about a mutant.
            if test.blocked {
                test.reached.clear();
                test.own.clear();
                continue;
            }
            let mut all = class.shared.clone();
            all.extend(&Reach::of(test));
            all.give_to(test);
        }
    }

    fn end(mut self) -> Events {
        if self.events.started && !self.events.done {
            let shared = self.class.as_ref().map(|class| class.shared.clone());
            let mut reached = shared.unwrap_or_default();
            self.child.iter().for_each(|child| reached.extend(child));
            let mut id = None;
            if let Some(running) = self.running.take() {
                reached.extend(&running.reached);
                id = Some(running.test.id);
            }
            self.events.unfinished = Some(Unfinished {
                id,
                reached: reached.0.into_keys().collect(),
            });
        }
        self.end_class(0);
        self.count_for_dependents();
        self.events
    }

    /// A test works with what the ones that it needs have made, so it can notice their mutants.
    fn count_for_dependents(&mut self) {
        let tests = &mut self.events.tests;
        if tests.iter().all(|test| test.depends.is_empty()) {
            return;
        }
        let mut own: BTreeMap<&str, Reach> = BTreeMap::new();
        for test in tests.iter() {
            own.entry(test.name()).or_default().extend(&Reach::of(test));
        }
        let all = Dependencies::of(tests.iter().map(|test| (test.name(), &*test.depends)));
        let mut reached: BTreeMap<String, Reach> = BTreeMap::new();
        let runs = |test: &&TestResult| !test.depends.is_empty() && !test.blocked;
        for test in tests.iter().filter(runs) {
            if !reached.contains_key(test.name()) {
                let needed = all.with([test.name()]);
                let mut all = Reach::default();
                let needed = needed.iter().filter_map(|name| own.get(name));
                needed.for_each(|ids| all.extend(ids));
                reached.insert(test.name().to_string(), all);
            }
        }
        for test in tests.iter_mut().filter(|test| !test.blocked) {
            if let Some(ids) = reached.get(test.name()) {
                ids.give_to(test);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST: &str = r#"{"event":"test","id":"A::b","method":"A::b","file":"/a.php"}"#;
    const PASSED: &str = r#"{"event":"test_end","passed":true,"skipped":false,"blocked":false,"issues":[],"message":"","millis":2}"#;

    fn read(lines: &[&str]) -> Events {
        Events::read(lines.join("\n\n").as_bytes())
    }

    fn reached(id: u32) -> String {
        format!(r#"{{"event":"reached","id":{id}}}"#)
    }

    #[test]
    fn what_is_reached_belongs_to_what_ran() {
        let class = r#"{"event":"class","name":"A"}"#;
        let ids: Vec<String> = (0..8).map(reached).collect();
        let other = TEST.replace("A::b", "A::c");
        let events = read(&[
            &ids[1],
            r#"{"event":"started"}"#,
            class,
            &ids[2],
            TEST,
            &ids[3],
            PASSED,
            r#"{"event":"child"}"#,
            &ids[4],
            &other,
            PASSED,
            &ids[5],
            r#"{"event":"class_end","millis":0}"#,
            &ids[6],
            r#"{"event":"outside","files":[]}"#,
            r#"{"event":"finished","code":0}"#,
        ]);
        let found: Vec<_> = (events.tests.iter())
            .map(|t| (t.id.as_str(), t.reached.clone()))
            .collect();
        assert_eq!(found, [("A::b", vec![2, 3, 5]), ("A::c", vec![2, 4, 5])]);
        assert_eq!(events.loading, BTreeSet::from([1, 6]));
        assert_eq!((events.unfinished, events.code), (None, Some(0)));
        assert!(!events.lost_process);
    }

    #[test]
    fn a_test_that_only_loads_the_file_for_all_has_not_reached_it_itself() {
        let loading = |id: u32, more: &str| {
            format!(r#"{{"event":"reached","id":{id},"loading":true{more}}}"#)
        };
        let (one, two) = (loading(1, r#","once":true"#), loading(2, r#","once":true"#));
        // This was in a process of the test alone.
        let three = loading(3, "");
        let events = read(&[TEST, &one, &two, &three, &reached(2), PASSED]);
        assert_eq!(events.tests[0].reached, [1, 2, 3]);
        assert_eq!(events.tests[0].own, [2, 3]);
        assert_eq!(events.loading, BTreeSet::from([1, 2, 3]));
    }

    #[test]
    fn a_class_without_tests_keeps_what_its_fixture_reached() {
        let class = r#"{"event":"class","name":"A"}"#;
        let started = r#"{"event":"started"}"#;
        let events = read(&[started, class, &reached(3), class, TEST, PASSED]);
        assert_eq!(events.loading, BTreeSet::from([3]));
        assert!(events.tests[0].reached.is_empty());
    }

    #[test]
    fn what_a_test_needs_counts_for_it() {
        let needs = |name: &str, needs: &str| {
            let depends = format!(r#""depends":["{needs}"]"#);
            let test = TEST.replace("A::b", name).replace('}', "");
            format!("{test},{depends}}}")
        };
        let last = needs("A::last", "A::middle");
        let middle = needs("A::middle", "A::b");
        let whole = needs("B::all", "A::class");
        let (one, two) = (reached(1), reached(2));
        let events = read(&[
            TEST, &one, PASSED, &middle, PASSED, &last, &two, PASSED, &whole, PASSED,
        ]);
        let found: Vec<_> = events.tests.iter().map(|t| &t.reached[..]).collect();
        assert_eq!(found, [&[1][..], &[1], &[1, 2], &[1, 2]]);
    }

    /// Such as one whose name is not UTF-8.
    #[test]
    fn what_a_test_without_a_method_needs_counts_for_it() {
        let last = TEST
            .replace(r#""method":"A::b""#, r#""depends":["A::b"]"#)
            .replace("A::b\",\"depends", "A::caf\u{fffd}#one\",\"depends");
        let events = read(&[TEST, &reached(1), PASSED, &last, &reached(2), PASSED]);
        assert_eq!(events.tests[1].method, None);
        assert_eq!(events.tests[1].id, "A::caf\u{fffd}#one");
        assert_eq!(events.tests[1].reached, [1, 2]);
    }

    #[test]
    fn a_blocked_test_has_reached_nothing() {
        let blocked = TEST.replace("A::b\"", "A::never\"").replace('}', "");
        let blocked = format!(r#"{blocked},"depends":["A::b"]}}"#);
        let waits = PASSED.replace(r#""blocked":false"#, r#""blocked":true"#);
        let class = r#"{"event":"class","name":"A"}"#;
        let end = r#"{"event":"class_end","millis":0}"#;
        let events = read(&[
            class,
            &reached(1),
            TEST,
            &reached(2),
            PASSED,
            &blocked,
            &waits,
            end,
        ]);
        assert_eq!(events.tests[0].reached, [1, 2]);
        assert_eq!(
            (events.tests[1].blocked, &*events.tests[1].reached),
            (true, &[][..])
        );
        // The fixture can still fail when no test of the class runs.
        let events = read(&[class, &reached(1), &blocked, &waits, end]);
        assert_eq!(events.loading, BTreeSet::from([1]));
    }

    #[test]
    fn files_from_outside_are_known_when_every_process_told_them() {
        let process = r#"{"event":"process"}"#;
        let told = r#"{"event":"process_outside","files":["/b"]}"#;
        let last = r#"{"event":"outside","files":["/a","/b"]}"#;
        let both = Some(vec![PathBuf::from("/a"), PathBuf::from("/b")]);
        assert_eq!(read(&[process, told, told, last]).outside, both);
        assert_eq!(read(&[process, process, told, last]).outside, None);
        assert_eq!(read(&[process, told, process, last]).outside, None);
        assert_eq!(read(&[process, told]).outside, None);
    }

    #[test]
    fn a_test_that_runs_again_is_one_test() {
        let first = PASSED.replace("true", "false");
        let events = read(&[TEST, &reached(1), &first, TEST, &reached(2), PASSED]);
        assert_eq!(events.tests.len(), 1);
        assert_eq!(events.tests[0].reached, [1, 2]);
        assert_eq!((events.tests[0].passed, events.tests[0].millis), (false, 4));
    }

    #[test]
    fn half_a_line_costs_only_itself() {
        let events = read(&[TEST, r#"{"event":"reac"#, &reached(2), PASSED]);
        assert_eq!(events.tests[0].reached, [2]);
        assert!(events.lost_process);
    }

    #[test]
    fn a_run_that_stops_tells_what_was_running() {
        let started = r#"{"event":"started"}"#;
        let events = read(&[started, TEST, &reached(2)]);
        let running = events.unfinished.unwrap();
        assert_eq!(running.id.as_deref(), Some("A::b"));
        assert_eq!(running.reached, [2]);
        assert_eq!(events.tests, []);
        // Before the first test there is none.
        assert_eq!(read(&[&reached(2)]).unfinished, None);
    }
}
