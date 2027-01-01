//! One run of PHPUnit, against the real one: 12, or 13 when `CHAOS_TEST_PHPUNIT` says so, which
//! needs PHP 8.4. `scripts/php-versions.sh` runs this file for every supported version.

mod common;

use chaos::config::{Settings, UserSettings};
use chaos::find::FindOptions;
use chaos::mutant::Mutant;
use chaos::php::find::find_mutants;
use chaos::php::instrument::instrument;
use chaos::php::runner::{Runner, find_runner};
use chaos::php::session::{End, Job, JobEnd, Session, TestResult, runtime_path};
use chaos::process::Signal;
use chaos::project::{Project, locate, open_project};
use chaos::sandbox::Sandbox;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};
use tempfile::TempDir;
use tokio::sync::{Semaphore, SemaphorePermit};
use tokio_util::sync::CancellationToken;

const TOKEN: &str = "tok";
const LIMIT: Duration = Duration::from_secs(40);
/// The machine is shared with the person who works on it.
static RUNS: Semaphore = Semaphore::const_new(2);

const PRICE: &str = "<?php
declare(strict_types=1);
function total(int $a, int $b): int { return $a + $b; }
function net(int $a): int { return $a - 1; }
function twice(int $a): int { return $a * 2; }
";

/// Starts a PHP that prints `total(1, 2)`, with this environment.
const CHILD: &str = r#"
    private static function child(?array $environment): string {
        $code = 'require $argv[1]; echo total(1, 2);';
        $command = [PHP_BINARY, '-r', $code, dirname(__DIR__) . '/src/price.php'];
        $process = proc_open($command, [1 => ['pipe', 'w']], $pipes, null, $environment);
        $out = stream_get_contents($pipes[1]);
        proc_close($process);
        return $out;
    }
"#;

/// A project in a temporary folder, with its sandbox and the mutants of `src/price.php`.
struct World {
    // Dropped in this order: the sandbox lies in the temporary folder.
    sandbox: Sandbox,
    runner: Runner,
    mutants: Vec<Mutant>,
    repo: PathBuf,
    _tmp: TempDir,
    _permit: SemaphorePermit<'static>,
}

fn has_pcntl() -> bool {
    let mut php = Command::new("php");
    php.args(["-r", "exit((int) !function_exists('pcntl_fork'));"]);
    let has = php.status().unwrap().success();
    if !has {
        eprintln!("NOT TESTED: this PHP has no pcntl");
    }
    has
}

fn major() -> u32 {
    std::env::var("CHAOS_TEST_PHPUNIT").map_or(12, |major| major.parse().unwrap())
}

/// A file with one test class, which loads the audited file.
fn class(name: &str, body: &str) -> String {
    format!(
        "<?php
use PHPUnit\\Framework\\Attributes\\{{
    DataProvider, Depends, DependsExternal, DependsExternalUsingDeepClone, DependsExternalUsingShallowClone,
    DependsOnClass, DependsOnClassUsingDeepClone, DependsOnClassUsingShallowClone, DependsUsingDeepClone,
    RunInSeparateProcess
}};
use PHPUnit\\Framework\\TestCase;
require_once dirname(__DIR__) . '/src/price.php';
final class {name} extends TestCase {{
{body}
}}
"
    )
}

/// With a limit, so that a test which goes wrong never takes all memory of the machine.
fn config(attributes: &str, more: &str) -> String {
    let limit = "<php><ini name=\"memory_limit\" value=\"256M\"/></php>";
    let limit = if more.contains("<php>") { "" } else { limit };
    format!(
        "<phpunit {attributes}><testsuites><testsuite name=\"all\"><directory>tests</directory>\
         </testsuite></testsuites>{limit}{more}</phpunit>"
    )
}

impl World {
    /// `body` is that of the class `ATest`.
    async fn new(body: &str) -> World {
        World::with(&[("tests/ATest.php", &class("ATest", body))]).await
    }

    async fn with(files: &[(&str, &str)]) -> World {
        World::with_file("src/price.php", files).await
    }

    async fn with_file(audited: &str, files: &[(&str, &str)]) -> World {
        World::with_source(audited, PRICE, files).await
    }

    async fn with_source(audited: &str, source: &str, files: &[(&str, &str)]) -> World {
        let permit = RUNS.acquire().await.unwrap();
        let tmp = tempfile::Builder::new()
            .prefix("c")
            .tempdir_in("/tmp")
            .unwrap();
        let base = tmp.path().canonicalize().unwrap();
        let repo = base.join("repo");
        let usual = [
            ("composer.json", "{}"),
            ("phpunit.xml", &config("", "")),
            (audited, source),
        ];
        for (name, text) in usual.iter().chain(files) {
            let path = repo.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        let copied = Command::new("cp")
            .arg("-R")
            .arg(common::phpunit_vendor(major()))
            .arg(repo.join("vendor"))
            .status();
        assert!(copied.unwrap().success());

        let file = repo.join(audited);
        let settings = Settings::default();
        let user = UserSettings {
            allowed_folders: vec![base.clone()],
            allow_project_commands: false,
            languages_off: vec![],
            host: chaos::host::HostCheck::default(),
        };
        let location = locate(&file, &user).unwrap();
        let project: Project = open_project(location, &settings, &user).unwrap();
        let runner = find_runner(&project, &settings).unwrap();
        assert_eq!(runner.phpunit_version.0, major());
        let sandbox = Sandbox::create_in(&project, &[], &base.join(".cache")).unwrap();
        let found = find_mutants(source, &file, &FindOptions::default()).unwrap();
        let changed = instrument(source, &found, TOKEN, &runtime_path(&sandbox).unwrap());
        sandbox.replace_file(&file, &changed.source).unwrap();
        World {
            sandbox,
            runner,
            mutants: found.mutants,
            repo,
            _tmp: tmp,
            _permit: permit,
        }
    }

    fn session(&self) -> Session {
        Session::new(&self.runner, &self.sandbox)
    }

    async fn run(&self, job: &Job) -> JobEnd {
        self.session().run(job, LIMIT, stop()).await
    }

    /// As `run`, after a run that has told of all tests.
    async fn run_after(&self, first: &JobEnd, job: &Job) -> JobEnd {
        let mut session = self.session();
        session.know(first);
        session.run(job, LIMIT, stop()).await
    }

    /// Everything, with nothing switched on.
    async fn first(&self) -> JobEnd {
        self.run(&Job::default()).await
    }

    /// The mutant that turns the sign in the function on this line into another one.
    fn on_line(&self, line: usize, replacement: &str) -> u32 {
        let mut all = self.mutants.iter();
        let found = all.find(|m| m.line as usize == line && m.replacement.contains(replacement));
        found.unwrap_or_else(|| panic!("{:#?}", self.mutants)).id
    }

    fn total(&self) -> u32 {
        self.on_line(3, "$a - $b")
    }

    fn net(&self) -> u32 {
        self.on_line(4, "$a + 1")
    }

    fn twice(&self) -> u32 {
        self.on_line(5, "$a / 2")
    }

    fn put(&self, name: &str) -> PathBuf {
        self.sandbox.path_of(&self.repo.join(name))
    }

    /// Lets `script` start PHP, with `RUN`. It gets the arguments of PHP.
    fn wrap_php(&mut self, script: &str) {
        let wrapper = self.repo.with_file_name("php");
        let php = self.runner.php.display();
        fs::write(
            &wrapper,
            script.replace("RUN", &format!("exec {php} \"$@\"")),
        )
        .unwrap();
        fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
        self.runner.php = wrapper;
    }
}

fn stop() -> CancellationToken {
    CancellationToken::new()
}

fn with(mutant: u32) -> Job {
    Job {
        mutant: Some(mutant),
        ..Job::default()
    }
}

#[track_caller]
fn accepted(end: &JobEnd) {
    assert_eq!(end.end, End::Finished { code: 0 }, "{end:#?}");
    assert!(!end.has_failed(), "{end:#?}");
}

#[track_caller]
fn test<'a>(end: &'a JobEnd, id: &str) -> &'a TestResult {
    let found = end.tests.iter().find(|test| test.id == id);
    found.unwrap_or_else(|| panic!("no {id}: {end:#?}"))
}

fn ids(end: &JobEnd) -> Vec<&str> {
    end.tests.iter().map(|test| test.id.as_str()).collect()
}

fn failed(end: &JobEnd) -> Vec<&str> {
    let failed = end.tests.iter().filter(|test| !test.passed);
    failed.map(|test| test.id.as_str()).collect()
}

const USUAL: &str = r#"
    public static function setUpBeforeClass(): void { twice(1); }
    public function testTotal(): void { self::assertSame(3, total(1, 2)); }
    public static function rows(): array { return ['one' => [net(2)], "two\nlines" => [2], [3]]; }
    #[DataProvider('rows')]
    public function testNet(int $n): void { self::assertSame($n - 1, net($n)); }
    public function testNetTwice(): void { self::assertSame(1, net(net(3))); }
"#;

#[tokio::test]
async fn a_run_tells_what_each_test_reached() {
    let world = World::new(USUAL).await;
    let end = world.first().await;
    accepted(&end);
    let (total, net, twice) = (world.total(), world.net(), world.twice());
    let names = [
        "ATest::testTotal",
        "ATest::testNet#one",
        "ATest::testNet#two\nlines",
        "ATest::testNet#0",
        "ATest::testNetTwice",
    ];
    assert_eq!(ids(&end), names);
    for one in &end.tests {
        assert!(one.reached.contains(&twice), "{one:?}");
        let is_total = one.id == "ATest::testTotal";
        assert_eq!(one.reached.contains(&total), is_total, "{one:?}");
        assert_eq!(one.reached.contains(&net), !is_total, "{one:?}");
        assert_eq!(one.file, world.repo.join("tests/ATest.php"));
        assert!(!one.skipped && one.issues.is_empty() && one.message.is_empty());
    }
    let row = test(&end, "ATest::testNet#one");
    assert_eq!(row.method.as_deref(), Some("ATest::testNet"));
    // Before the first test, by the data provider.
    assert!(end.loading.contains(&net) && !end.loading.contains(&total));
    assert_eq!(end.tokens, [TOKEN]);
    assert_eq!(end.outside, Some(vec![]));
    assert!(!end.lost_process && !end.stopped_early);
    assert_eq!((&end.unfinished, end.lost.len()), (&None, 0));
}

#[tokio::test]
async fn each_test_can_have_a_mutant_of_its_own() {
    let world = World::new(USUAL).await;
    let each = [
        ("ATest::testTotal".to_string(), world.net()),
        ("ATest::testNetTwice".to_string(), world.net()),
    ];
    let job = Job {
        each: each.into(),
        ..Job::default()
    };
    let end = world.run(&job).await;
    assert_eq!(failed(&end), ["ATest::testNetTwice"]);
}

#[tokio::test]
async fn a_mutant_is_on_and_only_that_one() {
    let world = World::new(USUAL).await;
    let end = world.run(&with(world.total())).await;
    assert_eq!(end.end, End::Finished { code: 1 });
    assert_eq!(failed(&end), ["ATest::testTotal"]);
    let message = &test(&end, "ATest::testTotal").message;
    assert!(message.contains("-1 is identical to 3"), "{message}");
    assert_eq!(end.tests.len(), 5);
    assert!(end.has_failed() && !end.stopped_early);

    let job = Job {
        stop_on_defect: true,
        ..with(world.total())
    };
    let end = world.run(&job).await;
    assert_eq!(ids(&end), ["ATest::testTotal"]);
    assert!(end.has_failed() && end.stopped_early);
}

#[tokio::test]
async fn chosen_methods_run_with_all_their_data_sets() {
    let other = class(
        "BTest",
        "    public function testNet(): void { self::fail(); }",
    );
    let files = [
        ("tests/ATest.php", &*class("ATest", USUAL)),
        ("tests/BTest.php", &*other),
    ];
    let world = World::with(&files).await;
    let job = |files: &[&str], methods: Option<&[&str]>| Job {
        files: files.iter().map(PathBuf::from).collect(),
        methods: methods.map(|names| names.iter().map(|name| name.to_string()).collect()),
        ..Job::default()
    };
    let first = world.first().await;
    let end = world
        .run_after(
            &first,
            &job(&["tests/ATest.php"], Some(&["ATest::testNet"])),
        )
        .await;
    accepted(&end);
    let rows = ["one", "two\nlines", "0"].map(|row| format!("ATest::testNet#{row}"));
    assert_eq!(ids(&end), rows);

    let both = ["ATest::testTotal", "BTest::testNet"];
    let end = world
        .run_after(
            &first,
            &job(&["tests/ATest.php", "tests/BTest.php"], Some(&both)),
        )
        .await;
    assert_eq!(ids(&end), both);
    assert_eq!(failed(&end), ["BTest::testNet"]);

    let whole = world.repo.join("tests/BTest.php");
    let end = world.run(&job(&[whole.to_str().unwrap()], None)).await;
    assert_eq!(ids(&end), ["BTest::testNet"]);
}

/// PHPUnit runs nothing with a pattern that PHP refuses.
#[tokio::test]
async fn the_longest_filter_still_works() {
    let world = World::new(USUAL).await;
    let mut first = world.first().await;
    // A lot of tests that are gone since.
    let one = test(&first, "ATest::testTotal").clone();
    first.tests.extend((0..4000).map(|n| TestResult {
        method: Some(format!("A::t{n}")),
        ..one.clone()
    }));
    let mut session = world.session();
    session.know(&first);
    let mut methods = vec!["ATest::testTotal".to_string()];
    while session.fits(&methods) {
        methods.push(format!("A::t{}", methods.len()));
    }
    let job = |methods: &[String]| Job {
        methods: Some(methods.to_vec()),
        ..Job::default()
    };
    let end = session.run(&job(&methods), LIMIT, stop()).await;
    let is_refused = matches!(&end.end, End::Failed { reason } if reason.contains("too many"));
    assert!(is_refused, "{end:#?}");
    // PHPUnit calls this a failure too, which says nothing about a mutant.
    let end = session
        .run(&job(&["A::t1".to_string()]), LIMIT, stop())
        .await;
    let is_none = matches!(&end.end, End::Failed { reason } if reason.contains("no test"));
    assert!(is_none && !end.has_failed(), "{end:#?}");
    methods.pop();
    let end = session.run(&job(&methods), LIMIT, stop()).await;
    accepted(&end);
    assert_eq!(ids(&end), ["ATest::testTotal"]);
    // The others are told, so that nobody takes this for a run of all.
    assert_eq!(end.not_run.len(), methods.len() - 1);
    assert!(!end.is_clean());
}

/// The top of a file runs once, for the first test that needs it. The others use what it made.
#[tokio::test]
async fn what_the_top_of_a_file_reaches_counts_for_every_test() {
    let source = "<?php
const DAYS = 7;
define('WEEKS', weeks(52));
function weeks(int $n): int { return $n + 1; }
function days(int $n): int { return $n * DAYS; }
";
    let body = "
    protected function setUp(): void { require_once dirname(__DIR__) . '/src/days.php'; }
    public function testFirst(): void { self::assertSame(7, days(1)); }
    public function testWeeks(): void { self::assertSame(53, WEEKS); }";
    let test_class =
        class("ATest", body).replace("require_once dirname(__DIR__) . '/src/price.php';", "");
    let files = [("tests/ATest.php", &*test_class)];
    let world = World::with_source("src/days.php", source, &files).await;
    let end = world.first().await;
    accepted(&end);
    let (weeks, days) = (world.on_line(4, "$n - 1"), world.on_line(5, "$n / DAYS"));
    assert!(end.loading.contains(&weeks), "{end:#?}");
    assert!(!end.loading.contains(&days), "{end:#?}");
    let end = world.run(&with(weeks)).await;
    assert_eq!(failed(&end), ["ATest::testWeeks"]);
}

// Review Focus 1: a test that starts a process.

#[tokio::test]
async fn a_child_process_has_the_mutant_and_tells_what_it_reached() {
    let body = format!(
        "{CHILD}
    public function testChild(): void {{ self::assertSame('3', self::child(null)); }}
    public function testOther(): void {{ self::assertTrue(true); }}"
    );
    let world = World::new(&body).await;
    let end = world.first().await;
    accepted(&end);
    let total = world.total();
    assert!(test(&end, "ATest::testChild").reached.contains(&total));
    assert!(test(&end, "ATest::testOther").reached.is_empty());
    assert!(!end.lost_process);

    let end = world.run(&with(total)).await;
    assert_eq!(failed(&end), ["ATest::testChild"]);
}

#[tokio::test]
async fn a_child_without_the_environment_is_not_measured() {
    let clears = [
        "self::child([])",
        "self::child(['PATH' => '/bin', 'CHAOS_MUTANT' => '1'])",
        "self::child(['CHAOS_EVENTS' => getenv('CHAOS_EVENTS')])",
        "(static function () { foreach (getenv() as $name => $_) { putenv($name); } return self::child(null); })()",
    ];
    for clear in clears {
        let body = format!(
            "{CHILD}
    public function testChild(): void {{ self::assertSame('3', {clear}); }}"
        );
        let world = World::new(&body).await;
        let total = world.total();
        // The child has every mutant off, so it does what the original does.
        for mutant in [None, Some(total)] {
            let job = Job {
                mutant,
                ..Job::default()
            };
            let end = world.run(&job).await;
            accepted(&end);
            assert!(end.lost_process, "{clear}");
            assert!(end.lost.contains(&total), "{clear}: {end:#?}");
            assert!(!end.lost.contains(&world.net()));
            assert!(test(&end, "ATest::testChild").reached.contains(&total));
        }
    }
}

#[tokio::test]
async fn a_test_that_clears_the_environment_keeps_the_mutant() {
    let body = "
    public function testClears(): void {
        foreach (getenv() as $name => $_) { putenv($name); }
        $_ENV = $_SERVER = [];
        self::assertSame(3, total(1, 2));
    }";
    let world = World::new(body).await;
    accepted(&world.first().await);
    let end = world.run(&with(world.total())).await;
    assert_eq!(failed(&end), ["ATest::testClears"]);
    assert!(!end.lost_process);
}

/// What a process has reached for one test it can reach again for the next one.
#[tokio::test]
async fn a_process_that_outlives_a_test_tells_it_for_each() {
    let body = r#"
    private static $process;
    private static array $pipes = [];
    public static function setUpBeforeClass(): void {
        $code = 'require $argv[1]; while (($line = fgets(STDIN)) !== false) { echo total((int) $line, 1), "\n"; }';
        $command = [PHP_BINARY, '-r', $code, dirname(__DIR__) . '/src/price.php'];
        self::$process = proc_open($command, [['pipe', 'r'], ['pipe', 'w']], self::$pipes);
    }
    public static function tearDownAfterClass(): void {
        array_map(fclose(...), self::$pipes);
        proc_close(self::$process);
    }
    private static function ask(int $n): int {
        fwrite(self::$pipes[0], "$n\n");
        return (int) fgets(self::$pipes[1]);
    }
    public function testFirst(): void { self::assertSame(2, self::ask(1)); }
    public function testSecond(): void { self::assertSame(3, self::ask(2)); }
    public function testNone(): void { self::assertTrue(true); }"#;
    let world = World::new(body).await;
    let end = world.first().await;
    accepted(&end);
    let total = world.total();
    assert!(test(&end, "ATest::testFirst").reached.contains(&total));
    assert!(test(&end, "ATest::testSecond").reached.contains(&total));
    assert!(!test(&end, "ATest::testNone").reached.contains(&total));
}

/// What the top of a file did in such a process stays for the tests after it.
#[tokio::test]
async fn a_process_that_outlives_a_test_tells_what_the_top_of_a_file_reached() {
    let source = "<?php
define('WEEKS', weeks(52));
function weeks(int $n): int { return $n + 1; }
";
    let body = r#"
    private static $process;
    private static array $pipes = [];
    public static function setUpBeforeClass(): void {
        $code = 'while (fgets(STDIN) !== false) { require_once $argv[1]; echo WEEKS, "\n"; }';
        $command = [PHP_BINARY, '-r', $code, dirname(__DIR__) . '/src/weeks.php'];
        self::$process = proc_open($command, [['pipe', 'r'], ['pipe', 'w']], self::$pipes);
    }
    public static function tearDownAfterClass(): void {
        array_map(fclose(...), self::$pipes);
        proc_close(self::$process);
    }
    private static function ask(): int {
        fwrite(self::$pipes[0], "\n");
        return (int) fgets(self::$pipes[1]);
    }
    public function testFirst(): void { self::assertGreaterThan(1, self::ask()); }
    public function testSecond(): void { self::assertSame(53, self::ask()); }"#;
    let tests =
        class("ATest", body).replace("require_once dirname(__DIR__) . '/src/price.php';", "");
    let files = [("tests/ATest.php", &*tests)];
    let world = World::with_source("src/weeks.php", source, &files).await;
    let end = world.first().await;
    accepted(&end);
    let weeks = world.on_line(3, "$n - 1");
    assert!(end.loading.contains(&weeks), "{end:#?}");
    let end = world.run(&with(weeks)).await;
    assert_eq!(failed(&end), ["ATest::testSecond"]);
}

/// A fork begins with what PHPUnit's own process has written down.
#[tokio::test]
async fn a_fork_that_outlives_a_test_tells_it_for_each() {
    if !has_pcntl() {
        return;
    }
    let body = r#"
    private static int $child;
    private static $socket;
    public static function setUpBeforeClass(): void {
        total(1, 1);
        [$mine, self::$socket] = stream_socket_pair(STREAM_PF_UNIX, STREAM_SOCK_STREAM, 0);
        self::$child = pcntl_fork();
        if (self::$child === 0) {
            while (($line = fgets($mine)) !== false) { fwrite($mine, net((int) $line) . "\n"); }
        }
    }
    public static function tearDownAfterClass(): void {
        posix_kill(self::$child, SIGKILL);
        pcntl_waitpid(self::$child, $status);
    }
    private static function ask(int $n): int {
        fwrite(self::$socket, "$n\n");
        return (int) fgets(self::$socket);
    }
    public function testFirst(): void { self::assertSame(1, self::ask(2)); }
    public function testSecond(): void { self::assertSame(2, self::ask(3)); }
    public function testNone(): void { self::assertTrue(true); }"#;
    let world = World::new(body).await;
    let end = world.first().await;
    accepted(&end);
    let net = world.net();
    assert!(test(&end, "ATest::testFirst").reached.contains(&net));
    assert!(test(&end, "ATest::testSecond").reached.contains(&net));
    assert!(!test(&end, "ATest::testNone").reached.contains(&net));
}

#[tokio::test]
async fn a_fork_tells_what_it_reached_and_no_test_twice() {
    if !has_pcntl() {
        return;
    }
    // Forks that write at the same time, and one that does not stop but runs the rest as well.
    let body = r#"
    public function testForks(): void {
        $children = [];
        for ($n = 0; $n < 8; $n++) {
            $child = pcntl_fork();
            if ($child === 0) {
                $right = total(1, 2) === 3;
                for ($i = 0; $i < 300; $i++) { ChaosRuntime::event(['event' => 'reached', 'id' => 100000 + $i]); }
                posix_kill(getmypid(), $right ? SIGKILL : SIGTERM);
            }
            $children[] = $child;
        }
        foreach ($children as $child) {
            pcntl_waitpid($child, $status);
            self::assertSame(SIGKILL, pcntl_wtermsig($status));
        }
    }
    public function testGoesOn(): void {
        $child = pcntl_fork();
        if ($child !== 0) { pcntl_waitpid($child, $status); }
        self::assertSame(1, net(2));
    }
    public function testLast(): void { self::assertTrue(true); }"#;
    let world = World::new(body).await;
    let end = world.first().await;
    accepted(&end);
    let names = ["ATest::testForks", "ATest::testGoesOn", "ATest::testLast"];
    assert_eq!(ids(&end), names);
    // A broken line would show here.
    assert!(!end.lost_process, "{end:#?}");
    let forks = &test(&end, names[0]).reached;
    assert!(forks.contains(&world.total()));
    assert_eq!(forks.iter().filter(|id| **id >= 100_000).count(), 300);

    let end = world.run(&with(world.total())).await;
    assert_eq!(failed(&end), ["ATest::testForks"]);
}

// Review Focus 2: a mutant that makes PHP stop.

/// Runs a test that reaches `total` and then does this, between two others.
async fn stopping(what: &str, limit: Duration) -> (World, JobEnd) {
    let body = format!(
        "
    private static function deeper(int $n): int {{ return self::deeper($n + 1) + 1; }}
    public function testBefore(): void {{ self::assertSame(1, net(2)); }}
    public function testStops(): void {{ self::assertSame(3, total(1, 2)); {what} }}
    public function testAfter(): void {{ self::assertSame(4, twice(2)); }}"
    );
    // A small limit, or this would take all memory of the machine.
    let small = config(
        "",
        "<php><ini name=\"memory_limit\" value=\"48M\"/><ini name=\"display_errors\" value=\"1\"/></php>",
    );
    let files = [
        ("tests/ATest.php", &*class("ATest", &body)),
        ("phpunit.xml", &*small),
    ];
    let world = World::with(&files).await;
    let end = world.session().run(&Job::default(), limit, stop()).await;
    (world, end)
}

#[track_caller]
fn kept(world: &World, end: &JobEnd) {
    assert_eq!(ids(end), ["ATest::testBefore"], "{end:#?}");
    let running = end.unfinished.as_ref().unwrap();
    assert_eq!(running.id.as_deref(), Some("ATest::testStops"));
    assert!(running.reached.contains(&world.total()), "{end:#?}");
    assert!(end.reached().contains(&world.net()));
    assert!(!end.reached().contains(&world.twice()));
    assert_eq!(end.tokens, [TOKEN]);
}

#[tokio::test]
async fn exit_keeps_what_was_reached() {
    for code in [0, 3] {
        let (world, end) = stopping(&format!("exit({code});"), LIMIT).await;
        assert!(matches!(end.end, End::Died { .. }), "{end:#?}");
        assert_eq!(end.signal(), None);
        kept(&world, &end);
    }
}

#[tokio::test]
async fn fatal_error_keeps_what_was_reached() {
    // Two classes that do not fit are not an exception.
    let fatal =
        "eval('interface I { function f(int $a); } class C implements I { function f() {} }');";
    let (world, end) = stopping(fatal, LIMIT).await;
    assert!(matches!(end.end, End::Died { .. }), "{end:#?}");
    assert!(end.output.contains("must be compatible"), "{}", end.output);
    kept(&world, &end);
}

#[tokio::test]
async fn memory_exhausted_keeps_what_was_reached() {
    let eats = "$all = []; while (true) { $all[] = str_repeat('x', 100000); }";
    for what in [eats, "self::deeper(0);"] {
        let (world, end) = stopping(what, LIMIT).await;
        assert!(matches!(end.end, End::Died { .. }), "{end:#?}");
        // PHP throws away what a test has printed then, and its own message with that. After deep
        // recursion it can also crash, as it does with pcov.
        let crashed = end.signal() == Some(Signal::Number(11));
        assert!(
            end.signal().is_none() || (crashed && what != eats),
            "{end:#?}"
        );
        kept(&world, &end);
    }
}

#[tokio::test]
async fn a_signal_keeps_what_was_reached() {
    // As recursion does that PHP does not see.
    let (world, end) = stopping("posix_kill(getmypid(), 11); sleep(5);", LIMIT).await;
    assert_eq!(end.signal(), Some(Signal::Number(11)), "{end:#?}");
    kept(&world, &end);
}

#[tokio::test]
async fn an_endless_loop_is_stopped_and_keeps_what_was_reached() {
    let began = Instant::now();
    let limit = Duration::from_secs(3);
    let (world, end) = stopping("while (true) { total(1, 2); }", limit).await;
    assert_eq!(end.end, End::TimedOut);
    assert!(began.elapsed() < Duration::from_secs(40));
    kept(&world, &end);
}

/// Whether this process has not ended. The images of PHP have no `ps`, and macOS has no `/proc`.
fn runs(pid: &str) -> bool {
    if Path::new("/proc/self/stat").exists() {
        let state = fs::read_to_string(format!("/proc/{}/stat", pid.trim()));
        return state.is_ok_and(|text| !text.contains(") Z "));
    }
    let mut ps = Command::new("ps");
    let output = ps.args(["-o", "stat=", "-p", pid.trim()]).output().unwrap();
    let state = String::from_utf8_lossy(&output.stdout).trim().to_string();
    !state.is_empty() && !state.starts_with('Z')
}

/// Starts processes that would go on for five minutes: one in the group of PHPUnit, one below
/// that, and one in a group of its own without an environment. That one is PHP, since macOS has no
/// program `setsid`.
const HANGS: &str = r#"
    public function testHangs(): void {
        $sleep = 'echo $$ >> pids; exec sleep 300';
        $one = proc_open(['sh', '-c', "($sleep) & $sleep"], [], $pipes);
        $alone = 'posix_setsid(); fwrite(fopen("pids", "a"), getmypid() . "\n"); sleep(300);';
        $two = proc_open([PHP_BINARY, '-r', $alone], [], $pipes, null, ['PATH' => getenv('PATH')]);
        total(1, 2);
        END
    }"#;

#[tokio::test]
async fn a_hang_is_stopped_with_all_its_children() {
    let world = World::new(&HANGS.replace("END", "sleep(300);")).await;
    let mut session = world.session();
    let end = session
        .run(&Job::default(), Duration::from_secs(4), stop())
        .await;
    assert_eq!(end.end, End::TimedOut);
    let pids = fs::read_to_string(world.put("pids")).unwrap();
    // In dash both shells of the first one give the same number.
    assert_eq!(pids.lines().count(), 3, "{pids}");
    assert!(!pids.lines().any(runs), "{pids}");
    assert!(end.reached().contains(&world.total()));
}

#[tokio::test]
async fn what_a_test_leaves_running_ends_with_the_run() {
    let world =
        World::new(&HANGS.replace("END", "usleep(300000); self::assertTrue(true); exit(0);")).await;
    let end = world.first().await;
    assert!(matches!(end.end, End::Died { .. }), "{end:#?}");
    let pids = fs::read_to_string(world.put("pids")).unwrap();
    let left: Vec<&str> = pids.lines().filter(|pid| runs(pid)).collect();
    for pid in &left {
        // SAFETY: a plain system call, for a process of this test.
        unsafe { libc::kill(pid.trim().parse().unwrap(), libc::SIGKILL) };
    }
    // The one with neither a parent, the group nor the environment cannot be told from others.
    assert!(left.len() <= 1, "{left:?} of {pids}");
}

#[tokio::test]
async fn cancelling_and_dropping_end_everything() {
    let world = World::new(&HANGS.replace("END", "sleep(300);")).await;
    let pids = world.put("pids");
    let mut session = world.session();
    for drops in [false, true] {
        let _ = fs::remove_file(&pids);
        let stop = stop();
        let job = Job::default();
        let began = Instant::now();
        let ready = async {
            while fs::read_to_string(&pids)
                .unwrap_or_default()
                .lines()
                .count()
                < 3
            {
                assert!(began.elapsed() < LIMIT, "they have not started");
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            // Else it says nothing that none runs afterwards.
            let started = fs::read_to_string(&pids).unwrap();
            assert!(started.lines().all(runs), "{started}");
        };
        let run = session.run(&job, LIMIT, stop.clone());
        if drops {
            tokio::select! {
                end = run => panic!("{end:#?}"),
                _ = ready => {}
            }
        } else {
            let cancel = async {
                ready.await;
                stop.cancel();
            };
            let (end, ()) = tokio::join!(run, cancel);
            assert_eq!(end.end, End::Stopped);
        }
        let pids = fs::read_to_string(&pids).unwrap();
        assert!(!pids.lines().any(runs), "{pids}");
    }
}

// The settings of the project.

#[tokio::test]
async fn helper_never_asks_for_the_temp_folder() {
    let bootstrap = "<?php
mkdir($own = getcwd() . '/own-temp');
putenv(\"TMPDIR=$own\");
if (sys_get_temp_dir() !== $own) { throw new RuntimeException('asked before: ' . sys_get_temp_dir()); }
";
    let files = [
        ("tests/ATest.php", &*class("ATest", USUAL)),
        ("phpunit.xml", &*config("bootstrap=\"boot.php\"", "")),
        ("boot.php", bootstrap),
    ];
    let world = World::with(&files).await;
    let end = world.first().await;
    accepted(&end);
    assert_eq!(end.tests.len(), 5);
}

const OWN: &str = r#"<?php
use PHPUnit\Event\Test\{Finished, FinishedSubscriber};
use PHPUnit\Runner\Extension\{Extension, Facade, ParameterCollection};
use PHPUnit\TextUI\Configuration\Configuration;
final class Own implements Extension, FinishedSubscriber {
    public function bootstrap(Configuration $c, Facade $facade, ParameterCollection $p): void {
        file_put_contents('own.txt', $p->get('word') . "\n");
        $facade->registerSubscriber($this);
    }
    public function notify(Finished $event): void {
        file_put_contents('own.txt', $event->test()->id() . "\n", FILE_APPEND);
    }
}
"#;

#[tokio::test]
async fn project_extension_still_runs() {
    let extension = "<extensions><bootstrap class=\"Own\"><parameter name=\"word\" value=\"hello\"/></bootstrap></extensions>";
    let one = "    public function testOne(): void { self::assertSame(1, net(2)); }";
    let files = [
        ("tests/ATest.php", &*class("ATest", one)),
        ("phpunit.xml", &*config("bootstrap=\"own.php\"", extension)),
        ("own.php", OWN),
    ];
    let world = World::with(&files).await;
    let end = world.first().await;
    accepted(&end);
    assert_eq!(ids(&end), ["ATest::testOne"]);
    let own = fs::read_to_string(world.put("own.txt")).unwrap();
    assert_eq!(own, "hello\nATest::testOne\n");
}

#[tokio::test]
async fn random_order_is_kept() {
    let body: String = (0..12)
        .map(|n| {
            format!("    public function test{n}(): void {{ self::assertSame(1, net(2)); }}\n")
        })
        .collect();
    let files = [
        ("tests/ATest.php", &*class("ATest", &body)),
        ("phpunit.xml", &*config("executionOrder=\"random\"", "")),
    ];
    let world = World::with(&files).await;
    let usual: Vec<String> = (0..12).map(|n| format!("ATest::test{n}")).collect();
    // One in twelve factorial has the usual order.
    let end = world.first().await;
    accepted(&end);
    assert_ne!(ids(&end), usual);
    let mut sorted = ids(&end);
    sorted.sort_unstable();
    let mut all: Vec<&str> = usual.iter().map(String::as_str).collect();
    all.sort_unstable();
    assert_eq!(sorted, all);
    assert!(end.output.contains("Random Seed"), "{}", end.output);
}

/// PHPUnit takes the time for it, so a run in another second would have another order. A failure
/// by the order alone would then look like the work of a mutant.
#[tokio::test]
async fn random_order_is_the_same_in_every_run() {
    let body: String = (0..12)
        .map(|n| {
            format!(
                "    public function test{n}(): void {{ self::assertSame(1, net(2)); echo '<', mt_rand(), '>'; }}\n"
            )
        })
        .collect();
    // Nothing that the seed brings along may count against a run.
    let strict = "failOnPhpunitWarning=\"true\" beStrictAboutOutputDuringTests=\"false\"";
    // Those that the release does not warn about by itself.
    let orders: &[&str] = match major() {
        12 => &["random", "depends,random", "defects,random"],
        _ => &["random", "random,defects"],
    };
    for order in orders {
        let config = config(&format!("executionOrder=\"{order}\" {strict}"), "");
        let files = [
            ("tests/ATest.php", &*class("ATest", &body)),
            ("phpunit.xml", &*config),
        ];
        let world = World::with(&files).await;
        let first = world.first().await;
        accepted(&first);
        tokio::time::sleep(Duration::from_millis(1100)).await;
        let next = world.first().await;
        accepted(&next);
        assert_eq!(ids(&first), ids(&next), "{order}");
        assert!(!first.output.contains("-seed"), "{}", first.output);
        let mut sorted = ids(&first);
        sorted.sort_unstable();
        assert_ne!(ids(&first), sorted, "{order}");
    }
}

/// What PHPUnit warns about counts in most projects: its own default config is this strict. And
/// what failed in one run may not come first in the next.
#[tokio::test]
async fn an_order_by_defects_works_and_no_run_knows_another() {
    let body = "
    public function testOne(): void { self::assertSame(1, net(2)); }
    public function testTwo(): void { self::assertFileDoesNotExist(__DIR__ . '/../fail'); }";
    let orders: &[&str] = match major() {
        12 => &["defects", "depends,defects", "defects,random"],
        _ => &["defects", "reverse,defects", "random,defects"],
    };
    for order in orders {
        let strict = "cacheDirectory=\".cache/own\" failOnWarning=\"true\" failOnPhpunitWarning=\"true\" failOnPhpunitDeprecation=\"true\"";
        let config = config(&format!("executionOrder=\"{order}\" {strict}"), "");
        let files = [
            ("tests/ATest.php", &*class("ATest", body)),
            ("phpunit.xml", &*config),
        ];
        let world = World::with(&files).await;
        let mut session = world.session();
        let first = session.run(&Job::default(), LIMIT, stop()).await;
        accepted(&first);
        assert!(first.gives().is_empty(), "{order}: {first:#?}");
        assert!(!first.output.contains("PHPUnit Warnings"), "{first:#?}");
        assert!(!first.output.contains("PHPUnit Deprecations"), "{first:#?}");
        fs::write(world.put("fail"), "").unwrap();
        let failed = session.run(&Job::default(), LIMIT, stop()).await;
        assert!(failed.has_failed(), "{order}: {failed:#?}");
        fs::remove_file(world.put("fail")).unwrap();
        let next = session.run(&Job::default(), LIMIT, stop()).await;
        accepted(&next);
        assert_eq!(ids(&first), ids(&next), "{order}");
        for own in [".cache", ".phpunit.cache", ".phpunit.result.cache"] {
            assert!(!world.put(own).exists(), "{order}: {own}");
        }
    }
}

#[tokio::test]
async fn nothing_is_told_about_the_order_when_it_is_not_random() {
    let body = "public function testOne(): void {
        file_put_contents(__DIR__ . '/../own.txt', implode(' ', $_SERVER['argv']) . mt_rand() . \"\\n\", FILE_APPEND);
        self::assertSame(1, net(2));
    }";
    for order in ["", "executionOrder=\"reverse\""] {
        let files = [
            ("tests/ATest.php", &*class("ATest", body)),
            ("phpunit.xml", &*config(order, "")),
        ];
        let world = World::with(&files).await;
        accepted(&world.first().await);
        let own = fs::read_to_string(world.put("own.txt")).unwrap();
        accepted(&world.first().await);
        let next = fs::read_to_string(world.put("own.txt")).unwrap();
        assert!(!own.contains("random") && !own.contains("order"), "{own}");
        // The numbers of the project stay random too.
        assert_ne!(own.lines().last(), next.lines().last(), "{order}");
    }
}

#[tokio::test]
async fn process_isolation_is_kept() {
    let body = "
    public static function setUpBeforeClass(): void { twice(1); }
    public function testOne(): void { putenv('SEEN=1'); $GLOBALS['seen'] = 1; self::assertSame(3, total(1, 2)); }
    public function testTwo(): void { self::assertFalse(getenv('SEEN')); self::assertArrayNotHasKey('seen', $GLOBALS); self::assertSame(1, net(2)); }
    public function testStops(): void { if (total(1, 2) !== 3) { exit(1); } self::assertTrue(true); }";
    let files = [
        ("tests/ATest.php", &*class("ATest", body)),
        ("phpunit.xml", &*config("processIsolation=\"true\"", "")),
    ];
    let world = World::with(&files).await;
    let end = world.first().await;
    accepted(&end);
    assert_eq!(
        ids(&end),
        ["ATest::testOne", "ATest::testTwo", "ATest::testStops"]
    );
    let (one, two) = (test(&end, "ATest::testOne"), test(&end, "ATest::testTwo"));
    assert!(one.reached.contains(&world.total()) && !one.reached.contains(&world.net()));
    assert!(two.reached.contains(&world.net()) && !two.reached.contains(&world.total()));
    assert!(two.reached.contains(&world.twice()));
    assert!(!end.lost_process);
    // A process takes some time, which the limit of a mutant has to know.
    assert!(one.millis >= 5, "{one:?}");

    let end = world.run(&with(world.total())).await;
    assert_eq!(failed(&end), ["ATest::testOne", "ATest::testStops"]);
    assert!(
        test(&end, "ATest::testStops")
            .reached
            .contains(&world.total())
    );
}

#[tokio::test]
async fn one_isolated_test_among_others() {
    let body = "
    public function testBefore(): void { self::assertSame(1, net(2)); }
    #[RunInSeparateProcess]
    public function testAlone(): void { self::assertSame(3, total(1, 2)); }
    public function testAfter(): void { self::assertSame(4, twice(2)); }";
    let world = World::new(body).await;
    let end = world.first().await;
    accepted(&end);
    let reached = |id: &str, mutant: u32| test(&end, id).reached.contains(&mutant);
    assert!(reached("ATest::testAlone", world.total()));
    assert!(!reached("ATest::testBefore", world.total()));
    assert!(!reached("ATest::testAfter", world.total()));
}

/// PHPUnit puts these back between two tests, and calls a test risky that changes them.
#[tokio::test]
async fn static_and_global_state_that_is_put_back() {
    let body = "
    private static int $count = 0;
    public function testOne(): void { self::assertSame(3, total(1, 2)); self::assertSame(1, net(2)); }
    public function testTwo(): void { self::assertSame(3, total(1, 2)); }
    public function testThree(): void { self::assertSame(4, total(2, 2)); self::assertSame(0, self::$count++); }
    public function testFour(): void { self::assertSame(1, net(2)); self::assertSame(0, self::$count++); }";
    let attributes = "backupStaticProperties=\"true\" backupGlobals=\"true\"";
    let strict =
        format!("{attributes} beStrictAboutChangesToGlobalState=\"true\" failOnRisky=\"true\"");
    for (attributes, is_strict) in [(attributes, false), (&strict, true)] {
        let files = [
            ("tests/ATest.php", &*class("ATest", body)),
            ("phpunit.xml", &*config(attributes, "")),
        ];
        let world = World::with(&files).await;
        let end = world.first().await;
        let (total, net) = (world.total(), world.net());
        let reached = |id: &str| {
            let reached = &test(&end, &format!("ATest::{id}")).reached;
            (reached.contains(&total), reached.contains(&net))
        };
        assert_eq!(reached("testOne"), (true, true));
        assert_eq!(reached("testTwo"), (true, false));
        assert_eq!(reached("testThree"), (true, false));
        assert_eq!(reached("testFour"), (false, true));
        // Only the tests that change something themselves are risky.
        let own: &[&str] = if is_strict {
            &["ATest::testThree", "ATest::testFour"]
        } else {
            &[]
        };
        assert_eq!(failed(&end), own, "{end:#?}");
        let end = world.run(&with(total)).await;
        for id in ["ATest::testOne", "ATest::testTwo", "ATest::testThree"] {
            assert!(failed(&end).contains(&id), "{end:#?}");
        }
    }
}

const ISSUES: &str = r#"
    public function testFine(): void { self::assertSame(1, net(2)); }
    public function testRisky(): void { net(2); }
    public function testWarning(): void { $a = []; self::assertNull($a['none']); }
    public function testSameWarning(): void { for ($n = 0; $n < 2; $n++) { self::warn(); } self::assertTrue(true); }
    public function testSameAgain(): void { self::warn(); self::assertTrue(true); }
    private static function warn(): void { trigger_error('careful', E_USER_WARNING); }
    public function testNotice(): void { trigger_error('look', E_USER_NOTICE); self::assertTrue(true); }
    public function testDeprecated(): void { trigger_error('old', E_USER_DEPRECATED); self::assertTrue(true); }
    public function testQuiet(): void { @trigger_error('quiet', E_USER_WARNING); self::assertTrue(true); }
    public function testSkipped(): void { self::markTestSkipped('no'); }
    public function testIncomplete(): void { self::markTestIncomplete('later'); }"#;

/// What the project always has says nothing about a mutant.
#[tokio::test]
async fn a_deprecation_that_the_project_always_has_does_not_count() {
    let body = r#"
    private static function old(string $text): void { trigger_error($text, E_USER_DEPRECATED); }
    public function testOld(): void { self::old('old'); self::assertGreaterThan(-9, total(1, 2)); }
    public function testSum(): void { if (total(1, 2) !== 3) { self::old('sum'); } self::assertTrue(true); }
    public function testAfter(): void { self::assertSame(1, net(2)); }"#;
    let files = [
        ("tests/ATest.php", &*class("ATest", body)),
        ("phpunit.xml", &config("failOnDeprecation=\"true\"", "")),
    ];
    let world = World::with(&files).await;
    let first = world.first().await;
    assert_eq!(failed(&first), ["ATest::testOld"]);
    assert!(test(&first, "ATest::testOld").only_gives);
    let given = "deprecation: old in tests/ATest.php:";
    assert!(first.gives().iter().any(|text| text.starts_with(given)));

    let job = |mutant| Job {
        stop_on_defect: true,
        ..with(mutant)
    };
    let end = world.run_after(&first, &job(world.net())).await;
    assert_eq!(failed(&end), ["ATest::testAfter"], "{end:#?}");
    // Another one is something that a test has noticed.
    let end = world.run_after(&first, &job(world.total())).await;
    assert_eq!(failed(&end), ["ATest::testSum"]);
    assert!(test(&end, "ATest::testSum").message.contains("sum"));
    let end = world.run_after(&first, &with(world.twice())).await;
    assert!(end.is_clean(), "{end:#?}");
}

/// A test passes exactly when PHPUnit accepts a run with only that test.
#[tokio::test]
async fn whether_a_test_passes_is_up_to_the_settings() {
    let all = [
        "Risky",
        "Warning",
        "Notice",
        "Deprecation",
        "Skipped",
        "Incomplete",
    ];
    let failing: [&[&str]; 6] = [
        &["testRisky"],
        &["testWarning", "testSameWarning", "testSameAgain"],
        &["testNotice"],
        &["testDeprecated"],
        &["testSkipped"],
        &["testIncomplete"],
    ];
    let files = [("tests/ATest.php", &*class("ATest", ISSUES))];
    let world = World::with(&files).await;
    for chosen in 0..=all.len() {
        let setting = all.get(chosen).map(|name| format!("failOn{name}=\"true\""));
        let setting = setting.unwrap_or_default();
        fs::write(world.put("phpunit.xml"), config(&setting, "")).unwrap();
        let end = world.first().await;
        let expected = failing.get(chosen).copied().unwrap_or_default();
        let expected: Vec<String> = expected.iter().map(|id| format!("ATest::{id}")).collect();
        assert_eq!(failed(&end), expected, "{setting}: {end:#?}");
        assert_eq!(end.tests.len(), 10);
        let code = i32::from(!expected.is_empty());
        assert_eq!(end.end, End::Finished { code }, "{setting}");
        for one in &end.tests {
            assert_eq!(one.message.is_empty(), one.passed, "{one:?}");
        }
        assert!(
            test(&end, "ATest::testRisky")
                .issues
                .contains(&"risky".to_string())
        );
        assert!(test(&end, "ATest::testSkipped").skipped);
        assert!(
            !test(&end, "ATest::testQuiet")
                .issues
                .contains(&"warning".to_string())
        );
    }
    // PHPUnit itself agrees about each of them alone.
    fs::write(
        world.put("phpunit.xml"),
        config("failOnWarning=\"true\"", ""),
    )
    .unwrap();
    let first = world.first().await;
    for id in [
        "testRisky",
        "testWarning",
        "testSameAgain",
        "testNotice",
        "testQuiet",
    ] {
        let job = Job {
            methods: Some(vec![format!("ATest::{id}")]),
            ..Job::default()
        };
        let end = world.run_after(&first, &job).await;
        let code = i32::from(id == "testWarning" || id == "testSameAgain");
        assert_eq!(end.end, End::Finished { code }, "{id}");
        assert_eq!(!end.tests[0].passed, code == 1, "{id}");
    }
}

#[tokio::test]
async fn a_run_stops_at_a_risky_test_only_when_that_fails_it() {
    let body = "
    public function testRisky(): void { net(2); }
    public function testAfter(): void { self::assertSame(3, total(1, 2)); }";
    let files = [("tests/ATest.php", &*class("ATest", body))];
    let world = World::with(&files).await;
    let job = Job {
        stop_on_defect: true,
        ..Job::default()
    };
    let end = world.run(&job).await;
    accepted(&end);
    assert_eq!(end.tests.len(), 2);
    assert!(!end.stopped_early);

    fs::write(world.put("phpunit.xml"), config("failOnRisky=\"true\"", "")).unwrap();
    let mut session = world.session();
    // It learns the settings from the first run.
    for (count, early) in [(2, false), (1, true)] {
        let end = session.run(&job, LIMIT, stop()).await;
        assert_eq!((end.tests.len(), end.stopped_early), (count, early));
        assert!(end.has_failed());
    }
    let end = session.run(&job, LIMIT, stop()).await;
    let mut other = world.session();
    other.know(&end);
    assert_eq!(other.run(&job, LIMIT, stop()).await.tests.len(), 1);
}

#[tokio::test]
async fn failures_outside_of_a_test_are_told() {
    let before = "
    public static function setUpBeforeClass(): void { twice(1); throw new LogicException('no fixture'); }
    public function testOne(): void { self::assertTrue(true); }";
    let after = "
    public static function tearDownAfterClass(): void { throw new LogicException('not cleaned'); }
    public function testOne(): void { self::assertSame(1, net(2)); }";
    let rows = "
    public static function rows(): array { throw new LogicException('no rows'); }
    #[DataProvider('rows')]
    public function testOne(int $n): void { self::assertTrue(true); }";
    for (body, message) in [
        (before, "no fixture"),
        (after, "not cleaned"),
        (rows, "no rows"),
    ] {
        let world = World::new(body).await;
        let end = world.first().await;
        assert!(end.has_failed(), "{end:#?}");
        assert!(
            matches!(end.end, End::Finished { code } if code != 0),
            "{end:#?}"
        );
        let found = end.problems.iter().any(|p| p.message.contains(message));
        assert!(found, "{message}: {end:#?}");
        assert_eq!(failed(&end), [] as [&str; 0]);
        if message == "no fixture" {
            assert!(end.reached().contains(&world.twice()));
        }
    }
}

#[tokio::test]
async fn a_file_that_cannot_load_ends_the_run_before_any_test() {
    let files = [
        ("tests/ATest.php", &*class("ATest", USUAL)),
        ("phpunit.xml", &*config("bootstrap=\"boot.php\"", "")),
        (
            "boot.php",
            "<?php require 'src/price.php'; if (total(1, 2) !== 3) { nothing(); }",
        ),
    ];
    let world = World::with(&files).await;
    accepted(&world.first().await);
    let end = world.run(&with(world.total())).await;
    assert!(matches!(end.end, End::Died { .. }), "{end:#?}");
    assert!(end.output.contains("nothing()"), "{}", end.output);
    assert!(end.loading.contains(&world.total()));
    assert_eq!((&end.unfinished, end.tests.len()), (&None, 0));
    assert_eq!(end.outside, None);
}

// Tests that need each other.

fn chosen(mutant: Option<u32>, files: &[&str], methods: &[&str]) -> Job {
    Job {
        mutant,
        files: files.iter().map(PathBuf::from).collect(),
        methods: Some(methods.iter().map(|name| name.to_string()).collect()),
        ..Job::default()
    }
}

#[tokio::test]
async fn a_test_runs_with_the_tests_that_it_needs() {
    let body = "
    public function testMakes(): int { self::assertTrue(true); return total(1, 2); }
    #[Depends('testMakes')]
    public function testUses(int $sum): int { self::assertSame(3, $sum); return $sum; }
    #[DependsUsingDeepClone('testUses')]
    public function testLater(int $sum): void { self::assertSame(3, $sum); }
    public function testOther(): void { self::assertSame(1, net(2)); }";
    let world = World::new(body).await;
    let first = world.first().await;
    accepted(&first);
    assert!(first.is_clean());
    let total = world.total();
    for name in ["ATest::testMakes", "ATest::testUses", "ATest::testLater"] {
        assert!(test(&first, name).reached.contains(&total), "{first:#?}");
    }
    assert!(!test(&first, "ATest::testOther").reached.contains(&total));

    let all = ["ATest::testMakes", "ATest::testUses", "ATest::testLater"];
    let later = |mutant| chosen(mutant, &["tests/ATest.php"], &["ATest::testLater"]);
    let end = world.run_after(&first, &later(None)).await;
    assert_eq!(ids(&end), all);
    assert!(end.is_clean(), "{end:#?}");
    let end = world.run_after(&first, &later(Some(total))).await;
    assert_eq!(failed(&end), ["ATest::testUses"]);
    // It waits for one that has failed.
    assert!(test(&end, "ATest::testLater").blocked);
    assert_eq!(end.not_run, ["ATest::testLater"]);
    assert!(end.has_failed() && !end.is_clean());
}

/// In every way in which PHPUnit lets a test need one of another class.
#[tokio::test]
async fn a_test_runs_with_what_it_needs_in_other_files() {
    let makes = "
    public function testMakes(): stdClass { self::assertTrue(true); return (object) ['sum' => total(1, 2)]; }
    public function testMore(): void { self::assertTrue(true); }";
    let by_method = "
    #[ATTRIBUTE(ZTest::class, 'testMakes')]
    public function testUses(stdClass $made): void { self::assertSame(3, $made->sum); }";
    let by_class = "
    #[ATTRIBUTE(ZTest::class)]
    public function testUses(): void { self::assertTrue(true); }";
    let ways = [
        ("DependsExternal", by_method),
        ("DependsExternalUsingDeepClone", by_method),
        ("DependsExternalUsingShallowClone", by_method),
        ("DependsOnClass", by_class),
        ("DependsOnClassUsingDeepClone", by_class),
        ("DependsOnClassUsingShallowClone", by_class),
    ];
    for (attribute, uses) in ways {
        // The class has it from a parent, in a file of its own.
        let parent = class("UsesTest", &uses.replace("ATTRIBUTE", attribute))
            .replace("final class", "abstract class")
            .replace("dirname(__DIR__)", "dirname(__DIR__, 2)");
        let child =
            "<?php require_once __DIR__ . '/more/uses.php'; final class ATest extends UsesTest {}";
        let files = [
            ("tests/ATest.php", child),
            ("tests/more/uses.php", &*parent),
            ("tests/ZTest.php", &*class("ZTest", makes)),
        ];
        let world = World::with(&files).await;
        let first = world.first().await;
        assert!(first.is_clean(), "{attribute}: {first:#?}");
        let total = world.total();
        let uses = test(&first, "ATest::testUses");
        assert!(uses.reached.contains(&total), "{attribute}: {uses:?}");

        let mut expected = vec!["ZTest::testMakes", "ATest::testUses"];
        if attribute.starts_with("DependsOnClass") {
            expected.insert(1, "ZTest::testMore");
        }
        let job = chosen(None, &["tests/ATest.php"], &["ATest::testUses"]);
        let end = world.run_after(&first, &job).await;
        assert_eq!(ids(&end), expected, "{attribute}: {end:#?}");
        assert!(end.is_clean(), "{attribute}: {end:#?}");

        // Also when the whole file is asked for.
        let job = Job {
            methods: None,
            ..job
        };
        let end = world.run_after(&first, &job).await;
        assert!(ids(&end).contains(&"ATest::testUses"));
        assert!(end.is_clean(), "{attribute}: {end:#?}");
    }
}

#[tokio::test]
async fn a_test_that_did_not_run_is_no_pass() {
    let body = "
    public function testMakes(): void { if (net(2) !== 1) { self::markTestSkipped('not today'); } self::assertTrue(true); }
    #[Depends('testMakes')]
    public function testUses(): void { self::assertSame(3, total(1, 2)); }";
    let world = World::new(body).await;
    let first = world.first().await;
    assert!(first.is_clean());
    let job = chosen(Some(world.net()), &[], &["ATest::testUses"]);
    let end = world.run_after(&first, &job).await;
    // PHPUnit is content with that.
    accepted(&end);
    assert_eq!(end.not_run, ["ATest::testUses"], "{end:#?}");
    assert!(!end.is_clean());
    // Nor when all tests run.
    let end = world.run_after(&first, &with(world.net())).await;
    assert_eq!(end.not_run, ["ATest::testUses"]);

    // A session that knows nothing cannot tell what the test needs.
    let end = world.run(&job).await;
    let is_refused = matches!(&end.end, End::Failed { reason } if reason.contains("testUses"));
    assert!(is_refused, "{end:#?}");
}

/// PHP takes any byte in a name, and the events are JSON.
#[tokio::test]
async fn a_name_that_is_not_text_cannot_be_chosen() {
    let body = "
    public function testCafX(): void { self::assertSame(3, total(1, 2)); }
    #[Depends('testCafX')]
    public function testAfter(): void { self::assertTrue(true); }
    public function testUsual(): void { self::assertTrue(true); }";
    let world = World::new(body).await;
    let file = world.put("tests/ATest.php");
    let mut bytes = Vec::new();
    for part in fs::read_to_string(&file).unwrap().split_inclusive("CafX") {
        bytes.extend(part.trim_end_matches('X').bytes());
        if part.ends_with("CafX") {
            bytes.push(0xe9);
        }
    }
    fs::write(&file, bytes).unwrap();
    let end = world.first().await;
    assert!(end.is_clean(), "{end:#?}");
    let methods: Vec<_> = end.tests.iter().map(|t| t.method.as_deref()).collect();
    assert_eq!(methods, [None, None, Some("ATest::testUsual")]);
    // The second one needs the first.
    for test in &end.tests[..2] {
        assert!(test.reached.contains(&world.total()), "{test:#?}");
    }
}

// How long a run takes.

/// A limit that is too short makes a time-out, which counts as caught.
#[tokio::test]
async fn the_time_of_a_run_has_everything_around_its_tests() {
    let body = "
    public static function setUpBeforeClass(): void { usleep(400_000); }
    public static function tearDownAfterClass(): void { usleep(200_000); }
    public function testMakes(): void { usleep(300_000); self::assertTrue(true); }
    #[Depends('testMakes')]
    public function testUses(): void { self::assertSame(3, total(1, 2)); }";
    let files = [
        ("tests/ATest.php", &*class("ATest", body)),
        ("tests/BTest.php", &*class("BTest", body)),
        ("phpunit.xml", &*config("bootstrap=\"boot.php\"", "")),
        ("boot.php", "<?php usleep(500_000);"),
    ];
    let world = World::with(&files).await;
    let first = world.first().await;
    accepted(&first);
    let uses = test(&first, "ATest::testUses");
    assert!(uses.millis < 300, "{uses:?}");
    assert!((600..1200).contains(&uses.class_millis), "{uses:?}");
    assert!((500..1800).contains(&first.startup_millis), "{first:#?}");

    let mut session = world.session();
    session.know(&first);
    let job = chosen(None, &["tests/ATest.php"], &["ATest::testUses"]);
    let one = session.millis(&job).unwrap();
    assert!((1400..3000).contains(&one), "{one}");
    let all = session.millis(&Job::default()).unwrap();
    assert!(all >= one + 900, "{one} {all}");
    assert!(world.session().millis(&job).is_err());
}

// Where the audited file can run outside of the body of a test.

/// Each place reaches a mutant of its own, and the comment says for which tests it counts.
#[tokio::test]
async fn code_that_runs_around_a_test_is_told() {
    let bodies = [
        // Before any test, so for all of them. A test class cannot have a constructor of its own:
        // that of PHPUnit is final.
        (
            "    public static function rows(): array { return [[twice(1)]]; }
    #[DataProvider('rows')] public function testRow(int $n): void { self::assertSame(2, $n); }",
            "all",
        ),
        // For the tests of the class.
        (
            "    public static function setUpBeforeClass(): void { twice(1); }",
            "class",
        ),
        (
            "    public static function tearDownAfterClass(): void { twice(1); }",
            "class",
        ),
        // PHPUnit drops a test object after its test.
        (
            "    private $late; protected function setUp(): void { $this->late = new class { public function __destruct() { twice(1); } }; }",
            "class",
        ),
        // After all tests.
        (
            "    public function testLate(): void { register_shutdown_function(static fn () => twice(1)); self::assertTrue(true); }",
            "all",
        ),
        (
            "    private static $late; public function testLate(): void { self::$late = new class { public function __destruct() { twice(1); } }; self::assertTrue(true); }",
            "all",
        ),
    ];
    for (body, place) in bodies {
        let one = "    public function testOne(): void { self::assertSame(3, total(1, 2)); }";
        let world = World::new(&format!("{body}\n{one}")).await;
        let end = world.first().await;
        accepted(&end);
        let twice = world.twice();
        let found = if end.loading.contains(&twice) {
            "all"
        } else if test(&end, "ATest::testOne").reached.contains(&twice) {
            "class"
        } else {
            "nowhere"
        };
        assert_eq!(found, place, "{body}: {end:#?}");
    }
}

/// What one test leaves behind for another belongs to the first one only. PHPUnit does not
/// know of it either.
#[tokio::test]
async fn what_an_earlier_test_leaves_behind_is_not_told() {
    let body = "
    private static ?int $kept = null;
    public function testFills(): void { self::$kept = total(1, 2); self::assertNotNull(self::$kept); }
    public function testReads(): void { self::assertSame(3, self::$kept ?? 3); }";
    let world = World::new(body).await;
    let first = world.first().await;
    let total = world.total();
    assert!(test(&first, "ATest::testFills").reached.contains(&total));
    assert!(!test(&first, "ATest::testReads").reached.contains(&total));
    // Only a run of the whole class notices this mutant.
    let end = world.run(&with(total)).await;
    assert_eq!(failed(&end), ["ATest::testReads"]);
    let job = chosen(Some(total), &[], &["ATest::testFills"]);
    assert!(world.run_after(&first, &job).await.is_clean());
}

// Which file was loaded.

#[tokio::test]
async fn the_original_is_not_taken_for_the_copy() {
    let one = class(
        "ATest",
        "    public function testOne(): void { self::assertSame(3, total(1, 2)); }",
    );
    let world = World::with(&[("tests/ATest.php", &*one)]).await;
    // As a link that leads back.
    let copy = world.put("src");
    fs::remove_dir_all(&copy).unwrap();
    symlink(world.repo.join("src"), &copy).unwrap();
    let end = world.run(&with(world.total())).await;
    accepted(&end);
    assert_eq!(end.tokens, [] as [&str; 0]);
    assert!(end.reached().is_empty());
    assert_eq!(end.outside, Some(vec![world.repo.join("src/price.php")]));
}

#[tokio::test]
async fn a_process_of_a_test_tells_which_files_it_loaded() {
    let body = "
    public function testOne(): void { $end = 'OUTSIDE'; require_once $end; self::assertTrue(true); }
    public function testExits(): void { if (net(2) !== 1) { exit(0); } self::assertTrue(true); }
    public function testKilled(): void { if (total(1, 2) !== 3) { posix_kill(getmypid(), SIGKILL); } self::assertTrue(true); }";
    let files = [
        ("tests/ATest.php", &*class("ATest", body)),
        ("phpunit.xml", &*config("processIsolation=\"true\"", "")),
    ];
    let world = World::with(&files).await;
    let outside = world.repo.with_file_name("other.php");
    fs::write(&outside, "<?php\n").unwrap();
    let file = world.put("tests/ATest.php");
    let text = fs::read_to_string(&file).unwrap();
    fs::write(&file, text.replace("OUTSIDE", outside.to_str().unwrap())).unwrap();
    let end = world.first().await;
    accepted(&end);
    assert_eq!(end.outside, Some(vec![outside.clone()]), "{end:#?}");
    let end = world.run(&with(world.net())).await;
    assert_eq!(end.outside, Some(vec![outside]), "{end:#?}");
    // A process that is killed tells nothing.
    if has_pcntl() {
        let end = world.run(&with(world.total())).await;
        assert_eq!(failed(&end), ["ATest::testKilled"]);
        assert_eq!(end.outside, None);
    }
}

#[tokio::test]
async fn a_package_runs_with_the_phpunit_above_it() {
    let one = class(
        "ATest",
        "    public function testOne(): void { self::assertSame(3, total(1, 2)); self::assertFileExists('here'); }",
    );
    let files = [
        ("pkg/composer.json", "{}"),
        ("pkg/phpunit.xml", &*config("", "")),
        ("pkg/here", ""),
        ("pkg/tests/ATest.php", &*one),
    ];
    let world = World::with_file("pkg/src/price.php", &files).await;
    assert_eq!(world.runner.root, world.repo.join("pkg"));
    let job = Job {
        files: vec!["tests/ATest.php".into()],
        ..Job::default()
    };
    let end = world.run(&job).await;
    accepted(&end);
    let one = test(&end, "ATest::testOne");
    assert_eq!(one.file, world.repo.join("pkg/tests/ATest.php"));
    assert!(one.reached.contains(&world.total()));
}

#[tokio::test]
async fn a_phpt_file_is_a_test() {
    let phpt = "--TEST--\ntotal\n--FILE--\n<?php require dirname(__DIR__) . '/src/price.php'; echo total(1, 2);\n--EXPECT--\n3\n";
    let files = [
        ("tests/ATest.php", &*class("ATest", USUAL)),
        ("tests/total.phpt", phpt),
    ];
    let world = World::with(&files).await;
    let job = |mutant| Job {
        mutant,
        files: vec!["tests/total.phpt".into()],
        ..Job::default()
    };
    let end = world.run(&job(None)).await;
    accepted(&end);
    let one = test(&end, "tests/total.phpt");
    assert_eq!(
        (&one.method, &one.file),
        (&None, &world.repo.join("tests/total.phpt"))
    );
    assert!(one.reached.contains(&world.total()));
    let end = world.run(&job(Some(world.total()))).await;
    assert_eq!(failed(&end), ["tests/total.phpt"]);
}

// What the project can see of Chaos.

#[tokio::test]
async fn the_project_sees_little_of_chaos() {
    let bootstrap = "<?php
$own = fn (array $names) => array_values(array_filter($names, fn ($name) => stripos($name, 'chaos') !== false));
file_put_contents('seen.json', json_encode([
    'variables' => array_keys($GLOBALS),
    'functions' => get_defined_functions()['user'],
    'constants' => array_keys(get_defined_constants(true)['user'] ?? []),
    'loaders' => count(spl_autoload_functions()),
    'error' => error_get_last(),
    'error_handler' => get_debug_type(set_error_handler(null)),
    'exception_handler' => get_debug_type(set_exception_handler(null)),
    'buffers' => ob_get_level(),
    'streams' => stream_get_wrappers(),
    'locale' => setlocale(LC_ALL, 0),
]));
restore_error_handler();
restore_exception_handler();
file_put_contents('classes.json', json_encode($own(get_declared_classes())));
";
    let files = [
        ("tests/ATest.php", &*class("ATest", USUAL)),
        ("phpunit.xml", &*config("bootstrap=\"boot.php\"", "")),
        ("boot.php", bootstrap),
    ];
    let world = World::with(&files).await;
    let end = world.first().await;
    accepted(&end);
    let output = end.output.to_lowercase();
    // The folder of the sandbox has the name in it.
    assert!(
        !output.replace("/.cache/chaos/", "").contains("chaos"),
        "{output}"
    );
    // As without Chaos.
    let usual = Command::new(&world.runner.php)
        .arg(&world.runner.phpunit)
        .current_dir(&world.repo)
        .output()
        .unwrap();
    assert!(usual.status.success(), "{usual:?}");
    let seen = |path: PathBuf| fs::read_to_string(path).unwrap();
    assert_eq!(
        seen(world.put("seen.json")),
        seen(world.repo.join("seen.json"))
    );
    let classes = seen(world.put("classes.json"));
    assert_eq!(classes, r#"["ChaosRuntime","ChaosExtension"]"#);
}

/// The setting that loads the helper takes the place of the one in the user's own `php.ini`.
#[tokio::test]
async fn a_prepended_file_of_the_user_still_runs() {
    let one = class(
        "ATest",
        "    public function testOne(): void { self::assertSame([3, 'yes'], [total(1, 2), $GLOBALS['mine'] ?? 'no']); }",
    );
    let mut world = World::with(&[("tests/ATest.php", &*one)]).await;
    let ini = world.repo.with_file_name("ini");
    fs::create_dir(&ini).unwrap();
    let mine = ini.join("mine.php");
    fs::write(&mine, "<?php $mine = 'yes';").unwrap();
    let setting = format!("auto_prepend_file = \"{}\"\n", mine.display());
    fs::write(ini.join("zz.ini"), setting).unwrap();
    world.wrap_php(&format!(
        "#!/bin/sh\nexport PHP_INI_SCAN_DIR=\"$PHP_INI_SCAN_DIR:{}\"\nRUN\n",
        ini.display()
    ));
    accepted(&world.first().await);
}

#[tokio::test]
async fn a_php_that_cannot_start_is_no_result() {
    let mut world = World::new(USUAL).await;
    world.runner.php = world.repo.join("no-php");
    let end = world.first().await;
    let is_told = matches!(&end.end, End::Failed { reason } if reason.contains("no-php"));
    assert!(is_told, "{end:#?}");
}

/// Nothing that a run leaves can change or fill up the next one.
#[tokio::test]
async fn a_run_starts_with_an_empty_folder() {
    let body = "
    public function testLeaves(): void { file_put_contents(sys_get_temp_dir() . '/left', 'x'); self::assertCount(1, glob(sys_get_temp_dir() . '/l*')); }";
    let world = World::new(body).await;
    let mut session = world.session();
    for _ in 0..3 {
        accepted(&session.run(&Job::default(), LIMIT, stop()).await);
    }
    let folders = fs::read_dir(world.sandbox.runtime_dir()).unwrap();
    let names = folders.map(|entry| entry.unwrap().file_name().into_string().unwrap());
    assert_eq!(names.filter(|name| name.starts_with("w-")).count(), 1);
    assert!(Path::new(&runtime_path(&world.sandbox).unwrap()).is_file());
}

/// So that the containers, which have no composer and no network, find them.
#[test]
#[ignore = "only for scripts/php-versions.sh"]
fn installs_every_phpunit() {
    for major in [12, 13] {
        assert!(common::phpunit_vendor(major).is_dir());
    }
}

/// PHPUnit 13 can run a test that fails once more. That is one test, which reached both.
#[tokio::test]
async fn a_test_that_is_tried_again_is_one_test() {
    if major() < 13 {
        return;
    }
    let body = "
    private static int $tries = 0;
    #[PHPUnit\\Framework\\Attributes\\Retry(2)]
    public function testAgain(): void {
        if (self::$tries++ === 0) { twice(1); self::fail('the first time'); }
        self::assertSame(1, net(2));
    }";
    let world = World::new(body).await;
    let end = world.first().await;
    accepted(&end);
    assert_eq!(ids(&end), ["ATest::testAgain"]);
    let reached = &test(&end, "ATest::testAgain").reached;
    assert!(reached.contains(&world.twice()) && reached.contains(&world.net()));
}

// Compiled code that later runs load.

/// Tells whether the run has compiled code, and what the audited file and another one do.
const TELLS: &str = "
    public function testTells(): void {
        $sum = 'total';
        $has = ini_get('opcache.enable_cli') === '1' && (string) ini_get('opcache.file_cache') !== '';
        file_put_contents('OUTSIDE/told', ($has ? 'with ' : 'without ') . $sum(1, 2) . ' ' . other() . \"\\n\", FILE_APPEND);
        self::assertTrue(true);
    }";

struct Kept {
    world: World,
    session: Session,
    job: Job,
}

impl Kept {
    /// A project whose files are an hour old, after one run without compiled code.
    async fn new(body: &str, change: impl FnOnce(&mut World)) -> (Kept, JobEnd) {
        let load = "require_once dirname(__DIR__) . '/src/other.php';\nfinal class";
        let test = class("ATest", body).replace("final class", load);
        let mut world = World::with(&[
            ("tests/ATest.php", &*test),
            (
                "src/other.php",
                "<?php function other(): string { return 'old'; }",
            ),
        ])
        .await;
        let outside = world.repo.parent().unwrap().to_path_buf();
        let test = test.replace("OUTSIDE", outside.to_str().unwrap());
        fs::write(world.put("tests/ATest.php"), test).unwrap();
        let find = "find \"$0\" -exec touch -h -t 202001010000 {} +";
        let mut touch = Command::new("sh");
        touch.args(["-c", find]).arg(world.sandbox.root());
        assert!(touch.status().unwrap().success());
        change(&mut world);
        let mut session = world.session();
        let job = Job {
            files: vec![world.repo.join("tests/ATest.php")],
            tells_files: true,
            ..Job::default()
        };
        let first = session.run(&job, LIMIT, stop()).await;
        accepted(&first);
        (
            Kept {
                world,
                session,
                job,
            },
            first,
        )
    }

    async fn compile(&mut self, first: &JobEnd) -> bool {
        let audited = self.world.put("src/price.php");
        let (session, tests) = (&mut self.session, &self.job.files);
        (session.compile(&first.files, &audited, tests, LIMIT, stop(), |_| {})).await
    }

    async fn run(&mut self) -> JobEnd {
        self.session.run(&self.job, LIMIT, stop()).await
    }

    fn told(&self) -> String {
        fs::read_to_string(self.world.repo.with_file_name("told")).unwrap()
    }

    /// The files that there is compiled code of, by the end of their paths.
    fn compiled(&self) -> Vec<String> {
        let mut find = Command::new("find");
        find.arg(self.world.sandbox.runtime_dir().join("compiled"));
        let found = find.args(["-name", "*.bin"]).output().unwrap().stdout;
        let found = String::from_utf8(found).unwrap();
        found.lines().map(str::to_string).collect()
    }
}

fn has_opcache() -> bool {
    let mut php = Command::new("php");
    php.args(["-r", "exit((int) !extension_loaded('Zend OPcache'));"]);
    let has = php.status().unwrap().success();
    if !has {
        eprintln!("NOT TESTED: this PHP has no opcache");
    }
    has
}

/// Gives a file other text of the same length, and leaves the second in which it was changed.
fn change_within_the_second(path: &Path, from: &str, to: &str) {
    assert_eq!(from.len(), to.len());
    let text = fs::read_to_string(path).unwrap();
    assert!(text.contains(from), "{text}");
    let modified = fs::metadata(path).unwrap().modified().unwrap();
    fs::write(path, text.replace(from, to)).unwrap();
    let file = fs::File::options().write(true).open(path).unwrap();
    file.set_modified(modified).unwrap();
}

#[tokio::test]
async fn compiled_code_gives_the_same_run() {
    if !has_opcache() {
        return;
    }
    let (mut kept, first) = Kept::new(&format!("{USUAL}{TELLS}"), |_| {}).await;
    assert!(kept.compile(&first).await);
    let compiled = kept.compiled();
    let has = |name: &str| compiled.iter().any(|file| file.ends_with(name));
    assert!(has("/src/other.php.bin") && has("/tests/ATest.php.bin"));
    assert!(has("/src/Framework/TestCase.php.bin"));
    assert!(!has("/src/price.php.bin"));
    for _ in 0..2 {
        let end = kept.run().await;
        assert!(end.is_same(&first), "{first:#?}\n{end:#?}");
    }
    // A run adds nothing.
    assert_eq!(kept.compiled(), compiled);
    assert_eq!(kept.told(), "without 3 old\nwith 3 old\nwith 3 old\n");
    assert!(!kept.session.may_be_stale());
    // Another choice of files was not tried with it.
    let all = kept.session.run(&Job::default(), LIMIT, stop()).await;
    accepted(&all);
    assert!(kept.told().ends_with("without 3 old\n"));
}

#[tokio::test]
async fn the_audited_file_is_never_an_earlier_one() {
    if !has_opcache() {
        return;
    }
    let (mut kept, first) = Kept::new(TELLS, |_| {}).await;
    assert!(kept.compile(&first).await);
    let audited = kept.world.put("src/price.php");
    kept.run().await;
    // Twice within the same second and of the same size. The file was old enough to be kept.
    for (from, to) in [(":($a + $b)", ":($a - $b)"), (":($a - $b)", ":($a % $b)")] {
        change_within_the_second(&audited, from, to);
        accepted(&kept.run().await);
    }
    let told = kept.told();
    let told: Vec<&str> = told.lines().collect();
    assert_eq!(
        told,
        ["without 3 old", "with 3 old", "with -1 old", "with 1 old"]
    );
    assert!(!kept.session.may_be_stale());
}

#[tokio::test]
async fn another_file_in_the_place_of_a_compiled_one_is_seen() {
    if !has_opcache() {
        return;
    }
    let (mut kept, first) = Kept::new(TELLS, |_| {}).await;
    assert!(kept.compile(&first).await);
    kept.run().await;
    assert!(!kept.session.may_be_stale());
    change_within_the_second(&kept.world.put("src/other.php"), "'old'", "'new'");
    kept.run().await;
    // This is what opcache does, and why the run says nothing.
    assert!(kept.told().ends_with("with 3 old\n"), "{}", kept.told());
    assert!(kept.session.may_be_stale());
    kept.session.stop_compiled();
    kept.run().await;
    assert!(kept.told().ends_with("without 3 new\n"), "{}", kept.told());
    assert!(!kept.session.may_be_stale());
}

/// PHP tells this only when it compiles the file.
#[tokio::test]
async fn a_file_that_php_says_something_about_is_compiled_each_time() {
    if !has_opcache() {
        return;
    }
    let body = format!(
        "{TELLS}
    public function testLoads(): void {{
        $said = [];
        set_error_handler(static function (int $kind, string $text) use (&$said): bool {{ $said[] = $text; return true; }});
        require dirname(__DIR__) . '/src/says.php';
        restore_error_handler();
        self::assertCount(1, $said);
    }}"
    );
    let says = "<?php function says(int $a = 1, $b) { return $b; }";
    let old = |world: &mut World| {
        let path = world.put("src/says.php");
        fs::write(&path, says).unwrap();
        let file = fs::File::options().write(true).open(&path).unwrap();
        let hour_ago = std::time::SystemTime::now() - Duration::from_secs(3600);
        file.set_modified(hour_ago).unwrap();
    };
    let (mut kept, first) = Kept::new(&body, old).await;
    assert!(
        first
            .files
            .iter()
            .any(|file| file.ends_with("src/says.php"))
    );
    assert!(kept.compile(&first).await);
    assert!(!kept.compiled().iter().any(|f| f.ends_with("says.php.bin")));
    let end = kept.run().await;
    assert!(end.is_same(&first), "{end:#?}");
    assert!(kept.told().ends_with("with 3 old\n"));
}

/// Now a run could still change it within the second in which it was made.
#[tokio::test]
async fn a_file_that_was_just_made_is_not_kept() {
    if !has_opcache() {
        return;
    }
    let young = |world: &mut World| {
        let later = std::time::SystemTime::now() + Duration::from_secs(20);
        let path = world.put("src/other.php");
        let file = fs::File::options().write(true).open(path).unwrap();
        file.set_modified(later).unwrap();
    };
    let (mut kept, first) = Kept::new(TELLS, young).await;
    assert!(kept.compile(&first).await);
    assert!(!kept.compiled().iter().any(|f| f.ends_with("other.php.bin")));
    assert!(kept.compiled().iter().any(|f| f.ends_with("ATest.php.bin")));
}

/// These are for a server, and would change what tests see.
#[tokio::test]
async fn settings_of_the_user_for_opcache_do_not_count() {
    if !has_opcache() {
        return;
    }
    let body = format!(
        "{TELLS}
    /** Said here. */
    public function testComment(): void {{
        $method = new ReflectionMethod(self::class, 'testComment');
        self::assertStringContainsString('Said here', (string) $method->getDocComment());
    }}
    #[RunInSeparateProcess]
    public function testApart(): void {{ self::assertSame(3, total(1, 2)); }}"
    );
    let set = |world: &mut World| {
        let more = "-d opcache.enable=0 -d opcache.save_comments=0 -d opcache.blacklist_filename=/nowhere \
             -d opcache.restrict_api=/nowhere -d opcache.jit=tracing -d opcache.jit_buffer_size=1M";
        let php = world.runner.php.display().to_string();
        world.wrap_php(&format!("#!/bin/sh\nexec {php} {more} \"$@\"\n"));
    };
    let (mut kept, first) = Kept::new(&body, set).await;
    assert!(kept.compile(&first).await);
    assert!(!kept.compiled().is_empty());
    let end = kept.run().await;
    assert!(end.is_same(&first), "{end:#?}");
    assert!(kept.told().ends_with("with 3 old\n"));
}

#[tokio::test]
async fn without_opcache_every_run_compiles() {
    // Chaos believes that it is there.
    let without = |world: &mut World| {
        world.wrap_php(
            "#!/bin/sh
for argument; do case $argument in */chaos_compile.php) echo 'Call to undefined function'; exit 255;; esac; done
RUN
",
        );
    };
    let (mut kept, first) = Kept::new(TELLS, without).await;
    assert!(!kept.compile(&first).await);
    let end = kept.run().await;
    assert!(end.is_same(&first), "{end:#?}");
    assert_eq!(kept.told(), "without 3 old\nwithout 3 old\n");
}

/// PHP does not start when the folder is gone, which would look like the work of a mutant.
#[tokio::test]
async fn a_run_goes_on_without_the_folder() {
    if !has_opcache() {
        return;
    }
    let (mut kept, first) = Kept::new(TELLS, |_| {}).await;
    assert!(kept.compile(&first).await);
    let folder = kept.world.sandbox.runtime_dir().join("compiled");
    fs::remove_dir_all(folder).unwrap();
    let end = kept.run().await;
    assert!(end.is_same(&first), "{end:#?}");
    assert_eq!(kept.told(), "without 3 old\nwithout 3 old\n");
}
