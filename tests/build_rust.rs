//! Builds small crates with the real cargo and all changes in them, and starts the programs.

#[path = "common/rust.rs"]
mod common;

use assert_cmd::cargo::cargo_bin_cmd;
use chaos::config::Settings;
use chaos::limits::Machine;
use chaos::rust::build::{
    BuildError, BuildFolder, Built, NOT_COMPILED_HERE, build, build_original,
};
use chaos::rust::cargo::Features;
use common::{GB, Repo, helper, machine, manifest, run};
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

fn left_out(built: &Built) -> Vec<(u32, &'static str)> {
    let left_out = built.left_out.iter();
    left_out
        .map(|left_out| (left_out.id, left_out.reason))
        .collect()
}

// How it starts.

const TWO: &str = "pub fn two() -> i32 { 1 + 1 }\n#[test]\nfn is_two() { assert_eq!(two(), 2); }\n";

#[tokio::test]
async fn a_change_is_on_in_the_program_that_was_built() {
    let repo = Repo::package(&[("src/lib.rs", TWO)]);
    let opened = repo.open("src/lib.rs", &Settings::default());
    let folder = repo.folder();
    let built = opened.build_in(&folder).await.unwrap();
    assert_eq!((built.rounds, left_out(&built)), (1, vec![]));
    assert!(built.programs[0].file.starts_with(folder.path()));
    let ran = run(&opened, &built.programs[0], 0).await;
    assert!(ran.passed, "{}", ran.output);
    assert_eq!(ran.reached.len(), opened.found.mutants.len());
    let ran = run(&opened, &built.programs[0], opened.id("1 + 1", "1 - 1")).await;
    assert!(
        !ran.passed && ran.output.contains("left: 0"),
        "{}",
        ran.output
    );
    // Nothing of it is in the project.
    let files: Vec<_> = fs::read_dir(repo.base.join("repo")).unwrap().collect();
    assert_eq!(files.len(), 2, "{files:?}");
}

#[tokio::test]
async fn missing_crates_are_told() {
    let repo = Repo::package(&[("src/lib.rs", TWO)]);
    let needs = "[dependencies]\nno-such-crate-of-chaos = \"1\"\n";
    repo.write("repo/Cargo.toml", &manifest("a", needs));
    let opened = repo.open("src/lib.rs", &Settings::default());
    let error = opened.build_in(&repo.folder()).await.unwrap_err();
    assert!(matches!(error, BuildError::MissingCrate { .. }), "{error}");
    let text = error.to_string();
    assert!(text.contains("no-such-crate-of-chaos"), "{text}");
    assert!(text.contains("Run `cargo fetch` in"), "{text}");
}

/// The helper is known in every package of the workspace, and in no other.
#[tokio::test]
async fn dependencies_are_built_without_us() {
    let repo = Repo::package(&[
        ("src/lib.rs", TWO),
        ("out/src/lib.rs", "extern crate chaos_rt;\n"),
    ]);
    repo.write("repo/out/Cargo.toml", &manifest("out", "[workspace]\n"));
    let needs = "[dependencies]\nout = { path = \"out\" }\n";
    repo.write("repo/Cargo.toml", &manifest("a", needs));
    let opened = repo.open("src/lib.rs", &Settings::default());
    let error = opened.build_in(&repo.folder()).await.unwrap_err();
    assert!(matches!(error, BuildError::DoesNotBuild { .. }), "{error}");
    assert!(
        error.to_string().contains("find crate for `chaos_rt`"),
        "{error}"
    );
}

#[tokio::test]
async fn a_workspace_of_two_packages_builds() {
    let user = "pub fn four() -> i32 { a::two() + a::two() }\n#[test]\nfn is_four() { assert_eq!(four(), 4); }\n";
    let repo = Repo::new(&[
        (
            "Cargo.toml",
            "[workspace]\nresolver = \"2\"\nmembers = [\"a\", \"b\"]\n",
        ),
        ("a/Cargo.toml", &manifest("a", "")),
        // Both forbid warnings, and the first one has some.
        (
            "a/src/lib.rs",
            &format!("#![deny(warnings)]\nfn unused() {{}}\n{TWO}"),
        ),
        (
            "b/Cargo.toml",
            &manifest("b", "[dependencies]\na = { path = \"../a\" }\n"),
        ),
        ("b/src/lib.rs", user),
        (
            ".cargo/config.toml",
            "[build]\nrustflags = [\"-Dwarnings\"]\n",
        ),
    ]);
    let settings = Settings {
        tests: Some(vec!["a".to_string(), "b".to_string()]),
        ..Settings::default()
    };
    let opened = repo.open("a/src/lib.rs", &settings);
    let folder = repo.folder();
    let built = opened.build_in(&folder).await.unwrap();
    assert_eq!((built.rounds, left_out(&built)), (1, vec![]));
    assert_eq!(built.programs.len(), 2);
    let minus = opened.id("1 + 1", "1 - 1");
    for program in &built.programs {
        assert!(run(&opened, program, 0).await.passed);
        let ran = run(&opened, program, minus).await;
        assert!(
            !ran.passed && ran.reached.contains(&minus),
            "{}",
            ran.output
        );
    }
}

const STARTED: &str = r#"
use std::{env, fs, path::Path};
#[test]
fn starts_as_with_cargo() {
    let folder = env::var("CARGO_MANIFEST_DIR").unwrap();
    assert_eq!(folder, env!("CARGO_MANIFEST_DIR"));
    assert_eq!(env::current_dir().unwrap(), Path::new(&folder));
    assert_eq!(fs::read_to_string("beside.txt").unwrap(), "here");
    assert_eq!(env::var("CARGO_PKG_DESCRIPTION").unwrap(), "two\nlines");
    assert_eq!(env::var("INSIDE").unwrap(), "inside");
    assert_eq!(env::var("BOTH").unwrap(), "inside");
    assert_eq!(env::var("ABOVE").unwrap(), "above");
    assert_eq!(env::var("SHARED").unwrap(), "shared");
    assert_eq!(env::var("BY_THE_RUNNER").unwrap(), "a b");
    assert!(env::var("CHAOS_BUILD").is_err());
    assert_eq!(a::two(), 2);
    let program = env!("CARGO_BIN_EXE_a");
    let output = std::process::Command::new(program).output().unwrap();
    assert_eq!(output.stdout, b"2\n");
}
"#;

/// With config files in the project, above it, and included from outside. The one above names a
/// wrapper that does not exist, which would stop the build if it was used.
#[tokio::test]
async fn a_program_starts_as_cargo_starts_it() {
    let repo = Repo::new(&[
        (
            "Cargo.toml",
            &manifest("a", "description = \"two\\nlines\"\n"),
        ),
        ("beside.txt", "here"),
        ("src/lib.rs", TWO),
        ("src/main.rs", "fn main() { println!(\"{}\", a::two()); }\n"),
        ("tests/it.rs", STARTED),
        (
            ".cargo/config.toml",
            "include = [\"../../shared.toml\"]\n[env]\nINSIDE = \"inside\"\nBOTH = \"inside\"\n\
             [target.'cfg(unix)']\nrunner = [\"env\", \"BY_THE_RUNNER=a b\"]\n",
        ),
    ]);
    repo.write("shared.toml", "[env]\nSHARED = \"shared\"\n");
    repo.write(
        ".cargo/config.toml",
        "[env]\nABOVE = \"above\"\nBOTH = \"above\"\n[build]\nrustc-wrapper = \"/no/such/wrapper\"\n",
    );
    let opened = repo.open("src/lib.rs", &Settings::default());
    assert_eq!(opened.workspace.configs_above.len(), 1);
    assert_eq!(opened.workspace.includes_outside.len(), 1);
    let folder = repo.folder();
    let built = opened.build_in(&folder).await.unwrap();
    assert_eq!(built.programs.len(), 3);
    for program in &built.programs {
        assert_eq!(program.runner, ["env", "BY_THE_RUNNER=a b"]);
        let ran = run(&opened, program, 0).await;
        assert!(ran.passed, "{}: {}", program.target, ran.output);
    }
    let test = built.programs.iter().find(|p| p.target == "it").unwrap();
    let ran = run(&opened, test, opened.id("1 + 1", "1 - 1")).await;
    assert!(!ran.passed, "{}", ran.output);
    let config = fs::read_to_string(repo.base.join("repo/.cargo/config.toml")).unwrap();
    assert!(config.contains("../../shared.toml"));
}

/// The runner takes an argument before the program, and nothing that is no program, as an emulator.
#[test]
fn a_runner_of_every_form_works() {
    use std::os::unix::fs::PermissionsExt;
    let source = "pub fn two() -> i32 { 1 + 1 }\n#[test]\nfn is_two() {\n    \
                  assert_eq!(two(), 2);\n    std::env::var(\"BY_THE_RUNNER\").unwrap();\n}\n";
    let output = std::process::Command::new("rustc").arg("-vV").output();
    let said = String::from_utf8(output.unwrap().stdout).unwrap();
    let host = said.lines().find_map(|line| line.strip_prefix("host: "));
    let host = host.unwrap();
    let variable = host.to_uppercase().replace(['-', '.'], "_");
    let variable = format!("CARGO_TARGET_{variable}_RUNNER");
    let (text, list) = ("\"RUN -x\"", "[\"RUN\", \"-x\"]");
    let mut all = vec![("", String::new())];
    for place in ["repo/", "", "home/"] {
        for target in [host, "'cfg(unix)'"] {
            for form in [text, list] {
                all.push((place, format!("[target.{target}]\nrunner = {form}\n")));
            }
        }
    }
    let cache = tempfile::Builder::new().prefix("c k").tempdir_in("/tmp");
    let cache = cache.unwrap();
    for (place, config) in all {
        let repo = Repo::package(&[("src/lib.rs", source)]);
        let runner = repo.base.join("tools/run");
        repo.write(
            "tools/run",
            "#!/bin/sh\n[ \"$1\" = -x ] || exit 7\nshift\n\
             case \"$(head -c 2 \"$1\")\" in '#!') exit 8;; esac\nBY_THE_RUNNER=1 exec \"$@\"\n",
        );
        fs::set_permissions(&runner, fs::Permissions::from_mode(0o755)).unwrap();
        let runner = runner.to_str().unwrap();
        let settings = format!("allowed_folders = [\"{}\"]\n", repo.base.display());
        repo.write("cfg/chaos/config.toml", &settings);
        repo.write("home/config.toml", "");
        let mut chaos = cargo_bin_cmd!("chaos");
        chaos
            .args(["audit", "src/lib.rs"])
            .current_dir(repo.base.join("repo"))
            .env("XDG_CONFIG_HOME", repo.base.join("cfg"))
            // Away from the config file above the project, and with a space.
            .env("XDG_CACHE_HOME", cache.path())
            .env("CARGO_HOME", repo.base.join("home"));
        if config.is_empty() {
            chaos.env(&variable, format!("{runner} -x"));
        } else {
            let file = match place {
                "home/" => "home/config.toml".to_string(),
                place => format!("{place}.cargo/config.toml"),
            };
            // With one above the project as well, which must not change what the project says.
            repo.write(".cargo/config.toml", "[env]\nABOVE = \"1\"\n");
            repo.write(&file, &config.replace("RUN", runner));
        }
        let output = chaos.output().unwrap();
        let said = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{place} {config}: {said}");
        let said = String::from_utf8_lossy(&output.stdout);
        assert!(said.contains("score 100"), "{place} {config}: {said}");
    }
}

/// Cargo 1.100 refuses a file that it comes across twice in one place.
#[test]
fn a_config_above_can_include_the_one_above_it() {
    let repo = Repo::new(&[]);
    repo.write("in/repo/Cargo.toml", &manifest("a", ""));
    let source = "pub fn two() -> i32 { 1 + 1 }\n#[test]\nfn is_two() {\n    \
                  assert_eq!(two(), 2);\n    assert_eq!(env!(\"BOTH\"), \"near\");\n    \
                  assert_eq!(env!(\"FAR\"), \"far\");\n}\n";
    repo.write("in/repo/src/lib.rs", source);
    let far = "[env]\nBOTH = \"far\"\nFAR = \"far\"\n";
    repo.write(".cargo/config.toml", far);
    let near = "include = [\"../../.cargo/config.toml\"]\n[env]\nBOTH = \"near\"\n";
    repo.write("in/.cargo/config.toml", near);
    let settings = format!("allowed_folders = [\"{}\"]\n", repo.base.display());
    repo.write("cfg/chaos/config.toml", &settings);
    let cache = tempfile::tempdir_in("/tmp").unwrap();
    let mut chaos = cargo_bin_cmd!("chaos");
    chaos
        .args(["audit", "src/lib.rs"])
        .current_dir(repo.base.join("in/repo"))
        .env("XDG_CONFIG_HOME", repo.base.join("cfg"))
        .env("XDG_CACHE_HOME", cache.path());
    let output = chaos.output().unwrap();
    let said = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{said}");
    let said = String::from_utf8_lossy(&output.stdout);
    assert!(said.contains("score 100"), "{said}");
}

#[test]
fn a_rustc_workspace_wrapper_of_the_project_is_refused() {
    let repo = Repo::package(&[("src/lib.rs", TWO)]);
    let config = format!("allowed_folders = [\"{}\"]\n", repo.base.display());
    repo.write("cfg/chaos/config.toml", &config);
    let audit = |variables: &[(&str, &str)]| {
        let mut chaos = cargo_bin_cmd!("chaos");
        chaos
            .args(["audit", "src/lib.rs"])
            .current_dir(repo.base.join("repo"))
            .env("XDG_CONFIG_HOME", repo.base.join("cfg"))
            .env("XDG_CACHE_HOME", repo.base.join("k"))
            .envs(variables.iter().copied());
        let output = chaos.output().unwrap();
        String::from_utf8_lossy(&output.stderr).into_owned()
    };
    for name in [
        "RUSTC_WORKSPACE_WRAPPER",
        "CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER",
    ] {
        let said = audit(&[(name, "mine")]);
        assert!(said.contains(&format!("{name} is set to `mine`")), "{said}");
    }
    repo.write(
        "repo/.cargo/config.toml",
        "[build]\nrustc-workspace-wrapper = \"mine\"\n",
    );
    let said = audit(&[]);
    assert!(
        said.contains("sets `rustc-workspace-wrapper` to `mine`"),
        "{said}"
    );
}

#[tokio::test]
async fn a_project_that_does_not_build_is_told_with_the_error() {
    let source = format!("{TWO}pub fn wrong() -> i32 {{ let a: i32 = 1 + 1; \"text\" }}\n");
    let repo = Repo::package(&[("src/lib.rs", &source)]);
    let opened = repo.open("src/lib.rs", &Settings::default());
    let error = opened.build_in(&repo.folder()).await.unwrap_err();
    assert!(matches!(error, BuildError::DoesNotBuild { .. }), "{error}");
    let text = error.to_string();
    assert!(
        text.contains("mismatched types") && text.contains("\"text\""),
        "{text}"
    );
    assert!(!text.contains("chaos_rt"), "{text}");
}

// What was compiled.

#[tokio::test]
async fn code_that_is_not_compiled_here_is_not_measured() {
    let source = "#[cfg(windows)]
pub fn other() -> i32 { 3 + 4 }
#[cfg(feature = \"x\")]
pub fn extra() -> i32 { 5 + 6 }
pub fn two() -> i32 { 1 + 1 }
#[test]
fn is_two() { assert_eq!(two(), 2); }
#[cfg(feature = \"x\")]
#[test]
fn is_extra() { assert_eq!(extra(), 11); }
";
    let repo = Repo::package(&[("src/lib.rs", source)]);
    repo.write("repo/Cargo.toml", &manifest("a", "[features]\nx = []\n"));
    let changes = [("3 + 4", "3 - 4"), ("5 + 6", "5 - 6"), ("1 + 1", "1 - 1")];
    let folder = repo.folder();
    let opened = repo.open("src/lib.rs", &Settings::default()).only(&changes);
    let (other, extra) = (opened.id("3 + 4", "3 - 4"), opened.id("5 + 6", "5 - 6"));
    let built = opened.build_in(&folder).await.unwrap();
    let expected = [(other, NOT_COMPILED_HERE), (extra, NOT_COMPILED_HERE)];
    assert_eq!(left_out(&built), expected);
    let settings = Settings {
        features: Features::Named(vec!["x".to_string()]),
        ..Settings::default()
    };
    let opened = repo.open("src/lib.rs", &settings).only(&changes);
    let built = opened.build_in(&folder).await.unwrap();
    assert_eq!(left_out(&built), [(other, NOT_COMPILED_HERE)]);
    assert!(
        run(&opened, &built.programs[0], 0)
            .await
            .reached
            .contains(&extra)
    );
}

/// With a `#[path]` only the build can tell. Without it the file is refused before that.
const ONLY_FOR_TESTS: &str = "#[cfg(test)]\n#[path = \"helpers.rs\"]\nmod by_path;\n";

#[tokio::test]
async fn a_file_only_for_tests_or_for_nobody_is_refused() {
    let repo = Repo::package(&[
        ("src/lib.rs", &format!("{ONLY_FOR_TESTS}{TWO}")),
        (
            "src/helpers.rs",
            "pub fn three() -> i32 { 1 + 2 }\n#[test]\nfn is_three() { assert_eq!(three(), 3); }\n",
        ),
        ("src/nobody.rs", "pub fn three() -> i32 { 1 + 2 }\n"),
    ]);
    let folder = repo.folder();
    let opened = repo.open("src/helpers.rs", &Settings::default());
    let error = opened.build_in(&folder).await.unwrap_err();
    assert!(matches!(error, BuildError::OnlyForTests), "{error}");
    let opened = repo.open("src/nobody.rs", &Settings::default());
    let error = opened.build_in(&folder).await.unwrap_err();
    assert!(matches!(error, BuildError::NotBuilt { .. }), "{error}");
    assert!(
        error
            .to_string()
            .contains("no `mod` in the package names it"),
        "{error}"
    );
}

/// A list of cargo names more files than those that the compiler has read.
#[tokio::test]
async fn a_file_that_only_a_build_script_names_is_refused() {
    let three = "pub fn three() -> i32 { 1 + 2 }\n";
    let refused = async |files: &[(&str, &str)], file: &str| {
        let repo = Repo::package(files);
        let opened = repo.open(file, &Settings::default());
        opened.build_in(&repo.folder()).await.unwrap_err()
    };
    let lib = format!("{ONLY_FOR_TESTS}{TWO}");
    let script = "fn main() { println!(\"cargo:rerun-if-changed=src/helpers.rs\"); }\n";
    let files = [
        ("src/lib.rs", lib.as_str()),
        ("src/helpers.rs", three),
        ("build.rs", script),
    ];
    let error = refused(&files, "src/helpers.rs").await;
    assert!(matches!(error, BuildError::OnlyForTests), "{error}");
    let script = "#[path = \"src/gen.rs\"]\nmod gen;\nfn main() { gen::three(); }\n";
    let files = [
        ("src/lib.rs", TWO),
        ("src/gen.rs", three),
        ("build.rs", script),
    ];
    let error = refused(&files, "src/gen.rs").await;
    assert!(matches!(error, BuildError::NotBuilt { .. }), "{error}");
    // Here the compiler has read it, and not as code.
    let text = "pub const T: &str = include_str!(\"gen.rs\");\n";
    let files = [("src/lib.rs", text), ("src/gen.rs", three)];
    let error = refused(&files, "src/gen.rs").await;
    assert!(matches!(error, BuildError::NotBuilt { .. }), "{error}");
    assert!(error.to_string().contains("as text"), "{error}");
}

#[tokio::test]
async fn a_file_in_two_programs_counts_once() {
    let repo = Repo::package(&[
        ("src/lib.rs", "pub mod x;\n"),
        ("src/main.rs", "mod x;\nfn main() { x::two(); }\n"),
        ("src/x.rs", TWO),
    ]);
    let opened = repo
        .open("src/x.rs", &Settings::default())
        .only(&[("1 + 1", "1 - 1")]);
    let folder = repo.folder();
    let built = opened.build_in(&folder).await.unwrap();
    assert_eq!(built.instrumented.switched.len(), 1);
    assert_eq!(left_out(&built), []);
    assert_eq!(built.programs.len(), 2);
    for program in &built.programs {
        assert!(
            !run(&opened, program, opened.id("1 + 1", "1 - 1"))
                .await
                .passed
        );
    }
}

#[tokio::test]
async fn a_procedural_macro() {
    let source = "use proc_macro::TokenStream;
fn two() -> i32 { 1 + 1 }
#[proc_macro]
pub fn two_as_text(_: TokenStream) -> TokenStream { two().to_string().parse().unwrap() }
#[test]
fn is_two() { assert_eq!(two(), 2); }
";
    let repo = Repo::new(&[
        ("Cargo.toml", &manifest("a", "[lib]\nproc-macro = true\n")),
        ("src/lib.rs", source),
        (
            "tests/it.rs",
            "#[test]\nfn expands() { assert_eq!(a::two_as_text!(), 2); }\n",
        ),
    ]);
    let opened = repo
        .open("src/lib.rs", &Settings::default())
        .only(&[("1 + 1", "1 - 1")]);
    let folder = repo.folder();
    let built = opened.build_in(&folder).await.unwrap();
    assert_eq!(left_out(&built), []);
    let minus = opened.id("1 + 1", "1 - 1");
    let results: Vec<_> = built
        .programs
        .iter()
        .map(|program| program.target.clone())
        .collect();
    assert_eq!(results, ["a", "it"]);
    // It ran while `it` was built, so there the change can do nothing any more.
    assert!(!run(&opened, &built.programs[0], minus).await.passed);
    let ran = run(&opened, &built.programs[1], minus).await;
    assert!(ran.passed && ran.reached.is_empty(), "{}", ran.output);
}

#[tokio::test]
async fn tests_of_the_settings_run_also_without_harness() {
    let more = "[[test]]\nname = \"own\"\nharness = false\ntest = false\n";
    let repo = Repo::new(&[
        ("Cargo.toml", &manifest("a", more)),
        ("src/lib.rs", TWO),
        ("tests/own.rs", "fn main() { assert_eq!(a::two(), 2); }\n"),
    ]);
    let settings = Settings {
        tests: Some(vec!["tests/own.rs".to_string(), "src/lib.rs".to_string()]),
        ..Settings::default()
    };
    let opened = repo.open("src/lib.rs", &settings);
    let folder = repo.folder();
    let built = opened.build_in(&folder).await.unwrap();
    let programs = built
        .programs
        .iter()
        .map(|p| (p.target.as_str(), p.harness));
    // In the order of `cargo test`, and last what only runs when it is named.
    assert_eq!(programs.collect::<Vec<_>>(), [("a", true), ("own", false)]);
    for program in &built.programs {
        assert!(
            !run(&opened, program, opened.id("1 + 1", "1 - 1"))
                .await
                .passed
        );
    }
}

// The folder.

/// The programs of two copies can stand beside each other in one build folder.
#[tokio::test]
async fn a_program_of_another_copy_is_noticed() {
    let repo = Repo::package(&[
        ("src/lib.rs", "pub mod x;\npub mod y;\n"),
        ("src/x.rs", TWO),
        ("src/y.rs", TWO),
    ]);
    let first = repo.open("src/x.rs", &Settings::default());
    // With older dates than the programs of the first.
    let mut second = repo.open("src/y.rs", &Settings::default());
    second.token = 2;
    let folder = repo.folder();
    let built = first.build_in(&folder).await.unwrap();
    let ran = run(&second, &built.programs[0], 0).await;
    assert!(ran.other_build && ran.reached.is_empty());
    let built = second.build_in(&folder).await.unwrap();
    let minus = second.id("1 + 1", "1 - 1");
    let ran = run(&second, &built.programs[0], minus).await;
    assert!(!ran.other_build && ran.reached.contains(&minus));
    assert!(
        ran.output.contains("y::is_two ... FAILED"),
        "{}",
        ran.output
    );
    assert!(ran.output.contains("x::is_two ... ok"), "{}", ran.output);
}

/// The library is not the audited file in the second copy, so nothing there writes it again, and its
/// files are older than what the first copy has built. This proves that cargo does not take that for
/// new. It does not prove what `prepare_copy` does: the path of the wrapper, another one for each
/// copy, is enough for it, also when the files keep their dates.
#[tokio::test]
async fn a_library_of_another_copy_is_built_again() {
    let members = "[workspace]\nresolver = \"2\"\nmembers = [\"a\", \"b\"]\n";
    let needs_a = manifest("b", "[dependencies]\na = { path = \"../a\" }\n");
    let repo = Repo::new(&[
        ("Cargo.toml", members),
        ("a/Cargo.toml", &manifest("a", "")),
        ("a/src/lib.rs", TWO),
        ("b/Cargo.toml", &needs_a),
        (
            "b/src/lib.rs",
            "pub fn four() -> i32 { a::two() + 2 }\n#[test]\nfn is_four() { assert_eq!(four(), 4); }\n",
        ),
    ]);
    let first = Settings {
        tests: Some(vec!["a".to_string(), "b".to_string()]),
        ..Settings::default()
    };
    let first = repo.open("a/src/lib.rs", &first);
    // With older dates than the library of the first.
    let mut second = repo.open("b/src/lib.rs", &Settings::default());
    second.token = 2;
    let folder = repo.folder();
    first.build_in(&folder).await.unwrap();
    let built = second.build_in(&folder).await.unwrap();
    let ran = run(&second, &built.programs[0], 0).await;
    assert!(ran.passed && !ran.other_build, "{}", ran.output);
}

const CACHE: &str = "CHAOS_TEST_CACHE";

#[test]
#[ignore = "only for the next test, which kills it"]
fn holds_a_build_folder() {
    let cache = PathBuf::from(std::env::var_os(CACHE).unwrap());
    let folder = BuildFolder::create(&cache).unwrap();
    fs::write(folder.path().join("built"), "").unwrap();
    std::thread::sleep(Duration::from_secs(60));
}

#[test]
fn a_killed_chaos_leaves_no_folder() {
    let tmp = TempDir::new().unwrap();
    let mut other = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "holds_a_build_folder", "--ignored"])
        .env(CACHE, tmp.path())
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let folders = || {
        let folders = fs::read_dir(tmp.path().join("chaos/builds"));
        let folders = folders
            .into_iter()
            .flatten()
            .map(|entry| entry.unwrap().path());
        folders.collect::<Vec<_>>()
    };
    let began = Instant::now();
    while !folders()
        .iter()
        .any(|folder| folder.join("t/built").exists())
    {
        assert!(began.elapsed() < Duration::from_secs(30));
        std::thread::sleep(Duration::from_millis(20));
    }
    let own = BuildFolder::create(tmp.path()).unwrap();
    assert_eq!(folders().len(), 2);
    other.kill().unwrap();
    other.wait().unwrap();
    drop(BuildFolder::create(tmp.path()).unwrap());
    // On a Mac the folder for temporary files is a link.
    let left: Vec<_> = (folders().iter())
        .map(|folder| folder.canonicalize().unwrap())
        .collect();
    let own = own.path().parent().unwrap().canonicalize().unwrap();
    assert_eq!(left, [own]);
}

#[tokio::test]
async fn the_original_is_built_beside_the_changed_one() {
    let source = format!(
        "{TWO}#[test]\nfn reads_itself() {{ assert!(!include_str!(\"lib.rs\").contains(&[\"chaos\", \"_rt\"].concat())); }}\n"
    );
    let repo = Repo::package(&[("src/lib.rs", &source)]);
    let opened = repo.open("src/lib.rs", &Settings::default());
    let folder = repo.folder();
    let built = opened.build_in(&folder).await.unwrap();
    let changed = opened.in_copy();
    let ran = run(&opened, &built.programs[0], 0).await;
    assert!(
        ran.output.contains("reads_itself ... FAILED"),
        "{}",
        ran.output
    );
    let stop = CancellationToken::new();
    let programs = opened.with(&folder, &machine, stop, async |ctx| {
        build_original(ctx).await
    });
    let programs = programs.await.unwrap();
    let original = run(&opened, &programs[0], 0).await;
    assert!(
        original.passed && original.reached.is_empty(),
        "{}",
        original.output
    );
    assert_eq!(opened.in_copy(), changed);
    // Those of before are as they were.
    let again = run(&opened, &built.programs[0], 0).await;
    assert!(!again.passed);
    assert_eq!(again.reached, ran.reached);
}

// Limits.

/// A package whose build script notes its process and the number of jobs, and ends only when there
/// is one job.
fn slow() -> Repo {
    let repo = Repo::package(&[("src/lib.rs", TWO)]);
    let script = format!(
        "fn main() {{
    let jobs = std::env::var(\"NUM_JOBS\").unwrap();
    std::fs::write({:?}, std::process::id().to_string()).unwrap();
    if jobs != \"1\" || std::path::Path::new({:?}).exists() {{
        std::thread::sleep(std::time::Duration::from_secs(600));
    }}
}}\n",
        repo.base.join("pid"),
        repo.base.join("always")
    );
    repo.write("repo/build.rs", &script);
    repo
}

fn runs(repo: &Repo) -> bool {
    let pid = fs::read_to_string(repo.base.join("pid")).unwrap_or_default();
    let Ok(pid) = pid.parse::<i32>() else {
        return false;
    };
    // SAFETY: signal 0 only asks whether there is such a process.
    unsafe { libc::kill(pid, 0) == 0 }
}

#[tokio::test]
async fn a_build_ends_at_half_of_the_time_limit() {
    let repo = slow();
    repo.write("always", "");
    let settings = Settings {
        time_limit: Duration::from_secs(10),
        ..Settings::default()
    };
    let opened = repo.open("src/lib.rs", &settings);
    helper(&opened.workspace).await;
    let began = Instant::now();
    let error = opened.build_in(&repo.folder()).await.unwrap_err();
    // Time that the machine did not give it does not count.
    assert!(
        began.elapsed() < Duration::from_secs(30),
        "{:?}",
        began.elapsed()
    );
    assert!(matches!(error, BuildError::TooSlow), "{error}");
    let text = error.to_string();
    assert!(
        text.contains("Building") && text.contains("`time_limit`"),
        "{text}"
    );
    assert!(repo.base.join("pid").exists() && !runs(&repo));
}

#[tokio::test]
async fn cancel_during_the_build_leaves_no_process() {
    let repo = slow();
    repo.write("always", "");
    let opened = repo.open("src/lib.rs", &Settings::default());
    let folder = repo.folder();
    let stop = CancellationToken::new();
    let building = opened.with(&folder, &machine, stop.clone(), async |ctx| {
        build(ctx).await
    });
    let stopping = async {
        while !runs(&repo) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        stop.cancel();
    };
    let (built, ()) = tokio::join!(building, stopping);
    let error = built.unwrap_err();
    assert_eq!(error.to_string(), "The audit was cancelled");
    assert!(!runs(&repo));
}

#[tokio::test]
async fn too_little_memory_gives_one_job_and_then_an_error() {
    let repo = slow();
    let opened = repo.open("src/lib.rs", &Settings::default());
    let folder = repo.folder();
    let short = || Machine {
        available: if runs(&repo) { 0 } else { 4 * GB },
        ..machine()
    };
    let stop = CancellationToken::new;
    let built = opened.with(&folder, &short, stop(), async |ctx| build(ctx).await);
    let built = built.await.unwrap();
    assert!(run(&opened, &built.programs[0], 0).await.passed);
    repo.write("always", "");
    repo.write("repo/src/lib.rs", &format!("{TWO}\n"));
    let opened = repo.open("src/lib.rs", &Settings::default());
    let error = opened.with(&folder, &short, stop(), async |ctx| build(ctx).await);
    let error = error.await.unwrap_err();
    assert!(matches!(error, BuildError::NoMemory), "{error}");
    assert!(!runs(&repo));
}

/// `CHAOS_RUST_CRATE` is the folder of a package, which is only read, and `CHAOS_RUST_FILES` a list
/// of its files, or nothing for all below `src`. Prints a line for each.
#[tokio::test]
#[ignore = "takes long, and needs a crate and its dependencies on this machine"]
async fn a_real_crate_builds() {
    let from = PathBuf::from(std::env::var_os("CHAOS_RUST_CRATE").unwrap());
    let repo = Repo::new(&[]);
    let copied = Command::new("cp")
        .arg("-r")
        .args([from, repo.base.join("repo")])
        .status();
    assert!(copied.unwrap().success());
    let files = std::env::var("CHAOS_RUST_FILES").unwrap_or_else(|_| {
        let found = Command::new("find")
            .args(["src", "-name", "*.rs"])
            .current_dir(repo.base.join("repo"))
            .output();
        String::from_utf8(found.unwrap().stdout).unwrap()
    });
    let folder = repo.folder();
    for (token, file) in (1..).zip(files.split_whitespace()) {
        let user = Settings::default();
        let mut opened = match repo.try_open(file, &user) {
            Ok(opened) => opened,
            Err(error) => {
                println!("{file}: {error}");
                continue;
            }
        };
        opened.token = token;
        match opened.build_in(&folder).await {
            Ok(built) => {
                let mut kinds = BTreeMap::<_, Vec<u32>>::new();
                for left_out in &built.left_out {
                    kinds.entry(left_out.reason).or_default().push(left_out.id);
                }
                println!(
                    "{file}: {} changes, {} rounds, {:.1} s",
                    opened.found.mutants.len(),
                    built.rounds,
                    built.took.as_secs_f64()
                );
                for (reason, ids) in kinds {
                    println!("{file}: {} {reason}: {ids:?}", ids.len());
                }
            }
            Err(error) => println!("{file}: {error}"),
        }
    }
}

/// A package that its own dev-dependency has once more, such as the published version of itself.
#[tokio::test]
async fn a_package_whose_name_a_dependency_has_too() {
    let needs = "[dev-dependencies]\nother = { path = \"other\" }\n[workspace]\nexclude = [\"other\", \"old\"]\n";
    let old = manifest("a", "[workspace]\n").replace("0.1.0", "0.2.0");
    let other = "[dependencies]\na = { path = \"../old\" }\n[workspace]\n";
    let repo = Repo::new(&[
        ("Cargo.toml", &manifest("a", needs)),
        (
            "src/lib.rs",
            &format!("{TWO}#[test]\nfn old() {{ assert_eq!(other::two(), 3); }}\n"),
        ),
        ("other/Cargo.toml", &manifest("other", other)),
        ("other/src/lib.rs", "pub fn two() -> i32 { a::two() }\n"),
        ("old/Cargo.toml", &old),
        ("old/src/lib.rs", "pub fn two() -> i32 { 3 }\n"),
    ]);
    let opened = repo.open("src/lib.rs", &Settings::default());
    let folder = repo.folder();
    let built = opened.build_in(&folder).await.unwrap();
    let minus = opened.id("1 + 1", "1 - 1");
    assert!(run(&opened, &built.programs[0], 0).await.passed);
    assert!(!run(&opened, &built.programs[0], minus).await.passed);
}

/// Cargo makes a full path of it, and shows that without quotes.
#[tokio::test]
async fn a_runner_with_a_space_in_its_path() {
    use std::os::unix::fs::PermissionsExt;
    let config = "[target.'cfg(unix)']\nrunner = [\"it's a/run.sh\", \"-x y\"]\n";
    let repo = Repo::package(&[
        ("src/lib.rs", TWO),
        (".cargo/config.toml", config),
        (
            "it's a/run.sh",
            "#!/bin/sh\n[ \"$1\" = '-x y' ] || exit 7\nshift\nexec \"$@\"\n",
        ),
    ]);
    let script = repo.base.join("repo/it's a/run.sh");
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    let opened = repo.open("src/lib.rs", &Settings::default());
    let folder = repo.folder();
    let built = opened.build_in(&folder).await.unwrap();
    let runner = &built.programs[0].runner;
    assert!(
        runner[0].to_str().unwrap().ends_with("/it's a/run.sh"),
        "{runner:?}"
    );
    assert_eq!(runner[1..], ["-x y"]);
    let ran = run(&opened, &built.programs[0], 0).await;
    assert!(ran.passed, "{}", ran.output);
}

/// `cargo test` passes for the first one, and for the second one in the project.
#[tokio::test]
async fn a_build_that_only_fails_here_says_why_it_can() {
    let main = "#[cfg(not(test))]\ncompile_error!(\"no abort\");\nfn main() {}\n";
    let repo = Repo::package(&[("src/lib.rs", TWO), ("src/main.rs", main)]);
    let opened = repo.open("src/lib.rs", &Settings::default());
    let said = opened
        .build_in(&repo.folder())
        .await
        .unwrap_err()
        .to_string();
    assert!(said.contains("no abort"), "{said}");
    assert!(
        said.contains("the build of `a` as a usual program, without its tests"),
        "{said}"
    );
    assert!(!said.contains(".git"), "{said}");

    let script =
        "fn main() { assert!(std::path::Path::new(\".git\").exists(), \"no history\"); }\n";
    let repo = Repo::package(&[("src/lib.rs", TWO), ("build.rs", script)]);
    let ran = Command::new("git")
        .args(["init", "-q"])
        .current_dir(repo.base.join("repo"))
        .status();
    assert!(ran.unwrap().success());
    let opened = repo.open("src/lib.rs", &Settings::default());
    let said = opened
        .build_in(&repo.folder())
        .await
        .unwrap_err()
        .to_string();
    assert!(said.contains("no history"), "{said}");
    assert!(
        said.contains("The copy that Chaos builds has no `.git`"),
        "{said}"
    );
}

/// The feature that it needs is on, so cargo takes it by its name and leaves the other one alone.
#[tokio::test]
async fn a_test_that_is_not_chosen_does_not_have_to_compile() {
    let more = "[features]\ndefault = [\"cli\"]\ncli = []\n[[test]]\nname = \"good\"\nrequired-features = [\"cli\"]\n";
    let repo = Repo::new(&[
        ("Cargo.toml", &manifest("a", more)),
        ("src/lib.rs", TWO),
        (
            "tests/good.rs",
            "#[test]\nfn good() { assert_eq!(a::two(), 2); }\n",
        ),
        ("tests/bad.rs", "#[test]\nfn bad() { a::three(); }\n"),
    ]);
    let settings = Settings {
        tests: Some(vec!["tests/good.rs".to_string()]),
        ..Settings::default()
    };
    let opened = repo.open("src/lib.rs", &settings);
    let folder = repo.folder();
    let built = opened.build_in(&folder).await.unwrap();
    let programs = built.programs.iter().map(|p| p.target.as_str());
    assert_eq!(programs.collect::<Vec<_>>(), ["good"]);
    assert_eq!(built.not_built, [""; 0]);
}

/// Cargo stops at the name of one whose feature is off. That is no reason to build the others.
#[tokio::test]
async fn a_chosen_test_whose_feature_is_off_does_not_bring_in_the_others() {
    let more = "[features]\ncli = []\nweb = []\n\
                [[test]]\nname = \"cli\"\nrequired-features = [\"cli\"]\n\
                [[test]]\nname = \"web\"\ntest = false\nrequired-features = [\"web\", \"cli\"]\n\
                [[test]]\nname = \"slow\"\ntest = false\n";
    let good = "#[test]\nfn good() { assert_eq!(a::two(), 2); }\n";
    let repo = Repo::new(&[
        ("Cargo.toml", &manifest("a", more)),
        ("src/lib.rs", TWO),
        ("tests/good.rs", good),
        ("tests/cli.rs", good),
        ("tests/web.rs", good),
        ("tests/slow.rs", good),
        ("tests/bad.rs", "#[test]\nfn bad() { a::three(); }\n"),
    ]);
    for (tests, expected) in [
        (
            vec!["tests/web.rs", "tests/good.rs", "tests/cli.rs"],
            vec!["good"],
        ),
        (vec!["tests/cli.rs"], vec![]),
        (vec!["tests/web.rs"], vec![]),
        (vec!["tests/web.rs", "tests/slow.rs"], vec!["slow"]),
    ] {
        let mut off = tests.clone();
        off.retain(|name| !["tests/good.rs", "tests/slow.rs"].contains(name));
        let settings = Settings {
            tests: Some(tests.iter().map(|name| name.to_string()).collect()),
            ..Settings::default()
        };
        let opened = repo.open("src/lib.rs", &settings);
        let folder = repo.folder();
        let built = opened.build_in(&folder).await.unwrap();
        let programs = built.programs.iter().map(|p| p.target.as_str());
        assert_eq!(programs.collect::<Vec<_>>(), expected);
        let mut not_built = built.not_built.clone();
        not_built.sort();
        off.sort();
        let named: Vec<_> = not_built
            .iter()
            .map(|name| format!("tests/{name}.rs"))
            .collect();
        assert_eq!(named, off);
    }
}
