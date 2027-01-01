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
    /** How deep to look for the line that loads a file. A test can call itself without end. */
    private const int DEEPEST = 200;

    /** What a trace calls the line that loads a file. */
    private const array LOADS = ['include', 'include_once', 'require', 'require_once'];

    private function __construct()
    {
    }

    /** Runs once, when this file is loaded: a test that changes the environment changes nothing. */
    public static function start(): void
    {
        $state = self::state();
        $mutant = getenv('CHAOS_MUTANT');
        $state->active = (int) $mutant;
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
            $state->tells = $state->tells || is_file(dirname($file) . '/tell_files');
        }
        // A test can also give a process only a part of its environment.
        $state->lost = $state->lost || ($files !== [] && $mutant === false);
        if ($state->lost) {
            self::event(['event' => 'lost']);
        }
    }

    /** Only in this process: one that a test starts has none on then. */
    public static function turnOn(int $mutant): void
    {
        self::state()->active = $mutant;
    }

    /** Writes down that the switch of this mutant was reached, and says if it is on. */
    public static function on(int $id): bool
    {
        static $state = null;
        $state ??= self::state();
        // Only PHPUnit's own process knows by itself that another test starts. Any other one can
        // live through several tests, and has to tell for each of them what it reaches.
        if ($state->turns !== [] && $state->own !== getmypid()) {
            $turn = self::turns($state);
            if ($turn !== $state->turn) {
                $state->turn = $turn;
                $state->reached = [];
            }
        }
        if (!($state->reached[$id] ?? false) && !(isset($state->reached[$id]) && isset($state->outside[$id]))) {
            self::note($id);
        }

        return $id === $state->active;
    }

    /** The same without writing it down, for code that runs before the switch itself. */
    public static function is(int $id): bool
    {
        return $id === self::state()->active;
    }

    /**
     * The audited file says that it runs. The token tells its copies apart. The mutants in
     * `$outside` are not in a function.
     *
     * @param list<int> $outside
     */
    public static function loaded(string $token, array $outside = []): void
    {
        $state = self::state();
        $state->loads = true;
        $state->outside += array_flip($outside);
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

    /** Tells which files this process has loaded that are not in the copy of the project. */
    public static function outside(string $event): void
    {
        // This file is in the folder beside that copy.
        $own = dirname(__DIR__) . '/';
        $isOutside = static fn (string $file): bool => !str_starts_with($file, $own);
        self::event(['event' => $event, 'files' => array_values(array_filter(get_included_files(), $isOutside))]);
        if (self::state()->tells) {
            self::event(['event' => 'files', 'files' => get_included_files()]);
        }
    }

    /**
     * From here on everything counts as not reached yet, in every process of this run. Only for the
     * process of PHPUnit itself.
     */
    public static function turn(): void
    {
        $state = self::state();
        $state->own = getmypid();
        $state->reached = [];
        $state->loads = false;
        foreach ($state->turns as $turns) {
            if (is_resource($turns)) {
                @fwrite($turns, '.');
            }
        }
        $state->turn = self::turns($state);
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
            // The mutants and tokens that are written down, as keys. A mutant has `false` as long as
            // only the loading of the audited file has reached it.
            'reached' => [],
            'loaded' => [],
            'subject' => null,
            // The files with events, open. There is more than one only without an environment.
            'files' => [],
            // Beside each of them, a file that gets a byte when a test starts or ends.
            'turns' => [],
            // How many bytes those had.
            'turn' => 0,
            // The process of PHPUnit itself, once its tests run.
            'own' => 0,
            // The audited file was loaded, in PHPUnit's own process since the last turn.
            'loads' => false,
            // The mutants that only the loading can reach, as keys. Once is enough for those: there
            // can be a loop around them.
            'outside' => [],
            // How many calls deep the line was that loaded it, the last time that was looked up.
            'depth' => 0,
            // Whether to tell every file that was loaded.
            'tells' => false,
            // The environment does not say which run this belongs to.
            'lost' => false,
        ];
    }

    private static function note(int $id): void
    {
        $state = self::state();
        $more = $state->lost ? ',"lost":true' : '';
        $isLoading = $state->loads && self::isLoading();
        if ($isLoading) {
            if (isset($state->reached[$id])) {
                return;
            }
            $more .= ',"loading":true';
            if ($state->own === getmypid()) {
                $more .= ',"once":true';
            }
        }
        $state->reached[$id] = !$isLoading;
        self::write("{\"event\":\"reached\",\"id\":{$id}{$more}}");
    }

    /**
     * Whether the audited file is being loaded. That happens once in a process, for the first test
     * that needs it, and every later test works with what came out of it.
     */
    private static function isLoading(): bool
    {
        $state = self::state();
        // While a file is loaded a loop in it can ask this very often, and nothing tells when that
        // is over. So it is looked up each time, first no deeper than where it was the last time.
        foreach ([$state->depth, self::DEEPEST] as $limit) {
            $calls = $limit > 0 ? debug_backtrace(DEBUG_BACKTRACE_IGNORE_ARGS, $limit) : [];
            // This one, `note` and `on`, which the audited file has called.
            $audited = $calls[2]['file'] ?? '';
            for ($at = count($calls) - 1; $at > 2; $at--) {
                if (in_array($calls[$at]['function'], self::LOADS, true) && ($calls[$at - 1]['file'] ?? '') === $audited) {
                    $state->depth = $at + 1;

                    return true;
                }
            }
        }

        return false;
    }

    private static function turns(stdClass $state): int
    {
        $bytes = 0;
        foreach ($state->turns as $turns) {
            // Half the time of `fstat`. A fork shares the place in the file, which is no harm here.
            if (is_resource($turns) && fseek($turns, 0, SEEK_END) === 0) {
                $bytes += (int) ftell($turns);
            }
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
            $state->turn = self::turns($state);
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
