//! The host check: which languages this machine can run, with the interpreter of each, its
//! version, and why a language is off. It runs at every start of Chaos, once per interpreter,
//! and nothing of it is kept for the next start, so a Node installed later is simply found.
//!
//! This is the answer for the machine. Which interpreter an audit uses is still decided per
//! project, in `project::open_project`, `typescript::runner`, `php::runner` and `rust::cargo`.

use crate::config::{
    UserSettings, load_settings, load_user_cargo, load_user_node, load_user_php, user_config_path,
};
use crate::php::runner::{find_runner as find_phpunit, php_on_path};
use crate::project::{
    Language, PHP_NEWEST, PHP_OLDEST, PHP_RANGE_TEXT, PYTHON_NEWEST, PYTHON_OLDEST,
    PYTHON_OLDEST_TEXT, PYTHON_RANGE_TEXT, SetupError, ask, language_off, locate_folder,
    open_project,
};
use crate::rust::cargo::{
    Homes, RUST_OLDEST, RUST_OLDEST_TEXT, RUSTUP_OLDEST_TEXT, cargo_in, check_folder, check_rustup,
    has_no_toolchain,
};
use crate::typescript::runner::{
    OLDEST_NODE, OLDEST_NODE_TEXT, can_run, find_runner, node_on_path,
};
use schemars::JsonSchema;
use serde::Serialize;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

/// What this machine can run, one entry per language. Empty when it was not checked.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct HostCheck {
    pub languages: Vec<LanguageCheck>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LanguageCheck {
    pub language: Language,
    /// The interpreter that was asked, or would have been. `None` when there is none.
    pub program: Option<PathBuf>,
    /// As the interpreter wrote it, without `Python ` or `v` in front.
    pub version: Option<String>,
    /// `None` when the language is on.
    pub off: Option<Off>,
}

/// Why a language is off.
#[derive(Debug, Clone, PartialEq)]
pub enum Off {
    /// `languages_off` in the user's own settings file.
    Setting,
    /// No interpreter on the path, or none where the `node`, `php` or `cargo` setting
    /// points. For Rust also a rustup without a toolchain.
    Missing,
    /// Newer than Chaos supports: `supports` names the versions it does.
    TooNew {
        found: String,
        supports: &'static str,
    },
    TooOld {
        found: String,
        needs: &'static str,
    },
    /// Cargo is of a rustup, by its version, that downloads a toolchain when it is asked something.
    OldRustup(String),
    /// The interpreter gave no answer that has a version in it.
    Unreadable(String),
}

/// Where the interpreters come from, replaceable in tests.
#[derive(Debug, Clone)]
pub struct Env {
    /// As in the environment variable `PATH`.
    pub path: Option<OsString>,
    /// `node` from the user's own settings file.
    pub node: Option<PathBuf>,
    /// `php` from there.
    pub php: Option<PathBuf>,
    /// `cargo` from there.
    pub cargo: Option<PathBuf>,
    /// Where rustup puts cargo.
    pub homes: Homes,
    /// For each `--version`.
    pub timeout: Duration,
}

impl Env {
    pub fn of_this_process() -> Result<Env, SetupError> {
        Ok(Env {
            path: std::env::var_os("PATH"),
            node: load_user_node()?,
            php: load_user_php()?,
            cargo: load_user_cargo()?,
            homes: Homes::of_this_process(),
            timeout: Duration::from_secs(5),
        })
    }
}

/// Checks each language: Python with the first `python3` on the path, TypeScript and
/// JavaScript with the Node that Chaos would pick, and PHP and Rust with the PHP and the cargo that
/// it would. Each is asked `--version` once.
pub fn check(user: &UserSettings, env: &Env) -> HostCheck {
    HostCheck {
        languages: vec![
            check_python(user, env),
            check_typescript(user, env),
            check_php(user, env),
            check_rust(user, env),
        ],
    }
}

fn check_python(user: &UserSettings, env: &Env) -> LanguageCheck {
    let program = std::env::split_paths(env.path.as_deref().unwrap_or_default())
        .filter(|folder| folder.is_absolute())
        .map(|folder| folder.join("python3"))
        .find(|python| can_run(python));
    let (version, problem) = match &program {
        None => (None, Some(Off::Missing)),
        Some(python) => {
            let mut command = Command::new(python);
            command.arg("--version");
            ask_version(&mut command, python, env.timeout, "Python ", python_needs)
        }
    };
    LanguageCheck::new(Language::Python, user, program, version, problem)
}

fn check_typescript(user: &UserSettings, env: &Env) -> LanguageCheck {
    let program = match &env.node {
        Some(node) => Some(node.clone()),
        // Outside a project: which project an audit is for is not known here.
        None => node_on_path(env.path.as_deref(), &[]),
    };
    let (version, problem) = match &program {
        None => (None, Some(Off::Missing)),
        Some(node) if !can_run(node) => (None, Some(Off::Missing)),
        Some(node) => {
            let mut command = Command::new(node);
            command.arg("--version").env_remove("NODE_OPTIONS");
            ask_version(&mut command, node, env.timeout, "v", node_needs)
        }
    };
    LanguageCheck::new(Language::TypeScript, user, program, version, problem)
}

fn check_php(user: &UserSettings, env: &Env) -> LanguageCheck {
    let program = match &env.php {
        Some(php) => Some(php.clone()),
        None => php_on_path(env.path.as_deref(), &[]),
    };
    let (version, problem) = match &program {
        None => (None, Some(Off::Missing)),
        Some(php) if !can_run(php) => (None, Some(Off::Missing)),
        Some(php) => {
            let mut command = Command::new(php);
            // Without the `php.ini`: an extension there can print something before the version.
            command.args(["-n", "--version"]);
            ask_version(&mut command, php, env.timeout, "PHP ", php_needs)
        }
    };
    LanguageCheck::new(Language::Php, user, program, version, problem)
}

fn check_rust(user: &UserSettings, env: &Env) -> LanguageCheck {
    let program = match &env.cargo {
        Some(cargo) => Some(cargo.clone()),
        None => cargo_in(env.path.as_deref(), &env.homes, &[]),
    };
    let (version, problem) = match &program {
        None => (None, Some(Off::Missing)),
        Some(cargo) if !can_run(cargo) => (None, Some(Off::Missing)),
        Some(cargo) => match check_rustup(cargo, env.timeout) {
            Ok(_) => {
                let mut command = Command::new(cargo);
                // Rustup would download a toolchain that is missing.
                command.arg("--version").env("RUSTUP_AUTO_INSTALL", "0");
                ask_version(&mut command, cargo, env.timeout, "cargo ", rust_needs)
            }
            Err(SetupError::OldRustup { found, .. }) => (None, Some(Off::OldRustup(found))),
            Err(error) => (None, Some(Off::Unreadable(error.to_string()))),
        },
    };
    if let Some(Off::Unreadable(said)) = &problem
        && has_no_toolchain(said)
    {
        // Rustup alone runs nothing, so there is no cargo either.
        return LanguageCheck::new(Language::Rust, user, None, None, Some(Off::Missing));
    }
    LanguageCheck::new(Language::Rust, user, program, version, problem)
}

/// `3.12.0+` is 3.12: whatever follows the digits of a part is left out.
fn python_needs(version: &str) -> Option<Option<Off>> {
    let found = major_minor(version)?;
    Some(if found < PYTHON_OLDEST {
        Some(too_old(version, PYTHON_OLDEST_TEXT))
    } else if found > PYTHON_NEWEST {
        Some(Off::TooNew {
            found: version.to_string(),
            supports: PYTHON_RANGE_TEXT,
        })
    } else {
        None
    })
}

fn php_needs(version: &str) -> Option<Option<Off>> {
    let found = major_minor(version)?;
    Some(if found < PHP_OLDEST {
        Some(too_old(version, PHP_RANGE_TEXT))
    } else if found > PHP_NEWEST {
        Some(Off::TooNew {
            found: version.to_string(),
            supports: PHP_RANGE_TEXT,
        })
    } else {
        None
    })
}

fn node_needs(version: &str) -> Option<Option<Off>> {
    let (major, _) = major_minor(version)?;
    Some((major < OLDEST_NODE).then(|| too_old(version, OLDEST_NODE_TEXT)))
}

fn rust_needs(version: &str) -> Option<Option<Off>> {
    let found = major_minor(version)?;
    Some((found < RUST_OLDEST).then(|| too_old(version, RUST_OLDEST_TEXT)))
}

fn too_old(found: &str, needs: &'static str) -> Off {
    Off::TooOld {
        found: found.to_string(),
        needs,
    }
}

/// The first two numbers, each with at least one digit.
fn major_minor(version: &str) -> Option<(u32, u32)> {
    let mut parts = version.split('.');
    let mut number = || -> Option<u32> {
        let part = parts.next()?;
        let digits = &part[..part
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(part.len())];
        digits.parse().ok()
    };
    Some((number()?, number()?))
}

type Judge = fn(&str) -> Option<Option<Off>>;

/// Runs `command` and reads its version after `prefix`. Python 2 writes it to stderr.
fn ask_version(
    command: &mut Command,
    program: &Path,
    timeout: Duration,
    prefix: &str,
    judge: Judge,
) -> (Option<String>, Option<Off>) {
    let answer = match ask(command, program, timeout) {
        Ok(answer) => answer,
        Err(error) => return (None, Some(Off::Unreadable(error.to_string()))),
    };
    if !answer.status.success() {
        let said = answer.stderr.trim();
        let detail = match said {
            "" => format!("it ended with {}", answer.status),
            said => format!("it ended with {}: {}", answer.status, first_line(said)),
        };
        return (None, Some(Off::Unreadable(detail)));
    }
    let text = match answer.stdout.trim() {
        "" => answer.stderr.trim(),
        text => text,
    };
    if text.is_empty() {
        return (
            None,
            Some(Off::Unreadable("it printed nothing".to_string())),
        );
    }
    let unreadable = || Off::Unreadable(format!("it printed `{}`", first_line(text)));
    let Some(version) = text
        .strip_prefix(prefix)
        .and_then(|rest| rest.split_whitespace().next())
    else {
        return (None, Some(unreadable()));
    };
    match judge(version) {
        Some(off) => (Some(version.to_string()), off),
        None => (None, Some(unreadable())),
    }
}

fn first_line(text: &str) -> &str {
    let line = text.lines().next().unwrap_or("");
    match line.char_indices().nth(200) {
        Some((end, _)) => &line[..end],
        None => line,
    }
}

impl LanguageCheck {
    fn new(
        language: Language,
        user: &UserSettings,
        program: Option<PathBuf>,
        version: Option<String>,
        problem: Option<Off>,
    ) -> LanguageCheck {
        // The setting wins, and what was found is still told.
        let off = if user.languages_off.contains(&language) {
            Some(Off::Setting)
        } else {
            problem
        };
        LanguageCheck {
            language,
            program,
            version,
            off,
        }
    }

    /// Why the language is off, with what to do, or `None` when it is on. It follows a
    /// "because", so it starts in lower case.
    pub fn why(&self) -> Option<String> {
        Some(
            self.off
                .as_ref()?
                .why(self.language, self.program.as_deref()),
        )
    }
}

/// The user's own settings file, as messages name it.
fn settings_file() -> String {
    user_config_path().map_or_else(
        || "$XDG_CONFIG_HOME/chaos/config.toml, else ~/.config/chaos/config.toml".to_string(),
        |file| file.display().to_string(),
    )
}

const LOOKS_AGAIN: &str = "Chaos looks again each time it starts.";

impl Off {
    /// As `LanguageCheck::why`, with the program that was asked or looked for.
    pub fn why(&self, language: Language, program: Option<&Path>) -> String {
        let shown = |program: Option<&Path>| match program {
            Some(program) => program.display().to_string(),
            None if language == Language::Rust => "cargo".to_string(),
            None => language.key().to_string(),
        };
        let file = settings_file();
        match (self, language) {
            (Off::Setting, _) => format!(
                "`languages_off` in your own settings file ({file}) turns it off. Take `{}` out of that list to turn it on.",
                language.key()
            ),
            (Off::Missing, Language::Python) => format!(
                "no `python3` was found on your path. Install Python {PYTHON_RANGE_TEXT}. A project with an interpreter of its own (a .venv or venv folder, an active virtual environment, or `python` in chaos.toml) is still audited with that one. {LOOKS_AGAIN}"
            ),
            (Off::Missing, Language::TypeScript) => match program {
                Some(node) => format!(
                    "`node` in your own settings file ({file}) names {}, which is not a program that can run. Set `node` to the path of Node {OLDEST_NODE_TEXT} or newer. {LOOKS_AGAIN}",
                    node.display()
                ),
                None => format!(
                    "Node was not found on your path. Install Node {OLDEST_NODE_TEXT} or newer, or set `node` to its path in your own settings file ({file}). {LOOKS_AGAIN}"
                ),
            },
            (Off::Missing, Language::Php) => match program {
                Some(php) => format!(
                    "`php` in your own settings file ({file}) names {}, which is not a program that can run. Set `php` to the path of PHP {PHP_RANGE_TEXT}. {LOOKS_AGAIN}",
                    php.display()
                ),
                None => format!(
                    "PHP was not found on your path. Install PHP {PHP_RANGE_TEXT}, or set `php` to its path in your own settings file ({file}). {LOOKS_AGAIN}"
                ),
            },
            (Off::Missing, Language::Rust) => match program {
                Some(cargo) => format!(
                    "`cargo` in your own settings file ({file}) names {}, which is not a program that can run. Set `cargo` to the path of the cargo of Rust {RUST_OLDEST_TEXT} or newer. {LOOKS_AGAIN}",
                    cargo.display()
                ),
                None => format!(
                    "Rust was not found: there is no `cargo` on your path or in the folder where rustup puts it, or it has no toolchain. Install Rust {RUST_OLDEST_TEXT} or newer from https://rustup.rs, or set `cargo` to its path in your own settings file ({file}). {LOOKS_AGAIN}"
                ),
            },
            // Rust has no newest version, so the first is not found today.
            (Off::TooNew { found, .. } | Off::TooOld { found, .. }, Language::Rust) => format!(
                "{} is of Rust {found}, and Chaos supports Rust {RUST_OLDEST_TEXT} and newer. Run `rustup update`, or set `cargo` to the path of a newer one in your own settings file ({file}). A project with a toolchain of its own (by rust-toolchain.toml or `rustup override`) is still audited with that one. {LOOKS_AGAIN}",
                shown(program)
            ),
            (Off::OldRustup(found), _) => format!(
                "{} is of rustup {found}. Chaos needs rustup {RUSTUP_OLDEST_TEXT} or newer, because an older one downloads a toolchain that is missing. Run `rustup self update`, or update it the way you installed it. {LOOKS_AGAIN}",
                shown(program)
            ),
            (Off::Unreadable(detail), Language::Rust) => format!(
                "`{} --version` gave no version that Chaos can read ({detail}). Chaos supports Rust {RUST_OLDEST_TEXT} and newer, on your path or as `cargo` in your own settings file ({file}). {LOOKS_AGAIN}",
                shown(program)
            ),
            (Off::TooNew { found, supports }, Language::Php) => format!(
                "{} is PHP {found}, which is newer than Chaos supports: PHP {supports}. Put a supported `php` first on your path, or set `php` to its path in your own settings file ({file}). {LOOKS_AGAIN}",
                shown(program)
            ),
            (Off::TooOld { found, .. }, Language::Php) => format!(
                "{} is PHP {found}, and Chaos supports PHP {PHP_RANGE_TEXT}. Put a newer `php` first on your path, or set `php` to its path in your own settings file ({file}). {LOOKS_AGAIN}",
                shown(program)
            ),
            (Off::Unreadable(detail), Language::Php) => format!(
                "`{} --version` gave no version that Chaos can read ({detail}). Chaos supports PHP {PHP_RANGE_TEXT}, on your path or as `php` in your own settings file ({file}). {LOOKS_AGAIN}",
                shown(program)
            ),
            (Off::TooNew { found, supports }, Language::Python) => format!(
                "{} is Python {found}, which is newer than Chaos supports: Python {supports}. Put a supported `python3` first on your path, or give the project an interpreter of its own (a .venv or venv folder, or `python` in chaos.toml). {LOOKS_AGAIN}",
                shown(program)
            ),
            // Node has no newest version, so this is not found today.
            (Off::TooNew { found, supports }, Language::TypeScript) => format!(
                "{} is Node {found}, which is newer than Chaos supports: Node {supports}. Set `node` to the path of a supported one in your own settings file ({file}). {LOOKS_AGAIN}",
                shown(program)
            ),
            (Off::TooOld { found, .. }, Language::Python) => format!(
                "{} is Python {found}, and Chaos supports Python {PYTHON_RANGE_TEXT}. Put a newer `python3` first on your path, or give the project an interpreter of its own. {LOOKS_AGAIN}",
                shown(program)
            ),
            (Off::TooOld { found, .. }, Language::TypeScript) => format!(
                "{} is Node {found}, and Chaos needs Node {OLDEST_NODE_TEXT} or newer. Put a newer one first on your path, or set `node` to its path in your own settings file ({file}). {LOOKS_AGAIN}",
                shown(program)
            ),
            (Off::Unreadable(detail), Language::Python) => format!(
                "`{} --version` gave no version that Chaos can read ({detail}). Chaos supports Python {PYTHON_RANGE_TEXT} as `python3` on your path. {LOOKS_AGAIN}",
                shown(program)
            ),
            (Off::Unreadable(detail), Language::TypeScript) => format!(
                "`{} --version` gave no version that Chaos can read ({detail}). Chaos needs Node {OLDEST_NODE_TEXT} or newer, on your path or as `node` in your own settings file ({file}). {LOOKS_AGAIN}",
                shown(program)
            ),
        }
    }

    fn key(&self) -> &'static str {
        match self {
            Off::Setting => "setting",
            Off::Missing => "missing",
            Off::TooOld { .. } | Off::OldRustup(_) => "too_old",
            Off::TooNew { .. } => "too_new",
            Off::Unreadable(_) => "unreadable",
        }
    }
}

impl HostCheck {
    fn of(&self, language: Language) -> Option<&LanguageCheck> {
        self.languages.iter().find(|l| l.language == language)
    }

    /// Whether the language is on. One that was not checked counts as on.
    pub fn is_on(&self, language: Language) -> bool {
        self.why_off(language).is_none()
    }

    /// Why the language is off, or `None` when it is on or was not checked.
    pub fn why_off(&self, language: Language) -> Option<String> {
        self.of(language)?.why()
    }

    pub fn report(&self) -> CheckReport {
        CheckReport {
            languages: self.languages.iter().map(LanguageReport::of).collect(),
            folder: None,
        }
    }

    /// One line per language.
    pub fn text(&self) -> String {
        self.report().text()
    }
}

/// What `chaos check` and the `check` tool answer.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
pub struct CheckReport {
    /// Python, then TypeScript, which covers JavaScript too, then PHP, then Rust.
    pub languages: Vec<LanguageReport>,
    /// What an audit in the folder would use, when a folder was given.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub folder: Option<FolderReport>,
}

#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
pub struct LanguageReport {
    /// `python`, `typescript`, `php` or `rust`.
    pub language: String,
    pub on: bool,
    /// The interpreter that was asked.
    pub program: Option<String>,
    pub version: Option<String>,
    /// `setting`, `missing`, `too_old`, `too_new` or `unreadable`, when it is off.
    pub off: Option<String>,
    /// Why it is off and what to do, when it is off.
    pub why: Option<String>,
}

impl LanguageReport {
    fn of(check: &LanguageCheck) -> LanguageReport {
        LanguageReport {
            language: check.language.key().to_string(),
            on: check.off.is_none(),
            program: check.program.as_ref().map(|p| p.display().to_string()),
            version: check.version.clone(),
            off: check.off.as_ref().map(|off| off.key().to_string()),
            why: check.why(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
pub struct FolderReport {
    pub path: String,
    /// One per language.
    pub tools: Vec<ToolReport>,
}

/// What runs the tests of one language in the folder, or why nothing can.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
pub struct ToolReport {
    /// `python`, `typescript`, `php` or `rust`.
    pub language: String,
    /// The folder of the project, where its tests run from.
    pub project: Option<String>,
    /// `pytest`, `vitest`, `jest`, `phpunit` or `cargo test`.
    pub runner: Option<String>,
    pub version: Option<String>,
    /// The Python, Node or PHP that runs the runner, or cargo itself.
    pub interpreter: Option<String>,
    /// Why an audit there could not run, or that there is no project of this language.
    pub problem: Option<String>,
}

impl CheckReport {
    pub fn text(&self) -> String {
        let mut text = String::new();
        for (report, language) in self.languages.iter().zip(Language::ALL) {
            let line = match (&report.why, &report.program, &report.version) {
                (Some(why), _, _) => format!("{}: off. {}", language.name(), capital(why)),
                (None, Some(program), Some(version)) => {
                    let interpreter = match language {
                        Language::Python => "Python",
                        Language::TypeScript => "Node",
                        Language::Php => "PHP",
                        Language::Rust => "cargo",
                    };
                    format!(
                        "{}: on, {interpreter} {version} at {program}.",
                        language.name()
                    )
                }
                (None, _, _) => format!("{}: not checked.", language.name()),
            };
            text.push_str(&line);
            text.push('\n');
        }
        if let Some(folder) = &self.folder {
            text.push_str(&format!("\nAn audit in {} would use:\n", folder.path));
            for (tool, language) in folder.tools.iter().zip(Language::ALL) {
                let line = match tool {
                    ToolReport {
                        problem: Some(problem),
                        ..
                    } => format!("{}: nothing. {}", language.name(), capital(problem)),
                    ToolReport {
                        runner: Some(runner),
                        version: Some(version),
                        interpreter: Some(interpreter),
                        project: Some(project),
                        ..
                    } => format!(
                        "{}: {runner} {version}, run by {interpreter}, for the project in {project}.",
                        language.name()
                    ),
                    _ => format!("{}: nothing.", language.name()),
                };
                text.push_str(&line);
                text.push('\n');
            }
        }
        text
    }
}

fn capital(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// What `chaos check` and the `check` tool answer: the host check from the start, and with a
/// folder also what an audit of a file in that folder would use. That runs no tests, but it
/// asks the project's interpreter for its versions as an audit does.
pub fn report(folder: Option<&Path>, user: &UserSettings) -> Result<CheckReport, String> {
    let mut report = user.host.report();
    if let Some(folder) = folder {
        let real = folder
            .canonicalize()
            .map_err(|error| format!("cannot use {}: {error}", folder.display()))?;
        if !real.is_dir() {
            return Err(format!("{} is not a folder.", folder.display()));
        }
        report.folder = Some(FolderReport {
            path: real.display().to_string(),
            tools: Language::ALL
                .into_iter()
                .map(|language| tool_in(&real, language, user))
                .collect(),
        });
    }
    Ok(report)
}

fn tool_in(folder: &Path, language: Language, user: &UserSettings) -> ToolReport {
    let mut tool = ToolReport {
        language: language.key().to_string(),
        project: None,
        runner: None,
        version: None,
        interpreter: None,
        problem: None,
    };
    let problem = |error: SetupError| match error {
        // The folder stands for the file, so the reason alone says it.
        SetupError::LanguageOff { language, why, .. } => language_off(language, &why) + ".",
        error => error.to_string(),
    };
    let location = match locate_folder(folder, language, user) {
        Ok(Some(location)) => location,
        Ok(None) => {
            let name = match language {
                Language::Php => "composer.json",
                Language::Rust => "Cargo.toml",
                Language::Python | Language::TypeScript => "package.json",
            };
            tool.problem = Some(format!(
                "there is no {name} in {} or in a folder above it that Chaos may use.",
                folder.display()
            ));
            return tool;
        }
        Err(error) => {
            tool.problem = Some(problem(error));
            return tool;
        }
    };
    tool.project = Some(location.root.display().to_string());
    let found = load_settings(&location.root).and_then(|settings| {
        let project = open_project(location, &settings, user)?;
        match language {
            Language::Python => Ok((
                "pytest".to_string(),
                format!("{}.{}", project.pytest_version.0, project.pytest_version.1),
                project.python,
            )),
            Language::TypeScript => {
                let runner = find_runner(&project, &settings)?;
                Ok((
                    runner.kind.name().to_string(),
                    runner.version.to_string(),
                    runner.node,
                ))
            }
            Language::Php => {
                let runner = find_phpunit(&project, &settings)?;
                let (major, minor, patch) = runner.phpunit_version;
                Ok((
                    "phpunit".to_string(),
                    format!("{major}.{minor}.{patch}"),
                    runner.php,
                ))
            }
            Language::Rust => {
                let toolchain = check_folder(&project)?;
                let (major, minor, patch) = toolchain.version;
                Ok((
                    "cargo test".to_string(),
                    format!("{major}.{minor}.{patch}"),
                    toolchain.cargo,
                ))
            }
        }
    });
    match found {
        Ok((runner, version, interpreter)) => {
            tool.runner = Some(runner);
            tool.version = Some(version);
            tool.interpreter = Some(interpreter.display().to_string());
        }
        Err(error) => tool.problem = Some(problem(error)),
    }
    tool
}

#[cfg(test)]
mod tests;
