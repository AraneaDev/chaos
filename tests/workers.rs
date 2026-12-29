//! What a whole audit says about its workers. In a file of its own, since it sets the folder of the
//! copies for the whole process.

#[allow(dead_code)]
mod common;

use chaos::audit::{AuditRequest, audit_on};
use chaos::config::UserSettings;
use chaos::limits::Machine;
use chaos::report::Report;
use common::project::Project;
use tokio_util::sync::CancellationToken;

fn audited(project: &Project, file: &str, cores: usize) -> Report {
    let request = AuditRequest {
        file: project.repo.join(file),
        lines: None,
        diff_base: None,
        strings: None,
        max_survivors: None,
        time_limit: None,
        fresh: true,
    };
    let user = UserSettings {
        allowed_folders: vec![project.base()],
        allow_project_commands: true,
        languages_off: vec![],
        host: chaos::host::HostCheck::default(),
    };
    // However many cores this machine has, and whatever else it does.
    let machine = || Machine {
        cores,
        available: 8 << 30,
        ..Machine::now()
    };
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let stop = CancellationToken::new();
    let report = runtime.block_on(audit_on(request, &user, stop, |_| {}, &machine));
    report.unwrap()
}

#[test]
fn the_report_says_how_many_workers_there_were_and_why() {
    let project = Project::priced();
    // Nothing else runs in this process yet.
    unsafe { std::env::set_var("XDG_CACHE_HOME", project.base().join(".cache")) };
    let settings = std::fs::read_to_string(project.repo.join("chaos.toml")).unwrap();
    project.write("chaos.toml", &format!("{settings}workers = 4\n"));
    let report = audited(&project, "price.py", 8);
    let json = serde_json::to_value(&report).unwrap();
    assert_eq!(json["workers"], 1, "{json}");
    assert_eq!(json["workers_allowed"], 4);
    assert_eq!(
        json["fewer_workers_reason"],
        "more were not expected to save time"
    );
    let text = report.text();
    let line = "Ran on 1 worker of at most 4: more were not expected to save time.\n";
    assert!(text.contains(line), "{text}");

    // Many changes that no test catches, and one test that needs a folder for itself when it sees
    // one.
    let functions: Vec<String> = (0..4)
        .map(|n| format!("def f{n}(a, b):\n    return a + b\n"))
        .collect();
    project.write("price.py", &functions.join("\n\n"));
    let place = project.base().join("taken");
    let slow: String = (0..4)
        .map(|n| format!("def test_slow_{n}():\n    sums()\n    time.sleep(0.2)\n\n\n"))
        .collect();
    let tests = format!(
        "import os\nimport time\nimport price\n\nPLACE = {place:?}\n\n\n\
         def sums():\n    return [getattr(price, f'f{{n}}')(3, 2) for n in range(4)]\n\n\n\
         def test_shares():\n    \
         if sums() != [5] * 4:\n        \
         try:\n            os.mkdir(PLACE)\n        \
         except FileExistsError:\n            \
         open(PLACE + '.wanted', 'w').close()\n            raise\n        \
         for _ in range(50):\n            \
         if os.path.exists(PLACE + '.wanted'):\n                break\n            \
         time.sleep(0.01)\n        \
         time.sleep(0.1)\n        os.rmdir(PLACE)\n\n\n{slow}"
    );
    project.write("tests/test_price.py", &tests);
    let report = audited(&project, "price.py", 8);
    let json = serde_json::to_value(&report).unwrap();
    assert_eq!(json["workers"], 4, "{json}");
    assert_eq!(json["fewer_workers_reason"], serde_json::Value::Null);
    assert_eq!(json["killed"], 0, "{json}");
    let text = report.text();
    let note = "while other changes were tested, and alone the outcome was another one, which is \
                what counts: tests/test_price.py::test_shares. It seems to disturb";
    assert!(text.contains(note), "{text}");
    assert!(json["notes"].to_string().contains(note), "{json}");
    let after = "After that the audit went on with 1 worker.";
    assert!(text.contains(after), "{text}");

    // Rust chooses its own workers. One core is left free.
    let project = Project::priced_rust();
    unsafe { std::env::set_var("XDG_CACHE_HOME", project.base().join(".cache")) };
    project.write("chaos.toml", "workers = 4\ntime_limit = 300\n");
    let two_tests = std::fs::read_to_string(project.repo.join("src/lib.rs")).unwrap();
    let more = "#[test]\nfn more_1() {}\n#[test]\nfn more_2() {}\n";
    project.write("src/lib.rs", &format!("{two_tests}{more}"));
    let report = audited(&project, "src/lib.rs", 3);
    let json = serde_json::to_value(&report).unwrap();
    assert_eq!(json["workers"], 2, "{json}");
    assert_eq!(json["workers_allowed"], 4);
    let why = "there is not enough memory free or allowed for more, or there are not enough cores";
    assert_eq!(json["fewer_workers_reason"], why);
    let text = report.text();
    let line = format!("Ran on 2 workers of at most 4: {why}.\n");
    assert!(text.contains(&line), "{text}");
    let report = audited(&project, "src/lib.rs", 8);
    assert_eq!(report.workers, 4);
    assert_eq!(report.fewer_workers_reason, None);
    // The tests of one program share the workers, and no others are there.
    project.write("src/lib.rs", &two_tests);
    let report = audited(&project, "src/lib.rs", 8);
    assert_eq!(report.workers, 2);
    let why = "no test program has more tests";
    assert_eq!(report.fewer_workers_reason.as_deref(), Some(why));
}
