//! What a run writes down: one JSON value on a line, with empty lines in between.
//!
//! The helper writes these in every process that loads the audited file:
//!
//! - `{"event": "loaded", "token"}`, once for each process.
//! - `{"event": "reached", "id"}`, once for each mutant and test. With `"lost": true` the process
//!   did not know its run, and so had no mutant on. With `"loading": true` the audited file was
//!   being loaded, for the first test that needs it.
//! - `{"event": "lost"}` when such a process starts.
//!
//! The extension writes these, only in the process of PHPUnit itself:
//!
//! - `ready` with `fails_on`, `started` before the first test, `aborted` when PHPUnit stops early,
//!   `outside` with the files that were loaded from outside of the copy, and `finished` with the
//!   exit `code`.
//! - `class` and `class_end` around the tests of a class.
//! - `test` and `test_end` around a test. When PHPUnit runs a test in a process of its own, `child`
//!   comes first, then what that process reaches, and only then these two.
//! - `problem` for a failure that is not of a test, such as in `setUpBeforeClass`.

use serde::Deserialize;
use std::collections::BTreeSet;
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
    },
    Lost,
    Ready {
        fails_on: Vec<String>,
    },
    Started,
    Aborted,
    Outside {
        files: Vec<PathBuf>,
    },
    Finished {
        code: i32,
    },
    Class,
    ClassEnd,
    Child,
    Test {
        id: String,
        method: Option<String>,
        file: PathBuf,
    },
    TestEnd {
        passed: bool,
        skipped: bool,
        issues: Vec<String>,
        message: String,
        millis: u64,
    },
    Problem {
        place: String,
        message: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestResult {
    /// As PHPUnit names it: `App\PriceTest::testTotal`, with `#` and the name of the data set
    /// behind it when there is one. The path for a test in a `.phpt` file.
    pub id: String,
    /// The id without a data set, which is what `Job::methods` takes. `None` for a `.phpt` file.
    pub method: Option<String>,
    /// The file of its class, in the original project.
    pub file: PathBuf,
    /// Whether PHPUnit with the settings of the project would accept a run with only this test. So
    /// a risky test or one with a warning has passed, unless the settings say something else.
    pub passed: bool,
    /// It was skipped or marked as incomplete. That is a pass too, unless the settings say
    /// something else.
    pub skipped: bool,
    /// What PHPUnit found besides failures, whether that counts or not: `risky`, `warning`,
    /// `notice`, `deprecation`, `skipped`, `incomplete`, `phpunit_warning` and so on.
    pub issues: Vec<String>,
    /// Why it has not passed, empty when it has.
    pub message: String,
    pub millis: u64,
    /// The mutants it reached, also through the fixture of its class and in processes that it
    /// started, in id order.
    pub reached: Vec<u32>,
}

/// A failure that is not of one test.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    /// The class, or the test that could not be made, or `PHPUnit`.
    pub place: String,
    pub message: String,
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
    /// The tests are over, and PHPUnit only has to tell about them.
    pub done: bool,
    pub code: Option<i32>,
    pub fails_on: Vec<String>,
    pub tests: Vec<TestResult>,
    pub unfinished: Option<Unfinished>,
    pub problems: Vec<Problem>,
    pub loading: BTreeSet<u32>,
    pub tokens: BTreeSet<String>,
    pub outside: Vec<PathBuf>,
    pub lost_process: bool,
    pub lost: BTreeSet<u32>,
}

/// The tests of one class.
struct Class {
    /// Where they begin in `Events::tests`.
    from: usize,
    /// What was reached while none of them ran, as by `setUpBeforeClass`.
    shared: BTreeSet<u32>,
}

/// A test that has not ended.
struct Running {
    test: TestResult,
    reached: BTreeSet<u32>,
}

#[derive(Default)]
struct Reader {
    events: Events,
    class: Option<Class>,
    running: Option<Running>,
    /// What the process for the next test has reached.
    child: Option<BTreeSet<u32>>,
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
            Event::Reached { id, lost, loading } => {
                if lost {
                    events.lost.insert(id);
                }
                if loading {
                    events.loading.insert(id);
                }
                self.place().insert(id);
            }
            Event::Lost => events.lost_process = true,
            Event::Ready { fails_on } => {
                events.ready = true;
                events.fails_on = fails_on;
            }
            Event::Started => events.started = true,
            Event::Aborted => events.aborted = true,
            Event::Outside { files } => {
                events.done = true;
                events.outside = files;
            }
            Event::Finished { code } => events.code = Some(code),
            Event::Class => {
                self.end_class();
                self.class = Some(Class {
                    from: self.events.tests.len(),
                    shared: BTreeSet::new(),
                });
            }
            Event::ClassEnd => self.end_class(),
            Event::Child => self.child = Some(BTreeSet::new()),
            Event::Test { id, method, file } => self.start(id, method, file),
            Event::TestEnd {
                passed,
                skipped,
                issues,
                message,
                millis,
            } => {
                let Some(Running { mut test, reached }) = self.running.take() else {
                    return;
                };
                test.passed &= passed;
                test.skipped = skipped;
                test.issues = issues;
                if test.message.is_empty() {
                    test.message = message;
                }
                test.millis += millis;
                test.reached = reached.into_iter().collect();
                self.events.tests.push(test);
            }
            Event::Problem { place, message } => events.problems.push(Problem { place, message }),
        }
    }

    /// Where a mutant belongs that is reached now.
    fn place(&mut self) -> &mut BTreeSet<u32> {
        if let Some(running) = &mut self.running {
            &mut running.reached
        } else if let Some(child) = &mut self.child {
            child
        } else if let Some(class) = &mut self.class {
            &mut class.shared
        } else {
            &mut self.events.loading
        }
    }

    fn start(&mut self, id: String, method: Option<String>, file: PathBuf) {
        let mut reached = self.child.take().unwrap_or_default();
        // PHPUnit 13 can run a test that fails once more.
        let from = self.class.as_ref().map_or(0, |class| class.from);
        let tests = &mut self.events.tests;
        let again = tests.len() > from && tests.last().is_some_and(|last| last.id == id);
        let test = match tests.pop_if(|_| again) {
            Some(before) => {
                reached.extend(&before.reached);
                before
            }
            None => TestResult {
                id,
                method,
                file,
                passed: true,
                skipped: false,
                issues: Vec::new(),
                message: String::new(),
                millis: 0,
                reached: Vec::new(),
            },
        };
        self.running = Some(Running { test, reached });
    }

    /// Every test of a class can depend on what its fixture did.
    fn end_class(&mut self) {
        let child = self.child.take().unwrap_or_default();
        let Some(mut class) = self.class.take() else {
            self.events.loading.extend(child);
            return;
        };
        class.shared.extend(child);
        let tests = &mut self.events.tests[class.from..];
        if tests.is_empty() {
            self.events.loading.extend(class.shared);
            return;
        }
        if class.shared.is_empty() {
            return;
        }
        for test in tests {
            let mut all = class.shared.clone();
            all.extend(&test.reached);
            test.reached = all.into_iter().collect();
        }
    }

    fn end(mut self) -> Events {
        if self.events.started && !self.events.done {
            let shared = self.class.as_ref().map(|class| class.shared.clone());
            let mut reached = shared.unwrap_or_default();
            reached.extend(self.child.iter().flatten());
            let mut id = None;
            if let Some(running) = self.running.take() {
                reached.extend(running.reached);
                id = Some(running.test.id);
            }
            self.events.unfinished = Some(Unfinished {
                id,
                reached: reached.into_iter().collect(),
            });
        }
        self.end_class();
        self.events
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST: &str = r#"{"event":"test","id":"A::b","method":"A::b","file":"/a.php"}"#;
    const PASSED: &str =
        r#"{"event":"test_end","passed":true,"skipped":false,"issues":[],"message":"","millis":2}"#;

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
            r#"{"event":"class_end"}"#,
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
    fn a_class_without_tests_keeps_what_its_fixture_reached() {
        let class = r#"{"event":"class","name":"A"}"#;
        let started = r#"{"event":"started"}"#;
        let events = read(&[started, class, &reached(3), class, TEST, PASSED]);
        assert_eq!(events.loading, BTreeSet::from([3]));
        assert!(events.tests[0].reached.is_empty());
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
