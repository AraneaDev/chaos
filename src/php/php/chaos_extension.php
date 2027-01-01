<?php

declare(strict_types=1);

use PHPUnit\Event\Code\Test;
use PHPUnit\Event\Code\TestMethod;
use PHPUnit\Event\Event;
use PHPUnit\Event\Test as Tests;
use PHPUnit\Event\TestRunner;
use PHPUnit\Event\TestSuite;
use PHPUnit\Event\Tracer\Tracer;
use PHPUnit\Runner\Extension\Extension;
use PHPUnit\Runner\Extension\Facade;
use PHPUnit\Runner\Extension\ParameterCollection;
use PHPUnit\TestRunner\IssueFilter;
use PHPUnit\TextUI\Configuration\Configuration;
use PHPUnit\TextUI\FailurePolicy;

/**
 * Tells Chaos which tests run and how they end, beside the extensions of the project.
 *
 * A test has passed when PHPUnit, with the settings of the project, does not end with an error
 * because of it. A risky test or a warning is up to those settings.
 */
final class ChaosExtension implements Extension, Tracer
{
    /** What to do for each event. The others do not matter, and some only exist in PHPUnit 13. */
    private const array EVENTS = [
        TestRunner\ExecutionStarted::class => 'executionStarted',
        TestRunner\ExecutionAborted::class => 'executionAborted',
        TestRunner\ExecutionFinished::class => 'executionFinished',
        TestRunner\ChildProcessStarted::class => 'childStarted',
        TestRunner\WarningTriggered::class => 'runnerIssue',
        TestRunner\NoticeTriggered::class => 'runnerIssue',
        TestRunner\DeprecationTriggered::class => 'runnerIssue',
        TestRunner\ErrorTriggered::class => 'issueOutside',
        TestRunner\Issue\WarningTriggered::class => 'issueOutside',
        TestRunner\PhpWarningTriggered::class => 'issueOutside',
        TestRunner\Issue\NoticeTriggered::class => 'issueOutside',
        TestRunner\PhpNoticeTriggered::class => 'issueOutside',
        TestRunner\Issue\DeprecationTriggered::class => 'issueOutside',
        TestRunner\PhpDeprecationTriggered::class => 'issueOutside',
        PHPUnit\Event\Application\Finished::class => 'applicationFinished',
        TestSuite\Started::class => 'suiteStarted',
        TestSuite\Skipped::class => 'suiteSkipped',
        TestSuite\Finished::class => 'suiteFinished',
        Tests\BeforeFirstTestMethodErrored::class => 'beforeClassFailed',
        Tests\BeforeFirstTestMethodFailed::class => 'beforeClassFailed',
        Tests\AfterLastTestMethodErrored::class => 'afterClassFailed',
        Tests\AfterLastTestMethodFailed::class => 'afterClassFailed',
        Tests\PreparationStarted::class => 'testStarted',
        Tests\Finished::class => 'testFinished',
        Tests\Errored::class => 'testFailed',
        Tests\Failed::class => 'testFailed',
        Tests\Skipped::class => 'testSkipped',
        Tests\MarkedIncomplete::class => 'testIncomplete',
        Tests\ConsideredRisky::class => 'testRisky',
        Tests\ErrorTriggered::class => 'issue',
        Tests\WarningTriggered::class => 'issue',
        Tests\PhpWarningTriggered::class => 'issue',
        Tests\NoticeTriggered::class => 'issue',
        Tests\PhpNoticeTriggered::class => 'issue',
        Tests\DeprecationTriggered::class => 'issue',
        Tests\PhpDeprecationTriggered::class => 'issue',
        Tests\PhpunitErrorTriggered::class => 'phpunitIssue',
        Tests\PhpunitWarningTriggered::class => 'phpunitIssue',
        Tests\PhpunitNoticeTriggered::class => 'phpunitIssue',
        Tests\PhpunitDeprecationTriggered::class => 'phpunitIssue',
    ];

    private const array KINDS = [
        Tests\ErrorTriggered::class => 'error',
        Tests\WarningTriggered::class => 'warning',
        Tests\PhpWarningTriggered::class => 'warning',
        Tests\NoticeTriggered::class => 'notice',
        Tests\PhpNoticeTriggered::class => 'notice',
        Tests\DeprecationTriggered::class => 'deprecation',
        Tests\PhpDeprecationTriggered::class => 'deprecation',
        Tests\PhpunitErrorTriggered::class => 'error',
        Tests\PhpunitWarningTriggered::class => 'phpunit_warning',
        Tests\PhpunitNoticeTriggered::class => 'phpunit_notice',
        Tests\PhpunitDeprecationTriggered::class => 'phpunit_deprecation',
        TestRunner\WarningTriggered::class => 'phpunit_warning',
        TestRunner\NoticeTriggered::class => 'phpunit_notice',
        TestRunner\DeprecationTriggered::class => 'phpunit_deprecation',
        TestRunner\ErrorTriggered::class => 'error',
        TestRunner\Issue\WarningTriggered::class => 'warning',
        TestRunner\PhpWarningTriggered::class => 'warning',
        TestRunner\Issue\NoticeTriggered::class => 'notice',
        TestRunner\PhpNoticeTriggered::class => 'notice',
        TestRunner\Issue\DeprecationTriggered::class => 'deprecation',
        TestRunner\PhpDeprecationTriggered::class => 'deprecation',
    ];

    /** A project can have these all the time. Then they say nothing about a mutant. */
    private const array GIVEN = ['deprecation', 'notice', 'phpunit_deprecation', 'phpunit_notice'];

    /** The settings that end a run before all tests have had their turn. */
    private const array STOPS = [
        'stopOnDefect',
        'stopOnError',
        'stopOnFailure',
        'stopOnWarning',
        'stopOnRisky',
        'stopOnDeprecation',
        'stopOnNotice',
        'stopOnIncomplete',
        'stopOnSkipped',
    ];

    /** The settings that say what a run fails on. The first three are not for PHPUnit 12. */
    private const array SETTINGS = [
        'self_deprecation' => 'SelfDeprecation',
        'direct_deprecation' => 'DirectDeprecation',
        'indirect_deprecation' => 'IndirectDeprecation',
        'deprecation' => 'Deprecation',
        'phpunit_deprecation' => 'PhpunitDeprecation',
        'notice' => 'Notice',
        'phpunit_notice' => 'PhpunitNotice',
        'warning' => 'Warning',
        'phpunit_warning' => 'PhpunitWarning',
        'risky' => 'Risky',
        'incomplete' => 'Incomplete',
        'skipped' => 'Skipped',
    ];

    /** The most of a message that is written down. */
    private const int LONGEST = 4000;

    /** A test can fork, and what it forks runs all of this too. */
    private int $process = 0;

    private ?IssueFilter $filter = null;

    /** @var array<string, bool> */
    private array $failsOn = ['error' => true];

    /** @var list<string> The settings that make PHPUnit stop before the end, as in its config. */
    private array $stopsOn = [];

    /** @var array<string, int>|null The mutant that is on in each test, when that is not the same one. */
    private ?array $each = null;

    /** The test that runs. */
    private ?string $test = null;

    private int $began = 0;

    /** When the class started whose tests run, and how long these took, in nanoseconds. */
    private int $classBegan = 0;

    private int $inTests = 0;

    /** When PHPUnit started a process for the next test. It tells of that test afterwards. */
    private ?int $childBegan = null;

    private bool $passed = true;

    /** It failed by something else than what is in `GIVEN`. */
    private bool $failed = false;

    /** @var array<string, true> What made it fail and is in `GIVEN`. */
    private array $gives = [];

    private bool $skipped = false;

    /** Why it was skipped, as PHPUnit or the test says it. */
    private string $why = '';

    /** The test never runs, because one that it needs has not passed. */
    private bool $blocked = false;

    /** @var array<string, true> */
    private array $issues = [];

    private string $message = '';

    /** How many assertions the test made. */
    private int $assertions = 0;

    public function bootstrap(Configuration $configuration, Facade $facade, ParameterCollection $parameters): void
    {
        $this->process = getmypid();
        $this->filter = new IssueFilter($configuration->source());
        foreach (self::SETTINGS as $kind => $setting) {
            $this->failsOn[$kind] = self::isSet($configuration, $setting);
        }
        foreach (self::STOPS as $setting) {
            if (method_exists($configuration, $setting) && $configuration->{$setting}()) {
                $this->stopsOn[] = $setting;
            }
        }
        $each = dirname((string) getenv('CHAOS_EVENTS')) . '/each';
        $this->each = is_file($each) ? json_decode((string) file_get_contents($each), true) : null;
        $facade->registerTracer($this);
        ChaosRuntime::event(['event' => 'ready', 'fails_on' => array_keys(array_filter($this->failsOn))]);
    }

    public function trace(Event $event): void
    {
        $method = self::EVENTS[$event::class] ?? null;
        if ($method !== null && getmypid() === $this->process) {
            $this->{$method}($event);
        }
    }

    private static function isSet(Configuration $configuration, string $setting): bool
    {
        // PHPUnit 13 works it out there. Older ones do it as below, with fewer settings.
        if (class_exists(FailurePolicy::class) && method_exists(FailurePolicy::class, "failOn{$setting}")) {
            return FailurePolicy::from($configuration)->{"failOn{$setting}"}();
        }
        $says = static fn (string $method): bool =>
            method_exists($configuration, $method) && $configuration->{$method}();

        return ($says('failOnAllIssues') || $says("failOn{$setting}")) && !$says("doNotFailOn{$setting}");
    }

    private function executionStarted(TestRunner\ExecutionStarted $event): void
    {
        ChaosRuntime::event(['event' => 'started']);
        ChaosRuntime::turn();
    }

    private function executionAborted(TestRunner\ExecutionAborted $event): void
    {
        ChaosRuntime::event(['event' => 'aborted', 'by' => $this->stopsOn]);
    }

    private function executionFinished(TestRunner\ExecutionFinished $event): void
    {
        $this->close();
        ChaosRuntime::outside('outside');
    }

    private function applicationFinished(PHPUnit\Event\Application\Finished $event): void
    {
        ChaosRuntime::event(['event' => 'finished', 'code' => $event->shellExitCode()]);
    }

    private function childStarted(TestRunner\ChildProcessStarted $event): void
    {
        ChaosRuntime::event(['event' => 'process']);
        // For a test of a class nothing was told yet, so what is open is one before it.
        if ($this->test === null || str_contains($this->test, '::')) {
            $this->close();
            $this->childBegan = hrtime(true);
            ChaosRuntime::event(['event' => 'child']);
        }
    }

    private function runnerIssue(
        TestRunner\WarningTriggered|TestRunner\NoticeTriggered|TestRunner\DeprecationTriggered $event,
    ): void {
        $this->outside('PHPUnit', self::KINDS[$event::class], $event->message());
    }

    /** As `issue`, outside of a test. Only PHPUnit 13 tells about these. */
    private function issueOutside(Event $event): void
    {
        $kind = self::KINDS[$event::class];
        if (
            $kind !== 'error'
            && (!$this->filter->shouldTestRunnerIssueBeProcessed($event) || $event->ignoredByBaseline())
        ) {
            return;
        }
        $message = "{$event->message()} in {$event->file()}:{$event->line()}";
        $this->outside('PHPUnit', $kind, $message, $this->counts($kind, $event));
    }

    /** Whether PHPUnit does not accept a run with this. */
    private function counts(string $kind, Event $event): bool
    {
        if ($kind !== 'deprecation' || !method_exists(FailurePolicy::class, 'failOnSelfDeprecation')) {
            return $this->failsOn[$kind];
        }
        $trigger = $event->trigger();

        return match (true) {
            $trigger->isSelf() => $this->failsOn['self_deprecation'],
            $trigger->isDirect() => $this->failsOn['direct_deprecation'],
            $trigger->isIndirect() => $this->failsOn['indirect_deprecation'],
            default => $this->failsOn['deprecation'],
        };
    }

    private function outside(string $place, string $kind, string $message, ?bool $fails = null): void
    {
        if ($fails ?? $this->failsOn[$kind]) {
            $isGiven = in_array($kind, self::GIVEN, true);
            $this->problem($place, $isGiven ? "{$kind}: {$message}" : $message, $isGiven);
        }
    }

    private function suiteStarted(TestSuite\Started $event): void
    {
        if ($event->testSuite()->isForTestClass()) {
            $this->close();
            $this->classBegan = hrtime(true);
            $this->inTests = 0;
            ChaosRuntime::event(['event' => 'class', 'name' => $event->testSuite()->name()]);
            ChaosRuntime::turn();
        }
    }

    private function suiteSkipped(TestSuite\Skipped $event): void
    {
        $this->close();
        ChaosRuntime::event([
            'event' => 'class_skipped',
            'name' => $event->testSuite()->name(),
            'tests' => $event->testSuite()->count(),
            'why' => substr($event->message(), 0, self::LONGEST),
        ]);
        if ($this->failsOn['skipped']) {
            $this->problem($event->testSuite()->name(), 'skipped: ' . $event->message());
        }
    }

    private function suiteFinished(TestSuite\Finished $event): void
    {
        if ($event->testSuite()->isForTestClass()) {
            $this->close();
            $millis = intdiv(hrtime(true) - $this->classBegan - $this->inTests, 1_000_000);
            ChaosRuntime::event(['event' => 'class_end', 'millis' => $millis]);
            ChaosRuntime::turn();
        }
    }

    private function beforeClassFailed(
        Tests\BeforeFirstTestMethodErrored|Tests\BeforeFirstTestMethodFailed $event,
    ): void {
        $this->close();
        $this->problem($event->testClassName(), $event->throwable()->asString());
    }

    private function afterClassFailed(
        Tests\AfterLastTestMethodErrored|Tests\AfterLastTestMethodFailed $event,
    ): void {
        $this->close();
        $this->problem($event->testClassName(), $event->throwable()->asString());
    }

    private function testStarted(Tests\PreparationStarted $event): void
    {
        $this->open($event->test());
    }

    private function testFinished(Tests\Finished $event): void
    {
        $this->open($event->test());
        $this->assertions = $event->numberOfAssertionsPerformed();
        $this->close();
    }

    private function testFailed(Tests\Errored|Tests\Failed $event): void
    {
        $this->open($event->test());
        $this->failed($event->throwable()->asString());
    }

    private function testSkipped(Tests\Skipped $event): void
    {
        // A test that skips itself has started, and one that waits for another never does.
        $waits = $this->test !== self::id($event->test()) && self::needs($event->test()) !== [];
        $this->skippedWith($event->test(), 'skipped', $event->message());
        $this->blocked = $waits;
    }

    private function testIncomplete(Tests\MarkedIncomplete $event): void
    {
        $this->skippedWith($event->test(), 'incomplete', $event->throwable()->message());
    }

    private function testRisky(Tests\ConsideredRisky $event): void
    {
        $this->open($event->test());
        $this->has('risky', $event->message());
    }

    /** What PHP or the project tells while a test runs, as far as the settings of the project count it. */
    private function issue(Event $event): void
    {
        if (!$this->filter->shouldBeProcessed($event)) {
            return;
        }
        $kind = self::KINDS[$event::class];
        if ($kind !== 'error' && $event->ignoredByBaseline()) {
            return;
        }
        $message = "{$event->message()} in {$event->file()}:{$event->line()}";
        $this->has($kind, $message, $this->counts($kind, $event));
    }

    private function phpunitIssue(
        Tests\PhpunitErrorTriggered
        |Tests\PhpunitWarningTriggered
        |Tests\PhpunitNoticeTriggered
        |Tests\PhpunitDeprecationTriggered $event,
    ): void {
        if (method_exists($event, 'ignoredByTest') && $event->ignoredByTest()) {
            return;
        }
        $kind = self::KINDS[$event::class];
        if ($this->test === self::id($event->test())) {
            $this->has($kind, $event->message());
        } else {
            // Such as a data provider that fails: there is no test to run then.
            $this->outside(self::id($event->test()), $kind, $event->message());
        }
    }

    /** PHPUnit 13 can try a test again that fails, which is still the same test. */
    private static function id(Test $test): string
    {
        $isAgain = method_exists($test, 'attempt') && $test->attempt() > 1;
        $end = $isAgain ? " (attempt {$test->attempt()} of {$test->maxAttempts()})" : '';

        return substr($test->id(), 0, strlen($test->id()) - strlen($end));
    }

    /**
     * The tests that this one names in `#[Depends]` or an attribute like it. `A::class` stands for
     * all tests of a class.
     *
     * @return list<string>
     */
    private static function needs(Test $test): array
    {
        $needs = [];
        foreach ($test instanceof TestMethod ? $test->metadata()->isDepends() : [] as $need) {
            $name = $need->isDependsOnClass() ? 'class' : $need->methodName();
            $needs[] = "{$need->className()}::{$name}";
        }

        return $needs;
    }

    private function open(Test $test): void
    {
        $id = self::id($test);
        if ($this->test === $id) {
            return;
        }
        $this->close();
        $this->test = $id;
        $this->began = $this->childBegan ?? hrtime(true);
        $this->childBegan = null;
        $this->passed = true;
        $this->failed = false;
        $this->gives = [];
        $this->skipped = false;
        $this->why = '';
        $this->blocked = false;
        $this->issues = [];
        $this->message = '';
        $this->assertions = 0;
        $told = ['event' => 'test', 'id' => $this->test, 'file' => $test->file()];
        if ($test instanceof TestMethod) {
            $method = "{$test->className()}::{$test->methodName()}";
            $told['depends'] = self::needs($test);
            // JSON cannot have another name, and a changed one would choose no test at all.
            $isText = json_encode([$method, $told['depends']]) !== false;
            $told['method'] = $isText ? $method : null;
            // A method can come from a class in another file, and PHPUnit wants that of the test.
            if (class_exists($test->className(), false)) {
                $told['file'] = (string) (new ReflectionClass($test->className()))->getFileName();
            }
        }
        if ($this->each !== null) {
            ChaosRuntime::turnOn($this->each[$told['method'] ?? ''] ?? 0);
        }
        ChaosRuntime::event($told);
        ChaosRuntime::turn();
    }

    private function close(): void
    {
        if ($this->test === null) {
            return;
        }
        $this->test = null;
        $took = hrtime(true) - $this->began;
        $this->inTests += $took;
        ChaosRuntime::event([
            'event' => 'test_end',
            'passed' => $this->passed,
            'skipped' => $this->skipped,
            'why' => $this->why,
            'blocked' => $this->blocked,
            'issues' => array_keys($this->issues),
            'message' => $this->message,
            'gives' => array_keys($this->gives),
            'only_gives' => $this->gives !== [] && !$this->failed,
            'millis' => intdiv($took, 1_000_000),
            'assertions' => $this->assertions,
        ]);
        ChaosRuntime::turn();
    }

    private function skippedWith(Test $test, string $kind, string $message): void
    {
        $this->open($test);
        $this->skipped = true;
        $this->why = substr($message, 0, self::LONGEST);
        $this->has($kind, $message);
    }

    private function has(string $kind, string $message, ?bool $fails = null): void
    {
        $this->issues[$kind] = true;
        if (!($fails ?? $this->failsOn[$kind])) {
            return;
        }
        $text = "{$kind}: {$message}";
        if (in_array($kind, self::GIVEN, true)) {
            $this->gives[$text] = true;
            $this->failedWith($text);
        } else {
            $this->failed($text);
        }
    }

    private function failed(string $message): void
    {
        $this->failed = true;
        $this->failedWith($message);
    }

    private function failedWith(string $message): void
    {
        $this->passed = false;
        if ($this->message === '') {
            $this->message = substr($message, 0, self::LONGEST);
        }
    }

    private function problem(string $place, string $message, bool $isGiven = false): void
    {
        ChaosRuntime::event([
            'event' => 'problem',
            'place' => $place,
            'message' => substr($message, 0, self::LONGEST),
            'is_given' => $isGiven,
        ]);
    }
}
