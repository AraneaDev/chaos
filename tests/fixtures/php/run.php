<?php

// Runs one file and prints what it did as JSON: what it noted and wrote, how it ended, and which
// switches it came past.

final class Run
{
    /** @var list<string> */
    public static array $log = [];
    public static ?string $end = null;

    public static function show(mixed $value): string
    {
        if (is_object($value) || is_array($value)) {
            return print_r($value, true);
        }

        return (is_float($value) ? var_export($value, true) : $value) . ' ' . gettype($value);
    }

    public static function finish(string $folder): void
    {
        $last = error_get_last();
        // The code can have used all of both.
        ini_set('memory_limit', '256M');
        set_time_limit(0);
        if (self::$end === null) {
            self::$end = 'stopped';
            if ($last !== null) {
                self::$end = "fatal {$last['message']} @{$last['line']}";
            }
        }
        $endless = '/Maximum execution time|Allowed memory size|too much|Maximum call stack size/';
        if (preg_match($endless, self::$end)) {
            self::$end = 'no end';
            self::$log = [];
            ob_get_clean();
        }
        $known = class_exists('ChaosRuntime', false);
        // The number of a class without a name depends on what else is in the file.
        $clean = fn (string $text): string => preg_replace(
            '/(class@anonymous)\0[^\s]*/',
            '$1',
            str_replace($folder, 'FOLDER', $text),
        );
        $result = [
            'end' => $clean(self::$end),
            'log' => array_map($clean, self::$log),
            'out' => $clean((string) ob_get_clean()),
            'reached' => $known ? ChaosRuntime::reached() : [],
            'tokens' => $known ? ChaosRuntime::tokens() : [],
        ];
        $flags = JSON_INVALID_UTF8_SUBSTITUTE | JSON_PARTIAL_OUTPUT_ON_ERROR;
        echo "\n", json_encode($result, $flags);
    }
}

function note(mixed ...$values): void
{
    if (count(Run::$log) >= 200) {
        throw new RangeError('too much');
    }
    Run::$log[] = implode(', ', array_map(Run::show(...), $values));
}

/** Notes what it gives back, or what it throws with the line. */
function tried(Closure $what): void
{
    try {
        note($what());
    } catch (Throwable $e) {
        note(get_class($e) . " {$e->getMessage()} @{$e->getLine()}");
    }
}

ob_start();
register_shutdown_function(Run::finish(...), dirname($argv[1]));
set_error_handler(static function (int $level, string $message, string $file, int $line): bool {
    // PHP 8.6 says this while it compiles. The file with all mutants in it still has the block that
    // an edit by hand takes away.
    if ($message === 'Returning from a finally block is deprecated') {
        return true;
    }
    note("error $level $message @$line");

    return true;
});

try {
    $value = (static fn (): mixed => require $GLOBALS['argv'][1])();
    Run::$end = 'value ' . Run::show($value);
    unset($value);
} catch (Throwable $e) {
    Run::$end = get_class($e) . " {$e->getMessage()} @{$e->getLine()}";
}
