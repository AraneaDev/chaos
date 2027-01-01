//! Sample projects in TypeScript with every mutant and its outcome worked out by hand, in
//! `tests/projects/typescript/*/expected.toml`. A run that gives another outcome, a mutant that
//! is not listed or no mutant that is listed fails and prints the difference. Each runs on real
//! vitest 4 and 5.
//!
//! `CHAOS_VITEST=5` runs them on one version only.

mod common;

use chaos::config::UserSettings;
use chaos::find::FindOptions;
use chaos::limits::Machine;
use chaos::project::{locate, open_project};
use chaos::sandbox::Sandbox;
use chaos::typescript::find::find_mutants;
use chaos::typescript::instrument::instrument;
use chaos::typescript::runner::find_runner;
use chaos::typescript::schedule::{Context, test_mutants};
use common::covered::{Line, check_all, check_program};
use common::expected::{Rows, rows_of};
use common::sample::{Audited, Copy, copy_folder, list_of, verified};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

const TOKEN: &str = "tok";

/// The machine is shared with the person who works on it.
static AUDITS: Semaphore = Semaphore::const_new(1);

fn versions() -> Vec<u32> {
    match std::env::var("CHAOS_VITEST") {
        Ok(major) => vec![major.parse().unwrap()],
        Err(_) => vec![4, 5],
    }
}

fn sample(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/projects/typescript")
        .join(name)
}

/// Puts the packages of this version of vitest in the project, as links.
fn install(copy: &Copy, major: u32) {
    common::link_vitest(major, &copy.repo.join("node_modules"));
}

/// What has to come out of an audit.
struct Expected {
    rows: Rows,
    /// What the report tells besides, all of it. Most samples have nothing to tell.
    notes: Vec<String>,
}

impl Expected {
    /// From the `expected.toml` of the sample, which can have a list `notes` at the top.
    fn of(name: &str) -> Expected {
        let file = sample(name).join("expected.toml");
        let text = fs::read_to_string(&file).unwrap();
        let mut table: toml::Table = toml::from_str(&text).unwrap();
        let notes = table.remove("notes").map(|notes| notes.try_into().unwrap());
        let rows = table.try_into();
        Expected {
            rows: rows.unwrap_or_else(|error| panic!("{}: {error}", file.display())),
            notes: notes.unwrap_or_default(),
        }
    }
}

fn copy_of(name: &str, major: u32) -> Copy {
    let copy = Copy::empty_named("repo");
    copy_folder(&sample(name), &copy.repo);
    install(&copy, major);
    copy
}

/// Makes the project a git repository, without its packages.
fn commit_all(copy: &Copy) {
    copy.write(".gitignore", "node_modules\n");
    common::git(&copy.repo, &["init", "-q"]);
    common::git(&copy.repo, &["add", "-A"]);
    common::git(&copy.repo, &["commit", "-q", "-m", "start"]);
}

/// Audits `file` with the settings of the project, by the steps of `chaos::audit::audit`, which
/// does not list the outcomes itself.
async fn audit(copy: &Copy, file: &str) -> (Audited, Vec<String>) {
    let _turn = AUDITS.acquire().await.unwrap();
    let user = UserSettings {
        allowed_folders: vec![copy.repo.clone()],
        allow_project_commands: false,
        languages_off: vec![],
        host: chaos::host::HostCheck::default(),
    };
    let mut settings = chaos::config::load_settings(&copy.repo).unwrap();
    // Far more than any of them needs, also on a busy machine.
    settings.time_limit = Duration::from_secs(1800);
    let location = locate(&copy.repo.join(file), &user).unwrap();
    let project = open_project(location, &settings, &user).unwrap();
    let runner = find_runner(&project, &settings).unwrap();
    let source = fs::read_to_string(&project.file).unwrap();
    let options = FindOptions {
        strings: settings.strings,
        off: settings.mutations_off.clone(),
        ..FindOptions::default()
    };
    let found = find_mutants(&source, &project.file, &options).unwrap();
    let instrumented = instrument(&source, &project.file, &found, TOKEN).unwrap();
    let sandbox = Sandbox::create_in(&project, &settings.exclude, &copy.cache()).unwrap();
    let context = Context {
        project: &project,
        runner: &runner,
        sandbox: &sandbox,
        source: &source,
        instrumented: &instrumented,
        token: TOKEN,
        mutants: &found.mutants,
        settings: &settings,
        deadline: Instant::now() + settings.time_limit,
        machine: &Machine::now,
    };
    let mut notes = Vec::new();
    let results = test_mutants(
        &context,
        CancellationToken::new(),
        |_: chaos::schedule::Progress| {},
        &mut notes,
    )
    .await
    .unwrap_or_else(|failure| panic!("the audit of {file} failed: {failure}, {notes:?}"));
    notes.extend(results.notes_of_file.iter().cloned());
    let rows = rows_of(file, &found.mutants, &results.outcomes, &found.skipped);
    drop(sandbox);
    (Audited { rows, results }, notes)
}

/// The files that are not in both of these with the same content, and how large they are in each.
fn changed(before: &[(PathBuf, Vec<u8>)], after: &[(PathBuf, Vec<u8>)]) -> Vec<String> {
    let all = |files: &[(PathBuf, Vec<u8>)]| files.iter().cloned().collect::<BTreeMap<_, _>>();
    let (before, after) = (all(before), all(after));
    let paths: BTreeSet<_> = before.keys().chain(after.keys()).collect();
    let differ = paths
        .into_iter()
        .filter(|path| before.get(*path) != after.get(*path));
    let size = |of: Option<&Vec<u8>>| of.map(Vec::len);
    differ
        .map(|path| {
            let (before, after) = (size(before.get(path)), size(after.get(path)));
            format!("{}: {before:?} bytes, then {after:?}", path.display())
        })
        .collect()
}

/// Audits `file` and compares with `expected`. Afterwards the project has to be as it was, with
/// no sandbox left.
async fn audit_as(copy: &Copy, major: u32, file: &str, expected: &Expected) {
    audit_on(copy, &format!("vitest {major}"), file, expected).await;
}

async fn audit_on(copy: &Copy, runner: &str, file: &str, expected: &Expected) -> Audited {
    let before = copy.snapshot();
    let (audited, notes) = audit(copy, file).await;
    if let Err(difference) = expected.rows.compare(&audited.rows) {
        panic!("{file} on {runner}: {difference}");
    }
    assert_eq!(notes, expected.notes, "{file} on {runner}: the notes");
    let changed = changed(&before, &copy.snapshot());
    assert!(
        changed.is_empty(),
        "{file}: the project changed: {changed:#?}"
    );
    assert_eq!(copy.sandboxes(), 0, "{file}: a sandbox is left");
    audited
}

/// Audits `file` of the sample on each version and compares with its `expected.toml`.
async fn check(name: &str, file: &str) {
    for major in versions() {
        let began = Instant::now();
        let copy = copy_of(name, major);
        let mut expected = Expected::of(name);
        expected.rows = expected.rows.of_file(file);
        audit_as(&copy, major, file, &expected).await;
        println!("{name}/{file} on vitest {major}: {:?}", began.elapsed());
    }
}

#[tokio::test]
async fn plain_functions() {
    check("outcomes", "src/price.ts").await;
}

/// Nothing is known about a file that no test loads, so nothing in it survived.
#[tokio::test]
async fn a_file_that_no_test_loads_is_not_reached() {
    check("outcomes", "src/spare.ts").await;
}

/// With an enum, an interface, overloads, parameters that are fields and a private field.
#[tokio::test]
async fn classes_with_types() {
    check("classes", "src/cart.ts").await;
}

/// The tests use each limit exactly and never go past it, which only some changes show.
#[tokio::test]
async fn limits_that_no_test_goes_past_survive() {
    check("limits", "src/limits.ts").await;
}

#[tokio::test]
async fn loops_switches_chains_signs_and_bits() {
    check("kinds", "src/orders.ts").await;
}

#[tokio::test]
async fn methods_become_their_counterpart_or_go_away() {
    check("partners", "src/scan.ts").await;
}

#[tokio::test]
async fn regular_expressions_are_changed_by_default() {
    check("patterns", "src/codes.ts").await;
}

#[tokio::test]
async fn texts_are_changed_when_the_project_asks_for_it() {
    check("texts", "src/page.ts").await;
}

/// Tests that run at the same time, and an async generator.
#[tokio::test]
async fn async_code_with_concurrent_tests() {
    check("async_code", "src/stream.ts").await;
}

#[tokio::test]
async fn timers_and_dates_with_a_fake_clock() {
    check("timers", "src/wait.ts").await;
}

#[tokio::test]
async fn a_component_in_jsdom() {
    check("component", "src/counter.ts").await;
}

#[tokio::test]
async fn a_file_that_imports_what_the_tests_mock() {
    check("mocked", "src/checkout.ts").await;
}

/// The mock takes the place of the whole module, so its own code is never loaded. The entry
/// `mock:<path>` that vitest keeps for it is no other copy of the file.
#[tokio::test]
async fn a_file_that_every_test_mocks_is_not_reached() {
    check("mocked", "src/gateway.ts").await;
}

/// Snapshots in a file and in the test, `describe.each`, and characters that take two places.
#[tokio::test]
async fn snapshots_and_tables_of_tests() {
    check("snapshots", "src/receipt.ts").await;
}

const WORKSPACE_FILE: &str = "packages/core/src/price.ts";

/// The workspace as a repository, since only that tells where the packages belong together.
async fn check_workspace(files: &[(&str, &str)], notes: &[&str]) {
    for major in versions() {
        let copy = copy_of("workspace", major);
        for (name, text) in files {
            copy.write(name, text);
        }
        commit_all(&copy);
        let mut expected = Expected::of("workspace");
        expected
            .notes
            .extend(notes.iter().map(|note| note.to_string()));
        audit_as(&copy, major, WORKSPACE_FILE, &expected).await;
    }
}

/// The tests of the other package find what those of the package itself miss.
#[tokio::test]
async fn a_workspace_with_a_vitest_project_per_package() {
    check_workspace(&[], &[]).await;
}

/// The same when the package has a config of its own, which is also how vitest describes it. The
/// one at the top lists the package, so that is the one to use, as with `npm test`.
#[tokio::test]
async fn a_workspace_where_each_package_has_a_config() {
    let config = "export default { test: { name: \"core\" } };\n";
    let note = "The tests ran with the vitest config vitest.config.ts, because packages/core is in \
                one of the projects that it lists. The tests of its other projects count too. Set \
                `runner_config` to use another config.";
    check_workspace(&[("packages/core/vitest.config.ts", config)], &[note]).await;
}

/// With `isolate: false` a worker keeps its modules from one test file to the next.
#[tokio::test]
async fn test_files_that_share_their_modules() {
    check("shared_modules", "src/store.ts").await;
}

#[tokio::test]
async fn loops_that_never_end_time_out() {
    check("endless_loop", "src/countdown.ts").await;
}

#[tokio::test]
async fn a_test_that_needs_the_one_before_it() {
    check("order_dependent", "src/names.ts").await;
}

/// What a file works out while it loads, in files that other files import or a test loads late.
#[tokio::test]
async fn constants_and_code_that_runs_while_the_file_loads() {
    check("constant", "src/rates.ts").await;
}

#[tokio::test]
async fn a_mutant_that_leaves_the_program() {
    check("exits", "src/program.ts").await;
}

/// What a build tool reads before the code runs has no outcome, and the reason says why.
#[tokio::test]
async fn what_cannot_be_switched_is_not_measured() {
    check("compile_time", "src/pages.ts").await;
}

// --- The code of `outcomes` in other places and other forms -------------------------------

/// What `outcomes/expected.toml` says, for the same code under another path.
fn outcomes_for(file: &str) -> Expected {
    let Expected { rows, notes } = Expected::of("outcomes");
    Expected {
        rows: rows.of_file("src/price.ts").renamed(file),
        notes,
    }
}

/// A project with the code and the tests of `outcomes` in these folders.
fn outcomes_in(copy: &Copy, code: &str, tests: &str, up: &str, major: u32) {
    let read = |rel: &str| fs::read_to_string(sample("outcomes").join(rel)).unwrap();
    copy.write("package.json", &read("package.json"));
    copy.write(&format!("{code}/price.ts"), &read("src/price.ts"));
    let import = format!("{up}{code}/price").replace('\\', "\\\\");
    let text = read("tests/price.test.ts").replace("../src/price", &import);
    copy.write(&format!("{tests}/price.test.ts"), &text);
    install(copy, major);
}

#[tokio::test]
async fn paths_with_awkward_characters_work() {
    for major in versions() {
        let copy = Copy::empty_named("my shop, v2 it's (1) $HOME ünï;x");
        outcomes_in(
            &copy,
            "src code, 1",
            "tests dir ; 2/[unit]",
            "../../",
            major,
        );
        let file = "src code, 1/price.ts";
        audit_as(&copy, major, file, &outcomes_for(file)).await;
    }
}

/// With a byte order mark, Windows line ends and a character that takes two places.
#[tokio::test]
async fn a_file_from_windows_gives_the_same_outcomes() {
    for major in versions() {
        let copy = copy_of("outcomes", major);
        let source = fs::read_to_string(sample("outcomes").join("src/price.ts")).unwrap();
        let source = source.replace("boolean {", "boolean { /* 💶 */");
        copy.write(
            "src/price.ts",
            &format!("\u{feff}{source}").replace('\n', "\r\n"),
        );
        audit_as(&copy, major, "src/price.ts", &outcomes_for("src/price.ts")).await;
    }
}

/// The project is one folder of a repository, and the copy is the whole repository.
#[tokio::test]
async fn a_project_below_the_root_of_the_repository() {
    for major in versions() {
        let copy = Copy::empty_named("repo");
        copy.write("docs/notes.md", "not code\n");
        outcomes_in(&copy, "service/src", "service/tests", "../../", major);
        fs::rename(
            copy.repo.join("package.json"),
            copy.repo.join("service/package.json"),
        )
        .unwrap();
        fs::rename(
            copy.repo.join("node_modules"),
            copy.repo.join("service/node_modules"),
        )
        .unwrap();
        commit_all(&copy);
        let file = "service/src/price.ts";
        audit_as(&copy, major, file, &outcomes_for(file)).await;
    }
}

/// Vitest reads folders side by side, so it gives the test files in another order each time.
/// None may be lost. Each folder here has the only
/// test of one function.
#[tokio::test]
async fn every_test_file_runs_in_whatever_order_they_come() {
    let mut source = String::new();
    for n in 0..16 {
        source += &format!("export const yes{n} = () => true;\n");
    }
    for major in versions() {
        let copy = copy_of("outcomes", major);
        fs::remove_dir_all(copy.repo.join("tests")).unwrap();
        for n in 0..16 {
            let test = format!(
                "import {{ expect, test }} from \"vitest\";\n\
                 import {{ yes{n} }} from \"../../../src/price\";\n\
                 test(\"yes\", () => expect(yes{n}()).toBe(true));\n"
            );
            copy.write(&format!("tests/{n}/unit/yes.test.ts"), &test);
        }
        copy.write("src/price.ts", &source);
        for _ in 0..3 {
            let (audited, notes) = audit(&copy, "src/price.ts").await;
            assert_eq!(audited.results.tests_used, 16, "vitest {major}");
            assert_eq!(notes, [] as [&str; 0], "vitest {major}");
            assert_eq!(audited.rows.mutant.len(), 32);
            for row in audited.rows.mutant {
                assert_eq!(row.outcome, "killed", "vitest {major}: {}", row.toml());
            }
        }
    }
}

// --- The same samples with jest ------------------------------------------------------------

/// The samples that are not about a feature of vitest. `compile_time` is about
/// `import.meta.glob` and `shared_modules` about `isolate: false`.
const ON_JEST: [(&str, &str); 19] = [
    ("outcomes", "src/price.ts"),
    ("outcomes", "src/spare.ts"),
    ("classes", "src/cart.ts"),
    ("limits", "src/limits.ts"),
    ("kinds", "src/orders.ts"),
    ("partners", "src/scan.ts"),
    ("patterns", "src/codes.ts"),
    ("texts", "src/page.ts"),
    ("async_code", "src/stream.ts"),
    ("timers", "src/wait.ts"),
    ("component", "src/counter.ts"),
    ("mocked", "src/checkout.ts"),
    ("mocked", "src/gateway.ts"),
    ("snapshots", "src/receipt.ts"),
    ("workspace", WORKSPACE_FILE),
    ("endless_loop", "src/countdown.ts"),
    ("order_dependent", "src/names.ts"),
    ("constant", "src/rates.ts"),
    ("exits", "src/program.ts"),
];

/// A native module cannot hoist a mock above its imports, so there the test says it in full.
const MOCKED_IN_ESM: &str = r#"
import { expect, jest, test } from "@jest/globals";
jest.unstable_mockModule("../src/gateway", () => ({
  charge: jest.fn((cents: number) => ({ ok: cents < 5000, id: `receipt ${cents}` })),
}));
const { pay } = await import("../src/checkout");
test("pays", () => { expect(pay(2)).toBe("receipt 200"); });
test("is refused", () => { expect(pay(60)).toBe("refused"); });
"#;

/// The sample as a project with jest 30, with its TypeScript compiled in this way.
fn jest_copy_of(name: &str, form: &str) -> Copy {
    let copy = Copy::empty_named("repo");
    copy_folder(&sample(name), &copy.repo);
    let mut texts = Vec::new();
    for (path, text) in copy.snapshot() {
        texts.push((path, String::from_utf8(text).unwrap()));
    }
    for (path, text) in texts {
        let file = copy.repo.join(&path);
        let is_test = file.components().any(|part| part.as_os_str() == "tests");
        if file.ends_with("vitest.config.ts") {
            fs::remove_file(&file).unwrap();
        } else if is_test {
            let mut text = text
                .replace("\"vitest\"", "\"@jest/globals\"")
                .replace(", vi }", ", jest }")
                .replace("vi.", "jest.")
                .replace("describe.concurrent(", "describe(")
                .replace("\", async ({ expect }) =>", "\", async () =>")
                .replace("expect(NOTE).toBeTypeOf(", "expect(typeof NOTE).toBe(")
                .replace(
                    "// Vitest Snapshot v1, https://vitest.dev/guide/snapshot.html",
                    "// Jest Snapshot v1, https://jestjs.io/docs/snapshot-testing",
                );
            if name == "async_code" {
                // There is no group of them in jest.
                text = text.replace("  test(", "  test.concurrent(");
            }
            fs::write(&file, text).unwrap();
        }
    }
    let script = match form {
        "esm" => "NODE_OPTIONS=--experimental-vm-modules jest",
        _ => "jest",
    };
    copy.write(
        "package.json",
        &format!(r#"{{ "private": true, "type": "module", "scripts": {{ "test": "{script}" }} }}"#),
    );
    let how = match form {
        "babel" => {
            copy.write(
                "babel.config.cjs",
                "module.exports = { presets: ['@babel/preset-typescript'], plugins: [() => ({ pre() { this.file.set('@babel/plugin-proposal-dynamic-import', '8.0.0'); } }), '@babel/plugin-transform-modules-commonjs'] };",
            );
            "transform: { '\\.ts$': ['babel-jest', { configFile: __dirname + '/babel.config.cjs' }] }"
        }
        "ts-jest" => {
            "transform: { '\\.ts$': ['ts-jest', { tsconfig: { target: 'es2022', module: 'commonjs', esModuleInterop: true, ignoreDeprecations: '6.0' } }] }"
        }
        "esm" => {
            if name == "mocked" {
                copy.write("tests/checkout.test.ts", MOCKED_IN_ESM);
            }
            "extensionsToTreatAsEsm: ['.ts'], transform: { '\\.ts$': ['@swc/jest', { jsc: { target: 'es2022', parser: { syntax: 'typescript' } }, module: { type: 'es6' } }] }"
        }
        other => panic!("{other}"),
    };
    let how = how.replace("'\\.", "'\\\\.");
    let more = match name {
        "component" => "testEnvironment: 'jsdom'",
        "workspace" => {
            "projects: [
               { ...how, displayName: 'core', rootDir: 'packages/core' },
               { ...how, displayName: 'app', rootDir: 'packages/app', setupFiles: ['./tests/setup.ts'],
                 moduleNameMapper: { '^@shop/core$': '<rootDir>/../core/src/price.ts' } },
             ]"
        }
        _ => "",
    };
    copy.write(
        "jest.config.cjs",
        &format!("const how = {{ {how} }};\nmodule.exports = {{ ...how, {more} }};\n"),
    );
    common::link_jest(30, &copy.repo.join("node_modules"));
    if name == "workspace" {
        commit_all(&copy);
    }
    copy
}

async fn check_on_jest(form: &str) {
    for (name, file) in ON_JEST {
        let began = Instant::now();
        let copy = jest_copy_of(name, form);
        let mut expected = Expected::of(name);
        expected.rows = expected.rows.of_file(file);
        audit_on(&copy, &format!("jest with {form}"), file, &expected).await;
        println!("{name}/{file} on jest with {form}: {:?}", began.elapsed());
    }
}

#[tokio::test]
async fn the_outcomes_are_the_same_on_jest_with_babel() {
    check_on_jest("babel").await;
}

#[tokio::test]
async fn the_outcomes_are_the_same_on_jest_with_ts_jest() {
    check_on_jest("ts-jest").await;
}

#[tokio::test]
async fn the_outcomes_are_the_same_on_jest_with_native_modules() {
    check_on_jest("esm").await;
}

/// How plain jest ends with this text as the file, in a process and a cache of its own.
/// The second part is whether it has printed the number of its tests.
fn plain_jest(copy: &Copy, file: &str, text: &str) -> (bool, bool) {
    let path = copy.repo.join(file);
    let before = fs::read_to_string(&path).unwrap();
    fs::write(&path, text).unwrap();
    let json = fs::read_to_string(copy.repo.join("package.json")).unwrap();
    let is_esm = json.contains("experimental-vm-modules");
    let cache = tempfile::tempdir().unwrap();
    let mut command = std::process::Command::new("timeout");
    command.args(["-s", "KILL", "20", "node"]);
    if is_esm {
        command.arg("--experimental-vm-modules");
    }
    let output = command
        .args(["node_modules/jest/bin/jest.js", "--ci", "--maxWorkers=2"])
        .arg("--no-watchman")
        .arg(format!("--cacheDirectory={}", cache.path().display()))
        .current_dir(&copy.repo)
        .output()
        .unwrap();
    fs::write(&path, before).unwrap();
    let said = String::from_utf8_lossy(&output.stderr).contains("Tests: ");
    (output.status.success(), said)
}

/// Types changes of the samples into the file and runs plain jest on it. Each way to compile takes
/// every third mutant and starts at another one, so all of them run. This takes long, so it runs
/// only when asked for: `--ignored`.
#[tokio::test]
#[ignore = "runs plain jest for each mutant"]
async fn plain_jest_agrees_with_each_outcome() {
    let (mut wrong, mut no_result, mut compared) = (Vec::new(), Vec::new(), 0);
    for (turn, form) in ["ts-jest", "babel", "esm"].into_iter().enumerate() {
        for (name, file) in ON_JEST {
            let copy = jest_copy_of(name, form);
            let mut expected = Expected::of(name);
            expected.rows = expected.rows.of_file(file);
            let audited = audit_on(&copy, &format!("jest with {form}"), file, &expected).await;
            let source = fs::read_to_string(copy.repo.join(file)).unwrap();
            if form == "ts-jest" {
                // Chaos checks no types, so a change that only they notice is no kill.
                let config = fs::read_to_string(copy.repo.join("jest.config.cjs")).unwrap();
                let config = config.replace("{ tsconfig:", "{ diagnostics: false, tsconfig:");
                assert!(config.contains("diagnostics"));
                copy.write("jest.config.cjs", &config);
            }
            let start = plain_jest(&copy, file, &source);
            assert_eq!(start, (true, true), "{name} with {form}");
            let settings = chaos::config::load_settings(&copy.repo).unwrap();
            let options = FindOptions {
                strings: settings.strings,
                off: settings.mutations_off.clone(),
                ..FindOptions::default()
            };
            let found = find_mutants(&source, &copy.repo.join(file), &options).unwrap();
            for mutant in found.mutants.iter().skip(turn).step_by(3) {
                let (word, _) =
                    common::expected::outcome_words(&audited.results.outcomes[&mutant.id]);
                let mut text = source.clone();
                text.replace_range(mutant.span.start..mutant.span.end, mutant.code());
                let (passes, said) = plain_jest(&copy, file, &text);
                compared += 1;
                let what = format!(
                    "{form} {file} {} => {}: {word}, plain jest passes: {passes}, says so: {said}",
                    mutant.original, mutant.replacement
                );
                println!("{what}");
                let found = matches!(word, "killed" | "timed_out");
                // jest ends so when a test calls `process.exit(0)` in the only test file. No test
                // has passed then, so that counts as caught.
                if passes && !said {
                    no_result.push(what.clone());
                }
                if found == (passes && said) {
                    wrong.push(what);
                }
            }
        }
    }
    println!("{compared} rows compared, {} differ", wrong.len());
    println!("jest ended with 0 and no result:\n{}", no_result.join("\n"));
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// The tests added after the audit catch the limit and call the function that no test called.
#[tokio::test]
async fn a_check_of_the_run_after_new_tests_says_what_they_catch() {
    for major in versions() {
        let _turn = AUDITS.acquire().await.unwrap();
        let copy = copy_of("outcomes", major);
        let tests = "\nimport { unused } from \"../src/price\";\n\
                     test(\"more\", () => {\n  expect(isLarge(100)).toBe(false);\n  \
                     expect(unused(3)).toBe(6);\n});\n";
        let json = verified(&copy, "src/price.ts", "tests/price.test.ts", tests);
        assert_eq!(list_of(&json, "amount >= 100"), "now_caught", "{json}");
        assert_eq!(list_of(&json, "amount / 2"), "now_caught", "{json}");
        assert_eq!(list_of(&json, "a - b"), "none", "caught by the audit");
    }
}

const FUNCTIONS: &str = r#"export const less = (a, b) => a < b;
export const twins = (names, name) => names.filter((each) => each === name).length;
export function unlike(names, name) {
  let count = 0;
  for (const each of names) {
    if (each !== name) count += 1;
  }
  return count;
}
export const lower = (a, b) => a < b;
export const most = (a, b) => a <= b;
export const same = (a) => a === "m";
export const alike = (a) => a === "m";
export const named = (a) => a === "m";
export const other = (a) => a !== "m";
export const strange = (a) => a !== "m";
export function both(a, b) { return a && b ? "yes" : "no"; }
export function either(a, b) { return a || b ? "yes" : "no"; }
export function last(a, b) { return a && b === "m" ? "yes" : "no"; }
export const none = (a) => a === null;
export const marked = (store) => store.mark(1) ? "yes" : "no";
export function apart(first, second) {
  return first
    && second === "m" ? "yes" : "no";
}
const END = Symbol();
export const end = END;
export const ended = (token) => token !== END;
export const many = (a) => a > 5;
export function tally(all, five) {
  let at;
  class Mark {
    hit = at === five;
  }
  let found = 0;
  for (at of all) {
    if (new Mark().hit) found++;
  }
  return found;
}
"#;

/// Each leaves out one case: two that are equal, one that is larger, and so on.
const GAPS: &str = r#"import { expect, test } from "vitest";
import * as it from "../src/gaps";

test("all", () => {
  expect([it.less(1, 2), it.less(3, 1)]).toEqual([true, false]);
  expect([it.lower(1, 2), it.lower(1, 1)]).toEqual([true, false]);
  expect([it.most(1, 2), it.most(2, 1)]).toEqual([true, false]);
  expect([it.same("m"), it.same("a")]).toEqual([true, false]);
  expect([it.alike("m"), it.alike("z")]).toEqual([true, false]);
  expect(it.named("a")).toBe(false);
  const names = ["b", "b", "a", "c"];
  expect([it.twins(names, "b"), it.unlike(names, "b")]).toEqual([2, 2]);
  expect(it.tally([5, 5, 1, 9], 5)).toBe(2);
  expect([it.other("m"), it.other("a")]).toEqual([false, true]);
  expect(it.strange("m")).toBe(false);
  expect([it.both(false, false), it.both(true, false), it.both(false, true)]).toEqual(["no", "no", "no"]);
  expect([it.either(true, true), it.either(true, false), it.either(false, true)]).toEqual(["yes", "yes", "yes"]);
  expect([it.last(true, "m"), it.last(false, "m"), it.last(false, "a")]).toEqual(["yes", "no", "no"]);
  expect(it.none(null)).toBe(true);
  const marks = [];
  it.marked({ mark: (id) => marks.push(id) > 0 });
  expect(marks).toEqual([1]);
  expect(it.apart(true, "m")).toBe("yes");
  expect(it.ended(it.end)).toBe(false);
  it.ended("x");
  expect([it.many(7), it.many(3)]).toEqual([true, false]);
});
"#;

const GAP_LINES: [Line; 20] = [
    // Each `new` asks what is in a field.
    Line {
        code: "hit = at === five",
        survive: &["at != five", "at !== five", "at == five"],
        covered: &[],
    },
    // Half of them match, so the count stays the same when the test is turned around.
    Line {
        code: "=> each === name",
        survive: &["each != name", "each !== name", "each == name"],
        covered: &[],
    },
    Line {
        code: "if (each !==",
        survive: &["each != name", "each === name", "each == name"],
        covered: &[],
    },
    // Two that are equal.
    Line {
        code: "less",
        survive: &["a <= b"],
        covered: &[],
    },
    // One that is larger.
    Line {
        code: "lower",
        survive: &["a != b"],
        covered: &["a !== b"],
    },
    Line {
        code: "most",
        survive: &["a < b"],
        covered: &[],
    },
    Line {
        code: "same",
        survive: &["a >= \"m\""],
        covered: &[],
    },
    Line {
        code: "alike",
        survive: &["a <= \"m\""],
        covered: &[],
    },
    // The text itself.
    Line {
        code: "named",
        survive: &["false", "a >= \"m\""],
        covered: &["a > \"m\""],
    },
    // One that is larger, with the smaller one there: `<` says yes for it, as the code does.
    Line {
        code: "other",
        survive: &["a < \"m\""],
        covered: &[],
    },
    Line {
        code: "strange",
        survive: &["false", "a < \"m\"", "a > \"m\""],
        covered: &[],
    },
    Line {
        code: "both",
        survive: &["false"],
        covered: &[],
    },
    Line {
        code: "either",
        survive: &["true"],
        covered: &[],
    },
    // Another text while the first side is true.
    Line {
        code: "last",
        survive: &["true", "b >= \"m\"", "b <= \"m\"", "a ?? b === \"m\""],
        covered: &[],
    },
    Line {
        code: "none",
        survive: &["a == null", "true"],
        covered: &[],
    },
    // The test only sees the call, which a constant leaves out. So the constants are caught, and
    // may not cover what still calls it.
    Line {
        code: "marked",
        survive: &["!store.mark(1)"],
        covered: &[],
    },
    // Anything else than two that are true. On one line the change of the last side would cover
    // those of the row. Over two lines each line keeps its own.
    Line {
        code: "return first",
        survive: &[
            "true",
            "first\n    || second === \"m\"",
            "first\n    ?? second === \"m\"",
        ],
        covered: &[],
    },
    Line {
        code: "&& second",
        survive: &["true", "second >= \"m\"", "second <= \"m\""],
        covered: &[],
    },
    // Nobody looks at the answer for another token. A symbol raises beside `<`, so that is caught
    // and may not cover this.
    Line {
        code: "ended",
        survive: &["false", "token != END"],
        covered: &[],
    },
    // The number itself, and those beside it.
    Line {
        code: "many",
        survive: &["a >= 5", "5 + 1"],
        covered: &["5 - 1"],
    },
];

/// What covers another change is what survives, so no line loses its survivor.
#[tokio::test]
async fn a_change_that_covers_others_survives_for_them() {
    let copy = copy_of("outcomes", 4);
    copy.write("src/gaps.ts", FUNCTIONS);
    copy.write("tests/gaps.test.ts", GAPS);
    let (audited, _) = audit(&copy, "src/gaps.ts").await;
    let path = copy.repo.join("src/gaps.ts");
    let found = find_mutants(FUNCTIONS, &path, &FindOptions::default()).unwrap();
    let outcomes: Vec<&str> = (audited.rows.mutant.iter())
        .map(|row| &*row.outcome)
        .collect();
    check_all(&found, &outcomes, FUNCTIONS, &GAP_LINES);
    let _turn = AUDITS.acquire().await.unwrap();
    check_program(&copy, "src/gaps.ts", &found, FUNCTIONS, &GAP_LINES);
}
