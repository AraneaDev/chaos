//! An audit of a PHP file, against the real PHPUnit: 12, or what `CHAOS_TEST_PHPUNIT` says.

mod common;

use chaos::config::Settings;
use chaos::find::FindOptions;
use chaos::left_out::Reach;
use chaos::limits::Machine;
use chaos::mutant::{Mutant, Outcome};
use chaos::php::find::find_mutants;
use chaos::php::instrument::instrument;
use chaos::php::runner::find_runner;
use chaos::php::schedule::{Context, test_mutants};
use chaos::php::select::select_tests;
use chaos::php::session::runtime_path;
use chaos::sandbox::Sandbox;
use chaos::schedule::{Failure, ONE_AT_A_TIME, Progress, Results};
use common::php;
use common::told::Told;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};
use tempfile::TempDir;
use tokio::sync::{Semaphore, SemaphorePermit};
use tokio_util::sync::CancellationToken;

const TOKEN: &str = "tok";
/// The machine is shared with the person who works on it.
static AUDITS: Semaphore = Semaphore::const_new(1);

const PRICE: &str = "<?php
namespace App;
final class Price
{
    public static function total(int $a, int $b): int { return $a + $b; }
    public static function net(int $a): int { return $a - 1; }
    public static function unused(int $a): int { return $a * 2; }
}
";
const TOTAL: u32 = 5;
const NET: u32 = 6;
const UNUSED: u32 = 7;

/// A project in a temporary folder, with room beside it for what tests keep outside of it. In its
/// files `OUTSIDE` is that folder.
struct World {
    tmp: TempDir,
    repo: PathBuf,
    settings: Settings,
    notes: Vec<String>,
    /// How many mutants were done, each time that was told, with the length of the file `whole`
    /// outside of the project then.
    progress: RefCell<Vec<(usize, u64)>>,
    /// All that are in the audited file.
    mutants: Vec<Mutant>,
    /// Only the mutants on these lines are tested, all when it is empty.
    lines: Vec<u32>,
    /// The same for what is written instead.
    replacements: Vec<&'static str>,
    /// The audited file.
    file: &'static str,
    _permit: SemaphorePermit<'static>,
}

fn class(name: &str, body: &str) -> String {
    format!(
        "<?php
namespace Tests;
use App\\Price;
use PHPUnit\\Framework\\Attributes\\{{DataProvider, Depends}};
use PHPUnit\\Framework\\TestCase;
final class {name} extends TestCase {{
{body}
}}
"
    )
}

const USUAL: &str = "
    public function testTotal(): void { self::assertSame(3, Price::total(1, 2)); }
    public function testNet(): void { Price::net(3); self::assertTrue(true); }";

impl World {
    async fn new(files: &[(&str, &str)]) -> World {
        let permit = AUDITS.acquire().await.unwrap();
        let tmp = tempfile::Builder::new()
            .prefix("c")
            .tempdir_in("/tmp")
            .unwrap();
        let base = tmp.path().canonicalize().unwrap();
        let repo = base.join("repo");
        let usual = [
            ("phpunit.xml", &*php::config("", "")),
            ("bootstrap.php", php::BOOTSTRAP),
            ("src/Price.php", PRICE),
        ];
        let put_in = |(name, text): &(&str, &str)| {
            let text = text.replace("OUTSIDE", base.to_str().unwrap());
            (name.to_string(), text)
        };
        let all: Vec<_> = usual.iter().chain(files).map(put_in).collect();
        let all: Vec<(&str, &str)> = all.iter().map(|(n, t)| (&**n, &**t)).collect();
        php::write(&repo, &all);
        World {
            tmp,
            repo,
            settings: Settings {
                workers: Some(1),
                ..Settings::default()
            },
            notes: Vec::new(),
            progress: RefCell::default(),
            mutants: Vec::new(),
            lines: Vec::new(),
            replacements: Vec::new(),
            file: "src/Price.php",
            _permit: permit,
        }
    }

    /// With one test class, `ATest`.
    async fn with(body: &str, more: &[(&str, &str)]) -> World {
        let test = class("ATest", body);
        World::new(&[&[("tests/ATest.php", &*test)], more].concat()).await
    }

    fn base(&self) -> PathBuf {
        self.tmp.path().canonicalize().unwrap()
    }

    fn on(mut self, lines: &[u32]) -> World {
        self.lines = lines.to_vec();
        self
    }

    async fn audit(&mut self) -> Results {
        let results = self.try_audit(&CancellationToken::new()).await;
        results.unwrap_or_else(|failure| panic!("{failure}\n{failure:#?}"))
    }

    async fn try_audit(&mut self, stop: &CancellationToken) -> Result<Results, Failure> {
        let base = self.base();
        let file = self.repo.join(self.file);
        let before = files_in(&self.repo);
        let project = php::open(&file, &base, &self.settings);
        let runner = find_runner(&project, &self.settings).unwrap();
        let selection = select_tests(&project, &self.settings, &runner).unwrap();
        let sandbox = Sandbox::create_in(&project, &[], &base.join(".cache")).unwrap();
        let source = fs::read_to_string(&file).unwrap();
        let found = find_mutants(&source, &file, &FindOptions::default()).unwrap();
        self.mutants = found.mutants.clone();
        let mut mutants = found.mutants.clone();
        mutants.retain(|m| self.lines.is_empty() || self.lines.contains(&m.line));
        let written = &self.replacements;
        mutants.retain(|m| written.is_empty() || written.contains(&&*m.replacement));
        let runtime = runtime_path(&sandbox).unwrap();
        let instrumented = instrument(&source, &found, TOKEN, &runtime);
        let context = Context {
            project: &project,
            runner: &runner,
            sandbox: &sandbox,
            source: &source,
            found: &found,
            instrumented: &instrumented,
            token: TOKEN,
            mutants: &mutants,
            selection: &selection,
            settings: &self.settings,
            deadline: Instant::now() + self.settings.time_limit,
            // Enough for more than one worker, also in a container with a single core.
            machine: &|| Machine {
                cores: 4,
                ..Machine::now()
            },
        };
        let whole = base.join("whole");
        let progress = |progress: Progress| {
            let length = fs::metadata(&whole).map_or(0, |of| of.len());
            self.progress.borrow_mut().push((progress.done, length));
        };
        let told = Told::new(progress);
        let results = test_mutants(&context, stop.clone(), &told, &mut self.notes).await;
        told.check(&results);
        if let Ok(results) = &results {
            self.notes.extend(results.notes_of_file.iter().cloned());
        }
        drop(sandbox);
        let left = fs::read_dir(base.join(".cache/chaos/sandboxes")).unwrap();
        let left: Vec<_> = left.map(|entry| entry.unwrap().path()).collect();
        assert!(!left.iter().any(|path| path.is_dir()), "{left:?}");
        let running = processes_in(&base);
        assert!(running.is_empty(), "{running:?}");
        assert!(files_in(&self.repo) == before, "the project has changed");
        if let Ok(results) = &results {
            assert!(results.outcomes.keys().eq(mutants.iter().map(|m| &m.id)));
        }
        results
    }

    fn mutant(&self, line: u32, replacement: &str) -> &Mutant {
        let mut all = self.mutants.iter();
        let found = all.find(|m| m.line == line && m.replacement == replacement);
        found.unwrap_or_else(|| panic!("{line} {replacement}: {:#?}", self.mutants))
    }

    fn outcome<'a>(&self, results: &'a Results, line: u32, replacement: &str) -> &'a Outcome {
        &results.outcomes[&self.mutant(line, replacement).id]
    }

    /// All outcomes on a line, as one letter each and each letter once.
    fn letters(&self, results: &Results, line: u32) -> String {
        let on = self.mutants.iter().filter(|m| m.line == line);
        let mut letters: Vec<char> = on
            .filter_map(|m| results.outcomes.get(&m.id))
            .map(letter)
            .collect();
        letters.sort_unstable();
        letters.dedup();
        letters.into_iter().collect()
    }
}

fn letter(outcome: &Outcome) -> char {
    match outcome {
        Outcome::Killed { .. } => 'K',
        Outcome::TimedOut => 'T',
        Outcome::Survived { .. } => 'S',
        Outcome::NotReached => 'N',
        Outcome::Possible { .. } => 'P',
        Outcome::NotMeasured { .. } => '?',
        Outcome::NotRun { .. } => '-',
    }
}

#[track_caller]
fn killed_by(outcome: &Outcome, name: &str) {
    match outcome {
        Outcome::Killed { test } => assert_eq!(test, name),
        other => panic!("{other:?}"),
    }
}

/// All files and links below a folder, each with when it changed.
fn files_in(folder: &Path) -> BTreeMap<PathBuf, SystemTime> {
    let mut found = BTreeMap::new();
    let mut folders = vec![folder.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            let meta = fs::symlink_metadata(&path).unwrap();
            if meta.is_dir() {
                folders.push(path.clone());
            }
            found.insert(path, meta.modified().unwrap());
        }
    }
    found
}

/// The commands of processes that have this folder in them. The images of PHP have no `ps`.
fn processes_in(base: &Path) -> Vec<String> {
    let mut all: Vec<String> = Vec::new();
    if let Ok(processes) = fs::read_dir("/proc") {
        let commands = processes.map(|process| process.unwrap().path().join("cmdline"));
        // One that has ended since has none.
        let texts = commands.filter_map(|command| fs::read(command).ok());
        all.extend(texts.map(|text| String::from_utf8_lossy(&text).replace('\0', " ")));
    } else {
        let mut ps = std::process::Command::new("ps");
        let output = ps.args(["-axwwo", "args="]).output().unwrap();
        let text = String::from_utf8_lossy(&output.stdout).into_owned();
        all.extend(text.lines().map(str::to_string));
    }
    all.retain(|command| command.contains(base.to_str().unwrap()));
    all
}

/// It fails in the first run only.
const FAILS_FIRST: &str = "
    public function testNet(): void {
        $file = 'OUTSIDE/count';
        $count = (int) @file_get_contents($file);
        file_put_contents($file, (string) ($count + 1));
        self::assertNotSame(0, $count);
        self::assertSame(2, Price::net(3));
    }";

const MINUS: &str = "$a - $b";
const PLUS: &str = "$a + 1";

#[tokio::test]
async fn a_mutant_is_killed_survives_or_is_not_reached() {
    let mut world = World::with(USUAL, &[]).await;
    let results = world.audit().await;
    killed_by(
        world.outcome(&results, TOTAL, MINUS),
        "Tests\\ATest::testTotal",
    );
    let survived = Outcome::Survived { tests_run: 1 };
    assert_eq!(world.outcome(&results, NET, PLUS), &survived);
    assert_eq!(world.letters(&results, UNUSED), "N");
    assert_eq!((results.tests_used, results.files_used), (2, 1));
    assert_eq!((results.workers, results.partial), (1, false));
    assert!(!results.no_test_loads_file);
    assert_eq!(world.notes, [] as [&str; 0]);
    assert_eq!(results.unreliable_tests, [] as [&str; 0]);
}

// The settings of the project stay as they are.

#[tokio::test]
async fn a_risky_test_counts_when_the_project_does_not_accept_it() {
    // With the mutant it asserts nothing.
    let body =
        "public function testNet(): void { if (Price::net(3) === 2) { self::assertTrue(true); } }";
    for (setting, letter) in [("", 'S'), ("failOnRisky=\"true\"", 'K')] {
        let config = php::config(setting, "");
        let mut world = World::with(body, &[("phpunit.xml", &config)]).await;
        let results = world.audit().await;
        let outcome = world.outcome(&results, NET, PLUS);
        assert_eq!(self::letter(outcome), letter, "{setting}: {outcome:?}");
    }
}

#[tokio::test]
async fn a_warning_counts_when_the_project_does_not_accept_it() {
    let body = "public function testNet(): void {
        if (Price::net(3) !== 2) { trigger_error('no', E_USER_WARNING); }
        self::assertTrue(true);
    }";
    for (setting, letter) in [("", 'S'), ("failOnWarning=\"true\"", 'K')] {
        let config = php::config(setting, "");
        let mut world = World::with(body, &[("phpunit.xml", &config)]).await;
        let results = world.audit().await;
        let outcome = world.outcome(&results, NET, PLUS);
        assert_eq!(self::letter(outcome), letter, "{setting}: {outcome:?}");
    }
}

#[tokio::test]
async fn tests_can_run_in_any_order_and_in_processes_of_their_own() {
    for setting in ["executionOrder=\"random\"", "processIsolation=\"true\""] {
        let config = php::config(setting, "");
        let mut world = World::with(USUAL, &[("phpunit.xml", &config)]).await;
        let results = world.audit().await;
        killed_by(
            world.outcome(&results, TOTAL, MINUS),
            "Tests\\ATest::testTotal",
        );
        assert_eq!(letter(world.outcome(&results, NET, PLUS)), 'S', "{setting}");
        assert_eq!(world.letters(&results, UNUSED), "N");
    }
}

/// The settings of the config that `phpunit --generate-configuration` writes, with another order.
fn usual_config(order: &str) -> String {
    let (schema, more) = match php::major() {
        12 => ("12.5", ""),
        _ => ("13.5", "warnWhenPhpIsNotConfiguredForDevelopment=\"true\""),
    };
    // PHPUnit 13 refuses its own config with less memory, as many machines have it.
    format!(
        "<phpunit xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\" \
         xsi:noNamespaceSchemaLocation=\"https://schema.phpunit.de/{schema}/phpunit.xsd\" \
         {more} failOnWarning=\"true\" failOnRisky=\"true\" failOnPhpunitDeprecation=\"true\" \
         displayDetailsOnPhpunitDeprecations=\"true\" beStrictAboutOutputDuringTests=\"true\" \
         beStrictAboutCoverageMetadata=\"true\" requireCoverageMetadata=\"true\" {order} \
         cacheDirectory=\".phpunit.cache\" bootstrap=\"bootstrap.php\">\
         <php><ini name=\"memory_limit\" value=\"-1\"/></php>\
         <testsuites><testsuite name=\"default\"><directory>tests</directory></testsuite></testsuites>\
         <source restrictWarnings=\"true\" restrictNotices=\"true\" ignoreIndirectDeprecations=\"true\">\
         <include><directory>src</directory></include></source></phpunit>"
    )
}

/// Most projects start from that config, and it has the order `defects`.
#[tokio::test]
async fn the_config_that_phpunit_writes_gives_the_same_as_one_without_an_order() {
    let covers = "#[\\PHPUnit\\Framework\\Attributes\\CoversClass(Price::class)]\nfinal class";
    let test = class("ATest", USUAL).replace("final class", covers);
    let orders: &[&str] = match php::major() {
        12 => &["defects", "depends,defects", "defects,random"],
        _ => &["defects", "reverse,defects", "random,defects"],
    };
    let orders = orders
        .iter()
        .map(|order| format!("executionOrder=\"{order}\""));
    let mut usual = None;
    for order in std::iter::once(String::new()).chain(orders) {
        let config = usual_config(&order);
        let files = [("phpunit.xml", &*config), ("tests/ATest.php", &*test)];
        let mut world = World::new(&files).await;
        let results = world.audit().await;
        assert_eq!(world.notes, [] as [&str; 0], "{order}");
        assert_eq!(world.letters(&results, TOTAL), "K", "{order} {results:#?}");
        assert_eq!(world.letters(&results, NET), "S", "{order}");
        let outcomes = results.outcomes;
        assert_eq!(usual.get_or_insert(outcomes.clone()), &outcomes, "{order}");
    }
}

#[tokio::test]
async fn an_extension_of_the_project_goes_on_working() {
    let extension = "<?php
namespace Tests;
use PHPUnit\\Event\\Test\\{Prepared, PreparedSubscriber};
use PHPUnit\\Runner\\Extension\\{Extension, Facade, ParameterCollection};
use PHPUnit\\TextUI\\Configuration\\Configuration;
final class Rate implements Extension, PreparedSubscriber {
    public static int $rate = 0;
    public function bootstrap(Configuration $c, Facade $facade, ParameterCollection $p): void {
        $facade->registerSubscriber($this);
    }
    public function notify(Prepared $event): void { self::$rate = 3; }
}";
    let body =
        "public function testTotal(): void { self::assertSame(Rate::$rate, Price::total(1, 2)); }";
    let more = "<extensions><bootstrap class=\"Tests\\Rate\"/></extensions>";
    let files = [
        ("phpunit.xml", &*php::config("", more)),
        ("tests/Rate.php", extension),
    ];
    let mut world = World::with(body, &files).await;
    let results = world.audit().await;
    assert_eq!(letter(world.outcome(&results, TOTAL, MINUS)), 'K');
}

#[tokio::test]
async fn a_deprecation_that_was_there_before_is_no_kill() {
    let source = PRICE.replace(
        "return $a - 1;",
        "@trigger_error('old', E_USER_DEPRECATED); trigger_error('older', E_USER_DEPRECATED); return $a - 1;",
    );
    let files = [
        (
            "phpunit.xml",
            &*php::config("failOnDeprecation=\"true\"", ""),
        ),
        ("src/Price.php", &*source),
    ];
    let mut world = World::with(USUAL, &files).await;
    let results = world.audit().await;
    assert_eq!(letter(world.outcome(&results, NET, PLUS)), 'S');
    assert_eq!(letter(world.outcome(&results, TOTAL, MINUS)), 'K');
    assert_eq!(world.notes.len(), 1, "{:?}", world.notes);
    assert!(world.notes[0].contains("deprecation: older in src/Price.php:6"));
}

// What notices a mutant.

#[tokio::test]
async fn an_end_of_the_process_and_a_hang_are_noticed() {
    let body = "
    public function testNet(): void {
        if (Price::net(3) !== 2) { exit(0); }
        self::assertTrue(true);
    }
    public function testTotal(): void {
        while (Price::total(1, 2) < 0) {}
        self::assertTrue(true);
    }";
    let mut world = World::with(body, &[]).await.on(&[TOTAL, NET]);
    let results = world.audit().await;
    killed_by(world.outcome(&results, NET, PLUS), "Tests\\ATest::testNet");
    assert_eq!(world.outcome(&results, TOTAL, MINUS), &Outcome::TimedOut);
}

#[tokio::test]
async fn a_fixture_and_a_data_provider_can_notice_it() {
    let body = "
    public static function setUpBeforeClass(): void {
        if (Price::net(3) !== 2) { throw new \\LogicException('no fixture'); }
    }
    public static function rows(): array { return Price::total(1, 2) === 3 ? [[1]] : throw new \\LogicException('none'); }
    #[DataProvider('rows')]
    public function testOne(int $n): void { self::assertSame(1, $n); }";
    let mut world = World::with(body, &[]).await.on(&[TOTAL, NET]);
    let results = world.audit().await;
    assert_eq!(letter(world.outcome(&results, NET, PLUS)), 'K');
    assert_eq!(letter(world.outcome(&results, TOTAL, MINUS)), 'K');
}

#[tokio::test]
async fn a_mutant_that_changes_which_tests_there_are_is_not_measured() {
    let body = "
    public static function rows(): array { return array_fill(0, max(1, Price::total(1, 1)), [1]); }
    #[DataProvider('rows')]
    public function testOne(int $n): void { self::assertSame(1, $n); }";
    let mut world = World::with(body, &[]).await.on(&[TOTAL]);
    let results = world.audit().await;
    let outcome = world.outcome(&results, TOTAL, MINUS);
    assert!(
        matches!(outcome, Outcome::NotMeasured { reason } if reason.contains("which tests")),
        "{outcome:?}"
    );
}

#[tokio::test]
async fn what_runs_while_the_file_loads_is_tested_with_all_tests() {
    let source = "<?php\nnamespace App;\ndefine('RATE', 10 + 2);\nfinal class Price { public static function rate(): int { return RATE; } }\n";
    let one = class(
        "ATest",
        "public function testNothing(): void { self::assertTrue(class_exists(Price::class)); }",
    );
    let two = class(
        "BTest",
        "public function testRate(): void { self::assertSame(12, RATE); }",
    );
    let files = [
        ("src/Price.php", source),
        ("tests/ATest.php", &*one),
        ("tests/BTest.php", &*two),
    ];
    let mut world = World::new(&files).await.on(&[3]);
    let results = world.audit().await;
    killed_by(
        world.outcome(&results, 3, "10 - 2"),
        "Tests\\BTest::testRate",
    );
}

#[tokio::test]
async fn a_test_runs_with_what_it_depends_on() {
    let body = "
    public function testFirst(): int { self::assertTrue(true); return 3; }
    #[Depends('testFirst')]
    public function testTotal(int $expected): void { self::assertSame($expected, Price::total(1, 2)); }";
    let mut world = World::with(body, &[]).await.on(&[TOTAL]);
    let results = world.audit().await;
    killed_by(
        world.outcome(&results, TOTAL, MINUS),
        "Tests\\ATest::testTotal",
    );
}

const AFTER_A: &str = "
    private static bool $ready = false;
    public function testA(): void { self::$ready = true; self::assertTrue(true); }
    public function testC(): void { self::assertIsInt(Price::net(3)); }";

/// `testB` and `testD` only pass after `testA`, which does not reach the mutants. The project
/// notices these mutants in its own run, so Chaos has to as well.
#[tokio::test]
async fn a_test_that_needs_others_of_its_file_runs_with_the_whole_file() {
    let body = format!(
        "{AFTER_A}
    public function testB(): void {{ self::assertTrue(self::$ready); self::assertSame(2, Price::net(3)); }}
    public function testD(): void {{ self::assertTrue(self::$ready); self::assertSame(3, Price::total(1, 2)); }}"
    );
    let mut world = World::with(&body, &[]).await.on(&[TOTAL, NET]);
    let results = world.audit().await;
    killed_by(world.outcome(&results, NET, PLUS), "Tests\\ATest::testB");
    killed_by(world.outcome(&results, TOTAL, MINUS), "Tests\\ATest::testD");
    assert_eq!(results.unreliable_tests, [] as [&str; 0]);
}

#[tokio::test]
async fn a_whole_file_that_passes_is_an_answer() {
    let body = format!(
        "{AFTER_A}
    public function testB(): void {{ self::assertTrue(self::$ready); self::assertIsInt(Price::net(3)); }}"
    );
    let mut world = World::with(&body, &[]).await.on(&[NET]);
    let results = world.audit().await;
    let survived = Outcome::Survived { tests_run: 2 };
    assert_eq!(world.outcome(&results, NET, PLUS), &survived);
    assert_eq!(results.unreliable_tests, [] as [&str; 0]);
}

/// A possible weak spot, with this test to repair first.
#[track_caller]
fn is_possible(outcome: &Outcome, by: Reach, test: &str) {
    let Outcome::Possible { reach, tests } = outcome else {
        panic!("{outcome:?}");
    };
    assert_eq!((*reach, &*tests.names), (by, &[test.to_string()][..]));
}

#[track_caller]
fn not_measured(outcome: &Outcome, why: &str) {
    assert!(
        matches!(outcome, Outcome::NotMeasured { reason } if reason.contains(why)),
        "{outcome:?}"
    );
}

/// `BTest` needs what `ATest` leaves behind, so its own file does not help.
#[tokio::test]
async fn a_mutant_is_a_possible_weak_spot_when_a_test_that_reached_it_gives_no_answer() {
    let state =
        "<?php\nnamespace Tests;\nfinal class State { public static bool $ready = false; }\n";
    let first = class(
        "ATest",
        "public function testTotal(): void { State::$ready = true; self::assertSame(3, Price::total(1, 2)); }",
    );
    let needs = class(
        "BTest",
        "public function testNet(): void { self::assertTrue(State::$ready); self::assertSame(2, Price::net(3)); }",
    );
    let weak = class(
        "CTest",
        "public function testType(): void { self::assertIsInt(Price::net(3)); }",
    );
    let files = [
        ("tests/State.php", state),
        ("tests/ATest.php", &*first),
        ("tests/BTest.php", &*needs),
        ("tests/CTest.php", &*weak),
    ];
    let mut world = World::new(&files).await.on(&[TOTAL, NET]);
    let results = world.audit().await;
    let net = world.outcome(&results, NET, PLUS);
    is_possible(net, Reach::Also, "Tests\\BTest::testNet");
    assert_eq!(results.unreliable_tests, ["Tests\\BTest::testNet"]);
    // Another test that notices a mutant decides as before.
    assert_eq!(letter(world.outcome(&results, TOTAL, MINUS)), 'K');
}

/// With the mutant `testB` gets a second data set after its first run.
#[tokio::test]
async fn a_test_that_changes_when_it_runs_alone_keeps_its_reason() {
    let body = "
    public static function rows(): array { return file_exists('OUTSIDE/flag') ? [[1], [2]] : [[1]]; }
    #[DataProvider('rows')]
    public function testB(int $n): void {
        $net = Price::net(3);
        if ($net !== 2 && !file_exists('OUTSIDE/flag')) { touch('OUTSIDE/flag'); self::fail(); }
        self::assertGreaterThan(0, $n);
    }
    public function testC(): void { Price::net(3); self::assertFileDoesNotExist('OUTSIDE/flag'); }
    public function testD(): void { self::assertIsInt(Price::net(3)); }";
    let mut world = World::with(body, &[]).await.on(&[NET]);
    let results = world.audit().await;
    // The first mutant that is tested.
    let first = results.outcomes.values().next().unwrap();
    not_measured(first, "which tests");
}

#[tokio::test]
async fn a_failure_that_does_not_come_back_is_no_answer() {
    let body = "
    public function testB(): void {
        if (Price::net(3) !== 2 && !file_exists('OUTSIDE/once')) { touch('OUTSIDE/once'); self::fail(); }
        self::assertTrue(true);
    }
    public function testC(): void { self::assertIsInt(Price::net(3)); }";
    let mut world = World::with(body, &[]).await.on(&[NET]);
    let results = world.audit().await;
    let first = results.outcomes.values().next().unwrap();
    is_possible(first, Reach::Also, "Tests\\ATest::testB");
}

#[tokio::test]
async fn a_test_that_failed_in_the_first_run_leaves_its_mutants_without_an_answer() {
    let body = format!(
        "{FAILS_FIRST}
    public function testC(): void {{ self::assertIsInt(Price::net(3)); }}"
    );
    let mut world = World::with(&body, &[]).await.on(&[NET]);
    let results = world.audit().await;
    assert_eq!(results.unreliable_tests, ["Tests\\ATest::testNet"]);
    let net = world.outcome(&results, NET, PLUS);
    is_possible(net, Reach::Also, "Tests\\ATest::testNet");
}

/// `BTest` uses the audited file through `Shop`, so it is in the second ring.
#[tokio::test]
async fn the_next_ring_runs_when_only_an_unreliable_test_has_reached_a_mutant() {
    let shop = "<?php\nnamespace App;\nfinal class Shop { public static function net(int $a): int { return Price::net($a); } }\n";
    let later = class(
        "BTest",
        "public function testShop(): void { self::assertSame(2, \\App\\Shop::net(3)); }",
    )
    .replace("use App\\Price;\n", "");
    let files = [("src/Shop.php", shop), ("tests/BTest.php", &*later)];
    // The run counts because of the other test in it.
    let body = format!(
        "{FAILS_FIRST}
    public function testTotal(): void {{ self::assertSame(3, Price::total(1, 2)); }}"
    );
    let mut world = World::with(&body, &files).await.on(&[NET]);
    let results = world.audit().await;
    assert_eq!(results.files_used, 2);
    killed_by(world.outcome(&results, NET, PLUS), "Tests\\BTest::testShop");
}

/// PHPUnit runs this one, but it is not in the copy.
#[tokio::test]
async fn a_test_file_that_cannot_be_used_is_told() {
    let config = php::config("", "").replace(
        "</testsuite>",
        "<file>../away/AwayTest.php</file></testsuite>",
    );
    let away = class(
        "AwayTest",
        "public function testNet(): void { self::assertSame(2, Price::net(3)); }",
    );
    let files = [("phpunit.xml", &*config), ("../away/AwayTest.php", &*away)];
    let mut world = World::with(USUAL, &files).await.on(&[NET]);
    let results = world.audit().await;
    assert_eq!(letter(world.outcome(&results, NET, PLUS)), 'S');
    let [note] = &world.notes[..] else {
        panic!("{:?}", world.notes)
    };
    assert!(
        note.contains("1 test file") && note.contains("away/AwayTest.php"),
        "{note}"
    );
}

/// `testB` alone does not see what the mutant does to `testA`.
#[tokio::test]
async fn tests_can_notice_a_mutant_together() {
    let body = "
    private static ?int $kept = null;
    private static function net(): int { return self::$kept ??= Price::net(3); }
    public function testA(): void { self::assertIsInt(self::net()); }
    public function testB(): void { Price::net(5); self::assertSame(self::$kept ?? 2, 2); }";
    let mut world = World::with(body, &[]).await.on(&[NET]);
    let results = world.audit().await;
    killed_by(world.outcome(&results, NET, PLUS), "Tests\\ATest::testB");
}

#[tokio::test]
async fn a_mutant_that_only_a_phpt_file_reaches_is_tested() {
    let phpt = "--TEST--\nnet\n--FILE--\n<?php\nrequire __DIR__ . '/../bootstrap.php';\necho App\\Price::net(3);\n--EXPECT--\n2\n";
    let config = "<phpunit bootstrap=\"bootstrap.php\"><testsuites><testsuite name=\"all\">\
        <directory>tests</directory><directory suffix=\".phpt\">tests</directory></testsuite></testsuites></phpunit>";
    let files = [("tests/net.phpt", phpt), ("phpunit.xml", config)];
    let body = "public function testTotal(): void { self::assertSame(3, Price::total(1, 2)); }";
    let mut world = World::with(body, &files).await.on(&[TOTAL, NET]);
    let results = world.audit().await;
    assert_eq!(letter(world.outcome(&results, NET, PLUS)), 'K');
    assert_eq!(letter(world.outcome(&results, TOTAL, MINUS)), 'K');
}

// Every test that reached a mutant has to do again what it did in the first run.

/// Ways in which `testB` or what it needs does less without `testA`, which does not reach the
/// mutants. None of them fails. The project notices the mutants in its own run.
const DOES_LESS: [(&str, &str); 8] = [
    (
        "asserts less, and with the mutant even less",
        "public function testB(): void {
            $net = Price::net(3);
            self::assertIsInt($net);
            if (self::$ready) { self::assertIsInt($net); self::assertSame(2, $net); }
            elseif ($net === 2) { self::assertTrue(true); }
        }",
    ),
    (
        "skips itself",
        "public function testB(): void {
            if (!self::$ready) { self::markTestSkipped('needs testA'); }
            self::assertSame(2, Price::net(3));
        }",
    ),
    (
        "is incomplete",
        "public function testB(): void {
            $net = Price::net(3);
            if (!self::$ready) { self::markTestIncomplete('needs testA'); }
            self::assertSame(2, $net);
        }",
    ),
    (
        "does not reach it",
        "public function testB(): void {
            foreach (self::$ready ? [3] : [] as $n) { self::assertSame(2, Price::net($n)); }
            self::assertIsBool(self::$ready);
        }",
    ),
    (
        "reaches it and asserts less",
        "public function testB(): void {
            self::assertIsInt(Price::net(1));
            foreach (self::$ready ? [3] : [] as $n) { self::assertSame(2, Price::net($n)); }
        }",
    ),
    (
        "one data set skips itself",
        "public static function rows(): array { return ['one' => [1], 'two' => [3]]; }
        #[DataProvider('rows')]
        public function testB(int $n): void {
            if ($n === 3 && !self::$ready) { self::markTestSkipped('needs testA'); }
            self::assertSame($n === 3 ? 2 : Price::net(1), Price::net($n));
        }",
    ),
    (
        "another data set reaches it",
        "public static function rows(): array { return ['one' => [1], 'two' => [2]]; }
        #[DataProvider('rows')]
        public function testB(int $n): void {
            if (($n === 1) === self::$ready) { self::assertSame($n === 1 ? 2 : Price::net(3), Price::net(3)); }
            self::assertTrue(true);
        }",
    ),
    (
        "what it needs skips itself",
        "public function testNeed(): void {
            if (!self::$ready) { self::markTestSkipped('needs testA'); }
            self::assertTrue(true);
        }
        #[Depends('testNeed')]
        public function testB(): void { self::assertSame(2, Price::net(3)); }",
    ),
];

#[tokio::test]
async fn a_test_that_does_less_when_fewer_run_has_not_answered() {
    // Alone nothing reaches the mutant any more, and with `testC` the run still does.
    let beside = "public function testC(): void { self::assertIsInt(Price::net(3)); }";
    for (why, body) in DOES_LESS {
        for beside in ["", beside] {
            let body = format!(
                "
    private static bool $ready = false;
    public function testA(): void {{ self::$ready = true; self::assertTrue(true); }}
    {body}
    {beside}"
            );
            let mut world = World::with(&body, &[]).await.on(&[NET]);
            let results = world.audit().await;
            let outcome = world.outcome(&results, NET, PLUS);
            assert!(
                matches!(outcome, Outcome::Killed { test } if test.starts_with("Tests\\ATest::testB")),
                "{why}, {beside:?}: {outcome:?}"
            );
            assert_eq!(results.unreliable_tests, [] as [&str; 0], "{why}");
        }
    }
}

/// What `BTest` needs is in another file, so its whole file does not help.
#[tokio::test]
async fn a_mutant_is_a_possible_weak_spot_when_a_test_does_less_in_every_run() {
    let state =
        "<?php\nnamespace Tests;\nfinal class State { public static bool $ready = false; }\n";
    let first = class(
        "ATest",
        "public function testReady(): void { State::$ready = true; self::assertTrue(true); }",
    );
    let weak = class(
        "CTest",
        "public function testType(): void { self::assertIsInt(Price::net(3)); }",
    );
    for body in [
        "if (!State::$ready) { self::markTestSkipped('needs ATest'); } self::assertSame(2, Price::net(3));",
        "if (State::$ready) { self::assertSame(2, Price::net(3)); } self::assertTrue(true);",
    ] {
        let needs = class(
            "BTest",
            &format!("public function testNet(): void {{ {body} }}"),
        );
        let files = [
            ("tests/State.php", state),
            ("tests/ATest.php", &*first),
            ("tests/BTest.php", &*needs),
            ("tests/CTest.php", &*weak),
        ];
        let mut world = World::new(&files).await.on(&[NET]);
        let results = world.audit().await;
        let net = world.outcome(&results, NET, PLUS);
        is_possible(net, Reach::Also, "Tests\\BTest::testNet");
        assert_eq!(results.unreliable_tests, [] as [&str; 0]);
    }
}

/// PHPUnit accepts the run of the project then, so nothing notices the mutant.
#[tokio::test]
async fn a_test_that_does_less_because_of_the_mutant_has_answered() {
    let ways = [
        "public function testB(): void {
            if (Price::net(3) !== 2) { self::markTestSkipped('no net'); }
            self::assertTrue(true);
        }",
        "public function testB(): void {
            if (Price::net(3) !== 2) { self::markTestSkipped('no net'); }
            self::assertTrue(true);
        }
        #[Depends('testB')]
        public function testC(): void { self::assertIsInt(Price::net(3)); }",
        "private static int $net = 0;
        public function testB(): void { self::$net = Price::net(3); self::assertIsInt(self::$net); }
        public function testC(): void { self::assertIsInt(self::$net === 2 ? Price::net(3) : 0); }",
        "public function testB(): void {
            if (Price::net(3) === 2) { self::assertTrue(true); }
            self::assertTrue(true);
        }",
    ];
    for body in ways {
        let mut world = World::with(body, &[]).await.on(&[NET]);
        let results = world.audit().await;
        let outcome = world.outcome(&results, NET, PLUS);
        assert_eq!(letter(outcome), 'S', "{body}: {outcome:?}");
    }
}

/// Nothing here depends on what else runs, and no test notices a mutant.
#[tokio::test]
async fn a_mutant_that_no_test_notices_has_survived_however_it_was_reached() {
    let bodies = [
        (
            "data sets with a new name in each run",
            "public static function rows(): array { return [uniqid('a', true) => [1], uniqid('b', true) => [2]]; }
            #[DataProvider('rows')]
            public function testB(int $n): void { self::assertIsInt($n === 1 ? Price::net($n) : 1); }",
        ),
        (
            "through what it needs",
            "public function testA(): int { self::assertTrue(true); return Price::net(3); }
            #[Depends('testA')]
            public function testB(int $net): void { self::assertIsInt($net); }
            #[Depends('testB')]
            public function testC(): void { self::assertTrue(true); }",
        ),
        (
            "in a process of its own",
            "#[\\PHPUnit\\Framework\\Attributes\\RunInSeparateProcess]
            public function testB(): void { self::assertIsInt(Price::net(3)); }
            public function testC(): void { self::assertIsInt(Price::net(3)); }",
        ),
        (
            "in a data provider",
            "public static function rows(): array { return [[Price::net(3)], [1]]; }
            #[DataProvider('rows')]
            public function testB(int $n): void { self::assertIsInt($n); }
            public function testC(): void { self::assertIsInt(Price::net(3)); }",
        ),
        (
            "in a fixture",
            "public static function setUpBeforeClass(): void { Price::net(3); }
            public function testB(): void { self::assertTrue(true); }
            public function testC(): void { self::assertIsInt(Price::net(3)); }",
        ),
        (
            "only once in a process",
            "private static ?int $net = null;
            protected function setUp(): void { self::$net ??= Price::net(3); }
            public function testB(): void { usleep(30000); self::assertIsInt(self::$net); }
            public function testC(): void { self::assertIsInt(self::$net); }",
        ),
        (
            "by a program that it starts",
            "private function net(): string {
                $code = 'require \"' . dirname(__DIR__) . '/bootstrap.php\"; echo App\\Price::net(3);';
                return (string) shell_exec(escapeshellarg(PHP_BINARY) . ' -r ' . escapeshellarg($code));
            }
            public function testB(): void { self::assertIsNumeric($this->net()); }
            public function testC(): void { self::assertIsNumeric($this->net()); }",
        ),
        (
            "by a test that always skips itself afterwards",
            "public function testB(): void { Price::net(3); self::markTestSkipped('later'); }
            public function testC(): void { self::assertIsInt(Price::net(3)); }",
        ),
        (
            "with another number of assertions each time",
            "public function testB(): void {
                Price::net(3);
                foreach (range(0, hrtime(true) % 9973) as $n) { self::assertIsInt($n); }
            }",
        ),
    ];
    for (how, body) in bodies {
        for setting in ["", "executionOrder=\"random\"", "processIsolation=\"true\""] {
            let config = php::config(setting, "");
            let mut world = World::with(body, &[("phpunit.xml", &config)]).await;
            world = world.on(&[NET]);
            let results = world.audit().await;
            let outcome = world.outcome(&results, NET, PLUS);
            assert_eq!(letter(outcome), 'S', "{how}, {setting}: {outcome:?}");
        }
    }
}

/// Only the first of these tests in a process gets to the mutant. `BTest` is in the second ring, so
/// that is another one in each run. The file that takes long runs last with a mutant.
#[tokio::test]
async fn a_value_that_is_kept_for_the_next_tests_does_not_cost_the_result() {
    let price = PRICE.replace(
        "    public static function unused",
        "    private static ?int $kept = null;
    public static function kept(): int { return self::$kept ??= self::rate(4); }
    private static function rate(int $a): int { return $a - 1; }
    public static function unused",
    );
    let shop = "<?php\nnamespace App;\nfinal class Shop { public static function kept(): int { return Price::kept(); } }\n";
    let test = |name: &str, more: &str| {
        let body = format!(
            "public function testOne(): void {{ {more} self::assertIsInt(Price::kept()); }}
            public function testTwo(): void {{ self::assertIsInt(Price::kept()); self::assertIsInt(Price::net(3)); }}"
        );
        class(name, &body)
    };
    let later = test("BTest", "")
        .replace("use App\\Price;\n", "")
        .replace("Price::kept", "\\App\\Shop::kept")
        .replace("self::assertIsInt(Price::net(3));", "");
    let (slow, quick) = (test("ATest", "sleep(2);"), test("CTest", ""));
    for order in ["", "executionOrder=\"random\""] {
        let config = php::config(order, "");
        let files = [
            ("phpunit.xml", &*config),
            ("src/Price.php", &*price),
            ("src/Shop.php", shop),
            ("tests/ATest.php", &*slow),
            ("tests/BTest.php", &*later),
            ("tests/CTest.php", &*quick),
        ];
        // `unused` keeps the first ring from being enough.
        let mut world = World::new(&files).await.on(&[NET, 9, 10]);
        let results = world.audit().await;
        assert_eq!(world.letters(&results, 9), "S", "{order}: {results:#?}");
        assert_eq!(world.letters(&results, NET), "S", "{order}: {results:#?}");
        assert_eq!(results.files_used, 3);
    }
}

/// Only the first run in which a test could notice something is not like the others, as when a
/// server was busy for a moment.
#[tokio::test]
async fn what_a_test_does_less_only_once_is_not_the_work_of_the_mutant() {
    let is_busy = "private static function isBusy(int $net): bool {
        return $net !== 2 && !file_exists('OUTSIDE/once') && touch('OUTSIDE/once');
    }";
    let ways = [
        "public function testB(): void {
            $net = Price::net(3);
            if (self::isBusy($net)) { self::markTestSkipped('busy'); }
            self::assertSame(2, $net);
        }",
        "private static int $net = 2;
        public function testB(): void { self::$net = Price::net(3); self::assertTrue(true); }
        public function testC(): void {
            if (self::isBusy(self::$net)) { self::assertTrue(true); return; }
            self::assertSame(2, Price::net(3));
        }",
        "public function testB(): void {
            $net = Price::net(3);
            self::assertTrue(true);
            if (self::isBusy($net)) { return; }
            self::assertSame(2, $net);
        }",
        // Only beside the other test of its file.
        "private static bool $ready = false;
        public function testA(): void { self::$ready = true; self::assertTrue(true); }
        public function testB(): void {
            $net = Price::net(3);
            if (!self::$ready) { self::markTestSkipped('not ready'); }
            if (self::isBusy($net)) { self::markTestSkipped('busy'); }
            self::assertSame(2, $net);
        }",
    ];
    let mut letters = Vec::new();
    for body in ways {
        let body = format!("{is_busy}\n{body}");
        let mut world = World::with(&body, &[]).await.on(&[NET]);
        world.settings.workers = Some(1);
        let results = world.audit().await;
        assert!(world.base().join("once").exists(), "{body}");
        letters.push(world.letters(&results, NET));
    }
    assert_eq!(letters, ["K"; 4]);
}

// The first run is one run like the others.

/// For tests that do less in the first run and in every run with a mutant, as when another program
/// has a lock at those moments. `clean` gets a line for each run without a mutant.
const IS_LESS: &str = "
    private static function isLess(int $net): bool {
        if ($net !== 2) { return true; }
        file_put_contents('OUTSIDE/clean', '.', FILE_APPEND);
        return filesize('OUTSIDE/clean') === 1;
    }";

fn unsteady_note(name: &str) -> String {
    format!("1 test does not do the same in every run without a change: Tests\\ATest::{name}")
}

#[tokio::test]
async fn what_a_test_does_less_in_the_first_run_only_is_no_answer() {
    let ways = [
        (
            "skipped",
            "testB",
            "public function testB(): void {
                $net = Price::net(3);
                if (self::isLess($net)) { self::markTestSkipped('in use'); }
                self::assertSame(2, $net);
            }",
        ),
        (
            "incomplete",
            "testB",
            "public function testB(): void {
                $net = Price::net(3);
                if (self::isLess($net)) { self::markTestIncomplete('in use'); }
                self::assertSame(2, $net);
            }",
        ),
        (
            "fewer assertions",
            "testB",
            "public function testB(): void {
                $net = Price::net(3);
                self::assertTrue(true);
                if (!self::isLess($net)) { self::assertSame(2, $net); }
            }",
        ),
        (
            "no reach of its own",
            "testC",
            "private static int $net = 2;
            public function testB(): void { self::$net = Price::net(3); self::assertTrue(true); }
            public function testC(): void {
                if (self::isLess(self::$net)) { self::assertTrue(true); return; }
                self::assertSame(2, Price::net(3));
            }",
        ),
    ];
    let (mut letters, mut worlds) = (Vec::new(), Vec::new());
    for (why, name, body) in ways {
        let mut world = World::with(&format!("{IS_LESS}\n{body}"), &[]).await;
        world = world.on(&[NET]);
        let results = world.audit().await;
        letters.push((why, world.letters(&results, NET)));
        let clean = fs::read(world.base().join("clean")).unwrap().len();
        worlds.push((why, name, results, world.notes, clean));
    }
    let expected = ways.map(|(why, _, _)| (why, "P".to_string()));
    assert_eq!(letters, expected);
    for (why, name, results, notes, clean) in worlds {
        for outcome in results.outcomes.values() {
            // The last one has another test that gets to them.
            let reach = match name {
                "testC" => Reach::Also,
                _ => Reach::Only,
            };
            is_possible(outcome, reach, &format!("Tests\\ATest::{name}"));
        }
        assert_eq!(notes, [unsteady_note(name)], "{why}");
        assert_eq!(results.unreliable_tests, [] as [&str; 0], "{why}");
        // Once for the whole audit and not for each mutant. To see that the number of assertions is
        // not new each time takes a few more.
        let most = if why == "fewer assertions" { 10 } else { 2 };
        assert!(clean <= most, "{why}: {clean}");
    }
}

/// Most runs make 2 assertions, the first and now and then a later one only 1.
#[tokio::test]
async fn a_number_of_assertions_that_is_less_now_and_then_is_not_new_each_time() {
    let body = "public function testB(): void {
        $net = Price::net(3);
        self::assertTrue(true);
        if ($net !== 2) { return; }
        file_put_contents('OUTSIDE/clean', '.', FILE_APPEND);
        if (filesize('OUTSIDE/clean') % 8 !== 1) { self::assertSame(2, $net); }
    }";
    let mut world = World::with(body, &[]).await.on(&[NET]);
    let results = world.audit().await;
    let net = world.outcome(&results, NET, PLUS);
    is_possible(net, Reach::Only, "Tests\\ATest::testB");
    assert_eq!(world.notes, [unsteady_note("testB")]);
}

/// Later it does not get to the mutant any more, with one or without.
#[tokio::test]
async fn a_test_that_reaches_a_mutant_in_the_first_run_only_does_not_do_the_same() {
    let body = "
    public function testB(): void { self::assertIsInt(Price::net(3)); }
    public function testC(): void {
        if (!file_exists('OUTSIDE/once')) { touch('OUTSIDE/once'); Price::net(3); }
        self::assertTrue(true);
    }";
    let mut world = World::with(body, &[]).await.on(&[NET]);
    let results = world.audit().await;
    let net = world.outcome(&results, NET, PLUS);
    is_possible(net, Reach::Also, "Tests\\ATest::testC");
    assert_eq!(world.notes, [unsteady_note("testC")]);
}

/// `testB` never ran in the first run, so nothing says that it reaches the mutant.
#[tokio::test]
async fn a_test_that_waited_for_a_skipped_one_in_the_first_run_can_still_notice_it() {
    let body = "
    public function testA(): void { self::assertIsInt(Price::net(3)); }
    public function testNeed(): void {
        if (!file_exists('OUTSIDE/once')) { touch('OUTSIDE/once'); self::markTestSkipped('in use'); }
        self::assertTrue(true);
    }
    #[Depends('testNeed')]
    public function testB(): void { self::assertSame(2, Price::net(3)); }";
    let mut world = World::with(body, &[]).await.on(&[NET]);
    let results = world.audit().await;
    let net = world.outcome(&results, NET, PLUS);
    is_possible(net, Reach::Also, "Tests\\ATest::testB");
}

#[tokio::test]
async fn a_kill_counts_also_when_its_test_skipped_itself_in_the_first_run() {
    let body = "public function testB(): void {
        $net = Price::net(3);
        if (!file_exists('OUTSIDE/once')) { touch('OUTSIDE/once'); self::markTestSkipped('in use'); }
        self::assertSame(2, $net);
    }";
    let mut world = World::with(body, &[]).await.on(&[NET]);
    let results = world.audit().await;
    assert_eq!(world.letters(&results, NET), "K", "{results:#?}");
}

/// No test here notices a mutant, and each does the same in every run, in its own way.
#[tokio::test]
async fn a_test_that_is_always_like_that_leaves_its_mutants_survived() {
    let clean = "if ($net === 2) { file_put_contents('OUTSIDE/clean', '.', FILE_APPEND); }";
    let number = "file_put_contents('OUTSIDE/all', '.', FILE_APPEND); clearstatcache();
            $run = filesize('OUTSIDE/all');";
    let ways = [
        (
            "always skipped",
            "self::markTestSkipped('later');".to_string(),
        ),
        (
            "always incomplete",
            "self::markTestIncomplete('later');".to_string(),
        ),
        (
            "another number each time",
            format!("{number} foreach (range(1, $run) as $n) {{ self::assertIsInt($n); }}"),
        ),
        (
            "one of two numbers",
            format!(
                "{number} foreach (range(0, intdiv($run, 2) % 2) as $n) {{ self::assertIsInt($n); }}"
            ),
        ),
    ];
    for (why, rest) in ways {
        let body =
            format!("public function testB(): void {{ $net = Price::net(3); {clean} {rest} }}");
        let mut world = World::with(&body, &[]).await.on(&[NET]);
        let results = world.audit().await;
        assert_eq!(world.letters(&results, NET), "S", "{why}: {results:#?}");
        assert_eq!(world.notes, [] as [&str; 0], "{why}");
        if why.starts_with("always") {
            // The first run, and one more for all mutants together.
            let runs = fs::read(world.base().join("clean")).unwrap().len();
            assert_eq!(runs, 2, "{why}");
        }
    }
}

/// Alone it rightly does less, which says nothing about whether it does the same in every run.
#[tokio::test]
async fn a_test_that_needs_its_neighbour_is_not_one_that_changes() {
    let body = "
    private static bool $ready = false;
    public function testA(): void { self::$ready = true; self::assertTrue(true); }
    public function testB(): void {
        if (!self::$ready) { self::markTestSkipped('needs testA'); }
        self::assertIsInt(Price::net(3));
    }";
    let mut world = World::with(body, &[]).await.on(&[NET]);
    let results = world.audit().await;
    assert_eq!(world.letters(&results, NET), "S", "{results:#?}");
    assert_eq!(world.notes, [] as [&str; 0]);
}

/// Without a mutant it makes 5 assertions in every run, and with one 3 and 2 in turn.
#[tokio::test]
async fn another_number_of_assertions_each_time_with_the_mutant_is_not_the_same_difference() {
    let body = "public function testB(): void {
        $count = 5;
        if (Price::net(3) !== 2) {
            file_put_contents('OUTSIDE/with', '.', FILE_APPEND);
            clearstatcache();
            $count = 2 + filesize('OUTSIDE/with') % 2;
        }
        foreach (range(1, $count) as $n) { self::assertIsInt($n); }
    }";
    let mut world = World::with(body, &[]).await.on(&[NET]);
    let results = world.audit().await;
    assert_eq!(world.letters(&results, NET), "P", "{results:#?}");
}

/// The process ends in the last look, so nothing tells whether the test always skips itself.
#[tokio::test]
async fn a_skip_that_could_not_be_looked_at_again_is_no_answer() {
    let body = "public function testB(): void {
        if (Price::net(3) === 2) {
            file_put_contents('OUTSIDE/clean', '.', FILE_APPEND);
            if (filesize('OUTSIDE/clean') > 1) { exit(0); }
        }
        self::markTestSkipped('later');
    }";
    let mut world = World::with(body, &[]).await.on(&[NET]);
    let results = world.audit().await;
    let net = world.outcome(&results, NET, PLUS);
    is_possible(net, Reach::Only, "Tests\\ATest::testB");
}

/// Another program had the lock in the first run, and has it again whenever a mutant is on.
#[tokio::test]
async fn a_test_that_did_less_in_the_first_run_is_found_after_two_mutants() {
    let body = "
    public function testBoth(): void {
        $seen = [Price::total(1, 2), Price::net(3)];
        file_put_contents('OUTSIDE/all', '.', FILE_APPEND);
        if ($seen !== [3, 2] || filesize('OUTSIDE/all') === 1) { self::markTestSkipped('in use'); }
        self::assertSame([3, 2], $seen);
    }";
    let mut world = World::with(body, &[]).await.on(&[TOTAL, NET]);
    let results = world.audit().await;
    for line in [TOTAL, NET] {
        assert_eq!(world.letters(&results, line), "P", "{results:#?}");
    }
    assert_eq!(world.notes, [unsteady_note("testBoth")]);
}

/// Only `testB` reaches the mutants. Each run of it leaves a line.
#[tokio::test]
async fn a_survivor_costs_one_more_run_only_when_its_file_has_more_tests() {
    let test = "public function testB(): void {
        file_put_contents('OUTSIDE/runs', '.', FILE_APPEND);
        self::assertIsInt(Price::net(3));
    }";
    let more = "public function testC(): void { self::assertTrue(true); }";
    for (body, for_each) in [(test.to_string(), 1), (format!("{test}\n{more}"), 2)] {
        let mut world = World::with(&body, &[]).await.on(&[NET]);
        let results = world.audit().await;
        assert_eq!(world.letters(&results, NET), "S", "{results:#?}");
        let runs = fs::read(world.base().join("runs")).unwrap().len();
        // And two without a mutant.
        assert_eq!(runs, 2 + for_each * results.outcomes.len(), "{body}");
    }
}

/// `testC` passes in the first run only, so the whole file says nothing about a mutant.
#[tokio::test]
async fn a_file_that_does_not_pass_again_does_not_cost_a_survivor_its_result() {
    let body = "
    public function testB(): void { self::assertIsInt(Price::net(3)); }
    public function testC(): void {
        file_put_contents('OUTSIDE/runs', '.', FILE_APPEND);
        self::assertSame(1, filesize('OUTSIDE/runs'));
    }";
    let mut world = World::with(body, &[]).await.on(&[NET]);
    let results = world.audit().await;
    assert_eq!(world.letters(&results, NET), "S", "{results:#?}");
}

/// The last look takes longer than its limit, so nobody knows whether the test does the same again.
#[tokio::test]
async fn a_last_look_that_there_was_no_time_for_is_told() {
    let body = "public function testB(): void {
        self::assertIsInt(Price::net(3));
        if (Price::net(3) !== 2) { return; }
        file_put_contents('OUTSIDE/clean', '.', FILE_APPEND);
        if (filesize('OUTSIDE/clean') > 1) { sleep(60); }
    }";
    let mut world = World::with(body, &[]).await.on(&[NET]);
    let results = world.audit().await;
    assert_eq!(world.letters(&results, NET), "S", "{results:#?}");
    assert!(results.partial);
}

/// The number is new in each run, but every mutant is caught, so nothing depends on it.
#[tokio::test]
async fn the_number_of_assertions_does_not_matter_when_all_is_caught() {
    let body = "public function testB(): void {
        self::assertSame(2, Price::net(3));
        file_put_contents('OUTSIDE/clean', '.', FILE_APPEND);
        foreach (range(1, filesize('OUTSIDE/clean')) as $n) { self::assertIsInt($n); }
    }";
    let mut world = World::with(body, &[]).await.on(&[NET]);
    let results = world.audit().await;
    assert_eq!(world.letters(&results, NET), "K", "{results:#?}");
    assert_eq!(world.notes, [] as [&str; 0]);
    // The first run, one for all kills, and the last check of those.
    let clean = fs::read(world.base().join("clean")).unwrap().len();
    assert_eq!(clean, 3);
}

/// `rate` works out its values once, and a wrong one only shows for 3.
const KEPT: &str = "<?php
namespace App;
final class Price
{
    private static ?array $all = null;
    public static function rate(int $a): int { return (self::$all ??= self::rates())[$a]; }
    public static function rates(): array { return [2 => 5, 3 => 7 * 3]; }
}
";
const RATES: u32 = 7;
const WRONG_RATE: &str = "7 / 3";

fn rate_test(name: &str) -> String {
    class(
        name,
        "public function testTwo(): void { self::assertSame(5, Price::rate(2)); }
        public function testThree(): void { self::assertSame(21, Price::rate(3)); }",
    )
}

/// `CTest` reaches the mutants too, and does not pass without `ATest`, which does not reach them.
#[tokio::test]
async fn a_file_that_needs_another_one_does_not_keep_the_others_from_running_whole() {
    let first = "<?php
namespace Tests;
final class Five { public static function get(): int { return 5; } }
final class ATest extends \\PHPUnit\\Framework\\TestCase {
    public function testFive(): void {
        self::assertSame(5, Five::get());
        self::assertSame('App\\Price', \\App\\Price::class);
    }
}
";
    let needs = class(
        "CTest",
        "public function testRates(): void { self::assertIsArray(Price::rates()); }
        public function testFive(): void { self::assertSame(5, Five::get()); }",
    );
    let files = [
        ("src/Price.php", KEPT),
        ("tests/ATest.php", first),
        ("tests/BTest.php", &*rate_test("BTest")),
        ("tests/CTest.php", &*needs),
    ];
    let mut world = World::new(&files).await.on(&[RATES]);
    let results = world.audit().await;
    let outcome = world.outcome(&results, RATES, WRONG_RATE);
    killed_by(outcome, "Tests\\BTest::testThree");
}

/// `BTest` would notice the mutants by itself, but finds the value there already.
#[tokio::test]
async fn a_value_that_a_test_in_another_file_has_worked_out_is_seen() {
    let weak = class(
        "ATest",
        "public function testTwo(): void { self::assertIsInt(Price::rate(2)); }",
    );
    let files = [
        ("src/Price.php", KEPT),
        ("tests/ATest.php", &*weak),
        ("tests/BTest.php", &*rate_test("BTest")),
    ];
    let mut world = World::new(&files).await.on(&[RATES]);
    let results = world.audit().await;
    let outcome = world.outcome(&results, RATES, WRONG_RATE);
    killed_by(outcome, "Tests\\BTest::testThree");
}

/// `testC` does not use the audited code, and fails in the first run of the whole file with a
/// mutant.
#[tokio::test]
async fn a_neighbour_that_fails_once_does_not_notice_a_mutant() {
    let body = "
    private static int $net = 2;
    public function testB(): void { self::$net = Price::net(3); self::assertIsInt(self::$net); }
    public function testC(): void {
        if (self::$net !== 2 && !file_exists('OUTSIDE/once')) { touch('OUTSIDE/once'); self::fail(); }
        self::assertTrue(true);
    }";
    let mut world = World::with(body, &[]).await.on(&[NET]);
    let results = world.audit().await;
    assert!(world.base().join("once").exists());
    assert_eq!(world.letters(&results, NET), "S", "{results:#?}");
}

/// Twice is still chance: with this one the whole file fails in two runs with the same mutant.
#[tokio::test]
async fn a_neighbour_that_fails_twice_does_not_notice_a_mutant() {
    let body = "
    private static int $net = 2;
    public function testB(): void { self::$net = Price::net(3); self::assertIsInt(self::$net); }
    public function testC(): void {
        if (self::$net !== 2 && (int) @filesize('OUTSIDE/fails') < 2) {
            file_put_contents('OUTSIDE/fails', '.', FILE_APPEND);
            self::fail();
        }
        self::assertTrue(true);
    }";
    let mut world = World::with(body, &[]).await.on(&[NET]);
    let results = world.audit().await;
    assert_eq!(fs::read(world.base().join("fails")).unwrap().len(), 2);
    assert_eq!(world.letters(&results, NET), "S", "{results:#?}");
}

/// `ATest` leaves a value behind, so `BTest` does not get to the mutants when it runs after that.
/// Nothing in `BTest` names the audited class, so it had a first run of its own.
#[tokio::test]
async fn a_value_that_another_file_sets_does_not_hide_a_mutant() {
    let kept = KEPT.replace(
        "    public static function rates",
        "    public static function set(array $all): void { self::$all = $all; }\n    public static function rates",
    );
    let shop = "<?php
namespace App;
final class Shop { public static function rate(int $a): int { return Price::rate($a); } }
";
    let sets = class(
        "ATest",
        "public function testSet(): void { Price::set([2 => 5, 3 => 21]); self::assertSame(5, Price::rate(2)); }",
    );
    let through = rate_test("BTest")
        .replace("use App\\Price", "use App\\Shop")
        .replace("Price::", "Shop::");
    let files = [
        ("src/Price.php", &*kept),
        ("src/Shop.php", shop),
        ("tests/ATest.php", &*sets),
        ("tests/BTest.php", &*through),
    ];
    let mut world = World::new(&files).await.on(&[RATES + 1]);
    let results = world.audit().await;
    let outcome = world.outcome(&results, RATES + 1, WRONG_RATE);
    killed_by(outcome, "Tests\\BTest::testThree");
}

/// `BTest`, which only runs after the others: `CLASS` in it is code that no search can follow to the
/// audited class.
fn tried_last(body: &str) -> String {
    let start = "$class = 'App' . chr(92) . 'Pri' . 'ce';";
    format!(
        "<?php
namespace Tests;
final class BTest extends \\PHPUnit\\Framework\\TestCase {{
{}
}}
",
        body.replace("CLASS", start)
    )
}

/// `UNUSED` is one line lower in it.
fn with_static() -> String {
    PRICE.replace(
        "    public static function unused",
        "    public static int $count = 0;\n    public static function unused",
    )
}

/// `testC` starts a program without its environment once a mutant has changed a value. `ATest` ran
/// in an earlier round than the mutant was reached.
#[tokio::test]
async fn a_program_that_loses_the_mutant_is_seen_beside_files_of_an_earlier_round() {
    let first = class(
        "ATest",
        "public function testTotal(): void { self::assertSame(3, Price::total(1, 2)); }",
    );
    let last = tried_last(
        "    private static int $unused = 4;
    public function testB(): void {
        CLASS
        self::$unused = $class::unused(2);
        self::assertIsInt(self::$unused);
    }
    public function testC(): void {
        if (self::$unused !== 4) {
            $code = 'require \"' . dirname(__DIR__) . '/bootstrap.php\"; echo App\\Price::unused(2);';
            shell_exec('env -i ' . escapeshellarg(PHP_BINARY) . ' -r ' . escapeshellarg($code));
        }
        self::assertTrue(true);
    }",
    );
    let files = [
        ("src/Price.php", &*with_static()),
        ("tests/ATest.php", &*first),
        ("tests/BTest.php", &*last),
    ];
    let mut world = World::new(&files).await.on(&[UNUSED + 1]);
    let results = world.audit().await;
    let outcome = world.outcome(&results, UNUSED + 1, "$a / 2");
    not_measured(outcome, "Chaos cannot switch mutants on");
}

/// Each test leaves a line with the mutant that is on, and only whole files have `testOther`.
#[tokio::test]
async fn whole_files_run_when_every_mutant_has_had_its_first_run() {
    let note = "file_put_contents('OUTSIDE/runs', getenv('CHAOS_MUTANT') . ' ' . $this->name() . PHP_EOL, FILE_APPEND);";
    let first = class(
        "ATest",
        &"public function testTotal(): void { NOTE self::assertIsInt(Price::total(1, 2)); }
        public function testNet(): void { NOTE self::assertIsInt(Price::net(3)); }
        public function testOther(): void { NOTE self::assertTrue(true); }"
            .replace("NOTE", note),
    );
    let last = tried_last(
        &"    public function testUnused(): void { NOTE CLASS self::assertIsNumeric($class::unused(2)); }"
            .replace("NOTE", note),
    );
    let files = [
        ("src/Price.php", &*with_static()),
        ("tests/ATest.php", &*first),
        ("tests/BTest.php", &*last),
    ];
    let mut world = World::new(&files).await.on(&[TOTAL, NET, UNUSED + 1]);
    let results = world.audit().await;
    let letters: String = results.outcomes.values().map(letter).collect();
    assert_eq!(letters, "S".repeat(letters.len()), "{results:#?}");
    let text = fs::read_to_string(world.base().join("runs")).unwrap();
    let ran: Vec<(u32, &str)> = text
        .lines()
        .filter_map(|line| line.split_once(' '))
        .filter_map(|(id, name)| Some((id.parse().ok()?, name)))
        .filter(|(id, _)| *id > 0)
        .collect();
    let whole = ran.iter().position(|(_, name)| *name == "testOther");
    let before: BTreeSet<u32> = ran[..whole.unwrap()].iter().map(|(id, _)| *id).collect();
    assert!(before.iter().eq(results.outcomes.keys()), "{text}");
}

/// The runs of the whole file take longer together than there is time.
#[tokio::test]
async fn a_whole_file_that_there_was_no_time_for_leaves_a_survivor() {
    let body = "
    public function testTotal(): void { self::assertIsInt(Price::total(1, 2)); }
    public function testNet(): void { self::assertIsInt(Price::net(3)); }
    public function testOther(): void {
        sleep((int) getenv('CHAOS_MUTANT') > 0 ? 3 : 1);
        self::assertTrue(true);
    }";
    let mut world = World::with(body, &[]).await.on(&[TOTAL, NET]);
    world.settings.time_limit = Duration::from_secs(12);
    let results = world.audit().await;
    let letters: String = results.outcomes.values().map(letter).collect();
    assert!(letters.len() >= 4, "{letters}");
    assert_eq!(letters, "S".repeat(letters.len()), "{results:#?}");
    assert!(results.partial);
}

/// `ATest` reaches the mutants too, and then puts the right value there. `BTest` reaches them only
/// when that has not happened, and it had a first run of its own.
#[tokio::test]
async fn a_file_that_another_one_keeps_from_the_mutant_runs_by_itself() {
    let kept = KEPT.replace(
        "    public static function rates",
        "    public static function set(array $all): int { self::$all = $all; return 1 + 1; }\n    public static function rates",
    );
    let shop = "<?php
namespace App;
final class Shop {
    public static function rate(int $a): int { return Price::rate($a); }
    public static function set(): int { return Price::set([2 => 5, 3 => 21]); }
}
";
    let first = class(
        "ATest",
        "public function testRates(): void { self::assertIsArray(Price::rates()); }
        public function testSet(): void { (new \\ReflectionProperty(Price::class, 'all'))->setValue(null, [2 => 5, 3 => 21]); self::assertTrue(true); }",
    );
    let through = class(
        "BTest",
        "public function testTwo(): void { self::assertSame(5, Shop::rate(2)); }
        public function testThree(): void { self::assertSame(21, Shop::rate(3)); }
        public function testSet(): void { self::assertSame(2, Shop::set()); }",
    )
    .replace("use App\\Price", "use App\\Shop");
    let files = [
        ("src/Price.php", &*kept),
        ("src/Shop.php", shop),
        ("tests/ATest.php", &*first),
        ("tests/BTest.php", &*through),
    ];
    let mut world = World::new(&files).await.on(&[RATES, RATES + 1]);
    let results = world.audit().await;
    let outcome = world.outcome(&results, RATES + 1, WRONG_RATE);
    killed_by(outcome, "Tests\\BTest::testThree");
}

/// `testC` passes in the first run and not in the next one of the whole file.
#[tokio::test]
async fn a_whole_file_that_does_not_pass_is_told() {
    let body = "
    public function testB(): void { self::assertIsInt(Price::net(3)); }
    public function testC(): void {
        file_put_contents('OUTSIDE/runs', '.', FILE_APPEND);
        self::assertSame(1, filesize('OUTSIDE/runs'));
    }";
    let mut world = World::with(body, &[]).await.on(&[NET]);
    let results = world.audit().await;
    assert_eq!(world.letters(&results, NET), "S", "{results:#?}");
    assert!(results.partial && results.has_other_reason, "{results:#?}");
    let told = "Some changes that survived were not tried with whole test files, which do not pass \
                that way without a change: tests/ATest.php.";
    assert!(
        world.notes.iter().any(|note| note == told),
        "{:?}",
        world.notes
    );
}

/// The whole file fails with a mutant every time, and without one from the third run on: after the
/// first run and the last look.
#[tokio::test]
async fn a_whole_file_that_does_not_pass_afterwards_takes_the_kill_back() {
    let body = "
    private static int $net = 2;
    public function testB(): void { self::$net = Price::net(3); self::assertIsInt(self::$net); }
    public function testC(): void {
        self::assertSame(2, self::$net);
        file_put_contents('OUTSIDE/clean', '.', FILE_APPEND);
        self::assertLessThan(3, filesize('OUTSIDE/clean'));
    }";
    let mut world = World::with(body, &[]).await.on(&[NET]);
    let results = world.audit().await;
    assert_eq!(world.letters(&results, NET), "S", "{results:#?}");
    assert!(results.partial && results.has_other_reason, "{results:#?}");
    let told = "not counted as caught, although whole test files failed with";
    let is_told = |note: &String| note.contains(told) && note.contains("after that");
    assert!(world.notes.iter().any(is_told), "{:?}", world.notes);
}

/// `testC` is skipped in the second run without a mutant, and sees every mutant in `net`.
#[tokio::test]
async fn a_test_that_does_not_do_the_same_each_time_does_not_notice_a_mutant() {
    let body = "
    private static int $net = 2;
    public function testB(): void { self::$net = Price::net(3); self::assertIsInt(self::$net); }
    public function testC(): void {
        self::assertSame(2, self::$net);
        file_put_contents('OUTSIDE/clean', '.', FILE_APPEND);
        if (filesize('OUTSIDE/clean') === 2) { self::markTestSkipped('now'); }
    }";
    let mut world = World::with(body, &[]).await.on(&[NET]);
    let results = world.audit().await;
    assert_eq!(world.letters(&results, NET), "S", "{results:#?}");
    assert!(results.partial && results.has_other_reason, "{results:#?}");
    let told = "the test that did so does not do the same in every run without a change.";
    let is_told = |note: &String| note.ends_with(told);
    assert!(world.notes.iter().any(is_told), "{:?}", world.notes);
}

/// `testC` leaves a mark in each run of the whole file with a mutant.
#[tokio::test]
async fn a_survivor_is_done_when_its_whole_file_has_run() {
    let body = "
    public function testB(): void { self::assertIsInt(Price::net(3)); }
    public function testC(): void {
        if ((int) getenv('CHAOS_MUTANT') > 0) { file_put_contents('OUTSIDE/whole', '.', FILE_APPEND); }
        self::assertTrue(true);
    }";
    let mut world = World::with(body, &[]).await.on(&[NET]);
    let results = world.audit().await;
    assert_eq!(world.letters(&results, NET), "S", "{results:#?}");
    let all = results.outcomes.len();
    assert!(all > 1);
    let progress = world.progress.borrow();
    let of_step = progress.iter().filter(|(_, whole)| *whole > 0);
    let of_step: Vec<(usize, u64)> = of_step.copied().collect();
    let expected: Vec<(usize, u64)> = (1..=all).map(|n| (n, n as u64)).collect();
    assert_eq!(of_step, expected, "{progress:?}");
    assert!(progress.iter().all(|(done, whole)| *done as u64 <= *whole));
}

const NO_EMPTY_RUN: &str = "<groups><exclude><group>slow</group></exclude></groups>";

/// All tests in the first file are in a group that the project leaves out, and it accepts no run
/// without a test.
#[tokio::test]
async fn a_ring_without_a_test_does_not_end_the_audit() {
    let config = php::config("failOnEmptyTestSuite=\"true\"", NO_EMPTY_RUN);
    let slow = "#[\\PHPUnit\\Framework\\Attributes\\Group('slow')]
    public function testNet(): void { self::assertSame(2, Price::net(3)); }";
    let shop = "<?php
namespace App;
final class Shop { public static function net(int $a): int { return Price::net($a); } }
";
    let empty = class("ATest", slow);
    let through = class(
        "BTest",
        "public function testNet(): void { self::assertSame(2, Shop::net(3)); }",
    )
    .replace("use App\\Price", "use App\\Shop");
    let through = &*through;
    let direct = class(
        "ATest",
        "public function testTotal(): void { self::assertSame(3, Price::total(1, 2)); }",
    );
    let last = class("BTest", slow)
        .replace("use App\\Price", "use App\\Shop")
        .replace("Price::net", "Shop::net");
    // The first ring has no test, and then the second one.
    for (first, second, line) in [(&*empty, through, NET), (&*direct, &*last, TOTAL)] {
        let files = [
            ("phpunit.xml", &*config),
            ("src/Shop.php", shop),
            ("tests/ATest.php", first),
            ("tests/BTest.php", second),
        ];
        let mut world = World::new(&files).await;
        let results = world.audit().await;
        assert_eq!(world.letters(&results, line), "K", "{results:#?}");
    }

    let files = [("phpunit.xml", &*config), ("tests/ATest.php", &*empty)];
    let mut world = World::new(&files).await;
    let failure = world.try_audit(&CancellationToken::new()).await;
    let failure = failure.unwrap_err().to_string();
    assert!(failure.contains("PHPUnit has run no test"), "{failure}");
}

/// PHPUnit accepts the run, and `testNet` never runs.
#[tokio::test]
async fn a_setting_that_stops_phpunit_is_told() {
    let body = "public function testWeak(): void { self::assertIsInt(Price::net(3)); }
    public function testSkip(): void { self::markTestSkipped('later'); }
    public function testNet(): void { self::assertSame(2, Price::net(3)); }";
    for (setting, told) in [
        ("stopOnSkipped=\"true\"", true),
        // It has nothing to stop at.
        ("stopOnFailure=\"true\"", false),
    ] {
        let config = php::config(setting, "");
        let mut world = World::with(body, &[("phpunit.xml", &config)]).await;
        world.audit().await;
        let note = "PHPUnit stopped at Tests\\ATest::testSkip because of `stopOnSkipped`, so the \
                    tests after it did not run.";
        let is_told = world.notes.iter().any(|n| n == note);
        assert_eq!(is_told, told, "{setting}: {:?}", world.notes);
        // The stop is the reason, and not that the file does not pass.
        assert!(!world.notes.iter().any(|n| n.contains("do not pass")));
    }
}

/// The groups are those of the folder and of the file in the config, and no test names one.
#[tokio::test]
async fn a_file_in_a_group_that_the_project_leaves_out_is_not_run() {
    let config = "<phpunit bootstrap=\"bootstrap.php\"><testsuites><testsuite name=\"all\">\
                  <directory>tests/fast</directory><directory groups=\"slow\">tests/slow</directory>\
                  <file groups=\"other,slow\">tests/OneTest.php</file>\
                  </testsuite></testsuites>\
                  <groups><exclude><group>slow</group></exclude></groups></phpunit>";
    let good = class(
        "ATest",
        "public function testNet(): void { self::assertSame(2, Price::net(3)); }",
    );
    let bad = "public function testNet(): void { self::assertSame(9, Price::net(3)); }";
    let files = [
        ("phpunit.xml", config),
        ("tests/fast/ATest.php", &*good),
        ("tests/slow/BTest.php", &*class("BTest", bad)),
        ("tests/OneTest.php", &*class("OneTest", bad)),
    ];
    let mut world = World::new(&files).await.on(&[NET]);
    let results = world.audit().await;
    assert_eq!(world.letters(&results, NET), "K", "{results:#?}");
    assert_eq!(results.files_used, 1);
}

/// `BTest` reaches other code of the audited file, and leaves a line for each run.
#[tokio::test]
async fn other_test_files_run_with_a_survivor_only_when_the_audited_file_has_statics() {
    let weak = class(
        "ATest",
        "public function testNet(): void { self::assertIsInt(Price::net(3)); }
        public function testOther(): void { self::assertTrue(true); }",
    );
    let other = class(
        "BTest",
        "public function testTotal(): void {
            file_put_contents('OUTSIDE/runs', '.', FILE_APPEND);
            self::assertSame(3, Price::total(1, 2));
        }",
    );
    let statics = with_static();
    for (source, for_each) in [(PRICE, 0), (&*statics, 1)] {
        let files = [
            ("src/Price.php", source),
            ("tests/ATest.php", &*weak),
            ("tests/BTest.php", &*other),
        ];
        let mut world = World::new(&files).await.on(&[NET]);
        let results = world.audit().await;
        assert_eq!(world.letters(&results, NET), "S", "{results:#?}");
        let runs = fs::read(world.base().join("runs")).unwrap().len();
        // And two without a mutant.
        assert_eq!(runs, 2 + for_each * results.outcomes.len(), "{source}");
    }
}

// Who is at fault.

/// It fails on the original file too. What it runs is a possible weak spot when no other test notices
/// it, and so is what no other test gets to.
#[tokio::test]
async fn a_test_that_fails_anyway_is_left_out() {
    let body = "
    public function testTotal(): void { self::assertSame(3, Price::total(1, 2)); Price::net(3); }
    public function testBad(): void { Price::total(1, 2); Price::net(3); self::assertTrue(false); }";
    let mut world = World::with(body, &[]).await;
    let results = world.audit().await;
    let bad = "Tests\\ATest::testBad";
    assert_eq!(world.letters(&results, TOTAL), "K");
    is_possible(world.outcome(&results, NET, PLUS), Reach::Also, bad);
    assert_eq!(world.letters(&results, NET), "P");
    assert_eq!(world.letters(&results, UNUSED), "P");
    let unused = world.mutants.iter().find(|m| m.line == UNUSED).unwrap();
    is_possible(&results.outcomes[&unused.id], Reach::Maybe, bad);
    assert_eq!(results.failing_tests, [bad]);
    assert!(results.unreliable_tests.is_empty());
    assert!(!results.partial, "{:?}", world.notes);
}

#[tokio::test]
async fn the_audit_stops_when_every_test_fails_anyway() {
    let body = "public function testNet(): void { self::assertSame(7, Price::net(3)); }";
    let mut world = World::with(body, &[]).await;
    let failure = world
        .try_audit(&CancellationToken::new())
        .await
        .unwrap_err();
    let text = failure.to_string();
    assert!(matches!(failure, Failure::TestsFail { .. }), "{failure:?}");
    assert!(
        text.contains("Tests\\ATest::testNet (Failed asserting"),
        "{text}"
    );
}

#[tokio::test]
async fn a_test_that_reads_the_source_is_the_fault_of_chaos() {
    let body = "public function testText(): void {
        Price::net(3);
        self::assertStringContainsString('return $a - 1;', file_get_contents(__DIR__ . '/../src/Price.php'));
    }";
    let mut world = World::with(body, &[]).await;
    let failure = world
        .try_audit(&CancellationToken::new())
        .await
        .unwrap_err();
    assert!(
        matches!(failure, Failure::BrokenBySwitches { .. }),
        "{failure:?}"
    );
}

#[tokio::test]
async fn a_project_that_does_not_load_says_why() {
    let files = [(
        "bootstrap.php",
        "<?php\nthrow new LogicException('no database');\n",
    )];
    let mut world = World::with(USUAL, &files).await;
    let failure = world
        .try_audit(&CancellationToken::new())
        .await
        .unwrap_err();
    assert!(matches!(failure, Failure::Runner { .. }), "{failure:?}");
    assert!(failure.to_string().contains("no database"), "{failure}");
}

#[tokio::test]
async fn a_test_that_failed_once_is_not_used() {
    // It fails in the first run only.
    let body = "
    public function testNet(): void {
        $file = 'OUTSIDE/count';
        $count = (int) @file_get_contents($file);
        file_put_contents($file, (string) ($count + 1));
        self::assertNotSame(0, $count);
        self::assertSame(2, Price::net(3));
    }
    public function testTotal(): void { self::assertSame(3, Price::total(1, 2)); }";
    let mut world = World::with(body, &[]).await.on(&[TOTAL, NET]);
    let results = world.audit().await;
    assert_eq!(results.unreliable_tests, ["Tests\\ATest::testNet"]);
    assert_eq!(letter(world.outcome(&results, TOTAL, MINUS)), 'K');
    assert_eq!(letter(world.outcome(&results, NET, PLUS)), 'P');
}

#[tokio::test]
async fn a_kill_that_something_outside_of_the_project_explains_is_taken_back() {
    // The mutant leaves something there, by which the test fails from then on.
    let body = "
    public function testNet(): void {
        self::assertFileDoesNotExist('OUTSIDE/broken');
        if (Price::net(3) !== 2) { touch('OUTSIDE/broken'); }
        self::assertSame(2, Price::net(3));
    }";
    let mut world = World::with(body, &[]).await.on(&[NET]);
    let results = world.audit().await;
    let letters = world.letters(&results, NET);
    assert!(
        !letters.contains('K') && !letters.contains('S'),
        "{results:?}"
    );
}

/// As Composer leaves a path repository: `vendor` has a link to the folder of the package.
#[tokio::test]
async fn the_class_of_a_linked_package_is_the_one_that_is_tested() {
    let bootstrap = php::BOOTSTRAP.replace("'src/'", "'vendor/acme/price/src/'");
    let files = [
        ("bootstrap.php", &*bootstrap),
        ("packages/price/src/Price.php", PRICE),
        // Nothing loads this one.
        ("src/Price.php", "<?php\n"),
    ];
    let mut world = World::with(USUAL, &files).await;
    fs::create_dir_all(world.repo.join("vendor/acme")).unwrap();
    let link = world.repo.join("vendor/acme/price");
    std::os::unix::fs::symlink("../../packages/price", &link).unwrap();
    world.file = "packages/price/src/Price.php";
    let results = world.audit().await;
    assert!(!results.no_test_loads_file);
    assert_eq!(letter(world.outcome(&results, TOTAL, MINUS)), 'K');
    assert_eq!(letter(world.outcome(&results, NET, PLUS)), 'S');
    assert_eq!(world.letters(&results, UNUSED), "N");
}

#[tokio::test]
async fn a_file_that_no_test_loads_is_told() {
    let body = "public function testNothing(): void { self::assertTrue(true); }";
    let mut world = World::with(body, &[]).await;
    let results = world.audit().await;
    assert!(results.no_test_loads_file);
    assert!(results.outcomes.values().all(|o| *o == Outcome::NotReached));
}

// Files, workers and time.

#[tokio::test]
async fn a_file_that_nothing_leads_to_is_tried_last() {
    let hidden = "<?php
namespace Tests;
final class BTest extends \\PHPUnit\\Framework\\TestCase {
    public function testUnused(): void {
        $class = 'App' . chr(92) . 'Pri' . 'ce';
        self::assertSame(4, $class::unused(2));
    }
}";
    let mut world = World::with(USUAL, &[("tests/BTest.php", hidden)]).await;
    let results = world.audit().await;
    killed_by(
        world.outcome(&results, UNUSED, "$a / 2"),
        "Tests\\BTest::testUnused",
    );
    assert_eq!(results.files_used, 1);
    assert_eq!(results.other_files_not_tried, 0);
    // Only one can exist at a time.
    drop((world, results));

    // One that does not work is no error, and is told.
    let broken = hidden.replace("assertSame(4", "assertSame(5");
    let mut world = World::with(USUAL, &[("tests/BTest.php", &broken)]).await;
    let results = world.audit().await;
    assert_eq!(world.letters(&results, UNUSED), "P");
    assert_eq!(results.other_files_not_tried, 1);
}

/// `NET` has survived by then, and that file runs because of `UNUSED`.
#[tokio::test]
async fn a_file_that_is_tried_last_can_also_notice_what_has_survived() {
    let hidden = "<?php
namespace Tests;
final class BTest extends \\PHPUnit\\Framework\\TestCase {
    public function testBoth(): void {
        $class = 'App' . chr(92) . 'Pri' . 'ce';
        self::assertSame(6, $class::unused(2) + $class::net(3));
        self::assertIsInt($class::total(1, 1));
    }
}";
    let mut world = World::with(USUAL, &[("tests/BTest.php", hidden)]).await;
    let results = world.audit().await;
    killed_by(world.outcome(&results, NET, PLUS), "Tests\\BTest::testBoth");
    let total = world.outcome(&results, TOTAL, MINUS);
    killed_by(total, "Tests\\ATest::testTotal");
}

/// The user can allow more workers, and there is still one, with the same outcomes.
#[tokio::test]
async fn changes_are_tested_one_at_a_time_however_many_workers_are_allowed() {
    let mut world = World::with(USUAL, &[]).await;
    let one = world.audit().await;
    world.settings.workers = Some(4);
    let four = world.audit().await;
    assert_eq!(one.fewer_workers_reason, None);
    assert_eq!((four.workers, four.one_worker_reason), (1, None));
    assert_eq!(four.fewer_workers_reason, Some(ONE_AT_A_TIME));
    assert_eq!(one.outcomes, four.outcomes);
    assert!(four.outcomes.values().any(|outcome| letter(outcome) == 'K'));
}

/// Asks a server on a fixed port for what a function of `Price` gives. As test helpers often do, it
/// starts the server when nobody has, and else uses the one that is there.
const ASK: &str = "<?php
namespace Tests;
trait Ask {
    private static function ask(string $name): string {
        $is_up = fn () => (bool) @fsockopen('127.0.0.1', PORT);
        $server = null;
        if (!$is_up()) {
            $command = [PHP_BINARY, '-S', '127.0.0.1:PORT', dirname(__DIR__) . '/server.php'];
            $quiet = ['file', '/dev/null', 'w'];
            $server = proc_open($command, [1 => $quiet, 2 => $quiet], $pipes);
            while (!$is_up()) { usleep(10000); }
        }
        $answer = file_get_contents('http://127.0.0.1:PORT/?name=' . $name);
        usleep(500000);
        if ($server) {
            proc_terminate($server);
            proc_close($server);
        }
        return $answer;
    }
}
";

const SERVER: &str = "<?php
require __DIR__ . '/bootstrap.php';
echo App\\Price::{$_GET['name']}(5, 3);
";

/// With another change beside it, a test could get its answer from the server of that one, and then
/// its own change survived.
#[tokio::test]
async fn a_server_of_another_change_never_hides_a_survivor() {
    let ask = ASK.replace("PORT", &common::free_port().to_string());
    let asks = |class_name: &str, name: &str, sum: &str| {
        let body = format!(
            "    use Ask;
    public function testAsks(): void {{
        Price::{name}(1, 1);
        self::assertSame('{sum}', self::ask('{name}'));
    }}"
        );
        let start = "require_once __DIR__ . '/Ask.php';\nfinal class";
        class(class_name, &body).replace("final class", start)
    };
    let files = [
        ("server.php", SERVER),
        ("tests/Ask.php", &*ask),
        ("tests/ATest.php", &*asks("ATest", "total", "8")),
        ("tests/BTest.php", &*asks("BTest", "net", "4")),
    ];
    let mut world = World::new(&files).await.on(&[TOTAL, NET]);
    // One in each function.
    world.replacements = vec!["$a - $b", PLUS];
    world.settings.workers = Some(4);
    let mut seen = Vec::new();
    for _ in 0..10 {
        let results = world.audit().await;
        assert_eq!(results.outcomes.len(), 2);
        seen.push([TOTAL, NET].map(|line| world.letters(&results, line)));
    }
    assert!(
        seen.iter().flatten().all(|letters| letters == "K"),
        "{seen:?}"
    );
}

#[tokio::test]
async fn the_time_limit_gives_what_is_known_by_then() {
    let body = "
    public function testNet(): void { usleep(900_000); self::assertSame(2, Price::net(3)); }";
    let mut world = World::with(body, &[]).await;
    world.settings.time_limit = Duration::from_secs(6);
    let results = world.audit().await;
    assert!(results.partial);
    let letters: String = results.outcomes.values().map(letter).collect();
    assert!(letters.contains('-'), "{letters}");

    world.settings.time_limit = Duration::from_secs(1);
    let failure = world.try_audit(&CancellationToken::new()).await;
    let slow = Failure::TooSlowFor { runner: "PHPUnit" };
    assert_eq!(failure.unwrap_err(), slow);
}

#[tokio::test]
async fn an_audit_can_be_cancelled() {
    let body = "public function testNet(): void { sleep(30); self::assertSame(2, Price::net(3)); }";
    let mut world = World::with(body, &[]).await;
    let stop = CancellationToken::new();
    let later = stop.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(2)).await;
        later.cancel();
    });
    let began = Instant::now();
    assert_eq!(world.try_audit(&stop).await, Err(Failure::Cancelled));
    assert!(began.elapsed() < Duration::from_secs(12));
}

// A test that notices a change runs once more alone.

/// Leaves the number of the mutant for each process of PHPUnit, and whether there is compiled code of
/// this file.
const COUNTS: &str = r#"
$folder = ini_get('opcache.enable_cli') === '1' ? (string) ini_get('opcache.file_cache') : '';
$has = $folder !== '' && glob($folder . '/*' . __FILE__ . '.bin') !== [];
file_put_contents('OUTSIDE/runs', getenv('CHAOS_MUTANT') . ($has ? ' with' : ' without') . "\n", FILE_APPEND);
"#;

impl World {
    async fn counted(files: &[(&str, &str)]) -> World {
        let bootstrap = format!("{}{COUNTS}", php::BOOTSTRAP);
        World::new(&[&[("bootstrap.php", &*bootstrap)], files].concat()).await
    }

    /// For each run that was counted the mutant, 0 for none, and whether it had compiled code.
    fn runs(&self) -> Vec<(u32, bool)> {
        let text = fs::read_to_string(self.base().join("runs")).unwrap();
        let lines = text.lines().map(|line| line.split_once(' ').unwrap());
        lines
            .map(|(mutant, how)| (mutant.parse().unwrap(), how == "with"))
            .collect()
    }

    /// How many runs each mutant had, in the order in which they were tested.
    fn runs_of_each(&self, results: &Results) -> Vec<usize> {
        let runs = self.runs();
        let of = |id: &u32| runs.iter().filter(|(mutant, _)| mutant == id).count();
        results.outcomes.keys().map(of).collect()
    }
}

const IS_TWO: &str = "public function testB(): void { self::assertSame(2, Price::net(3)); }";
/// It reaches the mutants too, so there is something to leave out.
const LATER: &str = "public function testC(): void { self::assertIsInt(Price::net(3)); }";

/// Each has something that a run alone would not have, or that it would have to show.
#[tokio::test]
async fn a_test_that_was_not_alone_runs_alone() {
    let before = "public function testA(): void { self::assertIsInt(Price::net(3)); }";
    let depends = "public function testA(): int { self::assertIsInt(Price::net(3)); return 1; }
        #[Depends('testA')]
        public function testB(int $one): void { self::assertSame(2, Price::net(3)); }";
    let fixture = "public static function setUpBeforeClass(): void { if (Price::net(3) !== 2) { throw new \\Exception('no'); } }
        public function testB(): void { self::assertIsInt(Price::net(3)); }";
    let other = class("BTest", LATER);
    let cases = [
        (format!("{before}\n{IS_TWO}\n{LATER}"), None),
        (format!("{depends}\n{LATER}"), None),
        (fixture.to_string(), Some(&*other)),
        (IS_TWO.to_string(), Some(&*other)),
    ];
    for (body, other) in cases {
        let test = class("ATest", &body);
        let mut files = vec![("tests/ATest.php", &*test)];
        files.extend(other.map(|other| ("tests/BTest.php", other)));
        let mut world = World::counted(&files).await;
        world.lines = vec![NET];
        let results = world.audit().await;
        assert_eq!(world.letters(&results, NET), "K", "{results:#?}");
        let runs = world.runs_of_each(&results);
        assert!(
            runs.len() > 2 && runs.iter().all(|runs| *runs >= 2),
            "{body}: {runs:?}"
        );
    }
}

/// `testB` never notices anything by itself: loading the other file makes it fail.
#[tokio::test]
async fn a_test_that_fails_by_another_file_is_not_named() {
    let first = class(
        "ATest",
        "public function testB(): void { Price::net(3); self::assertArrayNotHasKey('broken', $GLOBALS); }",
    );
    let other = class("BTest", IS_TWO).replace(
        "final class",
        "if (Price::net(3) !== 2) { $GLOBALS['broken'] = true; }\nfinal class",
    );
    let files = [("tests/ATest.php", &*first), ("tests/BTest.php", &*other)];
    let mut world = World::new(&files).await.on(&[NET]);
    let results = world.audit().await;
    assert!(results.outcomes.len() > 2);
    for outcome in results.outcomes.values() {
        killed_by(outcome, "Tests\\BTest::testB");
    }
}

/// It fails with a change and passes when it runs again. That it did fail again with one of them
/// proves nothing either, and that one is looked at once more.
#[tokio::test]
async fn a_test_that_fails_now_and_then_is_asked_again_each_time() {
    for failing in ["[1, 4]", "[1, 2, 3]"] {
        let body = "
    public function testB(): void {
        $net = Price::net(3);
        if ($net !== 2) {
            file_put_contents('OUTSIDE/count', '.', FILE_APPEND);
            clearstatcache();
            self::assertNotContains(filesize('OUTSIDE/count'), FAILING);
        }
        self::assertTrue(true);
    }
    public function testC(): void { self::assertIsInt(Price::net(3)); }";
        let body = body.replace("FAILING", failing);
        let mut world = World::with(&body, &[]).await.on(&[NET]);
        let results = world.audit().await;
        assert!(results.outcomes.len() > 2);
        let killed = results.outcomes.values().filter(|o| letter(o) == 'K');
        assert_eq!(killed.count(), 0, "{failing}: {results:#?}");
    }
}

// The copy of the project between two runs.

/// Every run finds the copy as it was, with the changed file in it.
#[tokio::test]
async fn what_a_test_does_to_the_copy_is_gone_in_the_next_run() {
    let source = "dirname(__DIR__) . '/src/Price.php'";
    let does = [
        format!("unlink({source});"),
        format!("file_put_contents({source}, '<?php exit(9);');"),
        format!("chmod({source}, 0);"),
        format!("rename(dirname({source}), dirname(__DIR__) . '/gone');"),
        format!("unlink({source}); mkdir({source});"),
    ];
    for does in does {
        let body = format!(
            "
    public function testB(): void {{
        self::assertFileDoesNotExist(__DIR__ . '/left');
        self::assertSame(2, Price::net(3));
    }}
    public static function tearDownAfterClass(): void {{ touch(__DIR__ . '/left'); {does} }}"
        );
        let mut world = World::with(&body, &[]).await.on(&[NET, UNUSED]);
        let results = world.audit().await;
        let letters = [NET, UNUSED].map(|line| world.letters(&results, line));
        assert_eq!(letters, ["K", "N"], "{does}: {results:#?}");
        assert_eq!(world.notes, [] as [&str; 0], "{does}");
    }
}

// Compiled code that later runs load.

/// So many changes that it is worth a trial.
const ROWS: usize = 16;

/// A class with a method for each row, which `testRow` tests, and `more_code` for `body`.
async fn many(body: &str, more_code: &str, files: &[(&str, &str)]) -> World {
    let rows = (0..ROWS).map(|n| {
        format!(
            "    public static function row{n}(int $a): int {{ return $a - {}; }}\n",
            n + 2
        )
    });
    let price = format!(
        "<?php\nnamespace App;\nfinal class Price\n{{\n{more_code}\n{}}}\n",
        rows.collect::<String>()
    );
    let test = class(
        "ATest",
        &format!(
            "{body}
    public function testRow(): void {{
        for ($n = 0; $n < {ROWS}; $n++) {{ self::assertSame(-1 - $n, Price::{{'row' . $n}}(1)); }}
    }}"
        ),
    );
    let usual = [("src/Price.php", &*price), ("tests/ATest.php", &*test)];
    let mut world = World::counted(&[&usual[..], files].concat()).await;
    let first = 5;
    world.lines = (first..=first + ROWS as u32).collect();
    world
}

fn has_opcache() -> bool {
    let mut php = std::process::Command::new("php");
    php.args(["-r", "exit((int) !extension_loaded('Zend OPcache'));"]);
    let has = php.status().unwrap().success();
    if !has {
        eprintln!("NOT TESTED: this PHP has no opcache");
    }
    has
}

#[tokio::test]
async fn compiled_code_is_used_when_it_changes_nothing() {
    let mut world = many("", "", &[]).await;
    let results = world.audit().await;
    assert!(
        results.outcomes.values().all(|o| letter(o) == 'K'),
        "{results:#?}"
    );
    assert_eq!(world.notes, [] as [&str; 0]);
    let runs = world.runs();
    // The first run tells what is right.
    assert_eq!(runs[0], (0, false));
    let has = has_opcache();
    assert!(runs[1..].iter().all(|(_, with)| *with == has), "{runs:?}");
    // The same report the next time.
    let again = world.audit().await;
    assert_eq!(again.outcomes, results.outcomes);
}

#[tokio::test]
async fn compiled_code_is_not_used_when_a_test_does_something_else_with_it() {
    let body = "public function testSees(): void {
        if (ini_get('opcache.enable_cli') === '1') { self::markTestSkipped('no'); }
        self::assertTrue(true);
    }";
    let mut world = many(body, "", &[]).await;
    let results = world.audit().await;
    assert!(
        results.outcomes.values().all(|o| letter(o) == 'K'),
        "{results:#?}"
    );
    assert_eq!(world.notes, [] as [&str; 0]);
    let with = world.runs().iter().filter(|(_, with)| *with).count();
    assert_eq!(with, usize::from(has_opcache()));
}

/// The change puts another file with the same date and size in the place of one that is compiled
/// already. With the code from before, no test would notice that.
#[tokio::test]
async fn a_change_that_exchanges_a_compiled_file_is_noticed() {
    let code = "    public static function keep(): bool { return true || rename(__DIR__ . '/../tests/new.php', __DIR__ . '/../tests/old.php'); }";
    let body = "public function testKeeps(): void {
        Price::keep();
        self::assertSame('old', require __DIR__ . '/old.php');
    }";
    let files = [
        ("tests/old.php", "<?php return 'old';"),
        ("tests/new.php", "<?php return 'new';"),
    ];
    let mut world = many(body, code, &files).await;
    let results = world.audit().await;
    let on_line = |line: u32| {
        let all = world.mutants.iter().filter(move |m| m.line == line);
        all.map(|m| (&*m.replacement, letter(&results.outcomes[&m.id])))
            .collect::<Vec<_>>()
    };
    let keep = on_line(5);
    assert!(keep.iter().any(|(_, letter)| *letter == 'K'), "{keep:?}");
    let runs = world.runs();
    if has_opcache() {
        assert!(runs[1].1, "{runs:?}");
        assert!(!runs.last().unwrap().1, "{runs:?}");
    }
}

/// Two folders with a file of the same name and date, and tests that load the one in `conf/now`.
/// `does` is done before that, and `undoes` after it.
async fn two_folders(does: &str, undoes: &str) -> World {
    let code = "    public static function swaps(): bool { return false; }";
    let body = format!(
        "public function testLoads(): void {{
        $conf = dirname(__DIR__) . '/conf';
        {does}
        $got = [require $conf . '/now/cfg.php', require $conf . '/next/cfg.php'];
        {undoes}
        self::assertSame('old', $got[0]);
    }}"
    );
    let files = [
        ("conf/now/cfg.php", "<?php return 'old';"),
        ("conf/next/cfg.php", "<?php return 'new';"),
    ];
    let world = many(&body, code, &files).await;
    let hour_ago = SystemTime::now() - Duration::from_secs(3600);
    for (name, _) in files {
        let path = world.repo.join(name);
        let file = fs::File::options().write(true).open(path).unwrap();
        file.set_modified(hour_ago).unwrap();
    }
    world
}

/// Afterwards every file is what it was. With the code from before, no test would notice the change.
#[tokio::test]
async fn a_change_that_swaps_two_folders_and_swaps_them_back_is_noticed() {
    let swap = |from: &str, to: &str| {
        format!(
            "if (Price::swaps()) {{
            rename(\"$conf/{from}\", \"$conf/tmp\");
            rename(\"$conf/{to}\", \"$conf/{from}\");
            rename(\"$conf/tmp\", \"$conf/{to}\");
        }}"
        )
    };
    let mut world = two_folders(&swap("now", "next"), &swap("now", "next")).await;
    let results = world.audit().await;
    assert!(
        results.outcomes.values().all(|o| letter(o) == 'K'),
        "{results:#?}"
    );
    if has_opcache() {
        let swaps = world.mutants.iter().find(|m| m.line == 5).unwrap().id;
        let runs = world.runs();
        // Its first run says nothing, and the changes after it go on with the compiled code.
        let at = runs.iter().position(|run| *run == (swaps, true)).unwrap();
        assert_eq!(runs[at + 1], (swaps, false), "{runs:?}");
        assert!(runs.last().unwrap().1, "{runs:?}");
    }
}

/// Nothing is moved, so nothing is done again, although the folder is another one after each run.
#[tokio::test]
async fn tests_that_write_in_a_source_folder_keep_the_compiled_code() {
    let writes = "file_put_contents($conf . '/now/made.txt', 'x');
        file_put_contents(dirname(__DIR__) . '/src/made.php', '<?php return ' . getmypid() . ';');
        self::assertSame(getmypid(), require dirname(__DIR__) . '/src/made.php');";
    let mut world = two_folders(writes, "").await;
    let results = world.audit().await;
    let row = |m: &&Mutant| m.line > 5;
    let rows: Vec<char> = (world.mutants.iter().filter(row))
        .filter_map(|m| results.outcomes.get(&m.id).map(letter))
        .collect();
    assert!(rows.iter().all(|letter| *letter == 'K'), "{results:#?}");
    let runs = world.runs();
    let has = has_opcache();
    assert!(runs[1..].iter().all(|(_, with)| *with == has), "{runs:?}");
}

/// This looks the same as moving `conf/now`, so the trial ends it, after one run.
#[tokio::test]
async fn tests_that_write_in_a_folder_and_in_the_one_above_do_without() {
    let writes = "file_put_contents($conf . '/now/made.txt', 'x');
        file_put_contents($conf . '/made.txt', 'x');";
    let mut world = two_folders(writes, "").await;
    let results = world.audit().await;
    let row = |m: &&Mutant| m.line > 5;
    let rows: Vec<char> = (world.mutants.iter().filter(row))
        .filter_map(|m| results.outcomes.get(&m.id).map(letter))
        .collect();
    assert!(rows.iter().all(|letter| *letter == 'K'), "{results:#?}");
    let with = world.runs().iter().filter(|(_, with)| *with).count();
    assert_eq!(with, usize::from(has_opcache()));
}

/// `try_audit` looks for what stays behind.
#[tokio::test]
async fn nothing_of_the_compiled_code_stays_after_a_stop() {
    let mut world = many("", "", &[]).await;
    let stop = CancellationToken::new();
    let (later, runs) = (stop.clone(), world.base().join("runs"));
    tokio::spawn(async move {
        while fs::read_to_string(&runs).map_or(0, |text| text.lines().count()) < 6 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        later.cancel();
    });
    assert_eq!(world.try_audit(&stop).await, Err(Failure::Cancelled));
    assert_eq!(world.runs().last().unwrap().1, has_opcache());
}

/// Fails in every second run, whatever is on, and reaches `net` and `unused`.
const EVERY_SECOND: &str = "
    public function testNow(): void {
        Price::net(3);
        Price::unused(4);
        $toggle = 'OUTSIDE/toggle';
        if (file_exists($toggle)) { unlink($toggle); self::fail('now and then'); }
        touch($toggle);
        self::assertTrue(true);
    }";

/// Not one of the changes that it reaches is only a number in the report.
#[tokio::test]
async fn a_test_that_fails_now_and_then_hides_no_weak_spot_and_catches_nothing() {
    let sometimes = class("NowTest", EVERY_SECOND);
    let body = "
    public function testTotal(): void { self::assertIsInt(Price::total(1, 2)); }
    public function testNet(): void { self::assertIsInt(Price::net(3)); }";
    // An odd and an even number of changes, so that the runs come out at another moment.
    for lines in [
        &[TOTAL, NET, UNUSED][..],
        &[NET],
        &[UNUSED],
        &[TOTAL, UNUSED],
    ] {
        let more = [("tests/NowTest.php", &*sometimes)];
        let mut world = World::with(body, &more).await.on(lines);
        let results = world.audit().await;
        let of = |line| -> Vec<&Outcome> {
            let on = world.mutants.iter().filter(|m| m.line == line);
            on.filter_map(|m| results.outcomes.get(&m.id)).collect()
        };
        for outcome in of(NET) {
            is_possible(outcome, Reach::Also, "Tests\\NowTest::testNow");
        }
        for outcome in of(UNUSED) {
            is_possible(outcome, Reach::Only, "Tests\\NowTest::testNow");
        }
        for outcome in of(TOTAL) {
            assert_eq!(letter(outcome), 'S', "{lines:?} {outcome:?}");
        }
    }
}

/// Fails in one run only. When that is one with a change that no test checks, the change is still no
/// more than a possible weak spot, and what the same test does check stays caught.
#[tokio::test]
async fn a_test_that_fails_very_rarely_hides_no_weak_spot() {
    let mut doubted = 0;
    for run in 2..9 {
        let body = format!(
            "
    public function testRare(): void {{
        Price::net(3);
        Price::unused(4);
        self::assertSame(3, Price::total(1, 2));
        file_put_contents('OUTSIDE/runs', '.', FILE_APPEND);
        clearstatcache();
        self::assertNotSame({run}, filesize('OUTSIDE/runs'), 'by chance');
    }}"
        );
        let mut world = World::with(&body, &[]).await;
        let results = world.audit().await;
        let of = |line| -> String {
            let on = world.mutants.iter().filter(|m| m.line == line);
            on.filter_map(|m| results.outcomes.get(&m.id).map(letter))
                .collect()
        };
        let weak = of(NET) + &of(UNUSED);
        assert!(!weak.contains('K'), "{run}: {weak}");
        if results.unreliable_tests.is_empty() {
            assert!(of(TOTAL).chars().all(|c| c == 'K'), "{run}: {}", of(TOTAL));
        }
        doubted += usize::from(weak.contains('P'));
    }
    assert!(doubted > 0, "no run with a change was the one that failed");
}

/// Twice in a row on the copy and never on the original, which is no more than chance.
#[tokio::test]
async fn a_test_that_fails_twice_by_chance_does_not_stop_the_audit() {
    let body = "
    public function testTotal(): void { self::assertSame(3, Price::total(1, 2)); }
    public function testFlaky(): void {
        file_put_contents('OUTSIDE/runs', '.', FILE_APPEND);
        clearstatcache();
        self::assertGreaterThan(2, filesize('OUTSIDE/runs'));
    }";
    let mut world = World::with(body, &[]).await.on(&[TOTAL]);
    let results = world.audit().await;
    let failing = &results.failing_tests;
    assert!(
        failing.len() == 1 && failing[0].ends_with("testFlaky"),
        "{failing:?}"
    );
    for outcome in results.outcomes.values() {
        killed_by(outcome, "Tests\\ATest::testTotal");
    }
}

/// What a good test notices is caught, also when one that fails now and then came first.
#[tokio::test]
async fn a_good_test_catches_what_an_unsteady_one_also_failed_with() {
    let sometimes = class("ANowTest", EVERY_SECOND);
    let good = class(
        "BTest",
        "public function testNet(): void { self::assertSame(2, Price::net(3)); }",
    );
    let files = [
        ("tests/ANowTest.php", &*sometimes),
        ("tests/BTest.php", &*good),
    ];
    let mut world = World::new(&files).await.on(&[NET]);
    let results = world.audit().await;
    for outcome in results.outcomes.values() {
        killed_by(outcome, "Tests\\BTest::testNet");
    }
}

/// What is in such a file nobody knows, so what no other test gets to can be a weak spot.
#[tokio::test]
async fn a_test_file_that_ends_the_process_is_left_out_with_the_reason() {
    let fine = class("BrokenTest", "public function testIt(): void {}");
    let in_a_test = class(
        "BrokenTest",
        "public function testIt(): void { Price::unused(1); exit(3); }",
    );
    // PHPUnit 13 tells this itself, and without the exit code.
    let ends = match php::major() {
        12 => "3",
        _ => "Premature end of PHP process",
    };
    for (broken, why) in [
        (fine.replace("testIt()", "testIt("), "syntax error"),
        (format!("{fine}\nexit(3);\n"), ends),
        (
            fine.replace("extends TestCase", "extends Nothing"),
            "Nothing\" not found",
        ),
        (in_a_test, "testIt"),
    ] {
        let more = [("tests/BrokenTest.php", &*broken)];
        let mut world = World::with(USUAL, &more).await;
        let results = world.audit().await;
        assert_eq!(results.failing_tests, ["tests/BrokenTest.php"], "{why}");
        let said = results.notes_of_file.join("\n");
        assert!(said.contains("tests/BrokenTest.php ("), "{said}");
        assert!(said.contains(why), "{said}");
        let reach = if why == "testIt" {
            Reach::Only
        } else {
            Reach::Maybe
        };
        for mutant in &world.mutants {
            let outcome = &results.outcomes[&mutant.id];
            match mutant.line {
                TOTAL => assert_eq!(letter(outcome), 'K', "{why} {outcome:?}"),
                NET => assert_eq!(letter(outcome), 'S', "{why} {outcome:?}"),
                _ => is_possible(outcome, reach, "tests/BrokenTest.php"),
            }
        }
    }
}

#[tokio::test]
async fn without_a_test_file_that_runs_the_error_names_one() {
    let broken = class("ATest", "public function testIt(: void {}");
    let files = [
        ("tests/ATest.php", &*broken),
        ("tests/PriceTest.php", "<?php\nnope();\n"),
    ];
    let mut world = World::new(&files).await;
    let failure = world.try_audit(&CancellationToken::new()).await;
    let failure = failure.unwrap_err().to_string();
    assert!(
        failure.contains("tests/ATest.php: syntax error"),
        "{failure}"
    );
}

/// The other tests of its class work, so they judge, and the one to repair is named.
#[tokio::test]
async fn a_data_provider_that_fails_takes_only_its_own_test_along() {
    let body = "
    public static function data(): array { throw new \\RuntimeException('no data'); }
    #[DataProvider('data')]
    public function testWith(int $a): void { self::assertSame(2, Price::net($a)); }
    public function testOther(): void { self::assertSame(3, Price::total(1, 2)); Price::net(3); }";
    let mut world = World::with(body, &[]).await;
    let results = world.audit().await;
    let with = "Tests\\ATest::testWith";
    assert_eq!(results.failing_tests, [with]);
    assert_eq!(results.unreliable_tests, [""; 0]);
    for mutant in &world.mutants {
        let outcome = &results.outcomes[&mutant.id];
        match mutant.line {
            TOTAL => killed_by(outcome, "Tests\\ATest::testOther"),
            NET => assert_eq!(letter(outcome), 'S', "{outcome:?}"),
            _ => is_possible(outcome, Reach::Maybe, with),
        }
    }
}
