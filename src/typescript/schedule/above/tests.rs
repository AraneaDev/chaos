use super::*;
use crate::typescript::session::{Failure as Problem, FileId, TestResult};

fn test(project: &str, file: &str, name: &str, state: State, reached: &[u32]) -> TestResult {
    TestResult {
        id: TestId {
            project: project.into(),
            file: file.into(),
            names: vec![name.into()],
            nth: 0,
            task: "1_0".into(),
        },
        state,
        millis: 1,
        message: String::new(),
        reached: reached.to_vec(),
    }
}

/// A run with the files of these tests, where each file also reaches 1 while it loads.
fn run(tests: &[TestResult], shared: bool) -> FirstRun {
    let mut run = FirstRun::default();
    for test in tests {
        let TestId { project, file, .. } = test.id.clone();
        if !run.ran.iter().any(|id| id.file == file) {
            run.files.push(TestFile {
                project: project.clone(),
                file: file.clone(),
                shared,
                loading: vec![1],
                tokens: vec!["tok".into()],
                others: vec![],
            });
            run.ran.push(FileId { project, file });
        }
        run.tests.push(test.clone());
    }
    run
}

const PASSED: State = State::Passed;

#[test]
fn nothing_is_lost_when_the_tests_do_the_same() {
    let own = run(
        &[
            test("", "a", "at 10:20", PASSED, &[2]),
            test("", "a", "old", State::Skipped, &[]),
            test("", "b", "x", PASSED, &[3]),
        ],
        false,
    );
    // In a project with a name, with a time in a name, more code and another package's test.
    let mut there = run(
        &[
            test("core", "a", "at 11:45", PASSED, &[2, 4]),
            test("core", "b", "x", PASSED, &[3]),
            test("app", "c", "y", State::Failed, &[]),
        ],
        false,
    );
    assert_eq!(difference(&own, std::slice::from_ref(&there)), None);
    assert_eq!(difference(&FirstRun::default(), &[]), None);
    // An error that nothing caught fails the whole run.
    there.unhandled.push(Problem {
        name: "Error".into(),
        message: "late".into(),
        file: None,
    });
    let why = difference(&own, &[there]).unwrap();
    assert!(why.ends_with("fails there: Error: late"), "{why}");
}

#[test]
fn each_way_to_lose_a_test_is_named() {
    let own = [
        test("", "a", "x", PASSED, &[2]),
        test("", "b", "x", PASSED, &[3]),
    ];
    let says = |there: &[TestResult]| difference(&run(&own, false), &[run(there, false)]);
    let a = || own[0].clone();
    assert_eq!(says(&own), None);
    assert_eq!(says(&[a()]).unwrap(), "b does not run there");
    assert_eq!(says(&[]).unwrap(), "a, b do not run there");
    let b = |state, reached: &[u32]| test("", "b", "x", state, reached);
    let fails = "without any change to the code this fails there: b > x";
    assert_eq!(says(&[a(), b(State::Failed, &[3])]).unwrap(), fails);
    assert_eq!(says(&[a(), b(State::Unfinished, &[])]).unwrap(), fails);
    let skipped = "this runs with the config of the package and not there: b > x";
    assert_eq!(says(&[a(), b(State::Skipped, &[])]).unwrap(), skipped);
    assert_eq!(
        says(&[a(), b(PASSED, &[2])]).unwrap(),
        "b does not reach all of the same code there"
    );
}

/// A package can run its files twice, such as once for each environment.
#[test]
fn a_test_in_two_projects_has_to_run_twice() {
    let one = |project| test(project, "a", "x", PASSED, &[2]);
    let own = run(&[one("node"), one("dom")], false);
    assert!(difference(&own, &[run(&[one("all")], false)]).is_some());
    assert_eq!(difference(&own, &[run(&[one("1"), one("2")], false)]), None);
}

#[test]
fn files_that_share_a_process_reach_code_for_each_other() {
    let files =
        |a: &[u32], b: &[u32]| [test("", "a", "x", PASSED, a), test("", "b", "x", PASSED, b)];
    let own = run(&files(&[2, 3], &[]), true);
    assert_eq!(difference(&own, &[run(&files(&[], &[2, 3]), true)]), None);
    assert!(difference(&own, &[run(&files(&[], &[2]), true)]).is_some());
}
