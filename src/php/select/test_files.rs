//! What PHPUnit runs in a project, as its own classes read that from the config.

use crate::php::runner::Runner;
use crate::project::{SetupError, ask_for_up_to};
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

const QUESTION: &str = include_str!("../php/test_files.php");
/// Before the answer, since an extension can print something when PHP starts.
const MARK: &str = "chaos-php";
/// Room for a hundred thousand files.
const OUTPUT_CAP: usize = 64 * 1024 * 1024;

#[derive(Debug, Default, PartialEq, Eq, Deserialize)]
pub(super) struct TestFiles {
    /// The config has test suites.
    pub suites: bool,
    /// Those of the test suites that run by default, by the real places of their folders. The file
    /// itself can be a link.
    pub files: Vec<PathBuf>,
    /// The files that are loaded for every test, by Composer and as bootstrap file.
    pub before: Vec<PathBuf>,
    /// The classes of the extensions in the config.
    pub classes: Vec<String>,
}

/// Starts PHP outside the project. Nothing of the project is loaded and nothing is written.
pub(super) fn ask(runner: &Runner) -> Result<TestFiles, SetupError> {
    let failed = |detail: &str| SetupError::PhpunitConfig {
        config: runner.config.clone(),
        detail: detail.trim().to_string(),
    };
    let vendor = runner.phpunit.ancestors().nth(3);
    let composer = vendor.ok_or_else(|| failed("PHPUnit is in no vendor folder"))?;
    let mut command = Command::new(&runner.php);
    command
        .args(["-d", "display_errors=stderr", "-d", "log_errors=0", "-r"])
        .arg(QUESTION.trim_start_matches("<?php"))
        .arg("--")
        .arg(composer.join("composer"))
        .arg(runner.config.as_deref().unwrap_or("".as_ref()));
    let timeout = Duration::from_secs(60);
    let answer = ask_for_up_to(OUTPUT_CAP, &mut command, &runner.php, timeout)?;
    if !answer.status.success() {
        // The rest only says where in PHPUnit that was.
        let end = answer.stderr.find("\nStack trace:");
        return Err(failed(
            answer.stderr[..end.unwrap_or(answer.stderr.len())]
                .trim()
                .trim_start_matches("PHP ")
                .trim_start_matches("Fatal error: "),
        ));
    }
    let mut lines = answer.stdout.lines().skip_while(|line| *line != MARK);
    let json = lines.nth(1).unwrap_or("");
    let mut told: TestFiles =
        serde_json::from_str(json).map_err(|_| failed("PHP gave an unexpected answer"))?;
    // PHPUnit puts the path of a file behind the folder of the config as it is written.
    for file in &mut told.files {
        if let Some(real) = in_real_folder(file) {
            *file = real;
        }
    }
    Ok(told)
}

fn in_real_folder(file: &Path) -> Option<PathBuf> {
    let folder = file.parent()?.canonicalize().ok()?;
    Some(folder.join(file.file_name()?))
}
