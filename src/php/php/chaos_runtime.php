<?php

declare(strict_types=1);

/**
 * What the switches in an audited file ask. That file loads this one itself, so it also works in a
 * process that a test starts.
 *
 * What was reached goes to a file at once, one JSON value on a line, so that it is there however
 * the process ends. `events.rs` has the format. Without that file it stays in memory.
 *
 * A project can put static properties back between two tests, or call a test risky that changes
 * one. So there are none here: PHPUnit does not see the static variable of a method.
 */
final class ChaosRuntime
{
    /** How often to look if another test has started, in nanoseconds. */
    private const int LOOK_EVERY = 1_000_000;

    private function __construct()
    {
    }

    /** Runs once, when this file is loaded: a test that changes the environment changes nothing. */
    public static function start(): void
    {
        $state = self::state();
        $state->active = (int) getenv('CHAOS_MUTANT');
        $file = getenv('CHAOS_EVENTS');
        // Something else in the environment can have the same name, such as a Chaos around this one.
        if (is_string($file) && dirname($file, 2) === __DIR__) {
            $files = [$file];
        } else {
            $files = self::files();
            if ($files !== []) {
                $state->lost = true;
                $state->active = 0;
            }
        }
        foreach ($files as $file) {
            self::open($file);
        }
        if ($state->lost) {
            self::event(['event' => 'lost']);
        }
    }

    /** Writes down that the switch of this mutant was reached, and says if it is on. */
    public static function on(int $id): bool
    {
        static $state = null;
        $state ??= self::state();
        if (!isset($state->reached[$id]) || hrtime(true) >= $state->look) {
            self::note($id);
        }

        return $id === $state->active;
    }

    /** The same without writing it down, for code that runs before the switch itself. */
    public static function is(int $id): bool
    {
        return $id === self::state()->active;
    }

    /** The audited file says that it runs. The token tells its copies apart. */
    public static function loaded(string $token): void
    {
        $state = self::state();
        if (!isset($state->loaded[$token])) {
            $state->loaded[$token] = true;
            self::event(['event' => 'loaded', 'token' => $token]);
        }
    }

    /** Writes one line for Chaos. */
    public static function event(array $event): void
    {
        $flags = JSON_INVALID_UTF8_SUBSTITUTE | JSON_PARTIAL_OUTPUT_ON_ERROR | JSON_UNESCAPED_SLASHES;
        self::write((string) json_encode($event, $flags));
    }

    /** From here on everything counts as not reached yet, in every process of this run. */
    public static function turn(): void
    {
        $state = self::state();
        $state->reached = [];
        foreach ($state->turns as $turns) {
            if (is_resource($turns)) {
                @fwrite($turns, '.');
            }
        }
        $state->turn = self::turns();
    }

    /** An object that is identical to nothing else, for an arm that is never chosen. */
    public static function nothing(): object
    {
        return new self();
    }

    /**
     * Gives back what it gets. PHP only lets a call stand where a parameter can be a reference,
     * so a switch around a call goes in here.
     */
    public static function value(mixed $value): mixed
    {
        return $value;
    }

    /** Keeps what a `match` is about, for an arm that throws what PHP throws without one. */
    public static function subject(mixed $value): mixed
    {
        return self::state()->subject = $value;
    }

    /** What `subject` got, which is not kept any longer. */
    public static function unmatched(): mixed
    {
        $state = self::state();
        $value = $state->subject;
        $state->subject = null;

        return $value;
    }

    /** What to read a property from instead of from `null`, once that has given its warning. */
    public static function missing(mixed $value): object
    {
        return new self();
    }

    /** Only for `missing`. */
    public function __get(string $name): mixed
    {
        return null;
    }

    /**
     * What was reached since the last time this was asked, when it stays in memory.
     *
     * @return list<int>
     */
    public static function reached(): array
    {
        $state = self::state();
        $reached = array_keys($state->reached);
        $state->reached = [];

        return $reached;
    }

    /** @return list<string> */
    public static function tokens(): array
    {
        return array_map(strval(...), array_keys(self::state()->loaded));
    }

    private static function state(): stdClass
    {
        static $state = null;

        return $state ??= (object) [
            // The mutant that is switched on, 0 for none.
            'active' => 0,
            // The mutants and tokens that are written down, as keys.
            'reached' => [],
            'loaded' => [],
            'subject' => null,
            // The files with events, open. There is more than one only without an environment.
            'files' => [],
            // Beside each of them, a file that gets a byte when a test starts or ends.
            'turns' => [],
            // How many bytes those had, and when to look again.
            'turn' => 0,
            'look' => PHP_INT_MAX,
            // The environment does not say which run this belongs to.
            'lost' => false,
        ];
    }

    private static function note(int $id): void
    {
        $state = self::state();
        // A process that goes on through several tests has to tell for each what it reaches.
        if ($state->turns !== [] && hrtime(true) >= $state->look) {
            $state->look = hrtime(true) + self::LOOK_EVERY;
            $turn = self::turns();
            if ($turn !== $state->turn) {
                $state->turn = $turn;
                $state->reached = [];
            }
        }
        if (!isset($state->reached[$id])) {
            $state->reached[$id] = true;
            $lost = $state->lost ? ',"lost":true' : '';
            self::write("{\"event\":\"reached\",\"id\":{$id}{$lost}}");
        }
    }

    private static function turns(): int
    {
        $bytes = 0;
        foreach (self::state()->turns as $turns) {
            // Of an open file PHP does not remember the size.
            $bytes += is_resource($turns) ? (int) (fstat($turns)['size'] ?? 0) : 0;
        }

        return $bytes;
    }

    /** One call to the system for the whole line, at the end of the file: lines never mix. */
    private static function write(string $line): void
    {
        foreach (self::state()->files as $file) {
            // The line end before it ends what a process that was killed has left of a line.
            if (is_resource($file)) {
                @fwrite($file, "\n{$line}\n");
            }
        }
    }

    private static function open(string $path): void
    {
        $state = self::state();
        // With `e` a program that a test starts does not get the open file.
        $file = @fopen($path, 'abe');
        $turns = @fopen("{$path}.turns", 'abe');
        if ($file !== false) {
            $state->files[] = $file;
        }
        if ($turns !== false) {
            $state->turns[] = $turns;
            $state->turn = self::turns();
            $state->look = 0;
        }
    }

    /**
     * The files with events of every run that uses this folder.
     *
     * @return list<string>
     */
    private static function files(): array
    {
        $files = [];
        foreach (@scandir(__DIR__) ?: [] as $folder) {
            $file = __DIR__ . "/{$folder}/events";
            if (str_starts_with($folder, 'w-') && is_file($file)) {
                $files[] = $file;
            }
        }

        return $files;
    }
}

ChaosRuntime::start();
