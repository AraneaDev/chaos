//! Runs the real `chaos` binary against small projects with real pytest.

mod common;

use common::project::{PRICE, PRICE_TESTS, PRICE_TS, PRICE_TS_TESTS, Project};
use std::fs;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Runs chaos. An audit tests everything again, so that no test reuses a result unless that is
/// what it tests: those use `run_reusing`.
fn run(project: &Project, args: &[&str]) -> (i32, String, String) {
    match args {
        ["audit", rest @ ..] if !rest.contains(&"--list") => {
            run_reusing(project, &[&["audit", "--fresh"], rest].concat())
        }
        ["triage", rest @ ..] => run_reusing(project, &[&["triage", "--fresh"], rest].concat()),
        _ => run_reusing(project, args),
    }
}

fn run_reusing(project: &Project, args: &[&str]) -> (i32, String, String) {
    let output = project.chaos(args).output().unwrap();
    (
        output.status.code().unwrap_or(-1),
        String::from_utf8(output.stdout).unwrap(),
        String::from_utf8(output.stderr).unwrap(),
    )
}

#[test]
fn audit_prints_survivors_and_exits_0() {
    let project = Project::priced();
    let (code, out, err) = run(&project, &["audit", "price.py"]);
    assert_eq!(code, 0, "{err}");
    assert!(out.starts_with("price.py   score "), "{out}");
    assert!(out.contains("Survived, worst first ("), "{out}");
    // The tests never use 100 itself.
    assert!(out.contains("amount > 100  ->  amount >= 100"), "{out}");
    assert!(
        out.contains("No test notices what happens exactly on this limit."),
        "{out}"
    );
    assert!(out.contains("String mutations are off."), "{out}");
    assert_eq!(project.sandboxes(), 0);
}

#[test]
fn failing_tests_exit_1_and_name_them() {
    let project = Project::priced();
    project.write(
        "tests/test_price.py",
        "from price import total\n\n\ndef test_broken():\n    assert total(1, 1) == 3\n",
    );
    let (code, out, err) = run(&project, &["audit", "price.py"]);
    assert_eq!(code, 1, "{out}");
    assert!(err.contains("test_broken"), "{err}");
    assert!(out.is_empty(), "{out}");
    assert_eq!(project.sandboxes(), 0);
}

/// The id of the run that the first line ends in.
fn run_of(text: &str) -> &str {
    let first = text.lines().next().unwrap();
    first.rsplit_once("   run ").expect(first).1
}

fn saved_run(project: &Project, id: &str) -> serde_json::Value {
    let file = project.base().join(format!(".cache/chaos/runs/{id}.json"));
    serde_json::from_str(&fs::read_to_string(file).unwrap()).unwrap()
}

#[test]
fn the_text_names_the_run_and_the_number_of_each_change() {
    let project = Project::priced();
    let (code, out, err) = run(&project, &["audit", "price.py"]);
    assert_eq!(code, 0, "{err}");
    let id = run_of(&out);
    assert_eq!(id.len(), 6, "{out}");
    assert!(
        out.ends_with(&format!("\n\nAfter adding tests: verify {id}\n")),
        "{out}"
    );
    // The number in the text is that of the same change in the run.
    let saved = saved_run(&project, id);
    let mut seen = 0;
    for line in out.lines().filter(|line| line.contains("  ->  ")) {
        let (change, number) = line.rsplit_once("   #").expect(line);
        let number: u64 = number.parse().unwrap();
        let mutants = saved["mutants"].as_array().unwrap();
        let mutant = (mutants.iter().find(|m| m["number"] == number)).unwrap();
        assert!(mutant["result"]["survived"].is_object(), "{mutant}");
        let replacement = mutant["key"]["replacement"].as_str().unwrap();
        let (change, replacement) = (change.replace(' ', ""), replacement.replace(' ', ""));
        assert!(
            change.ends_with(&format!("->{replacement}")),
            "{line}: {mutant}"
        );
        seen += 1;
    }
    assert!(seen > 1, "{out}");
}

#[test]
fn the_saved_run_says_what_the_report_says() {
    let python = Project::priced();
    python.write("lonely.py", "def twice(a):\n    return a * 2\n");
    let typescript = Project::priced_typescript();
    for (project, args, complete) in [
        (&python, &["audit", "price.py", "--json"][..], true),
        (
            &python,
            &["audit", "price.py", "--json", "--lines", "6"],
            false,
        ),
        (&python, &["audit", "lonely.py", "--json"], true),
        (&typescript, &["audit", "price.ts", "--json"], true),
    ] {
        let (code, json, err) = run(project, args);
        assert_eq!(code, 0, "{err}");
        let json: serde_json::Value = serde_json::from_str(&json).unwrap();
        let saved = saved_run(project, json["run"].as_str().unwrap());
        assert_eq!(saved["id"], json["run"]);
        assert_eq!(saved["root"], project.repo.display().to_string());
        let file = project.repo.join(args[1]).display().to_string();
        assert_eq!(saved["file"], file);
        assert_eq!(saved["complete"], complete, "{args:?}");
        assert_eq!(saved["partial"], json["partial"]);
        assert_eq!(saved["strings"], json["strings"]);
        let mutants = saved["mutants"].as_array().unwrap();
        let numbers_of = |kind: &str| -> Vec<u64> {
            let of_kind = mutants
                .iter()
                .filter(|m| m["result"] == kind || m["result"].get(kind).is_some());
            of_kind.map(|m| m["number"].as_u64().unwrap()).collect()
        };
        for (kind, count) in [
            ("killed", "killed"),
            ("timed_out", "timed_out"),
            ("survived", "survived"),
            ("not_reached", "not_reached"),
        ] {
            let listed = numbers_of(kind).len();
            assert_eq!(json[count], listed, "{kind} of {args:?}");
        }
        assert_eq!(json["mutants"], mutants.len(), "nothing is skipped here");
        // The same numbers for the same changes.
        let survivors = json["survivors"].as_array().unwrap();
        let mut shown: Vec<u64> = Vec::new();
        for survivor in survivors {
            let numbers = survivor["numbers"].as_array().unwrap();
            assert_eq!(
                numbers.len(),
                survivor["replacements"].as_array().unwrap().len()
            );
            shown.extend(numbers.iter().map(|n| n.as_u64().unwrap()));
        }
        shown.sort_unstable();
        assert_eq!(shown, numbers_of("survived"));
        let unreached = json["not_reached_mutants"].as_array().unwrap();
        let mut unreached: Vec<u64> = (unreached.iter())
            .map(|m| m["number"].as_u64().unwrap())
            .collect();
        unreached.sort_unstable();
        assert_eq!(unreached, numbers_of("not_reached"));
        if args[1] == "price.ts" {
            assert!(!shown.is_empty() && !unreached.is_empty(), "{json}");
        }
    }
}

#[test]
fn a_list_and_a_failed_audit_save_no_run() {
    let project = Project::priced();
    let (code, _, err) = run(&project, &["audit", "price.py", "--list"]);
    assert_eq!(code, 0, "{err}");
    project.write("empty.py", "");
    let (code, out, err) = run(&project, &["audit", "empty.py"]);
    assert_eq!(code, 0, "{err}");
    assert!(!out.contains("   run "), "{out}");
    project.write("tests/test_price.py", "def test_x():\n    assert False\n");
    let (code, _, _) = run(&project, &["audit", "price.py"]);
    assert_eq!(code, 1);
    assert!(!project.base().join(".cache/chaos/runs").exists());
}

#[test]
fn a_cache_folder_that_cannot_be_written_leaves_a_note() {
    let project = Project::priced();
    // Only the runs: without a place for its copy an audit cannot run at all.
    let chaos = project.base().join(".cache/chaos");
    fs::create_dir(&chaos).unwrap();
    fs::write(chaos.join("runs"), "").unwrap();
    let (code, json, err) = run(&project, &["audit", "price.py", "--json"]);
    assert_eq!(code, 0, "{err}");
    let json: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert!(json["run"].is_null(), "{json}");
    assert!(json["survived"].as_u64().unwrap() > 0);
    let note = json["notes"][0].as_str().unwrap();
    assert!(note.contains("not saved as a run"), "{note}");
    assert!(note.contains("chaos/runs is not a folder"), "{note}");

    let (_, out, _) = run(&project, &["audit", "price.py"]);
    assert!(out.contains(note), "{out}");
    assert!(!out.contains("   run ") && !out.contains("verify"), "{out}");
    assert!(!out.contains("   #"), "a number is one of a run: {out}");
}

/// `41 caught, 2 timed out, 10 survived, 2 not reached by any test`
fn counts_of(text: &str) -> Vec<u64> {
    let line = text.lines().nth(1).unwrap();
    line.split(',')
        .map(|part| part.trim().split(' ').next().unwrap().parse().unwrap())
        .collect()
}

#[test]
fn json_lists_the_mutants_that_no_test_reaches() {
    let project = Project::priced();
    // No test imports this file, so every mutant in it is not reached.
    project.write("lonely.py", "def twice(a):\n    return a * 2\n");
    let (code, json, err) = run(&project, &["audit", "lonely.py", "--json"]);
    assert_eq!(code, 0, "{err}");
    let json: serde_json::Value = serde_json::from_str(&json).unwrap();
    let listed = json["not_reached_mutants"].as_array().unwrap();
    assert!(!listed.is_empty(), "{json}");
    assert_eq!(listed.len() as u64, json["not_reached"].as_u64().unwrap());
    assert_eq!(listed[0]["line"], 2);
    assert!(listed[0]["original"].is_string() && listed[0]["replacement"].is_string());
}

#[test]
fn json_has_the_same_numbers() {
    let project = Project::priced();
    let (_, text, err) = run(&project, &["audit", "price.py", "--max-survivors", "1"]);
    let (code, json, err_json) = run(
        &project,
        &["audit", "price.py", "--max-survivors", "1", "--json"],
    );
    assert_eq!(code, 0, "{err} {err_json}");
    let json: serde_json::Value = serde_json::from_str(&json).unwrap();
    let number = |key: &str| json[key].as_u64().unwrap();
    assert_eq!(
        counts_of(&text),
        [
            number("killed"),
            number("timed_out"),
            number("survived"),
            number("not_reached")
        ]
    );
    assert!(
        text.contains(&format!("   score {}   ", number("score"))),
        "{text}"
    );
    assert!(
        text.contains(&format!("   {} mutants   ", number("mutants"))),
        "{text}"
    );
    // Only one entry is shown, and the others are counted.
    let shown = json["survivors"].as_array().unwrap().len() as u64;
    assert_eq!(shown, 1);
    assert!(number("survivors_hidden") > 0);
    assert!(
        text.contains(&format!(
            "({shown} of {} places)",
            shown + number("survivors_hidden")
        )),
        "{text}"
    );
    assert_eq!(
        json["not_scored"]["total"].as_u64().unwrap() > 0,
        text.contains(" not scored: ")
    );
    // Every mutant is in exactly one count.
    assert_eq!(
        number("killed")
            + number("timed_out")
            + number("survived")
            + number("not_reached")
            + json["not_scored"]["total"].as_u64().unwrap(),
        number("mutants")
    );
}

#[test]
fn project_is_unchanged_afterwards() {
    let project = Project::priced();
    let before = project.fingerprint();
    let (code, _, err) = run(&project, &["audit", "price.py"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(project.fingerprint(), before);
    // A failing audit leaves it alone too.
    project.write("tests/test_price.py", "def test_x():\n    assert False\n");
    let before = project.fingerprint();
    let (code, _, _) = run(&project, &["audit", "price.py"]);
    assert_eq!(code, 1);
    assert_eq!(project.fingerprint(), before);
}

fn stop_with(signal: libc::c_int) {
    stop_in(&Project::priced(), &["audit", "price.py"], signal);
}

/// Runs `args` with tests that are slow enough to be stopped in the middle, and stops it.
fn stop_in(project: &Project, args: &[&str], signal: libc::c_int) {
    project.write(
        "tests/test_price.py",
        &format!("import time\n{PRICE_TESTS}\n\ndef test_slow():\n    time.sleep(20)\n"),
    );
    let mut command = Command::new(env!("CARGO_BIN_EXE_chaos"));
    command.args(args);
    project.env(&mut command);
    let mut child = command
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let began = Instant::now();
    while project.sandboxes() == 0 {
        assert!(
            began.elapsed() < Duration::from_secs(60),
            "no sandbox appeared"
        );
        assert!(
            child.try_wait().unwrap().is_none(),
            "ended before it was stopped"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    // Let pytest start, so there is something to stop.
    std::thread::sleep(Duration::from_millis(1500));
    assert!(
        child.try_wait().unwrap().is_none(),
        "ended before it was stopped"
    );
    // SAFETY: the pid is that of the child that was just started.
    unsafe { libc::kill(i32::try_from(child.id()).unwrap(), signal) };
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    let err = String::from_utf8(output.stderr).unwrap();
    assert!(err.contains("stopping, cleaning up"), "{err}");
    assert!(err.contains("cancelled"), "{err}");
    assert_eq!(project.sandboxes(), 0);
    assert_eq!(processes_in(&project.base()), [0_i32; 0], "processes left");
}

/// The processes whose working folder is below `base`: pytest and its tests run in the
/// copy, which lies there. Only Linux shows it in /proc; elsewhere none are found.
fn processes_in(base: &std::path::Path) -> Vec<i32> {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return vec![];
    };
    entries
        .flatten()
        .filter_map(|entry| entry.file_name().to_str()?.parse::<i32>().ok())
        .filter(|pid| {
            std::fs::read_link(format!("/proc/{pid}/cwd")).is_ok_and(|cwd| cwd.starts_with(base))
        })
        .collect()
}

#[test]
fn sighup_leaves_no_sandbox() {
    stop_with(libc::SIGHUP);
}

#[cfg(target_os = "linux")]
#[test]
fn the_waiting_pytest_ends_when_chaos_is_killed() {
    use std::os::unix::fs::PermissionsExt;
    let project = Project::priced();
    // The pytest plugin ends pytest itself once Chaos is gone, but only after it has
    // loaded. A start that hangs before that is what is left to the signal on Linux.
    let wrapper = project.base().join("slow-start");
    std::fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\ncase \"$*\" in *chaos_plugin*) sleep 30;; esac\nexec '{}' \"$@\"\n",
            common::python().display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
    project.write(
        "chaos.toml",
        &format!(
            "python = {:?}\ntime_limit = 300\n",
            wrapper.display().to_string()
        ),
    );
    let mut command = Command::new(env!("CARGO_BIN_EXE_chaos"));
    command.args(["audit", "price.py"]);
    project.env(&mut command);
    let mut child = command
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let chaos = i32::try_from(child.id()).unwrap();
    let parent_of = |pid: i32| -> Option<i32> {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        stat.rsplit_once(')')?
            .1
            .split_whitespace()
            .nth(1)?
            .parse()
            .ok()
    };
    // Its direct children with their work in the copy: the pytest that waits for jobs.
    let began = Instant::now();
    let waiting = loop {
        let found: Vec<i32> = processes_in(&project.base())
            .into_iter()
            .filter(|pid| parent_of(*pid) == Some(chaos))
            .filter(|pid| {
                std::fs::read(format!("/proc/{pid}/cmdline"))
                    .is_ok_and(|line| line.windows(14).any(|w| w == b"\0chaos_plugin\0"))
            })
            .collect();
        if !found.is_empty() {
            break found;
        }
        assert!(
            began.elapsed() < Duration::from_secs(60),
            "no pytest started"
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    // Past its start, so the request to end with Chaos is in place.
    std::thread::sleep(Duration::from_millis(500));
    // SAFETY: the pid is that of the child that was just started.
    unsafe { libc::kill(chaos, libc::SIGKILL) };
    child.wait().unwrap();
    let gone = |pid: &i32| !std::path::Path::new(&format!("/proc/{pid}")).exists();
    let began = Instant::now();
    while !waiting.iter().all(gone) && began.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(20));
    }
    let left: Vec<i32> = waiting.iter().copied().filter(|p| !gone(p)).collect();
    // Whatever is left belongs to this test's project: end it here.
    for pid in processes_in(&project.base()) {
        // SAFETY: a process of this test's own project.
        unsafe { libc::kill(pid, libc::SIGKILL) };
    }
    assert_eq!(left, [0_i32; 0], "the waiting pytest outlived Chaos");
}

#[test]
fn no_strings_wins_over_the_project_setting() {
    let project = Project::priced();
    project.write(
        "price.py",
        &format!("{}\n\nNAME = 'x'\n", common::project::PRICE),
    );
    project.write(
        "chaos.toml",
        &format!(
            "python = {:?}\ntime_limit = 300\nstrings = true\n",
            common::python().display().to_string()
        ),
    );
    let (code, on, err) = run(&project, &["audit", "price.py", "--json"]);
    assert_eq!(code, 0, "{err}");
    let (code, off, err) = run(&project, &["audit", "price.py", "--json", "--no-strings"]);
    assert_eq!(code, 0, "{err}");
    let strings =
        |text: &str| serde_json::from_str::<serde_json::Value>(text).unwrap()["strings"].clone();
    assert_eq!(strings(&on), true);
    assert_eq!(strings(&off), false);
}

#[test]
fn ctrl_c_leaves_no_sandbox() {
    stop_with(libc::SIGINT);
}

#[test]
fn sigterm_leaves_no_sandbox() {
    stop_with(libc::SIGTERM);
}

#[test]
fn empty_file_has_no_score() {
    let project = Project::priced();
    project.write("empty.py", "");
    let (code, out, err) = run(&project, &["audit", "empty.py"]);
    assert_eq!(code, 0, "{err}");
    assert!(out.starts_with("empty.py   no score   0 mutants"), "{out}");
    assert!(
        out.contains("No score: there was nothing to test."),
        "{out}"
    );
    assert!(!out.contains("score 0"), "{out}");
}

#[test]
fn constants_only_file_gets_a_score() {
    let project = Project::priced();
    project.write("limits.py", "LIMIT = 10\nNAMES = [1, 2]\n");
    project.write(
        "tests/test_limits.py",
        "import limits\n\n\ndef test_limits():\n    assert limits.LIMIT == 10\n    assert limits.NAMES == [1, 2]\n",
    );
    let (code, out, err) = run(&project, &["audit", "limits.py"]);
    assert_eq!(code, 0, "{err}");
    let header = out.lines().next().unwrap();
    assert!(header.starts_with("limits.py   score "), "{out}");
    assert!(!header.contains("no score"), "{out}");
    assert!(!header.contains(" 0 mutants"), "{out}");
}

#[test]
fn file_that_no_test_loads_scores_zero() {
    let project = Project::priced();
    project.write("lonely.py", "def f(a):\n    return a + 1\n");
    let (code, out, err) = run(&project, &["audit", "lonely.py"]);
    assert_eq!(code, 0, "{err}");
    assert!(out.starts_with("lonely.py   score 0   "), "{out}");
    assert!(out.contains("No test loads this file."), "{out}");
    assert!(!out.contains("Nothing was caught"), "{out}");
}

#[test]
fn test_file_is_refused() {
    let project = Project::priced();
    project.write("conftest.py", "");
    for file in ["tests/test_price.py", "conftest.py"] {
        let (code, out, err) = run(&project, &["audit", file]);
        assert_eq!(code, 1, "{out}");
        assert!(err.contains("is a test file"), "{err}");
        assert!(out.is_empty(), "{out}");
    }
    assert_eq!(project.sandboxes(), 0);
}

#[test]
fn lines_limit_the_mutants() {
    let project = Project::priced();
    let (_, all, _) = run(&project, &["audit", "price.py", "--json"]);
    let (code, part, err) = run(&project, &["audit", "price.py", "--lines", "1-2", "--json"]);
    assert_eq!(code, 0, "{err}");
    let count = |text: &str| {
        let json: serde_json::Value = serde_json::from_str(text).unwrap();
        json["mutants"].as_u64().unwrap()
    };
    assert!(count(&part) > 0 && count(&part) < count(&all));
    let json: serde_json::Value = serde_json::from_str(&part).unwrap();
    assert_eq!(json["lines"], serde_json::json!([{"from": 1, "to": 2}]));
    assert_eq!(json["diff_base"], serde_json::Value::Null);
}

/// The rows of a `--list` output, with the runs of spaces that align them as one.
fn listed(text: &str) -> Vec<String> {
    text.lines()
        .skip(1)
        .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect()
}

#[test]
fn list_prints_the_mutants_and_runs_no_test() {
    let project = Project::priced();
    // A suite that fails would stop an audit, so a list that works ran none of it.
    project.write(
        "tests/test_price.py",
        "def test_fails():\n    assert False\n",
    );
    let (code, out, err) = run(&project, &["audit", "price.py", "--list"]);
    assert_eq!(code, 0, "{err}");
    assert!(
        out.starts_with("price.py   32 mutants, no test run\n"),
        "{out}"
    );
    let others = |line: u32, a: &str, op: &str, b: &str| -> Vec<String> {
        [
            "+", "-", "*", "/", "//", "%", "**", ">>", "<<", "|", "&", "^",
        ]
        .iter()
        .filter(|other| **other != op)
        .map(|other| format!("line {line} arithmetic {a} {op} {b} -> {a} {other} {b}"))
        .collect()
    };
    let rows = |rows: &[&str]| -> Vec<String> { rows.iter().map(|r| r.to_string()).collect() };
    let expected = [
        rows(&["line 2 return a + b -> None"]),
        others(2, "a", "+", "b"),
        rows(&[
            "line 6 block if amount > 100: return amount - 10 ... -> return None",
            "line 6 condition amount > 100 -> False",
            "line 6 boundary amount > 100 -> amount >= 100",
            "line 6 boundary amount > 100 -> amount != 100",
            "line 6 number 100 -> 100 + 1",
            "line 7 return amount - 10 -> None",
        ]),
        others(7, "amount", "-", "10"),
        rows(&[
            "line 7 number 10 -> (10 + 1)",
            "line 7 number 10 -> (10 - 1)",
            "line 8 return amount -> None",
            "Left out 6 more changes, because another change on the same line covers them.",
        ]),
    ];
    assert_eq!(listed(&out), expected.concat());
    assert_eq!(project.sandboxes(), 0);
}

#[test]
fn list_follows_the_lines_and_the_project_settings() {
    let project = Project::priced();
    project.write(
        "chaos.toml",
        &format!(
            "python = {:?}\nmutations_off = [\"number\"]\n",
            common::python().display().to_string()
        ),
    );
    let (code, out, err) = run(&project, &["audit", "price.py", "--list", "--lines", "6"]);
    assert_eq!(code, 0, "{err}");
    assert!(
        out.starts_with("price.py   4 mutants, no test run\n"),
        "{out}"
    );
    let rows = listed(&out);
    let (covered, rows) = rows.split_last().unwrap();
    assert!(covered.starts_with("Left out 5 more changes"), "{out}");
    assert!(rows.iter().all(|row| row.starts_with("line 6 ")), "{out}");
    assert!(!out.contains("number"), "{out}");
}

#[test]
fn list_leaves_out_what_an_audit_could_not_switch() {
    let project = Project::priced();
    // Nested deeper than Python allows once every operator has its switch.
    let chain = format!("a = b\nx = [{}a]\n", "a - ".repeat(150));
    project.write("deep.py", &chain);
    let (code, out, err) = run(&project, &["audit", "deep.py", "--list"]);
    assert_eq!(code, 0, "{err}");
    let shown: usize = out.split_whitespace().nth(1).unwrap().parse().unwrap();
    let rows = out.lines().filter(|l| l.starts_with(" line ")).count();
    assert_eq!(rows, shown, "{out}");
    let last = out.lines().last().unwrap();
    assert!(
        last.starts_with("Left out ") && last.ends_with(" that could not be switched."),
        "{out}"
    );
    let left: usize = last.split_whitespace().nth(2).unwrap().parse().unwrap();
    // The list and the outermost operators are kept, the innermost ones are not. Each of the
    // 150 operators has the eleven others.
    assert!(
        left > 0 && shown > 0 && shown + left == 1 + 150 * 11,
        "{out}"
    );
}

#[test]
fn list_as_json_has_the_place_of_each_mutant_and_why_others_are_not_made() {
    let project = Project::priced();
    let deep = "a - ".repeat(150);
    let source = format!("\"é\"; x = b + c\nf'{{x + b=}}'\ny = [{deep}a]\n");
    project.write("odd.py", &source);
    let (code, out, err) = run(&project, &["audit", "odd.py", "--list", "--json"]);
    assert_eq!(code, 0, "{err}");
    let json: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(json["file"], "odd.py");
    // The names are in the order of the alphabet, whatever crates are in the program.
    for fields in [&json, &json["mutants"][0], &json["skipped"][0]] {
        assert!(fields.as_object().unwrap().keys().is_sorted(), "{fields}");
    }
    let mutants = json["mutants"].as_array().unwrap();
    for m in mutants {
        let at = |key: &str| m[key].as_u64().unwrap() as usize;
        assert_eq!(&source[at("start")..at("end")], m["original"], "{m}");
        assert!(m["reason"].is_null(), "{m}");
    }
    let sum = mutants
        .iter()
        .find(|m| m["replacement"] == "b - c")
        .unwrap();
    assert_eq!((&sum["line"], &sum["column"]), (&1.into(), &10.into()));
    assert_eq!(sum["mutator"], "arithmetic");
    let skipped = &json["skipped"][0];
    assert_eq!(
        (&skipped["line"], &skipped["mutator"]),
        (&2.into(), &"arithmetic".into())
    );
    assert!(
        skipped["reason"].as_str().unwrap().contains("debug field"),
        "{skipped}"
    );
    let left_out = json["left_out"].as_array().unwrap();
    assert!(
        left_out
            .iter()
            .all(|m| m["reason"].as_str().unwrap().contains("deep"))
    );
    assert!(!left_out.is_empty());
}

#[test]
fn list_shows_the_mutants_of_a_typescript_file() {
    let project = Project::priced();
    project.write("package.json", "{}");
    project.write(
        "price.ts",
        "export const total = (a: number, b: number): number => a + b;\n",
    );
    let (code, out, err) = run(&project, &["audit", "price.ts", "--list"]);
    assert_eq!(code, 0, "{err}");
    assert!(
        out.starts_with("price.ts   7 mutants, no test run\n"),
        "{out}"
    );
    let expected = [
        "line 1 return (a: number, b: number): number => a + b -> () => undefined",
        "line 1 return a + b -> undefined",
        "line 1 arithmetic a + b -> a - b",
        "line 1 arithmetic a + b -> a * b",
        "line 1 arithmetic a + b -> a / b",
        "line 1 arithmetic a + b -> a % b",
        "line 1 arithmetic a + b -> a ** b",
    ];
    assert_eq!(listed(&out), expected);
    assert_eq!(project.sandboxes(), 0);
}

#[test]
fn list_of_a_typescript_file_as_json_has_the_place_of_each_mutant() {
    let project = Project::priced();
    project.write("package.json", "{}");
    let source = "\u{feff}const a = \"é😀\";\r\nconst b = a?.c;\r\n";
    project.write("odd.tsx", source);
    project.write(
        "chaos.toml",
        "mutations_off = [\"regex\"]\nstrings = true\n",
    );
    let (code, out, err) = run(&project, &["audit", "odd.tsx", "--list", "--json"]);
    assert_eq!(code, 0, "{err}");
    let json: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(json["file"], "odd.tsx");
    let mutants = json["mutants"].as_array().unwrap();
    assert_eq!(mutants.len(), 2, "{out}");
    for m in mutants {
        let at = |key: &str| m[key].as_u64().unwrap() as usize;
        assert_eq!(&source[at("start")..at("end")], m["original"], "{m}");
    }
    let chain = &mutants[1];
    assert_eq!((&chain["line"], &chain["column"]), (&2.into(), &11.into()));
    assert_eq!(chain["mutator"], "chain");
    assert_eq!(chain["replacement"], "a.c");
}

#[test]
fn a_typescript_file_needs_a_runner_of_its_own() {
    let project = Project::priced();
    project.write("package.json", "{}");
    project.write("price.ts", "export const a = 1;\n");
    let (code, out, err) = run(&project, &["audit", "price.ts"]);
    assert_eq!((code, out.as_str()), (1, ""));
    assert!(err.contains("vitest") && !err.contains("pytest"), "{err}");
    project.write("price.ts", "export const = 1;\n");
    let (code, _, err) = run(&project, &["audit", "price.ts", "--list"]);
    assert_eq!(code, 1);
    assert!(err.contains("price.ts: syntax error on line 1"), "{err}");
}

#[test]
fn list_shows_the_mutants_of_a_php_file() {
    let project = Project::priced();
    project.write("composer.json", "{}");
    project.write(
        "src/Price.php",
        "<?php\nfunction total(int $a, int $b): int\n{\n    return $a + $b;\n}\n",
    );
    let (code, out, err) = run(&project, &["audit", "src/Price.php", "--list"]);
    assert_eq!(code, 0, "{err}");
    assert!(
        out.starts_with("src/Price.php   6 mutants, no test run\n"),
        "{out}"
    );
    let expected = [
        "line 4 arithmetic $a + $b -> $a - $b",
        "line 4 arithmetic $a + $b -> $a * $b",
        "line 4 arithmetic $a + $b -> $a / $b",
        "line 4 arithmetic $a + $b -> $a % $b",
        "line 4 arithmetic $a + $b -> $a ** $b",
        "line 4 return $a + $b -> 0",
    ];
    assert_eq!(listed(&out), expected);
    assert_eq!(project.sandboxes(), 0);
}

#[test]
fn list_of_a_php_file_as_json_has_the_place_of_each_mutant_and_what_is_skipped() {
    let project = Project::priced();
    let source = "\u{feff}<?php\r\n$a = \"é😀\"; $b = $a?->c;\r\n\
                  class D { public function e($f = 1) {} }\r\n";
    project.write("odd.php", source);
    project.write("chaos.toml", "mutations_off = [\"cast\"]\nstrings = true\n");
    let (code, out, err) = run(&project, &["audit", "odd.php", "--list", "--json"]);
    assert_eq!(code, 0, "{err}");
    let json: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(json["file"], "odd.php");
    let mutants = json["mutants"].as_array().unwrap();
    assert_eq!(mutants.len(), 2, "{out}");
    for m in mutants {
        let at = |key: &str| m[key].as_u64().unwrap() as usize;
        assert_eq!(&source[at("start")..at("end")], m["original"], "{m}");
    }
    let chain = &mutants[1];
    assert_eq!((&chain["line"], &chain["column"]), (&2.into(), &17.into()));
    assert_eq!(chain["mutator"], "chain");
    assert_eq!(chain["replacement"], "$a->c");
    let reasons: Vec<_> = (json["skipped"].as_array().unwrap().iter())
        .map(|s| s["reason"].as_str().unwrap())
        .collect();
    assert_eq!(
        reasons,
        [
            "a declaration cannot hold a switch",
            "PHP reads it before a switch can work",
        ]
    );
}

#[test]
fn a_php_file_that_cannot_be_audited_says_why() {
    let project = Project::priced();
    project.write("composer.json", "{}");
    project.write("price.php", "<?php\n$a = 1;\n");
    let (code, out, err) = run(&project, &["audit", "price.php"]);
    assert_eq!((code, out.as_str()), (1, ""));
    assert!(err.contains("PHPUnit"), "{err}");
    assert_eq!(project.sandboxes(), 0);
    project.write("price.php", "<?php\n$a = ;\n");
    let (code, _, err) = run(&project, &["audit", "price.php", "--list"]);
    assert_eq!(code, 1);
    assert!(err.contains("price.php: syntax error on line 2"), "{err}");
    project.write("PriceTest.php", "<?php\n");
    let (code, _, err) = run(&project, &["audit", "PriceTest.php", "--list"]);
    assert_eq!(code, 1);
    assert!(err.contains("is a test file"), "{err}");
}

#[test]
fn a_file_in_another_language_names_the_ones_that_are_read() {
    let project = Project::priced();
    for name in ["price.d.ts", "price.rb", "price"] {
        project.write(name, "");
        let (code, _, err) = run(&project, &["audit", name, "--list"]);
        assert_eq!(code, 1, "{name}");
        for ext in [
            ".py", ".ts", ".tsx", ".mts", ".cts", ".js", ".jsx", ".mjs", ".cjs",
        ] {
            assert!(err.contains(ext), "{name}: {err}");
        }
    }
}

#[test]
fn list_cannot_be_combined_with_what_only_a_run_has() {
    let project = Project::priced();
    for flag in ["--max-survivors=3", "--time-limit=9"] {
        let (code, out, err) = run(&project, &["audit", "price.py", "--list", flag]);
        assert_eq!(code, 1, "{flag}: {out}");
        assert!(err.contains("--list"), "{flag}: {err}");
    }
}

#[test]
fn a_flag_without_its_value_is_refused() {
    let project = Project::priced();
    for flag in ["--lines", "--time-limit", "--max-survivors"] {
        let (code, out, err) = run(&project, &["audit", "price.py", flag]);
        assert_eq!(code, 1, "{flag}: {err}");
        assert!(out.is_empty(), "{flag}: {out}");
        assert!(err.contains(flag), "{flag}: {err}");
    }
    assert_eq!(project.sandboxes(), 0);
}

#[test]
fn a_cap_on_survivors_says_how_many_there_are() {
    let project = Project::priced();
    let (code, all, err) = run(&project, &["audit", "price.py", "--json"]);
    assert_eq!(code, 0, "{err}");
    let all = serde_json::from_str::<serde_json::Value>(&all).unwrap();
    let entries = all["survivors"].as_array().unwrap();
    assert!(entries.len() > 1);
    // Every survivor is in one of the entries, and they are not one entry each.
    let listed: usize = (entries.iter())
        .map(|e| e["replacements"].as_array().unwrap().len())
        .sum();
    assert_eq!(listed as u64, all["survived"].as_u64().unwrap());
    assert!(entries.len() < listed);
    let (code, out, err) = run(&project, &["audit", "price.py", "--max-survivors", "1"]);
    assert_eq!(code, 0, "{err}");
    assert!(
        out.contains(&format!(
            "Survived, worst first (1 of {} places):",
            entries.len()
        )),
        "{out}"
    );
}

#[test]
fn bad_arguments_exit_1_with_a_message() {
    let project = Project::priced();
    let (code, _, err) = run(&project, &["audit", "price.py", "--lines", "9-2"]);
    assert_eq!(code, 1);
    assert!(err.contains("9 is after 2"), "{err}");
}

/// Starts an audit that is stopped as soon as its sandbox exists, and returns the child.
fn start_audit_in(project: &Project) -> std::process::Child {
    let mut command = Command::new(env!("CARGO_BIN_EXE_chaos"));
    command.args(["audit", "price.py"]);
    project.env(&mut command);
    command
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

fn signal_child(child: &std::process::Child, signal: libc::c_int) {
    // SAFETY: the pid is that of a child that is still waited for by the test.
    unsafe { libc::kill(i32::try_from(child.id()).unwrap(), signal) };
}

#[test]
fn a_second_signal_says_it_is_still_cleaning_up() {
    let project = Project::priced();
    project.write(
        "tests/test_price.py",
        &format!("import time\n{PRICE_TESTS}\n\ndef test_slow():\n    time.sleep(20)\n"),
    );
    let mut child = start_audit_in(&project);
    let began = Instant::now();
    while project.sandboxes() == 0 {
        assert!(began.elapsed() < Duration::from_secs(60), "no sandbox");
        std::thread::sleep(Duration::from_millis(20));
    }
    std::thread::sleep(Duration::from_millis(1500));
    // Two different signals do not merge into one.
    signal_child(&child, libc::SIGTERM);
    signal_child(&child, libc::SIGINT);
    let mut err = String::new();
    std::io::Read::read_to_string(child.stderr.as_mut().unwrap(), &mut err).unwrap();
    assert_eq!(child.wait().unwrap().code(), Some(1), "{err}");
    assert!(err.contains("still cleaning up"), "{err}");
    assert!(err.contains("cancelled"), "{err}");
    assert_eq!(project.sandboxes(), 0);
}

#[test]
fn cancelling_during_setup_leaves_nothing() {
    let project = Project::priced();
    // Runs only if the audit got as far as pytest.
    let marker = project.base().join("pytest-ran");
    project.write(
        "conftest.py",
        &format!("open({:?}, 'w').close()\n", marker.display().to_string()),
    );
    let mut child = start_audit_in(&project);
    let began = Instant::now();
    while project.sandboxes() == 0 {
        assert!(began.elapsed() < Duration::from_secs(60), "no sandbox");
        std::thread::sleep(Duration::from_millis(1));
    }
    signal_child(&child, libc::SIGTERM);
    let mut err = String::new();
    std::io::Read::read_to_string(child.stderr.as_mut().unwrap(), &mut err).unwrap();
    assert_eq!(child.wait().unwrap().code(), Some(1), "{err}");
    assert!(err.contains("cancelled"), "{err}");
    assert!(!marker.exists(), "pytest had started: the test is too slow");
    assert_eq!(project.sandboxes(), 0);
}

#[test]
fn an_ignored_file_a_test_needs_reaches_the_copy() {
    let project = Project::priced();
    project.write(".gitignore", "data/\n");
    project.write("data/rate.txt", "3\n");
    project.write(
        "tests/test_rate.py",
        "from pathlib import Path\nfrom price import total\n\n\ndef test_rate():\n    \
         rate = (Path(__file__).parent.parent / 'data' / 'rate.txt').read_text()\n    \
         assert total(int(rate), 1) == 4\n",
    );
    common::git(&project.repo, &["init", "-q"]);
    common::git(&project.repo, &["add", "-A"]);
    common::git(&project.repo, &["commit", "-q", "-m", "start"]);

    let (code, out, err) = run(&project, &["audit", "price.py"]);
    assert_eq!(code, 0, "{out}{err}");
}

/// Without a test file nothing can be said about the tests, so there is no report. With one that
/// does not use the file there is.
#[test]
fn a_project_without_a_test_file_gets_a_message_and_no_report() {
    let project = Project::priced();
    fs::remove_dir_all(project.repo.join("tests")).unwrap();
    project.write("checks.py", PRICE_TESTS);
    let (code, out, err) = run(&project, &["audit", "price.py", "--json"]);
    assert_eq!(code, 1, "{err}");
    assert!(out.is_empty(), "{out}");
    assert!(err.contains("Chaos finds no test file"), "{err}");
    assert!(err.contains("test_*.py, *_test.py"), "{err}");
    assert_eq!(project.sandboxes(), 0);
    let (code, out, err) = run(&project, &["audit", "price.py", "--list"]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("amount > 100"), "{out}");

    project.write("chaos.toml", "tests = [\"checks.py\"]\n");
    let (code, out, err) = run(&project, &["audit", "price.py", "--json"]);
    assert_eq!(code, 0, "{err}");
    let json: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert!(json["killed"].as_u64().unwrap() > 0, "{json}");

    fs::remove_file(project.repo.join("chaos.toml")).unwrap();
    project.write("tests/test_other.py", "def test_other():\n    pass\n");
    let (code, out, err) = run(&project, &["audit", "price.py", "--json"]);
    assert_eq!(code, 0, "{err}");
    let json: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(json["no_test_loads_file"], true, "{json}");
    assert_eq!(json["not_reached"], json["mutants"], "{json}");
}

/// Only the audit of a Rust file reads `memory_limit`.
#[test]
fn a_memory_limit_that_does_nothing_is_told_once() {
    let project = Project::priced();
    let said = "`memory_limit` in chaos.toml does nothing for Python";
    let told = |args: &[&str]| {
        let (code, out, err) = run_reusing(&project, args);
        assert_eq!(code, 0, "{err}");
        out.matches(said).count()
    };
    assert_eq!(told(&["audit", "price.py"]), 0);
    let settings = fs::read_to_string(project.repo.join("chaos.toml")).unwrap();
    project.write("chaos.toml", &format!("{settings}memory_limit = 2000\n"));
    assert_eq!(told(&["audit", "price.py"]), 1);
    // Also when that run is used again, and for all files of a triage together.
    assert_eq!(told(&["audit", "price.py"]), 1);
    project.write("rate.py", "def rate(n):\n    return n + 1\n");
    project.write(
        "tests/test_rate.py",
        "from rate import rate\n\n\ndef test_rate():\n    assert rate(1) == 2\n",
    );
    assert_eq!(told(&["triage", "."]), 1);
}

/// The notes that explain a narrower copy matter most when the audit then fails.
#[test]
fn copy_notes_are_printed_when_the_audit_fails() {
    let project = Project::priced();
    project.write(
        "tests/test_price.py",
        "from price import total\n\n\ndef test_broken():\n    assert total(1, 1) == -1\n",
    );
    common::git(&project.repo, &["init", "-q"]);
    common::git(&project.repo, &["add", "-A"]);
    common::git(&project.repo, &["commit", "-q", "-m", "start"]);
    project.write("vendor/lib/helper.py", "z = 3\n");
    common::git(&project.repo.join("vendor/lib"), &["init", "-q"]);

    let (code, _, err) = run(&project, &["audit", "price.py"]);
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("test_broken"), "{err}");
    assert!(
        err.contains("chaos: ") && err.contains("vendor/lib is a git repository that"),
        "{err}"
    );
}

/// An empty or relative PATH entry names the current folder, here the project. A `git` there
/// must never run.
#[test]
fn git_is_never_taken_from_the_project_through_path() {
    use std::os::unix::fs::PermissionsExt;
    let project = Project::priced();
    common::git(&project.repo, &["init", "-q"]);
    common::git(&project.repo, &["add", "-A"]);
    common::git(&project.repo, &["commit", "-q", "-m", "start"]);
    let marker = project.base().join("project-git-ran");
    let fake = project.repo.join("git");
    fs::write(
        &fake,
        format!("#!/bin/sh\n: > '{}'\nexit 1\n", marker.display()),
    )
    .unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!(":.:{}", std::env::var("PATH").unwrap());

    let output = project
        .chaos(&["audit", "price.py"])
        .env("PATH", path)
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&output.stderr);
    assert!(!marker.exists(), "the project's git ran: {err}");
    assert_eq!(output.status.code(), Some(0), "{err}");
}

// --- chaos verify ---------------------------------------------------------------------

/// Audits the file and gives the report.
fn audited(project: &Project, args: &[&str]) -> serde_json::Value {
    let (code, json, err) = run(project, &[&["audit", "--json"], args].concat());
    assert_eq!(code, 0, "{err}");
    serde_json::from_str(&json).unwrap()
}

/// Checks the run of `report` again, as JSON and only once. Whatever it says, each change that
/// the run had missed is in exactly one list, the saved run is as it was, and nothing is left.
fn verified(project: &Project, report: &serde_json::Value, args: &[&str]) -> serde_json::Value {
    let id = report["run"].as_str().unwrap();
    let before = saved_run(project, id);
    let runs = || fs::read_dir(project.base().join(".cache/chaos/runs")).unwrap();
    let count = runs().count();
    let (code, json, err) = run(project, &[&["verify", id, "--json"], args].concat());
    assert_eq!(code, 0, "{err}");
    let json: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(json["run"], id);
    let mut numbers: Vec<u64> = LISTS.iter().flat_map(|l| numbers_in(&json, l)).collect();
    if json.get("still_possible").is_some() {
        numbers.extend(numbers_in(&json, "still_possible"));
    }
    numbers.sort_unstable();
    assert_eq!(numbers, missed_in(&before), "{json}");
    assert_eq!(saved_run(project, id), before);
    assert_eq!(runs().count(), count, "it saves no run of its own");
    assert_eq!(project.sandboxes(), 0);
    json
}

const LISTS: [&str; 4] = ["now_caught", "still_missed", "gone", "unknown"];

fn numbers_in(json: &serde_json::Value, list: &str) -> Vec<u64> {
    let list = json[list].as_array().expect(list);
    list.iter().map(|m| m["number"].as_u64().unwrap()).collect()
}

/// The numbers of what survived, was not reached or is a possible weak spot in a saved run.
fn missed_in(saved: &serde_json::Value) -> Vec<u64> {
    let mutants = saved["mutants"].as_array().unwrap().iter();
    mutants
        .filter(|m| {
            let is = |kind| m["result"].get(kind).is_some();
            m["result"] == "not_reached" || is("survived") || is("possible")
        })
        .map(|m| m["number"].as_u64().unwrap())
        .collect()
}

/// The entry with this replacement, with its list.
fn found<'j>(
    json: &'j serde_json::Value,
    replacement: &str,
) -> (&'static str, &'j serde_json::Value) {
    for list in LISTS {
        let mut entries = json[list].as_array().unwrap().iter();
        if let Some(entry) = entries.find(|m| m["replacement"] == replacement) {
            return (list, entry);
        }
    }
    panic!("no {replacement} in {json}");
}

const AT_THE_LIMIT: &str = "\n\ndef test_limit():\n    assert discount(100) == 100\n";

#[test]
fn a_new_test_turns_a_survivor_into_now_caught() {
    let project = Project::priced();
    let report = audited(&project, &["price.py"]);
    project.write(
        "tests/test_price.py",
        &format!("{PRICE_TESTS}{AT_THE_LIMIT}"),
    );
    let json = verified(&project, &report, &[]);
    assert_eq!(json["file"], "price.py");
    assert_eq!(json["partial"], false);
    let (list, entry) = found(&json, "amount >= 100");
    assert_eq!(list, "now_caught");
    assert_eq!(entry["line"], 6);
    assert_eq!(entry["function"], "discount");
    assert_eq!(entry["mutator"], "boundary");
    assert_eq!(entry["original"], "amount > 100");
    // Nothing tells `1 + 2` from `1 | 2` yet.
    assert_eq!(found(&json, "a | b").0, "still_missed");

    // A second time, and the text has the same numbers.
    let id = report["run"].as_str().unwrap();
    let (code, out, err) = run(&project, &["verify", id]);
    assert_eq!(code, 0, "{err}");
    let mut lines = out.lines();
    let first = lines.next().unwrap();
    assert!(
        first.starts_with("price.py   ") && first.contains(id),
        "{out}"
    );
    let count = |list: &str| json[list].as_array().unwrap().len();
    let counts = format!(
        "{} now caught, {} still missed, 0 gone, 0 unknown",
        count("now_caught"),
        count("still_missed")
    );
    assert_eq!(lines.next().unwrap(), counts, "{out}");
    let (caught, missed) = out.split_once("\nStill missed").unwrap();
    let line = format!("amount > 100  ->  amount >= 100   #{}\n", entry["number"]);
    assert!(
        caught.contains("\nNow caught") && caught.contains(&line),
        "{out}"
    );
    assert!(
        !caught.contains("No test "),
        "hints are for what is missed: {out}"
    );
    assert!(missed.contains("a + b  ->  a | b   #"), "{out}");
    assert!(
        missed.contains("No test tells the result of this calculation"),
        "{out}"
    );
}

#[test]
fn a_survivor_without_a_new_test_is_still_missed() {
    let project = Project::priced();
    project.write("lonely.py", "def twice(a):\n    return a * 2\n");
    for file in ["price.py", "lonely.py"] {
        let report = audited(&project, &[file]);
        let json = verified(&project, &report, &[]);
        let saved = saved_run(&project, report["run"].as_str().unwrap());
        let mut still = numbers_in(&json, "still_missed");
        still.sort_unstable();
        assert_eq!(still, missed_in(&saved), "{json}");
        assert!(!still.is_empty());
        assert_eq!(json["not_checked"], 0);
        assert_eq!(json["ignored"], 0);
    }
}

#[test]
fn changed_code_is_gone_and_never_caught() {
    let project = Project::priced();
    let report = audited(&project, &["price.py"]);
    let changed = PRICE.replace("amount > 100", "amount > 101");
    project.write("price.py", &format!("# new\n{changed}"));
    project.write(
        "tests/test_price.py",
        &format!("{PRICE_TESTS}{AT_THE_LIMIT}"),
    );
    let json = verified(&project, &report, &[]);
    let (list, entry) = found(&json, "amount>=100");
    assert_eq!(list, "gone");
    assert_eq!(entry["line"], 6, "where it was");
    for number in numbers_in(&json, "now_caught") {
        let caught = json["now_caught"].as_array().unwrap();
        let caught = caught.iter().find(|m| m["number"] == number).unwrap();
        assert_ne!(caught["line"], 7, "{caught}");
    }
    // Without any of its code nothing has to run.
    project.write("price.py", "");
    project.write("tests/test_price.py", "def test_x():\n    assert False\n");
    let json = verified(&project, &report, &[]);
    for list in ["now_caught", "still_missed", "unknown"] {
        assert!(numbers_in(&json, list).is_empty(), "{json}");
    }
}

#[test]
fn moved_code_is_still_checked() {
    let project = Project::priced();
    let report = audited(&project, &["price.py"]);
    let moved = PRICE.replace(
        "if amount > 100:",
        "if (\n            amount\n            > 100\n    ):",
    );
    project.write("price.py", &format!("import os\n\n\n{moved}"));
    project.write(
        "tests/test_price.py",
        &format!("{PRICE_TESTS}{AT_THE_LIMIT}"),
    );
    let json = verified(&project, &report, &[]);
    assert!(numbers_in(&json, "gone").is_empty(), "{json}");
    assert!(numbers_in(&json, "unknown").is_empty(), "{json}");
    let survivors = report["survivors"].as_array().unwrap();
    let limit = survivors
        .iter()
        .find(|s| s["mutator"] == "boundary")
        .unwrap();
    let caught = json["now_caught"].as_array().unwrap();
    let entry = caught.iter().find(|m| m["number"] == limit["numbers"][0]);
    let entry = entry.expect("the limit is caught now");
    assert_eq!(entry["line"], 10, "where it is now");
}

#[test]
fn a_failing_test_suite_is_an_error_and_not_all_caught() {
    let project = Project::priced();
    let report = audited(&project, &["price.py"]);
    let id = report["run"].as_str().unwrap();
    project.write(
        "tests/test_price.py",
        "from price import total\n\n\ndef test_broken():\n    assert total(1, 1) == 3\n",
    );
    let (code, out, err) = run(&project, &["verify", id]);
    assert_eq!(code, 1, "{out}");
    assert!(out.is_empty(), "{out}");
    let (_, _, of_audit) = run(&project, &["audit", "price.py"]);
    assert_eq!(err, of_audit, "the same as for an audit");
    assert!(err.contains("fail without any change"), "{err}");
    assert_eq!(project.sandboxes(), 0);
}

#[test]
fn a_failing_test_beside_good_ones_leaves_possible_weak_spots_until_it_is_repaired() {
    let project = Project::priced();
    let broken = |expected: u32| {
        let test = format!("\n\ndef test_broken():\n    assert total(1, 1) == {expected}\n");
        project.write("tests/test_price.py", &format!("{PRICE_TESTS}{test}"));
    };
    broken(3);
    let report = audited(&project, &["price.py"]);
    let failing = serde_json::json!(["tests/test_price.py::test_broken"]);
    assert_eq!(report["failing_tests"], failing, "{report}");
    let possible = report["possible"].as_u64().unwrap();
    assert!(possible > 0, "{report}");
    let note = report["score_note"].as_str().unwrap();
    assert!(note.starts_with("Not finished: "), "{note}");
    let spots = report["possible_weak_spots"].as_array().unwrap();
    assert_eq!(spots.len() as u64, possible);
    assert!(spots.iter().any(|spot| spot["left_out_tests"] == failing));

    // The results of the run are used again, and it says all of this again.
    let again = audited(&project, &["price.py"]);
    for key in ["failing_tests", "possible", "score_note"] {
        assert_eq!(again[key], report[key], "{key}");
    }
    let number = spots[0]["number"].to_string();
    let id = report["run"].as_str().unwrap();
    let (code, _, err) = run(&project, &["ignore", id, &number, "--reason", "it is fine"]);
    assert_eq!(code, 1);
    assert!(err.contains("possible weak spot"), "{err}");

    let json = verified(&project, &report, &[]);
    assert_eq!(
        json["still_possible"].as_array().unwrap().len() as u64,
        possible
    );
    broken(2);
    let json = verified(&project, &report, &[]);
    assert!(json.get("still_possible").is_none(), "{json}");
    assert!(json.get("failing_tests").is_none(), "{json}");
    assert_eq!(project.sandboxes(), 0);
}

#[test]
fn a_mutant_without_time_is_unknown() {
    use std::os::unix::fs::PermissionsExt;
    let project = Project::priced();
    let report = audited(&project, &["price.py"]);
    // The interpreter alone takes longer than the limit.
    let wrapper = project.base().join("slow-python");
    let python = common::python();
    let script = format!("#!/bin/sh\nsleep 3\nexec '{}' \"$@\"\n", python.display());
    fs::write(&wrapper, script).unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
    let python = format!("python = {:?}\n", wrapper.display().to_string());
    project.write("chaos.toml", &python);
    let json = verified(&project, &report, &["--time-limit", "1"]);
    let unknown = json["unknown"].as_array().unwrap();
    assert!(!unknown.is_empty());
    for list in ["now_caught", "still_missed", "gone"] {
        assert!(numbers_in(&json, list).is_empty(), "{json}");
    }
    for entry in unknown {
        assert!(
            entry["reason"].as_str().unwrap().contains("time"),
            "{entry}"
        );
    }
    assert_eq!(json["partial"], true);
}

#[test]
fn hidden_survivors_are_checked_too() {
    let project = Project::priced();
    let settings = fs::read_to_string(project.repo.join("chaos.toml")).unwrap();
    project.write("chaos.toml", &format!("{settings}max_survivors = 1\n"));
    let report = audited(&project, &["price.py"]);
    assert!(report["survivors_hidden"].as_u64().unwrap() > 0);
    let json = verified(&project, &report, &[]);
    let still = numbers_in(&json, "still_missed").len() as u64;
    assert_eq!(report["survived"], still);
}

#[test]
fn a_run_without_missed_changes_says_so_and_runs_nothing() {
    let project = Project::priced();
    let report = audited(&project, &["price.py", "--lines", "8"]);
    assert_eq!(report["survived"], 0, "{report}");
    assert!(report["killed"].as_u64().unwrap() > 0);
    // Neither of these can go well when something runs.
    project.write("chaos.toml", "python = \"/nowhere/python\"\n");
    project.write("tests/test_price.py", "def test_x():\n    assert False\n");
    let id = report["run"].as_str().unwrap();
    let json = verified(&project, &report, &[]);
    assert_eq!(json["file"], "price.py");
    let (code, out, err) = run(&project, &["verify", id]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("had missed nothing"), "{out}");
    assert!(!out.contains("0 now caught"), "{out}");
}

/// The settings about what is changed are those of the run, however `chaos.toml` is now.
#[test]
fn settings_that_changed_since_the_run_make_nothing_look_gone() {
    let project = Project::priced();
    project.write(
        "price.py",
        "def name(a):\n    if same(a) is None:\n        return 'none'\n    return a\n\n\ndef same(a):\n    return a\n",
    );
    let tests = "from price import name\n\n\ndef test_name():\n    name(None)\n    name('a')\n";
    project.write("tests/test_price.py", tests);
    let settings = fs::read_to_string(project.repo.join("chaos.toml")).unwrap();
    let with = |more: &str| project.write("chaos.toml", &format!("{settings}{more}"));
    with("strings = true\n");
    let report = audited(&project, &["price.py"]);
    with("mutations_off = [\"string\", \"return\", \"condition\", \"equality\"]\n");
    let json = verified(&project, &report, &[]);
    assert!(numbers_in(&json, "still_missed").len() > 5);
    assert!(numbers_in(&json, "gone").is_empty(), "{json}");

    // Only made while `equality` is off, because that makes the same change. The call could do more
    // than answer, so nothing covers it.
    with("mutations_off = [\"equality\"]\n");
    let report = audited(&project, &["price.py"]);
    let none = "\n\ndef test_none():\n    assert name(None) == 'none'\n";
    project.write("tests/test_price.py", &format!("{tests}{none}"));
    for now in [
        "mutations_off = [\"equality\"]\n",
        "",
        "mutations_off = [\"condition\"]\n",
    ] {
        with(now);
        let json = verified(&project, &report, &[]);
        assert_eq!(
            found(&json, "not same(a) is None").0,
            "now_caught",
            "{now}: {json}"
        );
        assert!(numbers_in(&json, "gone").is_empty(), "{json}");
        assert!(numbers_in(&json, "unknown").is_empty(), "{json}");
    }
}

/// The hint of a change that is still missed is in the data too, and only there.
#[test]
fn a_still_missed_change_has_its_hint_in_the_data() {
    let project = Project::priced();
    let report = audited(&project, &["price.py"]);
    let json = verified(&project, &report, &[]);
    let id = report["run"].as_str().unwrap();
    let (_, text, _) = run(&project, &["verify", id]);
    let (list, entry) = found(&json, "amount >= 100");
    assert_eq!(list, "still_missed");
    let hint = entry["hint"].as_str().unwrap();
    assert_eq!(hint, "No test notices what happens exactly on this limit.");
    assert!(text.contains(&format!("\n          {hint}\n")), "{text}");
    project.write(
        "tests/test_price.py",
        &format!("{PRICE_TESTS}{AT_THE_LIMIT}"),
    );
    let json = verified(&project, &report, &[]);
    let (list, entry) = found(&json, "amount >= 100");
    assert_eq!(list, "now_caught");
    assert!(entry["hint"].is_null(), "{entry}");
}

#[test]
fn code_that_chaos_skips_now_is_unknown_and_not_gone() {
    let project = Project::priced();
    let add =
        "\n\ndef add(a, b):\n    for i in a:\n        if i:\n            continue\n        b(i)\n";
    project.write("price.py", &format!("{PRICE}{add}"));
    let report = audited(&project, &["price.py"]);
    let finally = add.replace("if i:", "try:\n            b()\n        finally:");
    project.write("price.py", &format!("{PRICE}{finally}"));
    let json = verified(&project, &report, &[]);
    let gone = json["gone"].as_array().unwrap();
    assert!(gone.iter().all(|m| m["mutator"] != "branch"), "{json}");
    let unknown = json["unknown"].as_array().unwrap();
    let entry = (unknown.iter()).find(|m| m["mutator"] == "branch");
    let entry = entry.unwrap_or_else(|| panic!("{json}"));
    assert_eq!(entry["function"], "add");
    let reason = entry["reason"].as_str().unwrap();
    assert!(
        reason.starts_with("could not be switched: leaves a finally block"),
        "{entry}"
    );
}

/// Which of two equal changes is which cannot be known, so neither is called gone.
#[test]
fn a_change_that_now_stands_twice_is_unknown_and_not_gone() {
    let project = Project::priced();
    let report = audited(&project, &["price.py"]);
    let twice = "    if a < 0:\n        return a + b\n    return a + b";
    project.write("price.py", &PRICE.replace("    return a + b", twice));
    let json = verified(&project, &report, &[]);
    let gone = json["gone"].as_array().unwrap();
    assert!(gone.iter().all(|m| m["function"] != "total"), "{json}");
    let unknown = json["unknown"].as_array().unwrap();
    let of_total = unknown.iter().filter(|m| m["function"] == "total");
    assert_eq!(of_total.count(), 2, "{json}");
    for entry in unknown {
        assert!(
            entry["reason"].as_str().unwrap().contains("times"),
            "{entry}"
        );
    }
}

#[test]
fn typescript_code_that_changed_is_gone_or_unknown() {
    let project = Project::priced_typescript();
    let report = audited(&project, &["price.ts"]);
    let twice = "  if (a < 0) {\n    return a * 2;\n  }\n  return a * 2;";
    let changed =
        (PRICE_TS.replace("amount > 100", "amount > 101")).replace("  return a * 2;", twice);
    project.write("price.ts", &changed);
    let json = verified(&project, &report, &[]);
    let (list, entry) = found(&json, "amount>=100");
    assert_eq!(list, "gone", "{json}");
    assert_eq!(entry["line"], 2, "where it was");
    let unknown = json["unknown"].as_array().unwrap();
    let of_twice: Vec<_> = unknown
        .iter()
        .filter(|m| m["function"] == "twice")
        .collect();
    assert!(!of_twice.is_empty(), "{json}");
    for entry in of_twice {
        assert!(
            entry["reason"].as_str().unwrap().contains("times"),
            "{entry}"
        );
    }
    assert!(numbers_in(&json, "now_caught").is_empty(), "{json}");
}

/// A note about the copy is said once, also when the run is checked again.
#[test]
fn verify_says_each_note_once() {
    let project = Project::priced();
    common::git(&project.base(), &["init", "-q"]);
    let note = "it does not track this project";
    let report = audited(&project, &["price.py"]);
    let json = verified(&project, &report, &[]);
    let notes = json["notes"].as_array().unwrap();
    let with_note = notes.iter().filter(|n| n.as_str().unwrap().contains(note));
    assert_eq!(with_note.count(), 1, "{json}");
    let id = report["run"].as_str().unwrap();
    let (code, out, err) = run(&project, &["verify", id]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(out.matches(note).count(), 1, "{out}");
    assert_eq!(err.matches(note).count(), 1, "{err}");
}

#[test]
fn verify_names_a_file_that_is_missing_or_not_allowed_any_more() {
    let project = Project::priced();
    let report = audited(&project, &["price.py"]);
    let id = report["run"].as_str().unwrap();
    let file = project.repo.join("price.py").display().to_string();
    let moved = project.repo.join("cost.py");
    fs::rename(&file, &moved).unwrap();
    let (code, out, err) = run(&project, &["verify", id]);
    assert_eq!((code, out.as_str()), (1, ""), "{err}");
    assert!(err.contains(&format!("{file} does not exist")), "{err}");
    fs::rename(&moved, &file).unwrap();
    let other = project.base().join("other");
    fs::create_dir(&other).unwrap();
    let config = format!("allowed_folders = [{:?}]\n", other.display().to_string());
    fs::write(project.base().join("cfg/chaos/config.toml"), config).unwrap();
    let (code, _, err) = run(&project, &["verify", id]);
    assert_eq!(code, 1);
    assert!(err.contains(&file), "{err}");
    assert!(
        err.contains("is not inside a folder Chaos may use"),
        "{err}"
    );
}

#[test]
fn verify_of_a_run_that_is_none_is_an_error() {
    let project = Project::priced();
    let (code, _, err) = run(&project, &["verify", "../../x"]);
    assert_eq!(code, 1);
    assert!(err.contains("`../../x` is not the id of a run"), "{err}");
    let (code, _, err) = run(&project, &["verify", "abcdef"]);
    assert_eq!(code, 1);
    assert!(err.contains("there is no run abcdef"), "{err}");
    let (code, _, err) = run(&project, &["verify", "abcdef", "--time-limit", "0"]);
    assert_eq!(code, 1);
    assert!(err.contains("between 1 and 86400 seconds"), "{err}");
}

#[test]
fn ctrl_c_during_verify_leaves_no_sandbox() {
    let project = Project::priced();
    let report = audited(&project, &["price.py"]);
    let id = report["run"].as_str().unwrap();
    stop_in(&project, &["verify", id], libc::SIGINT);
}

// --- chaos ignore ---------------------------------------------------------------------

const REASON: &str = "A total of exactly 100 cannot occur: the caller refuses it.";

/// The number of the change that survived with this replacement.
fn survivor(report: &serde_json::Value, replacement: &str) -> u64 {
    for entry in report["survivors"].as_array().unwrap() {
        let replacements = entry["replacements"].as_array().unwrap();
        if let Some(index) = replacements.iter().position(|r| r == replacement) {
            return entry["numbers"][index].as_u64().unwrap();
        }
    }
    panic!("no survivor {replacement} in {report}");
}

fn survives(report: &serde_json::Value, replacement: &str) -> bool {
    let entries = report["survivors"].as_array().unwrap().iter();
    entries
        .flat_map(|e| e["replacements"].as_array().unwrap())
        .any(|r| r == replacement)
}

/// Sets aside these changes of the run of `report`, or brings them back with `--remove`.
fn ignore(project: &Project, report: &serde_json::Value, rest: &[&str]) -> (i32, String, String) {
    let id = report["run"].as_str().unwrap();
    run(project, &[&["ignore", id], rest].concat())
}

fn ignored_file(project: &Project) -> std::path::PathBuf {
    project.repo.join(".chaos/ignored.json")
}

/// The entry `ignore` writes for change `number` of the run of `report`.
fn entry_of(project: &Project, report: &serde_json::Value, number: u64, reason: &str) -> String {
    let saved = saved_run(project, report["run"].as_str().unwrap());
    let mutants = saved["mutants"].as_array().unwrap();
    let key = &mutants.iter().find(|m| m["number"] == number).unwrap()["key"];
    let text = |name: &str| serde_json::to_string(&key[name]).unwrap();
    format!(
        "    {{\n      \"file\": {},\n      \"function\": {},\n      \"statement\": {},\n      \"mutator\": {},\n      \"original\": {},\n      \"replacement\": {},\n      \"occurrence\": {},\n      \"of\": {},\n      \"reason\": {}\n    }}",
        report["file"],
        text("function"),
        text("statement"),
        text("mutator"),
        text("original"),
        text("replacement"),
        key["occurrence"],
        key["of"],
        serde_json::to_string(reason).unwrap()
    )
}

fn file_with(entries: &[String]) -> String {
    if entries.is_empty() {
        return "{\n  \"version\": 1,\n  \"ignored\": []\n}\n".to_string();
    }
    format!(
        "{{\n  \"version\": 1,\n  \"ignored\": [\n{}\n  ]\n}}\n",
        entries.join(",\n")
    )
}

fn result_in(project: &Project, report: &serde_json::Value, number: u64) -> serde_json::Value {
    let saved = saved_run(project, report["run"].as_str().unwrap());
    let mutants = saved["mutants"].as_array().unwrap();
    mutants.iter().find(|m| m["number"] == number).unwrap()["result"].clone()
}

#[test]
fn an_ignored_change_is_not_run_and_is_counted() {
    let python = Project::priced();
    let typescript = Project::priced_typescript();
    for (project, file, line, catching) in [
        (
            &python,
            "price.py",
            6,
            (
                "tests/test_price.py",
                format!("{PRICE_TESTS}{AT_THE_LIMIT}"),
            ),
        ),
        (
            &typescript,
            "price.ts",
            2,
            (
                "price.test.ts",
                format!(
                    "{PRICE_TS_TESTS}\ntest('limit', () => {{\n  expect(discount(100)).toBe(100);\n}});\n"
                ),
            ),
        ),
    ] {
        let report = audited(project, &[file]);
        let number = survivor(&report, "amount >= 100");
        let (code, out, err) = ignore(project, &report, &[&number.to_string(), "--reason", REASON]);
        assert_eq!(code, 0, "{err}");
        let path = ignored_file(project);
        assert!(out.contains(&path.display().to_string()), "{out}");
        assert!(out.contains(&format!("#{number}")), "{out}");
        assert!(
            out.contains(REASON) && out.contains(&format!(" line {line} ")),
            "{out}"
        );
        let written = fs::read_to_string(&path).unwrap();
        assert_eq!(
            written,
            file_with(&[entry_of(project, &report, number, REASON)])
        );

        // Now a test would catch it, but it is not tested and not scored.
        project.write(catching.0, &catching.1);
        let again = audited(project, &[file]);
        assert!(!survives(&again, "amount >= 100"), "{again}");
        // What it covered is tested now, so that moves from the one to the other.
        let all = |report: &serde_json::Value| {
            report["mutants"].as_u64().unwrap() + report["covered"].as_u64().unwrap()
        };
        assert_eq!(all(&again), all(&report));
        assert_eq!(again["not_scored"]["ignored"], 1, "{again}");
        let listed = again["ignored_mutants"].as_array().unwrap();
        assert_eq!(listed.len(), 1, "{again}");
        assert_eq!(listed[0]["number"], number);
        assert_eq!(listed[0]["replacement"], "amount >= 100");
        assert_eq!(listed[0]["original"], "amount > 100");
        assert_eq!(listed[0]["reason"], REASON);
        assert_eq!(again["outdated_ignored"], serde_json::json!([]));
        let saved = result_in(project, &again, number);
        assert_eq!(saved, serde_json::json!({"ignored": {"reason": REASON}}));
        let (_, text, _) = run(project, &["audit", file]);
        assert!(text.contains(" not scored: 1 ignored"), "{text}");

        // A check of either run does not test it either.
        for of in [&report, &again] {
            let id = of["run"].as_str().unwrap();
            let (code, json, err) = run(project, &["verify", id, "--json"]);
            assert_eq!(code, 0, "{err}");
            let json: serde_json::Value = serde_json::from_str(&json).unwrap();
            assert_eq!(json["ignored"], 1, "{json}");
            for list in LISTS {
                assert!(!numbers_in(&json, list).contains(&number), "{json}");
            }
        }
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            written,
            "nothing else writes it"
        );
        assert_eq!(project.sandboxes(), 0);
    }
}

#[test]
fn it_stays_ignored_after_reformatting() {
    let project = Project::priced();
    let report = audited(&project, &["price.py"]);
    let number = survivor(&report, "amount >= 100");
    let (code, _, err) = ignore(
        &project,
        &report,
        &[&number.to_string(), "--reason", REASON],
    );
    assert_eq!(code, 0, "{err}");
    let moved = PRICE.replace(
        "if amount > 100:",
        "if (\n            amount\n            > 100\n    ):",
    );
    project.write("price.py", &format!("import os\n\n\n{moved}"));
    let again = audited(&project, &["price.py"]);
    assert!(!survives(&again, "amount >= 100"), "{again}");
    let listed = again["ignored_mutants"].as_array().unwrap();
    assert_eq!(listed.len(), 1, "{again}");
    assert_eq!(listed[0]["line"], 10, "where it is now");
    assert_eq!(again["outdated_ignored"], serde_json::json!([]));
}

#[test]
fn it_comes_back_when_the_statement_changes() {
    let project = Project::priced();
    let report = audited(&project, &["price.py"]);
    let number = survivor(&report, "amount >= 100");
    let (code, _, err) = ignore(
        &project,
        &report,
        &[&number.to_string(), "--reason", REASON],
    );
    assert_eq!(code, 0, "{err}");
    let entry = entry_of(&project, &report, number, REASON);
    project.write(
        "price.py",
        &PRICE.replace("if amount > 100:", "if amount > 100 and amount < 10000:"),
    );
    let again = audited(&project, &["price.py"]);
    assert!(survives(&again, "amount >= 100"), "{again}");
    assert_eq!(again["not_scored"]["ignored"], 0, "{again}");
    let outdated = again["outdated_ignored"].as_array().unwrap();
    assert_eq!(outdated.len(), 1, "{again}");
    assert_eq!(outdated[0]["reason"], REASON);
    assert_eq!(
        fs::read_to_string(ignored_file(&project)).unwrap(),
        file_with(&[entry])
    );
}

/// The same statement twice in a function, and one of the two goes: nobody knows which one is
/// left, so the entry does not move to it.
#[test]
fn an_entry_never_moves_to_an_equal_change() {
    let project = Project::priced();
    let twice = "    if a < 0:\n        return a + b\n    return a + b";
    project.write("price.py", &PRICE.replace("    return a + b", twice));
    let report = audited(&project, &["price.py"]);
    let unreached = report["not_reached_mutants"].as_array().unwrap();
    let first = unreached
        .iter()
        .find(|m| m["line"] == 3 && m["replacement"] == "a | b");
    let number = first.expect("not reached")["number"].as_u64().unwrap();
    let (code, _, err) = ignore(
        &project,
        &report,
        &[&number.to_string(), "--reason", "never"],
    );
    assert_eq!(code, 0, "{err}");
    let again = audited(&project, &["price.py"]);
    assert_eq!(again["not_scored"]["ignored"], 1, "{again}");
    assert!(
        survives(&again, "a | b"),
        "the other one is still tested: {again}"
    );

    project.write("price.py", PRICE);
    let again = audited(&project, &["price.py"]);
    assert_eq!(again["not_scored"]["ignored"], 0, "{again}");
    assert!(survives(&again, "a | b"), "{again}");
    assert_eq!(
        again["outdated_ignored"].as_array().unwrap().len(),
        1,
        "{again}"
    );
}

#[test]
fn a_caught_change_cannot_be_ignored() {
    let project = Project::priced();
    let report = audited(&project, &["price.py"]);
    let saved = saved_run(&project, report["run"].as_str().unwrap());
    let mutants = saved["mutants"].as_array().unwrap();
    let killed = mutants
        .iter()
        .find(|m| m["result"].get("killed").is_some())
        .unwrap();
    let killed = killed["number"].to_string();
    let number = survivor(&report, "amount >= 100").to_string();
    let (code, out, err) = ignore(&project, &report, &[&number, &killed, "--reason", REASON]);
    assert_eq!((code, out.as_str()), (1, ""), "{err}");
    assert!(
        err.contains(&format!("#{killed}")) && err.contains("caught"),
        "{err}"
    );
    let (code, _, err) = ignore(&project, &report, &[&number, "9999", "--reason", REASON]);
    assert_eq!(code, 1);
    assert!(err.contains("#9999"), "{err}");
    assert!(!project.repo.join(".chaos").exists(), "nothing is written");
    let (code, _, err) = run(&project, &["ignore", "abcdef", "1", "--reason", REASON]);
    assert_eq!(code, 1);
    assert!(err.contains("there is no run abcdef"), "{err}");
    assert!(!project.repo.join(".chaos").exists());
}

#[test]
fn a_reason_is_needed() {
    let project = Project::priced();
    let report = audited(&project, &["price.py"]);
    let number = survivor(&report, "amount >= 100").to_string();
    let long = "x".repeat(501);
    for rest in [
        &[number.as_str()][..],
        &[&number, "--reason", ""],
        &[&number, "--reason", "   "],
        &[&number, "--reason", "two\nlines"],
        &[&number, "--reason", &long],
        &[&number, "--reason", REASON, "--remove"],
        &["--reason", REASON],
    ] {
        let (code, out, err) = ignore(&project, &report, rest);
        assert_eq!((code, out.as_str()), (1, ""), "{rest:?}: {err}");
        assert!(!err.is_empty());
    }
    assert!(!project.repo.join(".chaos").exists(), "nothing is written");
    let padded = format!("  {}  ", "y".repeat(500));
    let (code, _, err) = ignore(&project, &report, &[&number, "--reason", &padded]);
    assert_eq!(code, 0, "{err}");
    let written = fs::read_to_string(ignored_file(&project)).unwrap();
    assert!(
        written.contains(&format!("\"{}\"", "y".repeat(500))),
        "trimmed: {written}"
    );
}

#[test]
fn remove_brings_it_back() {
    let project = Project::priced();
    let report = audited(&project, &["price.py"]);
    let number = survivor(&report, "amount >= 100");
    let n = number.to_string();
    let (code, _, err) = ignore(&project, &report, &[&n, "--reason", "first"]);
    assert_eq!(code, 0, "{err}");
    // The same again replaces the reason.
    let (code, _, err) = ignore(&project, &report, &[&n, "--reason", REASON]);
    assert_eq!(code, 0, "{err}");
    let entry = entry_of(&project, &report, number, REASON);
    assert_eq!(
        fs::read_to_string(ignored_file(&project)).unwrap(),
        file_with(&[entry])
    );
    let again = audited(&project, &["price.py"]);
    assert_eq!(
        result_in(&project, &again, number)["ignored"]["reason"],
        REASON
    );

    // By its number in the run where it was ignored.
    let (code, out, err) = ignore(&project, &again, &[&n, "--remove"]);
    assert_eq!(code, 0, "{err}");
    assert!(
        out.contains(&format!("#{number}")) && out.contains(REASON),
        "{out}"
    );
    assert_eq!(
        fs::read_to_string(ignored_file(&project)).unwrap(),
        file_with(&[])
    );
    let back = audited(&project, &["price.py"]);
    assert!(survives(&back, "amount >= 100"), "{back}");
    assert_eq!(back["not_scored"]["ignored"], 0);
    let (code, _, err) = ignore(&project, &again, &[&n, "--remove"]);
    assert_eq!(code, 1);
    assert!(err.contains("is not ignored"), "{err}");
}

#[test]
fn an_outdated_entry_is_told_after_a_full_audit_only() {
    let project = Project::priced();
    let report = audited(&project, &["price.py"]);
    let number = survivor(&report, "amount >= 100");
    let (code, _, err) = ignore(
        &project,
        &report,
        &[&number.to_string(), "--reason", REASON],
    );
    assert_eq!(code, 0, "{err}");
    let written = fs::read_to_string(ignored_file(&project)).unwrap();
    project.write("price.py", &PRICE.replace("amount > 100", "amount > 101"));
    let part = audited(&project, &["price.py", "--lines", "6"]);
    assert_eq!(part["outdated_ignored"], serde_json::json!([]), "{part}");
    let whole = audited(&project, &["price.py"]);
    let outdated = whole["outdated_ignored"].as_array().unwrap();
    assert_eq!(outdated.len(), 1, "{whole}");
    assert_eq!(outdated[0]["original"], "amount>100");
    let (_, text, _) = run(&project, &["audit", "price.py"]);
    assert!(
        text.contains("1 entry in .chaos/ignored.json matches nothing"),
        "{text}"
    );
    assert_eq!(
        fs::read_to_string(ignored_file(&project)).unwrap(),
        written,
        "never removed"
    );
}

#[test]
fn an_entry_for_strings_is_not_outdated_when_they_are_off() {
    let project = Project::priced();
    project.write(
        "price.py",
        &format!("{PRICE}\n\ndef name():\n    return 'cart'\n"),
    );
    let report = audited(&project, &["price.py", "--strings"]);
    let unreached = report["not_reached_mutants"].as_array().unwrap();
    let string = unreached
        .iter()
        .find(|m| m["mutator"] == "string")
        .expect("a string");
    let string = string["number"].to_string();
    let limit = survivor(&report, "amount >= 100").to_string();
    let (code, _, err) = ignore(&project, &report, &[&string, &limit, "--reason", REASON]);
    assert_eq!(code, 0, "{err}");
    let json = audited(&project, &["price.py"]);
    assert_eq!(json["strings"], false);
    assert_eq!(json["outdated_ignored"], serde_json::json!([]), "{json}");
    assert_eq!(json["not_scored"]["ignored"], 1, "{json}");
    let settings = fs::read_to_string(project.repo.join("chaos.toml")).unwrap();
    project.write(
        "chaos.toml",
        &format!("{settings}mutations_off = [\"boundary\"]\n"),
    );
    let json = audited(&project, &["price.py", "--strings"]);
    assert_eq!(json["outdated_ignored"], serde_json::json!([]), "{json}");
    assert_eq!(json["not_scored"]["ignored"], 1, "the string: {json}");
}

#[test]
fn a_link_out_of_the_project_is_refused_and_nothing_is_written() {
    use std::os::unix::fs::symlink;
    let project = Project::priced();
    let report = audited(&project, &["price.py"]);
    let number = survivor(&report, "amount >= 100").to_string();
    let elsewhere = project.base().join("elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    symlink(&elsewhere, project.repo.join(".chaos")).unwrap();
    let (code, _, err) = ignore(&project, &report, &[&number, "--reason", REASON]);
    assert_eq!(code, 1);
    assert!(err.contains(".chaos is a link"), "{err}");
    assert_eq!(
        fs::read_dir(&elsewhere).unwrap().count(),
        0,
        "nothing outside"
    );
    let (code, _, err) = run(&project, &["audit", "price.py"]);
    assert_eq!(code, 1, "no audit that ignores nothing");
    assert!(err.contains(".chaos is a link"), "{err}");

    fs::remove_file(project.repo.join(".chaos")).unwrap();
    fs::create_dir(project.repo.join(".chaos")).unwrap();
    let outside = elsewhere.join("ignored.json");
    fs::write(&outside, file_with(&[])).unwrap();
    symlink(&outside, ignored_file(&project)).unwrap();
    let (code, _, err) = ignore(&project, &report, &[&number, "--reason", REASON]);
    assert_eq!(code, 1);
    assert!(err.contains("ignored.json is a link"), "{err}");
    assert_eq!(fs::read_to_string(&outside).unwrap(), file_with(&[]));
    let id = report["run"].as_str().unwrap();
    for args in [&["audit", "price.py"][..], &["verify", id]] {
        let (code, _, err) = run(&project, args);
        assert_eq!(code, 1, "{args:?}");
        assert!(err.contains("ignored.json is a link"), "{err}");
    }
    let names = fs::read_dir(project.repo.join(".chaos")).unwrap().count();
    assert_eq!(names, 1, "no file is left behind");
}

#[test]
fn a_broken_file_stops_the_audit() {
    let project = Project::priced();
    let report = audited(&project, &["price.py"]);
    let id = report["run"].as_str().unwrap();
    let good = file_with(&[entry_of(
        &project,
        &report,
        survivor(&report, "amount >= 100"),
        REASON,
    )]);
    for (text, expected) in [
        ("{".to_string(), "is broken"),
        ("{\"version\": 2, \"ignored\": []}".to_string(), "version 2"),
        (
            "{\"version\": 1, \"ignored\": [], \"more\": 1}".to_string(),
            "more",
        ),
        (good.replace("\"of\"", "\"line\": 3, \"of\""), "line"),
        (good.replace(REASON, " "), "reason"),
    ] {
        project.write(".chaos/ignored.json", &text);
        for args in [
            &["audit", "price.py"][..],
            &["audit", "price.py", "--list"],
            &["verify", id],
            &["ignore", id, "1", "--reason", "x"],
        ] {
            let (code, out, err) = run(&project, args);
            assert_eq!((code, out.as_str()), (1, ""), "{args:?} {text}: {err}");
            assert!(err.contains(".chaos/ignored.json"), "{err}");
            assert!(err.contains(expected), "{expected}: {err}");
        }
        assert_eq!(fs::read_to_string(ignored_file(&project)).unwrap(), text);
    }
    fs::remove_file(ignored_file(&project)).unwrap();
    fs::create_dir(ignored_file(&project)).unwrap();
    let (code, _, err) = run(&project, &["audit", "price.py"]);
    assert_eq!(code, 1);
    assert!(err.contains("is not a file"), "{err}");
}

/// `ignore` writes where an audit of the file reads now, or nothing.
#[test]
fn ignore_refuses_a_run_whose_project_folder_is_another_one_now() {
    let project = Project::new();
    let settings = fs::read_to_string(project.repo.join("pyproject.toml")).unwrap();
    project.write(
        "pyproject.toml",
        &settings.replace("[\".\"]", "[\".\", \"app\"]"),
    );
    project.write("app/price.py", PRICE);
    project.write("tests/test_price.py", PRICE_TESTS);
    let report = audited(&project, &["app/price.py"]);
    let number = survivor(&report, "amount >= 100").to_string();
    project.write("app/pyproject.toml", "");
    let (code, out, err) = ignore(&project, &report, &[&number, "--reason", REASON]);
    assert_eq!((code, out.as_str()), (1, ""), "{err}");
    assert!(err.contains("audit") && err.contains("again"), "{err}");
    assert!(err.contains("nothing is written"), "{err}");
    assert!(!project.repo.join(".chaos").exists());
    assert!(!project.repo.join("app/.chaos").exists());
}

#[test]
fn ignore_refuses_a_run_whose_root_was_edited() {
    let project = Project::priced();
    let report = audited(&project, &["price.py"]);
    let number = survivor(&report, "amount >= 100").to_string();
    let id = report["run"].as_str().unwrap();
    let path = project.base().join(format!(".cache/chaos/runs/{id}.json"));
    let saved = fs::read_to_string(&path).unwrap();
    let repo = format!("\"root\":{:?}", project.repo.display().to_string());
    let wide = format!("\"root\":{:?}", project.base().display().to_string());
    assert!(saved.contains(&repo), "{saved}");
    fs::write(&path, saved.replace(&repo, &wide)).unwrap();
    let (code, _, err) = ignore(&project, &report, &[&number, "--reason", REASON]);
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("nothing is written"), "{err}");
    assert!(!project.base().join(".chaos").exists());
    assert!(!project.repo.join(".chaos").exists());
}

/// So that `--remove` can name them by the numbers of the newest run.
#[test]
fn a_run_where_every_change_is_ignored_is_saved() {
    let project = Project::priced();
    project.write("lonely.py", "def twice(a):\n    return a * 2\n");
    let report = audited(&project, &["lonely.py"]);
    let unreached = report["not_reached_mutants"].as_array().unwrap();
    let numbers: Vec<String> = unreached.iter().map(|m| m["number"].to_string()).collect();
    assert_eq!(
        numbers.len() as u64,
        report["mutants"].as_u64().unwrap(),
        "{report}"
    );
    let mut args: Vec<&str> = numbers.iter().map(String::as_str).collect();
    args.extend(["--reason", REASON]);
    let (code, _, err) = ignore(&project, &report, &args);
    assert_eq!(code, 0, "{err}");
    let again = audited(&project, &["lonely.py"]);
    assert_eq!(again["not_scored"]["ignored"], again["mutants"], "{again}");
    assert!(again["run"].is_string(), "{again}");
    let first: u64 = numbers[0].parse().unwrap();
    assert_eq!(
        result_in(&project, &again, first)["ignored"]["reason"],
        REASON
    );
    let (code, _, err) = ignore(&project, &again, &[&numbers[0], "--remove"]);
    assert_eq!(code, 0, "{err}");
}

#[test]
fn the_ignore_file_keeps_its_mode_and_leaves_no_other_file() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let project = Project::priced();
    let report = audited(&project, &["price.py"]);
    let number = survivor(&report, "amount >= 100").to_string();
    let (code, _, err) = ignore(&project, &report, &[&number, "--reason", REASON]);
    assert_eq!(code, 0, "{err}");
    let mode = || {
        fs::metadata(ignored_file(&project))
            .unwrap()
            .permissions()
            .mode()
            & 0o777
    };
    // Read without setting it, which would change it for the other tests for a moment.
    let status = fs::read_to_string("/proc/self/status").unwrap();
    let umask = status
        .lines()
        .find_map(|l| l.strip_prefix("Umask:"))
        .unwrap();
    let umask = u32::from_str_radix(umask.trim(), 8).unwrap();
    assert_eq!(mode(), 0o666 & !umask, "a new file");
    fs::set_permissions(ignored_file(&project), fs::Permissions::from_mode(0o600)).unwrap();
    // What a killed `ignore` leaves is replaced, never followed.
    let elsewhere = project.base().join("elsewhere");
    fs::write(&elsewhere, "x").unwrap();
    symlink(&elsewhere, project.repo.join(".chaos/.ignored.json.new")).unwrap();
    let (code, _, err) = ignore(&project, &report, &[&number, "--reason", "Another reason."]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(mode(), 0o600);
    assert_eq!(fs::read_to_string(&elsewhere).unwrap(), "x");
    let names = fs::read_dir(project.repo.join(".chaos")).unwrap().count();
    assert_eq!(names, 1, "only the file");
}

#[test]
fn list_shows_ignored_changes_as_ignored() {
    let project = Project::priced();
    let report = audited(&project, &["price.py"]);
    let number = survivor(&report, "amount >= 100").to_string();
    let (code, _, err) = ignore(&project, &report, &[&number, "--reason", REASON]);
    assert_eq!(code, 0, "{err}");
    let (code, out, err) = run(&project, &["audit", "price.py", "--list"]);
    assert_eq!(code, 0, "{err}");
    assert!(
        out.starts_with("price.py   32 mutants, no test run\n"),
        "{out}"
    );
    let rows = listed(&out);
    // It covered this one, which is there again.
    let covered = "line 6 number 100 -> 100 - 1";
    assert!(rows.iter().any(|r| r == covered), "{out}");
    let row = "line 6 boundary amount > 100 -> amount >= 100";
    assert!(!rows.iter().any(|r| r == row), "not as one to test: {out}");
    let at = rows
        .iter()
        .position(|r| r == "Ignored 1, which .chaos/ignored.json sets aside:");
    assert_eq!(
        rows[at.expect(&out) + 1],
        format!("{row} {REASON}"),
        "{out}"
    );
    let (code, json, err) = run(&project, &["audit", "price.py", "--list", "--json"]);
    assert_eq!(code, 0, "{err}");
    let json: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(json["mutants"].as_array().unwrap().len(), 32, "{json}");
    let ignored = json["ignored"].as_array().unwrap();
    assert_eq!(ignored.len(), 1, "{json}");
    assert_eq!(ignored[0]["replacement"], "amount >= 100");
    assert_eq!(ignored[0]["reason"], REASON);
}

#[test]
fn ignoring_from_a_run_whose_file_changed_says_so() {
    let project = Project::priced();
    let report = audited(&project, &["price.py"]);
    let number = survivor(&report, "amount >= 100").to_string();
    project.write("price.py", &PRICE.replace("amount > 100", "amount > 200"));
    let (code, _, err) = ignore(&project, &report, &[&number, "--reason", REASON]);
    assert_eq!(code, 0, "{err}");
    assert!(err.starts_with("chaos: "), "{err}");
    assert!(err.contains("changed since run"), "{err}");
    assert!(err.contains(&format!("#{number}")), "{err}");
    // Unchanged, it says nothing.
    project.write("price.py", PRICE);
    let (code, _, err) = ignore(&project, &report, &[&number, "--reason", REASON]);
    assert_eq!((code, err.as_str()), (0, ""), "{err}");
}

#[test]
fn a_run_whose_file_is_gone_says_how_to_remove_its_entries() {
    let project = Project::priced();
    let report = audited(&project, &["price.py"]);
    let number = survivor(&report, "amount >= 100").to_string();
    let (code, _, err) = ignore(&project, &report, &[&number, "--reason", REASON]);
    assert_eq!(code, 0, "{err}");
    let written = fs::read_to_string(ignored_file(&project)).unwrap();
    fs::remove_file(project.repo.join("price.py")).unwrap();
    let (code, out, err) = ignore(&project, &report, &[&number, "--remove"]);
    assert_eq!((code, out.as_str()), (1, ""), "{err}");
    let path = ignored_file(&project).display().to_string();
    assert!(err.contains(&path) && err.contains("by hand"), "{err}");
    assert_eq!(fs::read_to_string(ignored_file(&project)).unwrap(), written);
}

/// `price.py` in a repository, with everything committed.
fn committed() -> Project {
    let project = Project::priced();
    for args in [
        &["init", "-q"][..],
        &["add", "-A"],
        &["commit", "-q", "-m", "start"],
    ] {
        common::git(&project.repo, args);
    }
    project
}

fn commit_all(project: &Project, message: &str) {
    common::git(&project.repo, &["add", "-A"]);
    common::git(&project.repo, &["commit", "-q", "-m", message]);
}

/// The lines of every mutant that a report names.
fn lines_named(report: &serde_json::Value) -> Vec<u64> {
    let mut lines: Vec<u64> = (report["survivors"].as_array().unwrap().iter())
        .chain(report["not_reached_mutants"].as_array().unwrap())
        .map(|m| m["line"].as_u64().unwrap())
        .collect();
    lines.sort_unstable();
    lines.dedup();
    lines
}

fn listed_lines(project: &Project, args: &[&str]) -> Vec<u64> {
    let (code, json, err) = run(
        project,
        &[&["audit", "price.py", "--list", "--json"], args].concat(),
    );
    assert_eq!(code, 0, "{err}");
    let json: serde_json::Value = serde_json::from_str(&json).unwrap();
    let mutants = json["mutants"].as_array().unwrap().iter();
    mutants.map(|m| m["line"].as_u64().unwrap()).collect()
}

#[test]
fn only_mutants_on_changed_lines_run() {
    let project = committed();
    project.write("price.py", &PRICE.replace("amount - 10", "(amount - 10)"));
    // Those on line 7, and the `if` of line 6 as a whole, which reaches line 7.
    let changed = [&[6][..], &listed_lines(&project, &["--lines", "7"])].concat();
    assert!(changed.len() > 1);
    assert_eq!(listed_lines(&project, &["--diff-base", "HEAD"]), changed);
    let report = audited(&project, &["price.py", "--diff-base", "HEAD"]);
    assert_eq!(
        report["mutants"].as_u64().unwrap(),
        changed.len() as u64,
        "{report}"
    );
    assert_eq!(report["lines"], serde_json::Value::Null);
    assert_eq!(
        report["changed_lines"],
        serde_json::json!([{"from": 7, "to": 7}])
    );
    assert_eq!(report["diff_base"], "HEAD");
    assert!(
        lines_named(&report).iter().all(|l| *l == 6 || *l == 7),
        "{report}"
    );
    let id = report["run"].as_str().unwrap();
    let saved = saved_run(&project, id);
    assert_eq!(saved["complete"], false);
    // So that a later command can tell which part of the file it was.
    assert_eq!(
        saved["limit"],
        serde_json::json!({"lines": null, "diff_base": "HEAD", "changed_lines": [{"from": 7, "to": 7}]})
    );
    let (code, text, err) = run(&project, &["audit", "price.py", "--diff-base", "HEAD"]);
    assert_eq!(code, 0, "{err}");
    assert!(
        text.contains("\nOnly the lines changed since HEAD were audited: 7.\n"),
        "{text}"
    );
    // A check of the run tests what it missed, and nothing else.
    let checked = verified(&project, &report, &[]);
    let missed = report["survived"].as_u64().unwrap() + report["not_reached"].as_u64().unwrap();
    let still = checked["still_missed"].as_array().unwrap().len() as u64;
    assert_eq!(still, missed, "{checked}");
    assert_eq!(project.sandboxes(), 0);
}

#[test]
fn uncommitted_changes_count() {
    let project = committed();
    project.write("price.py", &PRICE.replace("a + b", "b + a"));
    commit_all(&project, "second");
    project.write(
        "price.py",
        &PRICE
            .replace("a + b", "b + a")
            .replace("amount - 10", "(amount - 10)"),
    );
    // The `if` of line 6 reaches line 7.
    assert_eq!(
        listed_lines(&project, &["--diff-base", "HEAD"]),
        [&[6][..], &listed_lines(&project, &["--lines", "7"])].concat()
    );
    let both = listed_lines(&project, &["--diff-base", "HEAD~1"]);
    assert!(both.contains(&2) && both.contains(&7), "{both:?}");
    assert!(both.iter().all(|l| [2, 6, 7].contains(l)), "{both:?}");
    // Staged counts the same.
    common::git(&project.repo, &["add", "price.py"]);
    assert_eq!(listed_lines(&project, &["--diff-base", "HEAD~1"]), both);
}

#[test]
fn an_untracked_file_counts_whole() {
    let project = committed();
    project.write("loose.py", "def twice(a):\n    return a * 2\n");
    let whole = audited(&project, &["loose.py"]);
    let report = audited(&project, &["loose.py", "--diff-base", "HEAD"]);
    assert_eq!(report["mutants"], whole["mutants"], "{report}");
    assert_eq!(report["lines"], serde_json::Value::Null);
    assert_eq!(report["changed_lines"], serde_json::Value::Null);
    assert_eq!(report["diff_base"], "HEAD");
    let (_, text, _) = run(&project, &["audit", "loose.py", "--diff-base", "HEAD"]);
    assert!(
        text.contains("\nThe file is new since HEAD, so all of it was audited.\n"),
        "{text}"
    );
}

#[test]
fn only_deleted_lines_give_no_score_and_run_nothing() {
    let project = committed();
    // A suite that fails would stop an audit, so a report means nothing ran.
    project.write(
        "tests/test_price.py",
        "def test_fails():\n    assert False\n",
    );
    let notes = format!("{PRICE}\n# One.\n# Two.\n# Three.\n");
    project.write("price.py", &notes);
    commit_all(&project, "notes");
    for (now, lines) in [
        (notes.clone(), "[]"),
        // The lines around a deletion count, and these have nothing to change on them.
        (notes.replace("# Two.\n", ""), "[{\"from\":10,\"to\":11}]"),
        // A changed line without anything to change on it.
        (format!("{notes}# A note.\n"), "[{\"from\":13,\"to\":13}]"),
    ] {
        project.write("price.py", &now);
        let (code, text, err) = run(&project, &["audit", "price.py", "--diff-base", "HEAD"]);
        assert_eq!(code, 0, "{err}");
        assert!(
            text.starts_with("price.py   no score   0 mutants   "),
            "{text}"
        );
        assert!(
            text.contains("\nNothing to change on the changed lines.\n"),
            "{text}"
        );
        assert!(!text.contains("No score"), "{text}");
        // The limit is always said, also when no line changed.
        let limit = if lines == "[]" {
            "\nNo line changed since HEAD.\n"
        } else {
            "\nOnly the lines changed since HEAD were audited: "
        };
        assert!(text.contains(limit), "{text}");
        let report = audited(&project, &["price.py", "--diff-base", "HEAD"]);
        assert_eq!(report["score"], serde_json::Value::Null);
        assert_eq!(report["run"], serde_json::Value::Null);
        assert_eq!(report["changed_lines"].to_string(), lines);
        assert_eq!(report["lines"], serde_json::Value::Null);
    }
    assert!(!project.base().join(".cache/chaos/runs").exists());
    assert_eq!(project.sandboxes(), 0);
}

#[test]
fn a_base_that_is_an_option_is_refused() {
    let project = committed();
    for base in ["--diff-base=-h", "--diff-base=--output=written"] {
        for list in [&[][..], &["--list"]] {
            let (code, out, err) = run(&project, &[&["audit", "price.py", base], list].concat());
            assert_eq!((code, out.as_str()), (1, ""), "{err}");
            assert!(err.contains("starts with `-`"), "{err}");
        }
    }
    assert!(!project.repo.join("written").exists());
}

#[test]
fn an_unknown_base_and_no_repository_are_clear_errors() {
    let project = committed();
    let (code, out, err) = run(&project, &["audit", "price.py", "--diff-base", "nope"]);
    assert_eq!((code, out.as_str()), (1, ""), "{err}");
    assert!(err.contains("`nope` is not a commit"), "{err}");
    let plain = Project::priced();
    let (code, out, err) = run(&plain, &["audit", "price.py", "--diff-base", "HEAD"]);
    assert_eq!((code, out.as_str()), (1, ""), "{err}");
    assert!(err.contains("not in a git repository"), "{err}");
    assert_eq!(project.sandboxes() + plain.sandboxes(), 0);
}

#[test]
fn lines_and_diff_base_together() {
    let project = committed();
    project.write(
        "price.py",
        &PRICE
            .replace("a + b", "b + a")
            .replace("amount - 10", "(amount - 10)"),
    );
    let two = listed_lines(&project, &["--lines", "2"]);
    assert_eq!(
        listed_lines(&project, &["--diff-base", "HEAD", "--lines", "1-5"]),
        two
    );
    let report = audited(
        &project,
        &["price.py", "--diff-base", "HEAD", "--lines", "1-5"],
    );
    assert_eq!(report["lines"], serde_json::json!([{"from": 1, "to": 5}]));
    let changed = serde_json::json!([{"from": 2, "to": 2}, {"from": 7, "to": 7}]);
    assert_eq!(report["changed_lines"], changed);
    assert_eq!(report["mutants"].as_u64().unwrap(), two.len() as u64);
    let (_, text, _) = run(
        &project,
        &["audit", "price.py", "--diff-base", "HEAD", "--lines", "1-5"],
    );
    assert!(text.contains(&format!("\n{BOTH}1-5.\n")), "{text}");
    let (code, text, err) = run(
        &project,
        &["audit", "price.py", "--diff-base", "HEAD", "--lines", "3-5"],
    );
    assert_eq!(code, 0, "{err}");
    assert!(
        text.contains("\nNo change on the changed lines starts on lines 3-5.\n"),
        "{text}"
    );
    assert!(text.contains(&format!("\n{BOTH}3-5.\n")), "{text}");
}

/// The limit line of `price.py` changed on lines 2 and 7, with `--lines`.
const BOTH: &str = "Only the lines changed since HEAD were audited: 2, 7, and of those changes only the ones that start on lines ";

/// `--lines` on the first line of a statement that a change further down reaches: the changes
/// tested are named with both limits, never as a whole file.
#[test]
fn lines_on_a_statement_that_reaches_a_changed_line() {
    let project = committed();
    let text = "def f(a, b):\n    if a:\n        return 1\n    return b\n";
    project.write("g.py", text);
    commit_all(&project, "g");
    project.write("g.py", &text.replace("return 1", "return 2"));
    let report = audited(&project, &["g.py", "--diff-base", "HEAD", "--lines", "2"]);
    assert!(report["mutants"].as_u64().unwrap() > 0, "{report}");
    assert_eq!(report["lines"], serde_json::json!([{"from": 2, "to": 2}]));
    assert_eq!(
        report["changed_lines"],
        serde_json::json!([{"from": 3, "to": 3}])
    );
    assert_eq!(report["diff_base"], "HEAD");
    let (code, text, err) = run(
        &project,
        &["audit", "g.py", "--diff-base", "HEAD", "--lines", "2"],
    );
    assert_eq!(code, 0, "{err}");
    assert!(
        text.contains("\nOnly the lines changed since HEAD were audited: 3, and of those changes only the ones that start on line 2.\n"),
        "{text}"
    );
}

/// The lines and replacements of the mutants that `--list` shows for `file`.
fn listed_changes(project: &Project, file: &str, args: &[&str]) -> Vec<(u64, String)> {
    let (code, json, err) = run(
        project,
        &[&["audit", file, "--list", "--json"], args].concat(),
    );
    assert_eq!(code, 0, "{err}");
    let json: serde_json::Value = serde_json::from_str(&json).unwrap();
    let mutants = json["mutants"].as_array().unwrap().iter();
    let change = |m: &serde_json::Value| {
        let line = m["line"].as_u64().unwrap();
        (line, m["replacement"].as_str().unwrap().to_string())
    };
    mutants.map(change).collect()
}

/// A change on a later line of a statement tests what starts on an earlier one.
#[test]
fn a_change_on_a_later_line_tests_the_whole_statement() {
    let project = committed();
    let files = [
        (
            "sum.py",
            "def total(x):\n    return (x\n            + 1)\n",
            ("+ 1)", "- 1)"),
        ),
        (
            "logic.py",
            "def both(a, b):\n    return (a\n            and not b)\n",
            ("and not b", "and b"),
        ),
        (
            "sum.ts",
            "export function total(x: number) {\n  return (x\n    + 1);\n}\n",
            ("+ 1)", "- 1)"),
        ),
    ];
    for (file, text, _) in files {
        project.write(file, text);
    }
    commit_all(&project, "statements");
    for (file, text, (from, to)) in files {
        project.write(file, &text.replace(from, to));
        let all = listed_changes(&project, file, &[]);
        let changed = listed_changes(&project, file, &["--diff-base", "HEAD"]);
        // Every mutant that reaches line 3, also those that start on line 2.
        let on_2: Vec<&(u64, String)> = changed.iter().filter(|(l, _)| *l == 2).collect();
        assert!(!on_2.is_empty(), "{file}: {changed:?}");
        assert!(changed.iter().all(|c| all.contains(c)), "{file}");
        let operator = if file.starts_with("logic") {
            "or "
        } else {
            "+"
        };
        assert!(
            on_2.iter().any(|(_, r)| r.contains(operator)),
            "{file}: {changed:?}"
        );
        // `--lines` still goes by the line a mutant starts on.
        let third = listed_changes(&project, file, &["--lines", "3"]);
        assert!(third.iter().all(|(l, _)| *l == 3), "{file}: {third:?}");
    }
}

#[test]
fn deleted_lines_test_the_code_around_them() {
    let project = committed();
    // The blank lines between the functions go: lines 2 and 3 are the ones around them now.
    project.write(
        "price.py",
        &PRICE.replace("\n\n\ndef discount", "\ndef discount"),
    );
    let around = listed_lines(&project, &["--diff-base", "HEAD"]);
    assert_eq!(around, listed_lines(&project, &["--lines", "2-3"]));
    assert!(!around.is_empty());
}

// Reusing earlier results.

/// The file outside the project that the tests of `counted` write a line to each time they run.
fn counter(project: &Project) -> std::path::PathBuf {
    project.base().join("count")
}

/// How often the tests of `counted` have run.
fn tests_ran(project: &Project) -> usize {
    fs::read_to_string(counter(project)).map_or(0, |text| text.lines().count())
}

/// `price.py` with a test that counts its runs, and others that leave the boundary at 100 open.
fn counted() -> Project {
    let project = Project::priced();
    let tests = format!(
        "{PRICE_TESTS}\n\ndef test_counted():\n    with open({:?}, 'a') as f:\n        f.write('x\\n')\n",
        counter(&project).display().to_string()
    );
    project.write("tests/test_price.py", &tests);
    project
}

/// The same for `price.ts`.
fn counted_typescript() -> Project {
    let project = Project::priced_typescript();
    let tests = format!(
        "import {{ appendFileSync }} from 'node:fs';\n{PRICE_TS_TESTS}\ntest('counted', () => {{\n  appendFileSync({:?}, 'x\\n');\n}});\n",
        counter(&project).display().to_string()
    );
    project.write("price.test.ts", &tests);
    project
}

/// An audit as JSON that may reuse what earlier ones found, with these variables set.
fn reusing(project: &Project, args: &[&str], env: &[(&str, &str)]) -> serde_json::Value {
    let mut command = project.chaos(&[&["audit", "--json"], args].concat());
    for (name, value) in env {
        command.env(name, value);
    }
    let output = command.output().unwrap();
    let err = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{err}");
    serde_json::from_slice(&output.stdout).unwrap()
}

fn reused(report: &serde_json::Value) -> u64 {
    report["reused"].as_u64().unwrap()
}

#[test]
fn the_second_audit_starts_no_test() {
    for (project, file) in [(counted(), "price.py"), (counted_typescript(), "price.ts")] {
        let first = reusing(&project, &[file], &[]);
        let ran = tests_ran(&project);
        assert!(ran > 0, "{first}");
        assert_eq!(reused(&first), 0, "{first}");
        let second = reusing(&project, &[file], &[]);
        assert_eq!(tests_ran(&project), ran, "{second}");
        assert_eq!(project.sandboxes(), 0);
        let n = reused(&second);
        assert!(n > 0, "{second}");
        for field in [
            "score",
            "mutants",
            "killed",
            "timed_out",
            "survived",
            "not_reached",
        ] {
            assert_eq!(second[field], first[field], "{field}: {second}");
        }
        assert_eq!(second["survivors"], first["survivors"], "{second}");
        // Each result says which run measured it, and the audit is a run of its own.
        let from = second["reused_from"].as_array().unwrap();
        assert_eq!(from.len() as u64, n, "{second}");
        assert!(from.iter().all(|r| r["run"] == first["run"]), "{second}");
        assert_ne!(second["run"], first["run"]);
        // A result reused again still names the run that measured it.
        let (code, text, err) = run_reusing(&project, &["audit", file]);
        assert_eq!(code, 0, "{err}");
        let line = format!(
            "\n{n} of {n} results come from an earlier audit of the same code and tests. From run {}.\n",
            first["run"].as_str().unwrap()
        );
        assert!(text.contains(&line), "{text}");
        assert_eq!(tests_ran(&project), ran);
    }
}

/// Audits twice, with `change` in between, and checks that every result was measured again.
fn runs_everything_again(
    project: &Project,
    env: &[(&str, &str)],
    change: impl FnOnce(),
    env_after: &[(&str, &str)],
) {
    let file = if project.repo.join("price.ts").exists() {
        "price.ts"
    } else {
        "price.py"
    };
    let first = reusing(project, &[file], env);
    let ran = tests_ran(project);
    change();
    let again = reusing(project, &[file], env_after);
    assert!(tests_ran(project) > ran, "{again}");
    assert_eq!(reused(&again), 0, "{again}");
    assert_eq!(again["killed"], first["killed"], "{again}");
}

/// What makes a test fail can be outside of the project, where nothing shows that it is repaired.
#[test]
fn what_was_missed_beside_a_failing_test_is_measured_again() {
    let project = Project::priced();
    let ready = project.repo.parent().unwrap().join("ready");
    let needs = AT_THE_LIMIT.replacen(
        "():\n",
        &format!("():\n    assert __import__('os').path.exists({ready:?})\n"),
        1,
    );
    assert!(needs.contains("exists"));
    project.write("tests/test_price.py", &format!("{PRICE_TESTS}{needs}"));
    let warnings = |report: &serde_json::Value| {
        let notes = report["notes"].as_array().unwrap().iter();
        let notes = notes.filter(|note| note.as_str().unwrap().contains("without any change"));
        notes.count()
    };
    let first = reusing(&project, &["price.py"], &[]);
    assert_eq!(first["failing_tests"][0], "tests/test_price.py::test_limit");
    // However often: the warning is told once, by the audit itself.
    for _ in 0..2 {
        let again = reusing(&project, &["price.py"], &[]);
        assert_eq!(reused(&again), again["killed"], "{again}");
        assert_eq!(warnings(&again), warnings(&first), "{again}");
        assert_eq!(again["failing_tests"], first["failing_tests"]);
    }
    fs::write(&ready, "").unwrap();
    let repaired = reusing(&project, &["price.py"], &[]);
    assert!(repaired.get("possible").is_none(), "{repaired}");
    assert!(repaired.get("failing_tests").is_none(), "{repaired}");
    assert_eq!(warnings(&repaired), 0, "{repaired}");
    let killed = |report: &serde_json::Value| report["killed"].as_u64().unwrap();
    assert!(killed(&repaired) > killed(&first), "{repaired}");
    // Now that all of them work, everything is used again.
    let last = reusing(&project, &["price.py"], &[]);
    assert!(reused(&last) > killed(&last), "{last}");
}

#[test]
fn a_changed_test_runs_everything_again() {
    let project = counted();
    let tests = fs::read_to_string(project.repo.join("tests/test_price.py")).unwrap();
    let change = || project.write("tests/test_price.py", &format!("{tests}# A note.\n"));
    runs_everything_again(&project, &[], change, &[]);
}

#[test]
fn a_changed_helper_runs_everything_again() {
    let project = counted();
    project.write("tests/conftest.py", "LIMIT = 100\n");
    let change = || project.write("tests/conftest.py", "LIMIT = 101\n");
    runs_everything_again(&project, &[], change, &[]);
}

#[test]
fn a_changed_chaos_toml_runs_everything_again() {
    let project = counted();
    let settings = fs::read_to_string(project.repo.join("chaos.toml")).unwrap();
    let change = || project.write("chaos.toml", &format!("{settings}# A note.\n"));
    runs_everything_again(&project, &[], change, &[]);
}

#[test]
fn a_changed_lock_file_runs_everything_again() {
    let project = counted();
    project.write("uv.lock", "version = 1\n");
    let change = || project.write("uv.lock", "version = 2\n");
    runs_everything_again(&project, &[], change, &[]);
}

#[test]
fn another_version_of_an_installed_package_runs_everything_again() {
    let project = counted();
    let site = project.base().join("lib/site-packages");
    fs::create_dir_all(site.join("fake-1.0.dist-info")).unwrap();
    let path = site.display().to_string();
    let env = [("PYTHONPATH", path.as_str())];
    let change = || {
        fs::rename(
            site.join("fake-1.0.dist-info"),
            site.join("fake-1.1.dist-info"),
        )
        .unwrap();
    };
    runs_everything_again(&project, &env, change, &env);

    let project = counted_typescript();
    let package = |version: &str| {
        let text = format!(r#"{{"name": "fake", "version": "{version}"}}"#);
        project.write("node_modules/fake/package.json", &text);
    };
    package("1.0.0");
    runs_everything_again(&project, &[], || package("1.0.1"), &[]);
}

#[test]
fn an_environment_variable_runs_everything_again() {
    let project = counted();
    let env = [("CHAOS_TEST_SETTING", "1")];
    runs_everything_again(&project, &[], || {}, &env);
    // Those that differ from one terminal to the next do not count.
    let before = tests_ran(&project);
    let terminal = [
        ("CHAOS_TEST_SETTING", "1"),
        ("TERM", "dumb"),
        ("COLUMNS", "7"),
    ];
    let again = reusing(&project, &["price.py"], &terminal);
    assert_eq!(tests_ran(&project), before, "{again}");
    assert!(reused(&again) > 0, "{again}");
}

#[test]
fn a_file_changed_during_the_audit_is_not_reused() {
    let project = counted();
    let notes = project.repo.join("notes.txt");
    let tests = fs::read_to_string(project.repo.join("tests/test_price.py")).unwrap();
    let writes = format!(
        "{tests}\n\ndef test_writes_into_the_project():\n    with open({:?}, 'a') as f:\n        f.write('x\\n')\n",
        notes.display().to_string()
    );
    project.write("tests/test_price.py", &writes);
    // With more workers the copies after the first run would show the change, and stop the audit.
    let settings = fs::read_to_string(project.repo.join("chaos.toml")).unwrap();
    project.write("chaos.toml", &format!("{settings}workers = 1\n"));
    let first = reusing(&project, &["price.py"], &[]);
    let saved = saved_run(&project, first["run"].as_str().unwrap());
    assert_eq!(saved["fingerprint"], serde_json::Value::Null, "{saved}");
    let why = "This run is not saved for reuse: the project changed while the tests ran.";
    assert!(first["notes"].to_string().contains(why), "{first}");
    let ran = tests_ran(&project);
    let again = reusing(&project, &["price.py"], &[]);
    assert!(tests_ran(&project) > ran, "{again}");
    assert_eq!(reused(&again), 0, "{again}");
}

#[test]
fn a_narrow_audit_helps_a_later_full_one() {
    let project = counted();
    let narrow = reusing(&project, &["price.py", "--lines", "2"], &[]);
    let measured = ["killed", "survived", "not_reached"].map(|f| narrow[f].as_u64().unwrap());
    let measured: u64 = measured.iter().sum();
    assert!(measured > 0, "{narrow}");
    let ran = tests_ran(&project);
    let full = reusing(&project, &["price.py"], &[]);
    assert_eq!(reused(&full), measured, "{full}");
    // The rest of the file had to be tested.
    assert!(tests_ran(&project) > ran, "{full}");
    let fresh = reusing(&project, &["price.py", "--fresh"], &[]);
    for field in ["killed", "survived", "not_reached"] {
        assert_eq!(full[field], fresh[field], "{field}: {full}");
    }
}

#[test]
fn an_ignored_change_does_not_cost_the_rest() {
    let project = counted();
    let first = reusing(&project, &["price.py"], &[]);
    let all = reused(&reusing(&project, &["price.py"], &[]));
    // One that covers no other change, which would have to be tested now.
    let number = survivor(&first, "a | b").to_string();
    let (code, _, err) = ignore(&project, &first, &[&number, "--reason", REASON]);
    assert_eq!(code, 0, "{err}");
    let ran = tests_ran(&project);
    let without = reusing(&project, &["price.py"], &[]);
    assert_eq!(tests_ran(&project), ran, "{without}");
    assert_eq!(reused(&without), all - 1, "{without}");
    assert_eq!(without["not_scored"]["ignored"], 1, "{without}");
    // Brought back, it has the result of the run before it was ignored, which saw the same code.
    let (code, _, err) = ignore(&project, &first, &[&number, "--remove"]);
    assert_eq!(code, 0, "{err}");
    let back = reusing(&project, &["price.py"], &[]);
    assert_eq!(tests_ran(&project), ran, "{back}");
    assert_eq!(reused(&back), all, "{back}");
    assert_eq!(back["survived"], first["survived"], "{back}");
}

#[test]
fn fresh_runs_everything() {
    let project = counted();
    let first = reusing(&project, &["price.py"], &[]);
    let ran = tests_ran(&project);
    let fresh = reusing(&project, &["price.py", "--fresh"], &[]);
    assert!(tests_ran(&project) > ran, "{fresh}");
    assert_eq!(reused(&fresh), 0, "{fresh}");
    assert_eq!(fresh["killed"], first["killed"], "{fresh}");
    // What it measured can be used later.
    let ran = tests_ran(&project);
    let later = reusing(&project, &["price.py"], &[]);
    assert_eq!(tests_ran(&project), ran, "{later}");
    let from = later["reused_from"].as_array().unwrap();
    assert!(from.iter().all(|r| r["run"] == fresh["run"]), "{later}");
    // `--list` runs nothing, so there is nothing to test again.
    let (code, _, err) = run_reusing(&project, &["audit", "price.py", "--list", "--fresh"]);
    assert_eq!(code, 1, "{err}");
}

// Triage: several files in one go.

const TAX: &str = "def tax(amount):\n    return amount * 2\n";

/// A triage as JSON, with its exit code and stderr.
fn triage_json(project: &Project, args: &[&str]) -> (i32, serde_json::Value, String) {
    let (code, out, err) = run(project, &[&["triage", "--json"], args].concat());
    let json = serde_json::from_str(&out).unwrap_or(serde_json::Value::Null);
    (code, json, err)
}

fn rows(report: &serde_json::Value) -> Vec<&str> {
    let rows = report["files"].as_array().unwrap().iter();
    rows.map(|row| row["file"].as_str().unwrap()).collect()
}

fn row<'a>(report: &'a serde_json::Value, file: &str) -> &'a serde_json::Value {
    let mut rows = report["files"].as_array().unwrap().iter();
    rows.find(|row| row["file"] == file).unwrap()
}

#[test]
fn triage_puts_the_weakest_file_first() {
    let project = Project::priced();
    project.write("tax.py", TAX);
    let (code, out, err) = run(&project, &["triage", "."]);
    assert_eq!(code, 0, "{err}");
    let (tax, price) = (out.find("tax.py").unwrap(), out.find("price.py").unwrap());
    assert!(tax < price, "{out}");
    assert!(out.contains("weakest first"), "{out}");
    let (code, report, err) = triage_json(&project, &["."]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(rows(&report), ["tax.py", "price.py"], "{report}");
    assert_eq!(row(&report, "tax.py")["score"], 0, "{report}");
    let price = row(&report, "price.py");
    assert_eq!(price["worst"]["original"], "amount > 100", "{report}");
    assert_eq!(report["partial"], false, "{report}");
    // Each row has its own run, which `verify` takes as that of any audit.
    let id = price["run"].as_str().unwrap();
    let (code, out, err) = run(&project, &["verify", id]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("still missed"), "{out}");
}

/// A row tells how many of its results an earlier audit measured, in the text and the JSON.
#[test]
fn a_second_triage_tells_what_it_reused() {
    let project = Project::priced();
    project.write("tax.py", TAX);
    let triage = |args: &[&str]| run_reusing(&project, &[&["triage"], args].concat());
    let (code, _, err) = triage(&["."]);
    assert_eq!(code, 0, "{err}");
    let (code, out, err) = triage(&[".", "--json"]);
    assert_eq!(code, 0, "{err}");
    let report: serde_json::Value = serde_json::from_str(&out).unwrap();
    let price = row(&report, "price.py");
    let measured = ["survived", "not_reached"]
        .iter()
        .map(|key| price[key].as_u64().unwrap())
        .sum::<u64>();
    let reused = price["reused"].as_u64().unwrap();
    assert!(reused >= measured && reused > 0, "{report}");
    let (code, out, err) = triage(&["."]);
    assert_eq!(code, 0, "{err}");
    let line = out
        .lines()
        .find(|line| line.starts_with("price.py"))
        .unwrap();
    assert!(line.contains(&format!("   {reused} reused")), "{out}");
}

/// Each file of a triage gets a share of the time that differs from one triage to the next. A
/// time limit only decides when an audit stops, so the next triage still reuses.
#[test]
fn a_triage_with_its_own_time_limit_reuses_the_one_before() {
    let project = Project::priced();
    project.write("tax.py", TAX);
    let triage = |args: &[&str]| run_reusing(&project, &[&["triage"], args].concat());
    // 400 seconds for two files: the first gets about 200, below the 300 of the project, less
    // what the triage took before it.
    let (code, _, err) = triage(&[".", "--time-limit", "400"]);
    assert_eq!(code, 0, "{err}");
    let (code, out, err) = triage(&[".", "--time-limit", "400", "--json"]);
    assert_eq!(code, 0, "{err}");
    let report: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert!(
        row(&report, "price.py")["reused"].as_u64().unwrap() > 0,
        "{report}"
    );
}

/// A run whose time ran out is partial, so a later audit with more time uses only the changes
/// it caught: what it reported as survived or not reached is tested again.
#[test]
fn a_run_that_ran_out_of_time_lends_only_its_kills() {
    let project = Project::priced();
    let python = common::python().display().to_string();
    let settings = format!("python = {python:?}\nworkers = 1\ntime_limit = 300\n");
    project.write("chaos.toml", &settings);
    project.write(
        "tests/conftest.py",
        "import time\nimport pytest\n\n\n@pytest.fixture(autouse=True)\ndef slow():\n    time.sleep(0.4)\n    yield\n",
    );
    let short = reusing(&project, &["price.py", "--time-limit", "8"], &[]);
    assert_eq!(short["partial"], true, "{short}");
    let killed = short["killed"].as_u64().unwrap();
    assert!(killed > 0, "{short}");
    let long = reusing(&project, &["price.py"], &[]);
    assert_eq!(reused(&long), killed, "{long}");
    assert_eq!(long["partial"], false, "{long}");
}

/// An audit that reuses everything says what the run it reused from said: that no test loads the
/// file, instead of the hint about assertions.
#[test]
fn a_reused_report_still_says_that_no_test_loads_the_file() {
    let project = Project::priced();
    project.write("tax.py", TAX);
    let first = reusing(&project, &["tax.py"], &[]);
    assert_eq!(first["no_test_loads_file"], true, "{first}");
    let second = reusing(&project, &["tax.py"], &[]);
    assert_eq!(
        reused(&second),
        second["mutants"].as_u64().unwrap(),
        "{second}"
    );
    assert_eq!(second["no_test_loads_file"], true, "{second}");
    let (code, out, err) = run_reusing(&project, &["audit", "tax.py"]);
    assert_eq!(code, 0, "{err}");
    assert!(!out.contains("Nothing was caught"), "{out}");
}

/// Without a fingerprint nothing is reused or saved for reuse, and the report says why.
#[test]
fn a_project_without_a_fingerprint_says_why_it_reuses_nothing() {
    let project = Project::priced();
    let outside = project.base().join("elsewhere");
    fs::create_dir_all(&outside).unwrap();
    std::os::unix::fs::symlink(&outside, project.repo.join("data")).unwrap();
    for _ in 0..2 {
        let report = reusing(&project, &["price.py"], &[]);
        assert_eq!(reused(&report), 0, "{report}");
        let notes = report["notes"].to_string();
        assert!(
            notes.contains("Results are not reused or saved for reuse"),
            "{notes}"
        );
        assert!(
            notes.contains("links to a folder outside the project"),
            "{notes}"
        );
    }
}

#[test]
fn one_broken_file_does_not_stop_the_rest() {
    let project = Project::priced();
    project.write("broken.py", "def broken(:\n    pass\n");
    let (code, report, err) = triage_json(&project, &["."]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(rows(&report), ["price.py"], "{report}");
    let failed = report["failed"].as_array().unwrap();
    assert_eq!(failed.len(), 1, "{report}");
    assert_eq!(
        failed[0]["files"],
        serde_json::json!(["broken.py"]),
        "{report}"
    );
    let (code, out, _) = run(&project, &["triage", "."]);
    assert_eq!(code, 0);
    assert!(out.contains("Could not be audited"), "{out}");
}

#[test]
fn triage_tells_the_same_failure_once() {
    let project = Project::priced();
    fs::remove_file(project.repo.join("price.py")).unwrap();
    fs::remove_dir_all(project.repo.join("tests")).unwrap();
    project.write("tests/test_nothing.py", "def test_nothing():\n    pass\n");
    for name in ["one.py", "two.py"] {
        project.write(name, "def broken(:\n    pass\n");
    }
    // When every file failed, the triage could not do what it was asked: exit code 1.
    let (code, out, err) = run(&project, &["triage", "."]);
    assert_eq!(code, 1, "{out}");
    assert!(err.contains("one.py") && err.contains("two.py"), "{err}");
    project.write("price.py", common::project::PRICE);
    project.write("tests/test_price.py", PRICE_TESTS);
    let (code, report, err) = triage_json(&project, &["."]);
    assert_eq!(code, 0, "{err}");
    let failed = report["failed"].as_array().unwrap();
    assert_eq!(failed.len(), 1, "{report}");
    assert_eq!(failed[0]["files"], serde_json::json!(["one.py", "two.py"]));
    let (_, out, _) = run(&project, &["triage", "."]);
    let reason = failed[0]["reason"].as_str().unwrap();
    assert_eq!(out.matches(reason).count(), 1, "{out}");
}

#[test]
fn triage_counts_and_names_the_files_over_the_limit() {
    let project = Project::priced();
    project.write("tax.py", TAX);
    let (code, report, err) = triage_json(&project, &[".", "--max-files", "1"]);
    assert_eq!(code, 0, "{err}");
    // The file with the most mutants goes first.
    assert_eq!(rows(&report), ["price.py"], "{report}");
    assert_eq!(
        report["left_out"],
        serde_json::json!(["tax.py"]),
        "{report}"
    );
    let (_, out, _) = run(&project, &["triage", ".", "--max-files", "1"]);
    assert!(out.contains("1 more file"), "{out}");
    assert!(out.contains("--max-files"), "{out}");
}

#[test]
fn triage_shares_the_time() {
    let project = Project::priced();
    // Audited first, as it has more changes than `price.py`: its tests never end.
    project.write(
        "a_slow.py",
        "def slow(x):\n    return x * 2 + x * 3 - x * 4 + x * 5 - x // 6 + x % 7\n",
    );
    project.write(
        "tests/test_a_slow.py",
        "import time\nfrom a_slow import slow\n\n\ndef test_slow():\n    time.sleep(1000)\n    assert slow(1) == 7\n",
    );
    let began = Instant::now();
    let (code, report, err) = triage_json(&project, &[".", "--time-limit", "40"]);
    assert_eq!(code, 0, "{err}");
    assert!(began.elapsed() < Duration::from_secs(70), "{report}");
    let price = row(&report, "price.py");
    assert!(price["score"].is_u64(), "{report}");
    assert_eq!(price["partial"], false, "{report}");
    // The slow file has its share and no more: a partial row or a failure, never silence.
    let failed = report["failed"].as_array().unwrap();
    let slow_failed = failed
        .iter()
        .any(|f| f["files"] == serde_json::json!(["a_slow.py"]));
    let slow_partial =
        rows(&report).contains(&"a_slow.py") && row(&report, "a_slow.py")["partial"] == true;
    assert!(slow_failed || slow_partial, "{report}");
    assert_eq!(project.sandboxes(), 0);
}

#[test]
fn diff_base_takes_the_changed_files_and_lines() {
    let project = Project::priced();
    project.write("tax.py", TAX);
    project.write(".gitignore", "__pycache__/\n");
    common::git(&project.repo, &["init", "-q"]);
    common::git(&project.repo, &["add", "-A"]);
    common::git(&project.repo, &["commit", "-q", "-m", "start"]);
    project.write(
        "price.py",
        &common::project::PRICE.replace("a + b", "b + a"),
    );
    let (code, report, err) = triage_json(&project, &[".", "--diff-base", "HEAD"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(rows(&report), ["price.py"], "{report}");
    let (_, whole, _) = triage_json(&project, &["price.py"]);
    let changed = row(&report, "price.py")["mutants"].as_u64().unwrap();
    let all = row(&whole, "price.py")["mutants"].as_u64().unwrap();
    assert!(changed > 0 && changed < all, "{report}\n{whole}");
    assert_eq!(report["diff_base"], "HEAD", "{report}");
}

#[test]
fn python_and_typescript_together() {
    let project = Project::priced_typescript();
    project.write(
        "chaos.toml",
        &format!(
            "python = {:?}\nworkers = 1\ntime_limit = 300\n",
            common::python().display().to_string()
        ),
    );
    project.write("price.py", common::project::PRICE);
    project.write("tests/test_price.py", PRICE_TESTS);
    let (code, report, err) = triage_json(&project, &["."]);
    assert_eq!(code, 0, "{err}");
    let mut found = rows(&report);
    found.sort_unstable();
    assert_eq!(found, ["price.py", "price.ts"], "{report}");
    for file in ["price.py", "price.ts"] {
        assert!(row(&report, file)["score"].is_u64(), "{report}");
        assert!(row(&report, file)["run"].is_string(), "{report}");
    }
}

#[test]
fn triage_names_ignored_entries_of_files_that_are_gone() {
    let project = Project::priced();
    fs::remove_file(project.repo.join("price.py")).unwrap();
    project.write("notes.py", "\"\"\"Only words.\"\"\"\n");
    project.write(
        ".chaos/ignored.json",
        r#"{"version": 1, "ignored": [{"file": "old.py", "function": "f", "statement": "return a + b", "mutator": "arithmetic", "original": "+", "replacement": "-", "occurrence": 1, "of": 1, "reason": "never reached"}]}"#,
    );
    let (code, report, err) = triage_json(&project, &["."]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(report["nothing_to_change"], 1, "{report}");
    let notes = report["notes"].to_string();
    assert!(
        notes.contains("old.py") && notes.contains("no longer exists"),
        "{report}"
    );
    // Never removed: the file is changed only by `ignore`.
    let text = fs::read_to_string(project.repo.join(".chaos/ignored.json")).unwrap();
    assert!(text.contains("old.py"), "{text}");
}

#[test]
fn a_cancelled_triage_leaves_no_copy_and_no_process() {
    let project = Project::priced();
    project.write("tax.py", TAX);
    project.write(
        "tests/test_price.py",
        &format!("import time\n{PRICE_TESTS}\n\ndef test_slow():\n    time.sleep(20)\n"),
    );
    let mut command = Command::new(env!("CARGO_BIN_EXE_chaos"));
    command.args(["triage", "--fresh", "--json", "."]);
    project.env(&mut command);
    let child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let began = Instant::now();
    while project.sandboxes() == 0 {
        assert!(
            began.elapsed() < Duration::from_secs(60),
            "no sandbox appeared"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    std::thread::sleep(Duration::from_millis(1500));
    // SAFETY: the pid is that of the child that was just started.
    unsafe { libc::kill(i32::try_from(child.id()).unwrap(), libc::SIGINT) };
    let output = child.wait_with_output().unwrap();
    let err = String::from_utf8(output.stderr).unwrap();
    // What is done is reported, as partial.
    assert_eq!(output.status.code(), Some(0), "{err}");
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["partial"], true, "{report}");
    assert!(
        !report["not_run"].as_array().unwrap().is_empty(),
        "{report}"
    );
    assert_eq!(project.sandboxes(), 0);
    assert_eq!(processes_in(&project.base()), [0_i32; 0], "processes left");
}

/// Two projects: `price.py` in the usual one, and `tax.py` in a second one next to it, whose test
/// breaks `.chaos/ignored.json` of the first. `tax.py` has more changes and is audited first,
/// so `price.py` then meets an error that concerns its whole project. The name of `tax.py`.
fn breaks_the_ignored_file() -> (Project, String) {
    let project = Project::priced();
    let other = project.base().join("other");
    let file = project.repo.join(".chaos/ignored.json");
    let write = |rel: &str, text: &str| {
        let path = other.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    };
    write(
        "pyproject.toml",
        "[tool.pytest.ini_options]\npythonpath = [\".\"]\n",
    );
    write(
        "chaos.toml",
        &format!(
            "python = {:?}\ntime_limit = 300\n",
            common::python().display().to_string()
        ),
    );
    // More changes than `price.py`, so that it is audited first.
    write(
        "tax.py",
        "def tax(a):\n    return a * 2 + a * 3 - a * 4 + a * 5 - a // 6 + a % 7\n",
    );
    write(
        "tests/test_tax.py",
        &format!(
            "from tax import tax\n\n\ndef test_tax():\n    assert tax(2) == 14\n\n\ndef test_breaks():\n    import pathlib\n    p = pathlib.Path({:?})\n    p.parent.mkdir(exist_ok=True)\n    p.write_text('{{ broken')\n",
            file.display().to_string()
        ),
    );
    let tax = other.join("tax.py").display().to_string();
    (project, tax)
}

#[test]
fn a_project_error_after_the_first_file_keeps_the_rows() {
    let (project, tax) = breaks_the_ignored_file();
    let other = project.base().join("other").display().to_string();
    let (code, report, err) = triage_json(&project, &[".", &other]);
    assert_eq!(code, 1, "{err}");
    assert_eq!(rows(&report), [tax.as_str()], "{report}");
    assert_eq!(report["partial"], true, "{report}");
    assert_eq!(
        report["not_run"],
        serde_json::json!(["price.py"]),
        "{report}"
    );
    assert!(
        report["error"].as_str().unwrap().contains("ignored.json"),
        "{report}"
    );
    assert!(err.contains("ignored.json"), "{err}");
    fs::remove_dir_all(project.repo.join(".chaos")).unwrap();
    let (code, out, err) = run(&project, &["triage", ".", &other]);
    assert_eq!(code, 1, "{err}");
    assert!(out.contains(&format!("{tax}   score")), "{out}");
    assert!(out.contains("ignored.json"), "{out}");
}

#[test]
fn a_short_time_limit_still_audits_the_files_it_has_time_for() {
    let project = Project::priced();
    for name in ["a.py", "b.py", "c.py"] {
        project.write(name, TAX);
    }
    // Under 10 seconds for each of the four, and enough for some of them at 10 seconds each.
    let (code, report, err) = triage_json(&project, &[".", "--time-limit", "35"]);
    assert_eq!(code, 0, "{err}");
    assert!(!rows(&report).is_empty(), "{report}");
    // Less than 10 seconds in all: nothing runs, and the text says why.
    let (code, report, err) = triage_json(&project, &[".", "--time-limit", "5"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(report["not_run"].as_array().unwrap().len(), 4, "{report}");
    assert_eq!(report["partial"], true, "{report}");
    let (_, out, _) = run(&project, &["triage", ".", "--time-limit", "5"]);
    assert!(out.contains("as the time was up"), "{out}");
    assert_eq!(project.sandboxes(), 0);
}

#[test]
fn a_time_cut_keeps_the_files_with_the_most_mutants() {
    let project = Project::priced();
    // Last by name, first by size.
    let big = format!(
        "{}\n\ndef more(a, b):\n    return a * b - 1\n",
        common::project::PRICE
    );
    project.write("zz_big.py", &big);
    // Its tests take all of its share, so that the time is up after it.
    project.write(
        "tests/test_zz_big.py",
        "import time\nimport zz_big\n\n\ndef test_big():\n    time.sleep(30)\n",
    );
    // Time for one file of at least 10 seconds, not for two.
    let (code, report, err) = triage_json(&project, &[".", "--time-limit", "12"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(
        report["not_run"],
        serde_json::json!(["price.py"]),
        "{report}"
    );
    // The big one had its turn: a row, or a failure with the reason.
    let failed = report["failed"].to_string();
    assert!(
        rows(&report) == ["zz_big.py"] || failed.contains("zz_big.py"),
        "{report}"
    );
}

/// A path with git on it and nothing else, so that this machine has no Node and no `python3`.
fn path_without_interpreters(project: &Project) -> String {
    let folder = project.base().join("nobin");
    fs::create_dir_all(&folder).unwrap();
    let git = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|dir| dir.join("git"))
        .find(|git| git.is_file())
        .unwrap();
    std::os::unix::fs::symlink(git, folder.join("git")).unwrap();
    folder.display().to_string()
}

fn run_with_path(project: &Project, path: &str, args: &[&str]) -> (i32, String, String) {
    let output = project.chaos(args).env("PATH", path).output().unwrap();
    (
        output.status.code().unwrap_or(-1),
        String::from_utf8(output.stdout).unwrap(),
        String::from_utf8(output.stderr).unwrap(),
    )
}

#[test]
fn an_audit_of_typescript_without_node_says_what_to_install() {
    let project = Project::priced();
    project.write("package.json", "{}");
    project.write("price.ts", "export const a = (x: number) => x > 1;\n");
    let path = path_without_interpreters(&project);
    let (code, out, err) = run_with_path(&project, &path, &["audit", "price.ts"]);
    assert_eq!((code, out.as_str()), (1, ""), "{err}");
    assert!(err.contains("price.ts"), "{err}");
    assert!(err.contains("Node 22 or newer"), "{err}");
    assert!(err.contains("`node`"), "{err}");
    assert_eq!(project.sandboxes(), 0);
}

#[test]
fn triage_tells_a_file_of_a_language_that_is_off_and_goes_on() {
    let project = Project::priced();
    project.write("package.json", "{}");
    project.write("price.ts", "export const a = (x: number) => x > 1;\n");
    let path = path_without_interpreters(&project);
    let (code, out, err) = run_with_path(
        &project,
        &path,
        &["triage", "--fresh", "--json", "price.py", "price.ts"],
    );
    assert_eq!(code, 0, "{err}");
    let report: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(rows(&report), ["price.py"], "{report}");
    let failed = report["failed"].as_array().unwrap();
    assert_eq!(failed.len(), 1, "{report}");
    assert_eq!(
        failed[0]["files"],
        serde_json::json!(["price.ts"]),
        "{report}"
    );
    let reason = failed[0]["reason"].as_str().unwrap();
    assert!(reason.contains("Node 22 or newer"), "{reason}");
}

#[test]
fn check_as_json_lists_every_language() {
    let project = Project::priced();
    let (code, out, err) = run(&project, &["check", "--json"]);
    assert_eq!(code, 0, "{err}");
    let report: serde_json::Value = serde_json::from_str(&out).unwrap();
    let languages = report["languages"].as_array().unwrap();
    let names: Vec<&str> = languages
        .iter()
        .map(|l| l["language"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["python", "typescript", "php", "rust"], "{report}");
    for language in languages {
        assert!(language["on"].is_boolean(), "{report}");
    }
    let (code, out, err) = run(&project, &["check"]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("Python: "), "{out}");
    assert!(out.contains("TypeScript and JavaScript: "), "{out}");
}

#[test]
fn check_without_interpreters_says_what_is_missing() {
    let project = Project::priced();
    let path = path_without_interpreters(&project);
    let (code, out, err) = run_with_path(&project, &path, &["check"]);
    // Missing languages are no failure of the check itself.
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("Python: off"), "{out}");
    assert!(out.contains("Python 3.11 to 3.15"), "{out}");
    assert!(out.contains("TypeScript and JavaScript: off"), "{out}");
    assert!(out.contains("Node 22 or newer"), "{out}");
}

#[test]
fn check_of_a_folder_names_what_an_audit_there_would_use() {
    let project = Project::priced();
    let (code, out, err) = run(&project, &["check", "."]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("pytest 9"), "{out}");
    let (code, out, err) = run(&project, &["check", ".", "--json"]);
    assert_eq!(code, 0, "{err}");
    let report: serde_json::Value = serde_json::from_str(&out).unwrap();
    let tools = report["folder"]["tools"].as_array().unwrap();
    let python = tools.iter().find(|t| t["language"] == "python").unwrap();
    assert_eq!(python["runner"], "pytest", "{report}");
    assert!(
        python["version"].as_str().unwrap().starts_with("9."),
        "{report}"
    );

    let typescript = Project::priced_typescript();
    let (code, out, err) = run(&typescript, &["check", "."]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("vitest 5"), "{out}");
}

#[test]
fn check_of_a_php_project_names_its_phpunit() {
    let project = Project::priced();
    let (code, out, err) = run(&project, &["check", "."]);
    assert_eq!(code, 0, "{err}");
    assert!(
        out.contains("PHP: nothing. There is no composer.json"),
        "{out}"
    );
    project.write("composer.json", "{}");
    project.write("vendor/phpunit/phpunit/phpunit", "<?php\n");
    project.write(
        "vendor/composer/installed.json",
        "{\"packages\": [{\"name\": \"phpunit/phpunit\", \"version\": \"12.5.51\"}]}",
    );
    let (code, out, err) = run(&project, &["check", "."]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("PHP: on, PHP 8."), "{out}");
    let line = out.lines().rfind(|line| line.starts_with("PHP:")).unwrap();
    assert!(line.contains("phpunit 12.5.51, run by "), "{line}");
}

#[test]
fn a_language_turned_off_in_the_user_file_is_refused() {
    let project = Project::priced();
    let config = project.base().join("cfg/chaos/config.toml");
    let text = fs::read_to_string(&config).unwrap();
    fs::write(&config, format!("{text}languages_off = [\"python\"]\n")).unwrap();
    let (code, _, err) = run(&project, &["audit", "price.py"]);
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("languages_off"), "{err}");
    let (code, out, err) = run(&project, &["check"]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("Python: off"), "{out}");
    fs::write(&config, text).unwrap();
    project.write("chaos.toml", "languages_off = [\"typescript\"]\n");
    let (code, _, err) = run(&project, &["audit", "price.py", "--list"]);
    assert_eq!(code, 1);
    assert!(
        err.contains("`languages_off` cannot be set in a project"),
        "{err}"
    );
}

#[test]
fn check_counts_a_python_newer_than_supported_as_off() {
    let project = Project::priced();
    let path = path_without_interpreters(&project);
    let python3 = project.base().join("nobin/python3");
    let script =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake_python.sh");
    std::os::unix::fs::symlink(script, &python3).unwrap();
    // The script prints its answer with `cat`, which this path does not have otherwise.
    let cat = ["/bin/cat", "/usr/bin/cat"]
        .into_iter()
        .find(|cat| std::path::Path::new(cat).is_file())
        .unwrap();
    std::os::unix::fs::symlink(cat, project.base().join("nobin/cat")).unwrap();
    fs::write(
        project.base().join("nobin/python3.answer"),
        "Python 3.16.0\n",
    )
    .unwrap();
    let (code, out, err) = run_with_path(&project, &path, &["check", "--json"]);
    assert_eq!(code, 0, "{err}");
    let report: serde_json::Value = serde_json::from_str(&out).unwrap();
    let python = &report["languages"][0];
    assert_eq!(python["language"], "python", "{report}");
    assert_eq!(python["on"], false, "{report}");
    assert_eq!(python["off"], "too_new", "{report}");
    assert_eq!(python["version"], "3.16.0", "{report}");
    assert!(
        python["why"].as_str().unwrap().contains("3.11 to 3.15"),
        "{report}"
    );
}

#[test]
fn list_shows_the_mutants_of_a_rust_file() {
    let project = Project::priced();
    project.write(
        "crate/Cargo.toml",
        "[package]\nname = \"a\"\nedition = \"2021\"\n",
    );
    project.write(
        "crate/src/lib.rs",
        "pub fn total(a: i32, b: i32) -> i32 {\n    let c = a;\n    c & b\n}\n",
    );
    let (code, out, err) = run(&project, &["audit", "crate/src/lib.rs", "--list"]);
    assert_eq!(code, 0, "{err}");
    assert!(
        out.starts_with("src/lib.rs   6 mutants, no test run\n"),
        "{out}"
    );
    let note = "Only a build shows which of these do not compile. An audit counts those but does not test them.";
    let expected = [
        "line 1 block { let c = a; ... } -> { 0 }",
        "line 1 block { let c = a; ... } -> { 1 }",
        "line 1 block { let c = a; ... } -> { -1 }",
        "line 3 return c & b -> 0",
        "line 3 arithmetic c & b -> (c) | (b)",
        "line 3 arithmetic c & b -> (c) ^ (b)",
    ];
    let mut rows = listed(&out);
    rows.retain(|row| row.starts_with("line "));
    assert_eq!(rows, expected);
    assert_eq!(out.matches(note).count(), 1, "{out}");
    assert!(out.contains("Skipped 1, which"), "{out}");
    assert_eq!(project.sandboxes(), 0);
    // Without a change there is nothing to say about them.
    project.write("crate/src/lib.rs", "fn f() {}\n");
    let (_, out, _) = run(&project, &["audit", "crate/src/lib.rs", "--list"]);
    assert_eq!(out, "src/lib.rs   0 mutants, no test run\n");
    project.write("crate/src/lib.rs", "fn f() {\n");
    let (code, _, err) = run(&project, &["audit", "crate/src/lib.rs", "--list"]);
    assert_eq!(code, 1);
    assert!(err.contains("src/lib.rs: syntax error on line 1"), "{err}");
}

#[test]
fn list_of_a_rust_file_as_json_has_the_place_of_each_mutant_and_why_others_are_not_made() {
    let project = Project::priced();
    project.write(
        "crate/Cargo.toml",
        "[package]\nname = \"a\"\nedition = \"2021\"\n",
    );
    let source =
        "\u{feff}const A: u8 = 1;\r\nfn f() { g(\"é😀\"); assert!({ for a in b {} c }); }\r\n";
    project.write("crate/src/lib.rs", source);
    project.write("crate/chaos.toml", "strings = true\n");
    let args = ["audit", "crate/src/lib.rs", "--list", "--json"];
    let (code, out, err) = run(&project, &args);
    assert_eq!(code, 0, "{err}");
    let json: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(json["file"], "src/lib.rs");
    let mutants = json["mutants"].as_array().unwrap();
    let text = mutants.iter().find(|m| m["mutator"] == "string").unwrap();
    let at = |key: &str| text[key].as_u64().unwrap() as usize;
    assert_eq!(&source[at("start")..at("end")], "\"é😀\"");
    assert_eq!((&text["line"], &text["column"]), (&2.into(), &12.into()));
    let left_out = json["left_out"].as_array().unwrap();
    assert_eq!(left_out.len(), 1, "{out}");
    assert_eq!(left_out[0]["mutator"], "loop");
    assert_eq!(left_out[0]["reason"], "a failed assert shows its code");
    let skipped = json["skipped"].as_array().unwrap();
    assert!(
        skipped
            .iter()
            .any(|s| s["reason"] == "a constant cannot hold a switch"),
        "{out}"
    );
}

/// The numbers are counted by hand. All 7 changes of `total` are noticed, and 12 of the 14 of
/// `reduced`: not that of `>` in `>=`, and not that of 100 in 101. No test calls `unused`, which has
/// 4. Covered are `true`, `<`, `<=`, `==` and 99 in `reduced`, and `!=`, 4 and 2 in `unused`. The
/// word `const` cannot go in front of the 3 functions.
#[test]
fn an_audit_of_a_rust_file() {
    let project = Project::priced_rust();
    let (code, out, err) = run(&project, &["audit", "src/lib.rs"]);
    assert_eq!(code, 0, "{err}");
    let first = out.lines().next().unwrap();
    assert!(
        first.starts_with("src/lib.rs   score 76   28 mutants   "),
        "{out}"
    );
    let mut lines = out.lines().skip(1);
    for expected in [
        "19 caught, 0 timed out, 2 survived, 4 not reached by the tests that ran",
        "3 not scored: 3 could not be switched. String mutations are off.",
        "Left out 8 more changes, because another change on the same line covers them.",
        "Ran 2 tests in 1 program: price.",
        "",
        "Survived, worst first (2 of 2 places):",
    ] {
        assert_eq!(lines.next(), Some(expected), "{out}");
    }
    assert!(
        !out.contains("does not compile") && !out.contains("Partial"),
        "{out}"
    );

    let (code, out, err) = run(&project, &["audit", "--json", "src/lib.rs"]);
    assert_eq!(code, 0, "{err}");
    let report: serde_json::Value = serde_json::from_str(&out).unwrap();
    for (key, count) in [
        ("score", 76),
        ("mutants", 28),
        ("covered", 8),
        ("killed", 19),
        ("timed_out", 0),
        ("survived", 2),
        ("not_reached", 4),
        ("tests_run", 2),
        ("test_files_used", 1),
        ("workers", 1),
    ] {
        assert_eq!(report[key], count, "{key} in {out}");
    }
    assert_eq!(report["test_programs"], serde_json::json!(["price"]));
    assert_eq!(report["not_compiled"], serde_json::json!([]));
    assert!(report["run"].is_string(), "{out}");
    for phase in ["building", "first_run", "changes"] {
        assert!(
            report["phases_ms"][phase].as_u64().unwrap() > 0,
            "{phase} in {out}"
        );
    }
    assert_eq!(project.sandboxes(), 0);
    let builds = fs::read_dir(project.base().join(".cache/chaos/builds")).unwrap();
    assert_eq!(
        builds
            .filter(|e| e.as_ref().unwrap().path().is_dir())
            .count(),
        0
    );
    assert!(!project.base().join("repo/target").exists());
}

/// What the build left out is told by name, and which tests of the workspace did not run.
#[test]
fn an_audit_of_a_rust_file_tells_what_did_not_run() {
    let project = Project::new();
    let manifest = |name: &str, more: &str| {
        format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n{more}")
    };
    project.write(
        "Cargo.toml",
        "[workspace]\nmembers = [\"a\", \"b\"]\nresolver = \"2\"\n",
    );
    project.write("a/Cargo.toml", &manifest("a", ""));
    project.write(
        "b/Cargo.toml",
        &manifest("b", "[dependencies]\na = { path = \"../a\" }\n"),
    );
    project.write(
        "b/src/lib.rs",
        "#[test] fn uses() { assert_eq!(a::twice(2), 4); }\n",
    );
    // A time minus a time is fine and a time by a time is nothing. The other system is not this one.
    project.write(
        "a/src/lib.rs",
        "use std::time::Duration; pub fn both(a: Duration, b: Duration) -> Duration { a + b }
#[cfg(windows)] pub fn there(x: i32) -> i32 { x + 1 }
pub fn twice(x: i32) -> i32 { x * 2 }
#[test] fn it() { both(Duration::ZERO, Duration::ZERO); }
",
    );
    let (code, out, err) = run(&project, &["audit", "--json", "a/src/lib.rs"]);
    assert_eq!(code, 0, "{err}");
    let report: serde_json::Value = serde_json::from_str(&out).unwrap();
    let note = "b depends on this package. Its tests did not run. Name it in the setting `tests`.";
    assert!(
        report["notes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|it| it == note),
        "{out}"
    );
    let left_out = report["not_compiled"].as_array().unwrap();
    let why = |line: u64, original: &str| {
        let mut all = left_out.iter();
        let it = all.find(|it| it["line"] == line && it["original"] == original);
        it.unwrap_or_else(|| panic!("{original} not in {out}"))["reason"]
            .as_str()
            .unwrap()
    };
    assert_eq!(why(1, "a + b"), "it does not compile");
    assert!(why(2, "x + 1").starts_with("not compiled here"), "{out}");
    // Only the first kind is proven to be no change at all.
    let all = left_out.iter();
    let invalid = all
        .filter(|it| it["reason"] == "it does not compile")
        .count();
    let of = |key: &str| report["not_scored"][key].as_u64().unwrap() as usize;
    assert_eq!(of("not_measured"), left_out.len() - invalid, "{out}");
}

/// The checks of the project come first, so that their messages are there before the rest is.
#[test]
fn a_rust_file_is_refused_with_the_reason_that_comes_first() {
    let project = Project::priced();
    project.write("crate/Cargo.toml", "[package]\nname = \"a\"\n");
    project.write("crate/src/lib.rs", "pub fn f() {}\n");
    let audit = |args: &[&str]| {
        let (code, out, err) = run(&project, args);
        assert_eq!((code, out.as_str()), (1, ""), "{err}");
        err
    };
    let err = audit(&["audit", "crate/src/lib.rs"]);
    assert!(err.contains("has edition 2015"), "{err}");
    project.write(
        "crate/Cargo.toml",
        "[package]\nname = \"a\"\nedition = \"2021\"\n",
    );
    project.write("crate/src/lib.rs", "#[cfg(test)] mod help;\n");
    project.write("crate/src/help.rs", "pub fn f() -> i32 { 1 + 2 }\n");
    let err = audit(&["audit", "crate/src/help.rs"]);
    assert!(err.contains("only compiled for tests"), "{err}");
    let (code, out, err) = run(&project, &["audit", "crate/src/lib.rs"]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("nothing to test"), "{out}");
    let (code, out, err) = run(&project, &["check", "crate"]);
    assert_eq!(code, 0, "{err}");
    let line = out.lines().rfind(|line| line.starts_with("Rust:")).unwrap();
    assert!(line.contains("cargo test 1."), "{line}");
}

/// Even `chaos check` would start it.
#[test]
fn a_toolchain_of_the_project_needs_permission() {
    let project = Project::priced();
    project.write(
        "crate/Cargo.toml",
        "[package]\nname = \"a\"\nedition = \"2021\"\n",
    );
    project.write("crate/src/lib.rs", "pub fn f() {}\n");
    let own = project.base().join("repo/own/toolchains/1.99.0");
    project.write("crate/rust-toolchain", own.to_str().unwrap());
    let script =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake_rustup.sh");
    let rustup = project.base().join("rustup");
    let usual = rustup.join("toolchains/1.94.1");
    for (folder, names) in [
        (&rustup, &["rustup", "cargo", "rustc"][..]),
        (&usual, &["cargo", "rustc"]),
        (&own, &["cargo", "rustc"]),
    ] {
        fs::create_dir_all(folder.join("bin")).unwrap();
        for name in names {
            std::os::unix::fs::symlink(&script, folder.join("bin").join(name)).unwrap();
        }
    }
    fs::write(rustup.join("default"), "1.94.1").unwrap();
    let path = format!("{}:/usr/bin:/bin", rustup.join("bin").display());
    let chaos = |args: &[&str]| {
        let mut command = project.chaos(args);
        // Cargo sets it for these tests, and then the file in the project does not count.
        command.env("PATH", &path).env_remove("RUSTUP_TOOLCHAIN");
        let output = command.output().unwrap();
        let text = |bytes| String::from_utf8(bytes).unwrap();
        (text(output.stdout), text(output.stderr))
    };
    let settings = project.base().join("cfg/chaos/config.toml");
    let allowed = fs::read_to_string(&settings).unwrap();
    let refused = allowed.replace("commands = true", "commands = false");
    assert_ne!(allowed, refused);
    fs::write(&settings, refused).unwrap();
    let message = format!(
        "sets `path` in rust-toolchain.toml to {}, which runs a program from the project",
        own.display()
    );
    let (out, err) = chaos(&["check", "crate"]);
    assert!(out.contains(&message), "{out}{err}");
    let (out, err) = chaos(&["audit", "crate/src/lib.rs"]);
    assert!(err.contains(&message), "{out}{err}");
    assert!(!own.join("starts").exists(), "it was started");

    fs::write(&settings, allowed).unwrap();
    let (out, err) = chaos(&["check", "crate"]);
    assert!(!out.contains(&message), "{out}{err}");
    assert!(own.join("starts").exists(), "{out}{err}");
}
