<?php

declare(strict_types=1);

// PHP runs this before PHPUnit, as `auto_prepend_file`. Whatever the project does to the
// environment later, the helper has read it by then. PHPUnit also gives this setting to a process
// that it starts for one test.
//
// Nothing here may leave a variable behind, and all of it has to work before any autoloader.

require_once __DIR__ . '/chaos_runtime.php';

(static function (): void {
    // `--extension` wants a class that is there. What it needs is loaded from PHPUnit itself, which
    // does not load it again.
    $phpunit = dirname($_SERVER['SCRIPT_FILENAME'] ?? '');
    $needed = ["{$phpunit}/src/Runner/Extension/Extension.php", "{$phpunit}/src/Event/Tracer.php"];
    if (basename($_SERVER['SCRIPT_FILENAME'] ?? '') === 'phpunit' && is_file($needed[0])) {
        foreach ($needed as $file) {
            require_once $file;
        }
        require_once __DIR__ . '/chaos_extension.php';
        // A project that runs its tests in a random order gets the same one in every run. PHPUnit
        // would take the time as the seed, and another order can make a test fail by itself.
        $given = $_SERVER['argv'] ?? [];
        $at = array_search('--configuration', $given, true);
        $config = $at === false ? false : @file_get_contents($given[$at + 1] ?? '');
        $before = libxml_use_internal_errors(true);
        $document = new DOMDocument();
        if (is_string($config) && $config !== '' && $document->loadXML($config)) {
            $orders = explode(',', (string) $document->documentElement?->getAttribute('executionOrder'));
            // The last one counts. These say something else than the order.
            $orders = array_diff(array_map(trim(...), $orders), ['defects', 'depends', 'no-depends']);
            if (end($orders) === 'random') {
                // The old option wants to hear about the order too, and later releases of PHPUnit 13
                // warn about it.
                $options = (string) @file_get_contents("{$phpunit}/src/TextUI/Configuration/Cli/Builder.php");
                $seed = str_contains($options, "'random-seed=")
                    ? ['--random-seed', '1']
                    : ['--random-order', '--random-order-seed', '1'];
                array_splice($_SERVER['argv'], $at, 0, $seed);
            }
        }
        libxml_clear_errors();
        libxml_use_internal_errors($before);
        error_clear_last();

        return;
    }
    // A process that PHPUnit started for a test. A fork ends in the same way and is not that one.
    $process = getmypid();
    $tell = static function () use ($process): void {
        if (getmypid() === $process) {
            ChaosRuntime::outside('process_outside');
        }
    };
    register_shutdown_function(static function () use ($tell): void {
        $tell();
        // What the project does at the end can still load a file. When it calls `exit` there, PHP
        // runs nothing after it.
        register_shutdown_function($tell);
    });
})();

// The setting takes the place of one in the user's own settings files, so that file runs here, and
// outside of a function, as PHP would do it.
require_once (static function (): string {
    $more = explode(',', (string) php_ini_scanned_files());
    $own = null;
    foreach ([(string) php_ini_loaded_file(), ...array_map(trim(...), $more)] as $file) {
        $sections = $file === '' ? false : @parse_ini_file($file, true);
        foreach ($sections ?: [] as $name => $section) {
            // These two are only for a web server.
            if (is_array($section) && preg_match('/^(PATH|HOST)\s*=/i', (string) $name) !== 1) {
                $own = $section['auto_prepend_file'] ?? $own;
            } elseif ($name === 'auto_prepend_file') {
                $own = $section;
            }
        }
    }
    error_clear_last();

    return is_string($own) && !in_array($own, ['', 'none'], true) ? $own : __DIR__ . '/chaos_runtime.php';
})();
