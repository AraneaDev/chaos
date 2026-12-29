//! What a whole audit says about its workers. In a file of its own, since it sets the folder of the
//! copies for the whole process.

#[allow(dead_code)]
mod common;

use chaos::audit::{AuditRequest, audit_on};
use chaos::config::UserSettings;
use chaos::limits::Machine;
use chaos::report::Report;
use chaos::schedule::ONE_AT_A_TIME;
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
fn the_report_says_why_there_is_one_worker_when_more_are_allowed() {
    let project = Project::priced();
    // Nothing else runs in this process yet.
    unsafe { std::env::set_var("XDG_CACHE_HOME", project.base().join(".cache")) };
    let settings = std::fs::read_to_string(project.repo.join("chaos.toml")).unwrap();
    let audited_with = |workers: &str| {
        project.write("chaos.toml", &format!("{settings}{workers}"));
        let report = audited(&project, "price.py", 8);
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["workers"], 1, "{json}");
        assert_eq!(json["one_worker_reason"], serde_json::Value::Null);
        (report.text(), json)
    };
    let (text, json) = audited_with("workers = 4\n");
    assert_eq!(json["workers_allowed"], 4);
    assert_eq!(json["fewer_workers_reason"], ONE_AT_A_TIME);
    let line = format!("Ran on 1 worker of at most 4: {ONE_AT_A_TIME}.\n");
    assert_eq!(text.matches(&line).count(), 1, "{text}");
    assert_eq!(text.matches(ONE_AT_A_TIME).count(), 1, "{text}");

    // Nobody asked for more.
    for workers in ["workers = 1\n", ""] {
        let (text, json) = audited_with(workers);
        assert_eq!(json["fewer_workers_reason"], serde_json::Value::Null);
        assert!(!text.contains("Ran on"), "{text}");
    }
}
