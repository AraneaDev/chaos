use super::*;

/// As `super::verdict`, for output that was read to its end.
fn verdict(code: Option<i32>, tests: Tests, output: &str) -> End {
    super::verdict(code, tests, &text(output, true))
}

fn text(text: &str, is_whole: bool) -> Text {
    Text {
        text: text.to_string(),
        is_whole,
    }
}

const PASSED: &str = "\nrunning 1 test\ntest a::t ... ok\n\nsuccesses:\n\nsuccesses:\n    a::t\n\n\
    test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 5 filtered out; finished in 0.00s\n\n";
const FAILED: &str = "\nrunning 2 tests\ntest a::t ... FAILED\ntest a::t2 ... ok\n\nsuccesses:\n\n\
    successes:\n    a::t2\n\nfailures:\n\n---- a::t stdout ----\n\nthread 'a::t' panicked at a.rs:2:19:\n\
    x\n    y\n\n\nfailures:\n    a::t\n\n\
    test result: FAILED. 1 passed; 1 failed; 0 ignored; 0 measured; 4 filtered out; finished in 0.00s\n\n";

fn passed(tests: usize) -> End {
    End::Passed { tests }
}

fn ended(code: i32) -> End {
    End::Ended { code: Some(code) }
}

fn failed(names: &[&str]) -> End {
    End::Failed {
        names: names.iter().map(ToString::to_string).collect(),
    }
}

#[test]
fn a_pass_needs_the_line_the_name_and_the_code() {
    let one = |code, output: &str| verdict(Some(code), Tests::One("a::t"), output);
    assert_eq!(one(0, PASSED), passed(1));
    assert_eq!(one(1, PASSED), ended(1));
    assert_eq!(
        verdict(None, Tests::One("a::t"), PASSED),
        End::Ended { code: None }
    );
    // The harness was at its end, and what it wrote there is not whole.
    let unclear = [
        PASSED.replace("    a::t\n", ""),
        PASSED.replace("    a::t\n\n", "    a::t\n"),
        PASSED.replace("successes:\n    ", "failures:\n    "),
        PASSED.replace("    a::t\n", "    a::t2\n"),
        PASSED.split("; 5 filtered").next().unwrap().to_string(),
        PASSED.split("test result").next().unwrap().to_string(),
        // Lines of others, at each place where the harness writes in parts.
        PASSED.replace("    a::t\n", "x\n    a::t\n"),
        PASSED.replace("    a::t\n", "    a::t\nx\n"),
        PASSED.replace("\ntest result", "\nx\ntest result"),
        PASSED.replace("\ntest result", "\nxtest result"),
        PASSED.replace("result: ok", "result: x\nok"),
        PASSED.replace("ok. 1", "okx\n. 1"),
        PASSED.replace("ok. 1", "ok. 1x\n"),
    ];
    for output in &unclear {
        assert_eq!(one(0, output), End::Unclear, "{output}");
        assert_eq!(one(3, output), ended(3), "{output}");
    }
    // It never came to its end.
    let early = PASSED.split("\nsuccesses").next().unwrap();
    for output in ["", early, &early.replace("ok", "x\n"), "successes: all\n"] {
        assert_eq!(one(0, output), ended(0), "{output}");
    }
    // The rest is not kept, so nobody knows.
    assert_eq!(one(0, &"x\n".repeat(KEPT)), End::Unclear);
}

/// Something that a test has left behind had stdout open, and reading it was given up.
#[test]
fn output_that_was_not_read_to_its_end_proves_no_early_exit() {
    let one =
        |code, output: &str| super::verdict(Some(code), Tests::One("a::t"), &text(output, false));
    assert_eq!(one(0, "\nrunning 1 test\n"), End::Unclear);
    assert_eq!(one(0, PASSED), passed(1));
    assert_eq!(one(101, "\nrunning 1 test\n"), ended(101));
}

#[test]
fn what_others_print_after_it_does_not_matter() {
    let output = format!("{PASSED}==12== ERROR SUMMARY: 0 errors\n");
    assert_eq!(verdict(Some(0), Tests::One("a::t"), &output), passed(1));
}

#[test]
fn all_that_were_asked_for_have_to_pass() {
    let names = ["a::t", "a::t2"].map(String::from);
    let two = Tests::Several(&names);
    let output = PASSED.replace("    a::t\n", "    a::t\n    a::t2\n");
    assert_eq!(
        verdict(Some(0), two, &output.replace("1 passed", "2 passed")),
        passed(2)
    );
    assert_eq!(verdict(Some(0), two, PASSED), End::NoSuchTest);
    let output = PASSED.replace("0 ignored", "1 ignored");
    assert_eq!(verdict(Some(0), two, &output), End::Ignored);
    assert_eq!(verdict(Some(0), Tests::Whole, &output), passed(1));
    let twice = ["a::t", "a::t"].map(String::from);
    assert_eq!(verdict(Some(0), Tests::Several(&twice), PASSED), passed(1));
}

#[test]
fn failures_are_those_of_this_program() {
    let names = ["a::t", "a::t2"].map(String::from);
    assert_eq!(
        verdict(Some(101), Tests::Several(&names), FAILED),
        failed(&["a::t"])
    );
    assert_eq!(verdict(Some(101), Tests::Whole, FAILED), failed(&["a::t"]));
    assert_eq!(verdict(Some(1), Tests::One("b"), FAILED), ended(1));
    assert_eq!(verdict(Some(0), Tests::One("a::t"), FAILED), End::Unclear);
}

#[test]
fn no_test_is_no_pass() {
    let output = "\nrunning 0 tests\n\ntest result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; \
        6 filtered out; finished in 0.00s\n\n";
    assert_eq!(verdict(Some(0), Tests::One("b"), output), End::NoSuchTest);
    assert_eq!(verdict(Some(0), Tests::Whole, output), End::NoSuchTest);
    // The test started a program that has none, and then ended this one.
    let output = format!("\nrunning 1 test\ntest b ... {output}");
    assert_eq!(verdict(Some(0), Tests::One("b"), &output), ended(0));
    let output = output
        .replace("0 ignored", "1 ignored")
        .replace("0 tests", "1 test\ntest c ... ignored");
    assert_eq!(verdict(Some(0), Tests::One("b"), &output), ended(0));
}

/// Only the end of a long output is kept, which can begin anywhere in a line.
#[test]
fn a_list_of_names_without_a_beginning() {
    let names: String = (0..90_000).map(|n| format!("    a::t{n}\n")).collect();
    let line = "\ntest result: ok. 90000 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; \
        finished in 0.00s\n";
    let output = format!("{names}{line}");
    for cut in 0..12 {
        let end = &output[output.len() - KEPT - cut..];
        assert_eq!(verdict(Some(0), Tests::Whole, end), passed(90_000), "{cut}");
    }
    // This is all that there was, so the harness did not write it.
    let short = &output[output.len() - 1000..];
    assert_eq!(verdict(Some(0), Tests::Whole, short), ended(0));

    let output = output.replace("ok. 90000 passed; 0", "FAILED. 0 passed; 90000");
    let end = &output[output.len() - KEPT - 5..];
    let End::Failed { names } = verdict(Some(101), Tests::Whole, end) else {
        panic!("no failure");
    };
    assert!(
        names.iter().all(|name| name.len() == "a::t10000".len()),
        "{:?}",
        &names[..2]
    );
    assert_eq!(names.last().unwrap(), "a::t89999");
}

#[test]
fn the_limit_leaves_room() {
    assert_eq!(memory_for(0, 0, None), 512 * MB);
    assert_eq!(memory_for(100 * MB, 100 * MB, None), 512 * MB);
    assert_eq!(memory_for(300 * MB, 200 * MB, None), 1200 * MB);
    // It has set aside 2 GB and uses little of it.
    assert_eq!(memory_for(8 * MB, 2008 * MB, None), 2512 * MB);
    assert_eq!(memory_for(300 * MB, 0, Some(1000)), 1000 * MB);
    assert_eq!(memory_for(0, 0, Some(200)), 200 * MB);
    assert_eq!(memory_for(u64::MAX, u64::MAX, Some(u64::MAX)), u64::MAX);
}

#[test]
fn a_file_with_what_was_reached_has_no_holes() {
    use std::os::unix::fs::MetadataExt;
    let folder = tempfile::tempdir().unwrap();
    let path = make_lost_file(folder.path(), 100_000).unwrap();
    std::fs::File::open(&path).unwrap().sync_all().unwrap();
    let file = std::fs::metadata(&path).unwrap();
    assert_eq!(file.len(), 100_001);
    assert!(
        file.blocks() * 512 >= file.len(),
        "{} blocks",
        file.blocks()
    );
}

#[tokio::test]
async fn a_folder_that_was_not_prepared_is_told() {
    let folder = tempfile::tempdir().unwrap();
    let program = Program {
        target: "a".to_string(),
        kind: crate::rust::cargo::TargetKind::Lib,
        file: PathBuf::from("/bin/true"),
        folder: folder.path().to_path_buf(),
        env: Vec::new(),
        runner: Vec::new(),
        harness: true,
        must_panic: false,
    };
    let session = Session::new(folder.path(), 7, 0);
    let error = session.list(&program).await.unwrap_err().to_string();
    assert!(error.starts_with("Cannot use the folder"), "{error}");
}

#[test]
fn a_list_is_whole_or_an_error() {
    assert_eq!(
        names("a::t: test\nb: benchmark\n\n1 test, 1 benchmark\n").unwrap(),
        ["a::t", "b"]
    );
    assert_eq!(names("0 tests, 0 benchmarks\n").unwrap(), [""; 0]);
    let broken = [
        "",
        "a::t: test\n",
        "a::t: test\n\n2 tests, 0 benchmarks\n",
        "a::t: test\nb: test\n\n1 test, 0 benchmarks\n",
        "x\na::t: test\n\n1 test, 0 benchmarks\n",
        "x a::t: test\n\n1 test, 0 benchmarks\n",
        "a::t: test\n\n1 test, 0 benchmarks\nx\n",
    ];
    for output in broken {
        assert!(names(output).is_err(), "{output}");
    }
}

#[test]
fn the_reason_of_an_ignored_test_is_read() {
    let output = "running 3 tests\ntest a::t ... ignored, needs a, b\ntest a::u - should panic ... \
                  ignored\ntest a::v ... ok\n";
    let ignored: Vec<_> = ignored_in(output).collect();
    assert_eq!(ignored, [("a::t", "needs a, b"), ("a::u", "")]);
}

#[test]
fn a_peak_above_the_limit_counts_also_when_nobody_saw_it() {
    let end = |end: End, own| within_limit(end, Some(500 * MB), own, End::Ended { code: None });
    let passed = || End::Passed { tests: 1 };
    assert_eq!(end(passed(), Some(500 * MB)), passed());
    assert_eq!(end(passed(), Some(501 * MB)), End::Ended { code: None });
    assert_eq!(end(passed(), None), End::Unclear);
    assert_eq!(end(End::TimedOut, None), End::TimedOut);
    let without = within_limit(passed(), None, None, End::Ended { code: None });
    assert_eq!(without, passed());
}

#[tokio::test]
async fn a_process_that_has_ended_stays_until_it_is_asked_for() {
    let folder = tempfile::tempdir().unwrap();
    let mut command = Command::new("sh");
    command.args(["-c", "sleep 0.1; exit 3"]);
    let mut process = Started::start_apart(command, folder.path(), KEPT).unwrap();
    for _ in 0..2 {
        process.leave_until_ended().await.unwrap();
        assert!(Process::with_id(process.id()).is_some());
    }
    assert_eq!(process.wait().await.unwrap().code(), Some(3));
    assert!(process.leave_until_ended().await.is_err());
    assert_eq!(process.end().await, []);
}
