use super::*;
use std::fs;
use std::os::unix::fs::symlink;
use std::time::Instant;
use tempfile::TempDir;

/// The committed scripts that stand in for an interpreter: each prints the file beside its
/// link, so no test runs a file it has just written.
fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

struct Machine {
    _tmp: TempDir,
    base: PathBuf,
}

impl Machine {
    fn new() -> Machine {
        let tmp = TempDir::new().unwrap();
        let base = tmp.path().canonicalize().unwrap();
        fs::create_dir_all(base.join("bin")).unwrap();
        Machine { _tmp: tmp, base }
    }

    /// A program in `folder` that answers `--version` with `answer`.
    fn program(&self, folder: &str, name: &str, answer: &str) -> PathBuf {
        let dir = self.base.join(folder);
        fs::create_dir_all(&dir).unwrap();
        let link = dir.join(name);
        let script = match name {
            "node" => "fake_node.sh",
            "php" => "fake_php.sh",
            _ => "fake_python.sh",
        };
        symlink(fixture(script), &link).unwrap();
        fs::write(dir.join(format!("{name}.answer")), answer).unwrap();
        link
    }

    fn env(&self) -> Env {
        Env {
            path: Some(self.base.join("bin").into_os_string()),
            node: None,
            php: None,
            cargo: None,
            homes: Homes::default(),
            timeout: Duration::from_secs(5),
        }
    }
}

fn user() -> UserSettings {
    UserSettings {
        allowed_folders: vec![],
        allow_project_commands: false,
        languages_off: vec![],
        host: HostCheck::default(),
    }
}

fn of(host: &HostCheck, language: Language) -> &LanguageCheck {
    host.languages
        .iter()
        .find(|l| l.language == language)
        .unwrap()
}

#[test]
fn the_floors_are_on_and_below_them_is_too_old() {
    for (python, node, python_on, node_on) in [
        ("Python 3.11.0\n", "v22.0.0\n", true, true),
        ("Python 3.10.9\n", "v21.7.3\n", false, false),
        ("Python 3.12.0+\n", "v22.1.0-nightly20250101\n", true, true),
        ("Python 3.14.0rc1\n", "v25.9.0\n", true, true),
        ("Python 2.7.18\n", "v8.17.0\n", false, false),
    ] {
        let machine = Machine::new();
        let python3 = machine.program("bin", "python3", python);
        let node_program = machine.program("bin", "node", node);
        let host = check(&user(), &machine.env());
        let (p, n) = (of(&host, Language::Python), of(&host, Language::TypeScript));
        assert_eq!(p.program.as_deref(), Some(python3.as_path()), "{python}");
        assert_eq!(n.program.as_deref(), Some(node_program.as_path()), "{node}");
        assert_eq!(p.off.is_none(), python_on, "{python}: {p:?}");
        assert_eq!(n.off.is_none(), node_on, "{node}: {n:?}");
        if !python_on {
            assert!(
                matches!(&p.off, Some(Off::TooOld { needs: "3.11", .. })),
                "{p:?}"
            );
        }
        if !node_on {
            assert!(
                matches!(&n.off, Some(Off::TooOld { needs: "22", .. })),
                "{n:?}"
            );
        }
        assert_eq!(host.is_on(Language::Python), python_on);
        assert_eq!(host.is_on(Language::TypeScript), node_on);
    }
}

#[test]
fn the_version_is_kept_as_the_program_wrote_it() {
    let machine = Machine::new();
    machine.program("bin", "python3", "Python 3.12.0+\n");
    machine.program("bin", "node", "v22.1.0-nightly20250101\n");
    let host = check(&user(), &machine.env());
    let p = of(&host, Language::Python);
    assert_eq!(p.version.as_deref(), Some("3.12.0+"));
    let n = of(&host, Language::TypeScript);
    assert_eq!(n.version.as_deref(), Some("22.1.0-nightly20250101"));
    let too_old = Machine::new();
    too_old.program("bin", "python3", "Python 3.10.9\n");
    too_old.program("bin", "node", "v21.7.3\n");
    let host = check(&user(), &too_old.env());
    assert_eq!(
        of(&host, Language::Python).off,
        Some(Off::TooOld {
            found: "3.10.9".to_string(),
            needs: "3.11"
        })
    );
    assert_eq!(
        of(&host, Language::TypeScript).off,
        Some(Off::TooOld {
            found: "21.7.3".to_string(),
            needs: "22"
        })
    );
}

#[test]
fn a_shim_that_prints_nothing_is_unreadable() {
    let machine = Machine::new();
    machine.program("bin", "python3", "");
    machine.program("bin", "node", "");
    let host = check(&user(), &machine.env());
    for language in [Language::Python, Language::TypeScript] {
        let found = of(&host, language);
        assert!(matches!(found.off, Some(Off::Unreadable(_))), "{found:?}");
        assert!(found.version.is_none(), "{found:?}");
        assert!(!host.is_on(language));
    }
}

#[test]
fn an_answer_that_is_no_version_is_unreadable() {
    let machine = Machine::new();
    machine.program("bin", "python3", "pyenv: python3: command not found\n");
    machine.program("bin", "node", "v22\n");
    let host = check(&user(), &machine.env());
    for language in [Language::Python, Language::TypeScript] {
        let found = of(&host, language);
        let Some(Off::Unreadable(detail)) = &found.off else {
            panic!("{found:?}");
        };
        assert!(!detail.is_empty(), "{found:?}");
    }
}

#[test]
fn no_program_is_missing() {
    let machine = Machine::new();
    let host = check(&user(), &machine.env());
    for language in [Language::Python, Language::TypeScript] {
        let found = of(&host, language);
        assert_eq!(found.off, Some(Off::Missing), "{found:?}");
        assert_eq!(found.program, None);
    }
    let host = super::check(
        &user(),
        &Env {
            path: None,
            ..machine.env()
        },
    );
    assert_eq!(of(&host, Language::Python).off, Some(Off::Missing));
}

#[test]
fn a_program_that_hangs_is_unreadable_after_the_limit() {
    let machine = Machine::new();
    let python3 = machine.program("bin", "python3", "Python 3.12.0\n");
    fs::write(machine.base.join("bin/python3.sleep"), "").unwrap();
    let env = Env {
        timeout: Duration::from_millis(300),
        ..machine.env()
    };
    let started = Instant::now();
    let host = check(&user(), &env);
    assert!(started.elapsed() < Duration::from_secs(5));
    let found = of(&host, Language::Python);
    assert_eq!(found.program.as_deref(), Some(python3.as_path()));
    assert!(matches!(found.off, Some(Off::Unreadable(_))), "{found:?}");
}

#[test]
fn the_setting_turns_a_working_language_off() {
    let machine = Machine::new();
    machine.program("bin", "python3", "Python 3.12.0\n");
    machine.program("bin", "node", "v22.0.0\n");
    let user = UserSettings {
        languages_off: vec![Language::TypeScript],
        ..user()
    };
    let host = check(&user, &machine.env());
    assert_eq!(of(&host, Language::TypeScript).off, Some(Off::Setting));
    assert!(!host.is_on(Language::TypeScript));
    assert!(host.is_on(Language::Python));
    let why = of(&host, Language::TypeScript).why().unwrap();
    assert!(why.contains("languages_off"), "{why}");
}

#[test]
fn the_node_setting_comes_before_the_path() {
    let machine = Machine::new();
    machine.program("bin", "node", "v20.0.0\n");
    let chosen = machine.program("tools", "node", "v24.1.0\n");
    let env = Env {
        node: Some(chosen.clone()),
        ..machine.env()
    };
    let host = check(&user(), &env);
    let found = of(&host, Language::TypeScript);
    assert_eq!(found.program.as_deref(), Some(chosen.as_path()));
    assert_eq!(found.off, None, "{found:?}");
    let gone = Env {
        node: Some(machine.base.join("nowhere/node")),
        ..machine.env()
    };
    let found = check_typescript(&user(), &gone);
    assert_eq!(found.off, Some(Off::Missing), "{found:?}");
    let why = found.why().unwrap();
    assert!(
        why.contains("nowhere/node") && why.contains("`node`"),
        "{why}"
    );
}

#[test]
fn a_node_of_a_package_folder_is_not_taken() {
    let machine = Machine::new();
    machine.program("project/node_modules/.bin", "node", "v22.0.0\n");
    let path = std::env::join_paths([
        machine.base.join("project/node_modules/.bin"),
        machine.base.join("bin"),
    ])
    .unwrap();
    let env = Env {
        path: Some(path),
        ..machine.env()
    };
    let found = check_typescript(&user(), &env);
    assert_eq!(found.off, Some(Off::Missing), "{found:?}");
}

#[test]
fn a_relative_folder_on_the_path_is_passed_over() {
    let machine = Machine::new();
    machine.program("bin", "python3", "Python 3.12.0\n");
    let env = Env {
        path: Some(OsString::from(format!(
            ".:bin:{}",
            machine.base.join("bin").display()
        ))),
        ..machine.env()
    };
    let host = check(&user(), &env);
    let found = of(&host, Language::Python);
    assert_eq!(
        found.program.as_deref(),
        Some(machine.base.join("bin/python3").as_path())
    );
}

#[test]
fn each_reason_says_what_to_do() {
    let machine = Machine::new();
    let host = check(&user(), &machine.env());
    let python = of(&host, Language::Python).why().unwrap();
    assert!(python.contains("Python 3.11 to 3.15"), "{python}");
    let node = of(&host, Language::TypeScript).why().unwrap();
    assert!(node.contains("Node 22 or newer"), "{node}");
    assert!(node.contains("`node`"), "{node}");
    let text = host.text();
    assert!(text.contains("Python: off"), "{text}");
    assert!(text.contains("TypeScript and JavaScript: off"), "{text}");
    assert!(!text.contains('\u{2014}'), "{text}");
}

#[test]
fn the_check_is_quick() {
    let machine = Machine::new();
    machine.program("bin", "python3", "Python 3.12.0\n");
    machine.program("bin", "node", "v22.0.0\n");
    let started = Instant::now();
    let host = check(&user(), &machine.env());
    assert!(host.is_on(Language::Python) && host.is_on(Language::TypeScript));
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "{:?}",
        started.elapsed()
    );
}

#[test]
fn json_lists_every_language() {
    let machine = Machine::new();
    machine.program("bin", "python3", "Python 3.12.0\n");
    let host = check(&user(), &machine.env());
    let json = serde_json::to_value(host.report()).unwrap();
    let languages = json["languages"].as_array().unwrap();
    assert_eq!(languages.len(), 4);
    assert_eq!(languages[0]["language"], "python");
    assert_eq!(languages[0]["on"], true);
    assert_eq!(languages[0]["version"], "3.12.0");
    assert_eq!(languages[1]["language"], "typescript");
    assert_eq!(languages[1]["on"], false);
    assert_eq!(languages[1]["off"], "missing");
    assert!(languages[1]["why"].as_str().unwrap().contains("Node 22"));
    assert!(languages[1].get("note").is_none());
    assert_eq!(languages[2]["language"], "php");
    assert_eq!(languages[2]["off"], "missing");
    assert_eq!(languages[3]["language"], "rust");
    assert_eq!(languages[3]["off"], "missing");
}

#[test]
fn newer_than_chaos_supports_is_off() {
    for (python, on) in [
        ("Python 3.15.9\n", true),
        ("Python 3.16.0\n", false),
        ("Python 4.0.0\n", false),
    ] {
        let machine = Machine::new();
        machine.program("bin", "python3", python);
        let host = check(&user(), &machine.env());
        let found = of(&host, Language::Python);
        if on {
            assert_eq!(found.off, None, "{python}: {found:?}");
            continue;
        }
        let version = python.trim().trim_start_matches("Python ").to_string();
        assert_eq!(
            found.off,
            Some(Off::TooNew {
                found: version,
                supports: "3.11 to 3.15"
            }),
            "{python}"
        );
        let why = found.why().unwrap();
        assert!(why.contains("Python 3.11 to 3.15"), "{why}");
        assert!(why.contains("`python`"), "{why}");
        let json = serde_json::to_value(host.report()).unwrap();
        assert_eq!(json["languages"][0]["off"], "too_new", "{json}");
    }
}

/// The texts in the messages say what the numbers say.
#[test]
fn the_supported_versions_read_as_their_numbers() {
    use crate::project::{PYTHON_NEWEST, PYTHON_OLDEST, PYTHON_OLDEST_TEXT, PYTHON_RANGE_TEXT};
    use crate::typescript::runner::{OLDEST_NODE, OLDEST_NODE_TEXT};
    let (oldest, newest) = (PYTHON_OLDEST, PYTHON_NEWEST);
    assert_eq!(PYTHON_OLDEST_TEXT, format!("{}.{}", oldest.0, oldest.1));
    assert_eq!(
        PYTHON_RANGE_TEXT,
        format!("{}.{} to {}.{}", oldest.0, oldest.1, newest.0, newest.1)
    );
    assert_eq!(OLDEST_NODE_TEXT, OLDEST_NODE.to_string());
    let (oldest, newest) = (PHP_OLDEST, PHP_NEWEST);
    assert_eq!(
        PHP_RANGE_TEXT,
        format!("{}.{} to {}.{}", oldest.0, oldest.1, newest.0, newest.1)
    );
}

fn php_found(answer: &str) -> LanguageCheck {
    let machine = Machine::new();
    machine.program("bin", "php", answer);
    let host = check(&user(), &machine.env());
    let starts = fs::read_to_string(machine.base.join("bin/php.starts")).unwrap();
    assert!(starts.starts_with("-n --version|"), "{starts}");
    assert_eq!(starts.lines().count(), 1, "{starts}");
    of(&host, Language::Php).clone()
}

#[test]
fn php_is_checked_like_the_others() {
    let found = php_found("PHP 8.3.6 (cli) (built: Dec 17 2026 16:03:43) (NTS)\nCopyright\n");
    assert_eq!((found.off, found.version.as_deref()), (None, Some("8.3.6")));
    assert_eq!(php_found("PHP 8.6.0RC2 (cli)\n").off, None);

    let old = php_found("PHP 8.2.30 (cli)\n");
    assert!(matches!(old.off, Some(Off::TooOld { .. })), "{old:?}");
    let new = php_found("PHP 8.7.0-dev (cli)\n");
    assert!(matches!(new.off, Some(Off::TooNew { .. })), "{new:?}");
    let odd = php_found("nothing here\n");
    assert!(matches!(odd.off, Some(Off::Unreadable(_))), "{odd:?}");
    for found in [old, new, odd] {
        let why = found.why().unwrap();
        assert!(why.contains("PHP 8.3 to 8.6"), "{why}");
        assert!(why.contains("`php`"), "{why}");
    }
}

#[test]
fn a_machine_without_php_says_what_to_install() {
    let machine = Machine::new();
    let host = check(&user(), &machine.env());
    let why = of(&host, Language::Php).why().unwrap();
    assert!(why.contains("PHP was not found on your path"), "{why}");
    assert!(why.contains("Install PHP 8.3 to 8.6"), "{why}");
    let text = host.text();
    assert!(text.contains("PHP: off. PHP was not found"), "{text}");
}

#[test]
fn the_php_setting_comes_before_the_path_and_the_language_can_be_off() {
    let machine = Machine::new();
    machine.program("bin", "php", "PHP 8.2.0 (cli)\n");
    let chosen = machine.program("tools", "php", "PHP 8.4.1 (cli)\n");
    let env = Env {
        php: Some(chosen.clone()),
        ..machine.env()
    };
    let found = check_php(&user(), &env);
    assert_eq!((found.program, found.off), (Some(chosen), None));
    let gone = Env {
        php: Some(machine.base.join("nowhere/php")),
        ..machine.env()
    };
    let why = check_php(&user(), &gone).why().unwrap();
    assert!(
        why.contains("nowhere/php") && why.contains("`php`"),
        "{why}"
    );
    let user = UserSettings {
        languages_off: vec![Language::Php],
        ..user()
    };
    let found = check_php(&user, &env);
    assert_eq!(found.off, Some(Off::Setting));
    assert!(found.why().unwrap().contains("Take `php` out"));
}

impl Machine {
    /// A rustup in `folder`, whose default toolchain is `version`, or without one.
    fn rustup(&self, folder: &str, version: &str) -> PathBuf {
        let bin = self.base.join(folder).join("bin");
        fs::create_dir_all(&bin).unwrap();
        for name in ["cargo", "rustup"] {
            symlink(fixture("fake_rustup.sh"), bin.join(name)).unwrap();
        }
        fs::write(self.base.join(folder).join("default"), version).unwrap();
        fs::create_dir_all(self.base.join(folder).join("toolchains").join(version)).unwrap();
        bin.join("cargo")
    }
}

#[test]
fn rust_is_checked_like_the_others() {
    for (version, on) in [
        ("1.94.0", true),
        ("1.100.1", true),
        ("1.101.0-nightly", true),
        ("1.93.1", false),
    ] {
        let machine = Machine::new();
        let cargo = machine.rustup(".", version).canonicalize().unwrap();
        let host = check(&user(), &machine.env());
        let found = of(&host, Language::Rust);
        let program = found.program.as_ref().unwrap();
        assert_eq!(program.canonicalize().unwrap(), cargo);
        assert_eq!(found.version.as_deref(), Some(version));
        assert_eq!(found.off.is_none(), on, "{found:?}");
        let starts = fs::read_to_string(machine.base.join("starts")).unwrap();
        assert!(starts.contains("cargo --version|"), "{starts}");
        assert!(
            starts.lines().all(|line| line.contains("|install=0|")),
            "{starts}"
        );
        let text = host.text();
        if on {
            assert!(
                text.contains(&format!("Rust: on, cargo {version} at ")),
                "{text}"
            );
        } else {
            let why = found.why().unwrap();
            assert!(
                why.contains("Rust 1.93.1, and Chaos supports Rust 1.94 and newer"),
                "{why}"
            );
            assert!(why.contains("rust-toolchain.toml"), "{why}");
        }
    }
}

#[test]
fn a_machine_without_a_rust_that_runs_says_what_to_install() {
    let nothing = Machine::new();
    let without = nothing.env();
    // Rustup is there, but it stands in front of nothing.
    let empty = Machine::new();
    empty.rustup(".", "");
    let gone = Machine::new();
    gone.rustup(".", "1.94.1");
    fs::write(gone.base.join("default"), "1.95.0").unwrap();
    let mut texts = vec![];
    for env in [without, empty.env(), gone.env()] {
        let host = check(&user(), &env);
        let found = of(&host, Language::Rust);
        assert_eq!((&found.off, &found.program), (&Some(Off::Missing), &None));
        texts.push(found.why().unwrap());
    }
    assert!(
        texts[0].contains("Install Rust 1.94 or newer from https://rustup.rs"),
        "{}",
        texts[0]
    );
    assert!(texts[0].contains("`cargo`"), "{}", texts[0]);
    assert!(texts.iter().all(|text| *text == texts[0]), "{texts:?}");
}

#[test]
fn cargo_can_be_named_or_found_where_rustup_puts_it_and_rust_can_be_off() {
    let machine = Machine::new();
    let usual = machine.rustup("home/.cargo", "1.94.1");
    let named = machine.rustup("own", "1.100.1");
    let env = Env {
        homes: Homes {
            user: Some(machine.base.join("home")),
            ..Homes::default()
        },
        ..machine.env()
    };
    let found = check_rust(&user(), &env);
    assert_eq!((found.program, found.off), (Some(usual), None));
    let env = Env {
        cargo: Some(named.clone()),
        ..env
    };
    let found = check_rust(&user(), &env);
    assert_eq!((found.program, found.off), (Some(named), None));
    let gone = Env {
        cargo: Some(machine.base.join("nowhere/cargo")),
        ..env.clone()
    };
    let why = check_rust(&user(), &gone).why().unwrap();
    assert!(
        why.contains("nowhere/cargo") && why.contains("`cargo`"),
        "{why}"
    );
    let user = UserSettings {
        languages_off: vec![Language::Rust],
        ..user()
    };
    let found = check_rust(&user, &env);
    assert_eq!(found.off, Some(Off::Setting));
    assert!(found.why().unwrap().contains("Take `rust` out"));
}

#[test]
fn the_supported_rust_reads_as_its_numbers() {
    assert_eq!(
        RUST_OLDEST_TEXT,
        format!("{}.{}", RUST_OLDEST.0, RUST_OLDEST.1)
    );
}

#[test]
fn an_old_rustup_is_named_and_downloads_nothing() {
    let machine = Machine::new();
    let cargo = machine.rustup("own", "1.94.1");
    fs::write(machine.base.join("own/default"), "stable").unwrap();
    fs::write(machine.base.join("own/rustup-version"), "1.27.1").unwrap();
    let env = Env {
        cargo: Some(cargo.clone()),
        ..machine.env()
    };
    let found = check_rust(&user(), &env);
    assert_eq!(found.off, Some(Off::OldRustup("1.27.1".to_string())));
    let why = found.why().unwrap();
    assert!(
        why.contains(&format!("{} is of rustup 1.27.1", cargo.display())),
        "{why}"
    );
    assert!(
        why.contains("rustup 1.28 or newer") && why.contains("`rustup self update`"),
        "{why}"
    );
    assert!(!machine.base.join("own/downloads").exists());
}
