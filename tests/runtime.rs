//! What an audit leaves of the runtime it runs on. That has one thread, which also has to
//! answer Ctrl-C and an MCP client.

#[allow(dead_code)]
mod common;

use chaos::audit::{AuditRequest, audit};
use chaos::config::UserSettings;
use chaos::python::find::{FindOptions, find_mutants};
use common::project::Project;
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

#[tokio::test(flavor = "current_thread")]
async fn finding_the_mutants_of_a_large_file_does_not_hold_up_the_runtime() {
    let project = Project::priced();
    let rows: String = (0..20_000).map(|n| format!("    {n},\n")).collect();
    let source = format!("X = [\n{rows}]\n");
    project.write("price.py", &source);
    let began = Instant::now();
    find_mutants(&source, &FindOptions::default()).unwrap();
    let alone = began.elapsed();

    let request = AuditRequest {
        file: project.repo.join("price.py"),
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
    let stop = CancellationToken::new();
    let mut longest = Duration::ZERO;
    let others = async {
        // Long enough to be in the middle of it, and then nothing more of the audit is needed.
        let until = Instant::now() + alone + Duration::from_secs(1);
        let mut last = Instant::now();
        loop {
            tokio::time::sleep(Duration::from_millis(2)).await;
            longest = longest.max(last.elapsed());
            last = Instant::now();
            if last > until {
                stop.cancel();
            }
        }
    };
    let result = tokio::select! {
        result = audit(request, &user, stop.clone(), |_| {}) => result,
        () = others => unreachable!("it does not end"),
    };
    assert!(result.is_err(), "it was cancelled");
    assert!(longest < alone / 2, "{longest:?} of {alone:?}");
}
