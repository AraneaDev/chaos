use super::*;
use crate::typescript::session::{Failure as Problem, FileId};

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
        skip: None,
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

/// Such a file could use the audited one, so with the own config nothing is known of the mutants.
#[test]
fn a_file_that_fails_before_it_loads_anything_has_to_run() {
    let mut own = run(&[], false);
    own.failed_files.push(("a".into(), "Error: no".into()));
    let gone = "a does not run there";
    let other = run(&[test("", "c", "y", PASSED, &[])], false);
    assert_eq!(difference(&own, &[other]).unwrap(), gone);
    let there = run(&[test("", "a", "x", PASSED, &[2])], false);
    assert_eq!(difference(&own, &[there]), None);
    let mut fails = FirstRun::default();
    fails.ran.push(FileId {
        project: String::new(),
        file: "a".into(),
    });
    assert_eq!(difference(&own, &[fails]), None);
    // vitest 5 knows more often that a file uses the audited one, and then it is an error.
    let mut broken = FirstRun::default();
    broken.errors.push(Problem {
        name: "Error".into(),
        message: "no".into(),
        file: Some("a".into()),
    });
    let other = run(&[test("", "c", "y", PASSED, &[])], false);
    assert_eq!(difference(&broken, &[other]).unwrap(), gone);
    // With another file that uses the audited one it is not used here either.
    let b = [test("", "b", "x", PASSED, &[2])];
    let mut own = run(&b, false);
    own.failed_files.push(("a".into(), "Error: no".into()));
    assert_eq!(difference(&own, &[run(&b, false)]), None);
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

#[test]
fn what_fails_with_the_own_config_too_is_not_lost() {
    let failed = State::Failed;
    let one = |file, name, state, reached: &[u32]| test("", file, name, state, reached);
    let a = || one("a", "x 1", PASSED, &[2]);
    // One test of `a`, and all of `b`, with code that only they reach.
    let own = run(
        &[
            a(),
            one("a", "x 2", failed, &[3]),
            one("b", "y", failed, &[4]),
        ],
        false,
    );
    let says = |there: &[TestResult]| difference(&own, &[run(there, false)]);
    let red = || one("a", "x 2", failed, &[]);
    assert_eq!(says(&[a(), red(), one("b", "y", failed, &[])]), None);
    assert_eq!(says(&[a(), red()]), None, "b does not run");
    // The other one of the two passes there, and it does not stand for the first.
    let swapped = [one("a", "x 1", failed, &[2]), one("a", "x 2", PASSED, &[2])];
    let fails = "without any change to the code this fails there: a > x 1";
    assert_eq!(says(&swapped).unwrap(), fails);
    // What a test reaches that fails there is of no use.
    let there = [one("a", "x 1", PASSED, &[]), one("a", "x 2", failed, &[2])];
    let why = says(&there).unwrap();
    assert!(why.contains("a does not reach"), "{why}");
}

#[test]
fn an_error_outside_of_a_test_counts_only_when_it_is_new() {
    let error = |file: Option<&str>| Problem {
        name: "Error".into(),
        message: "late".into(),
        file: file.map(Into::into),
    };
    let clean = || run(&[test("", "a", "x", PASSED, &[2])], false);
    let in_file = || FirstRun {
        errors: vec![error(Some("a"))],
        ..clean()
    };
    let loose = || FirstRun {
        unhandled: vec![error(None)],
        ..clean()
    };
    for broken in [&in_file as &dyn Fn() -> FirstRun, &loose] {
        assert!(difference(&clean(), &[broken()]).is_some());
        assert_eq!(difference(&broken(), &[broken()]), None);
    }
}
