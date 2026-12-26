<?php

/*
 * Tells which test files PHPUnit runs for a config, and what it loads before all of them. It uses
 * the classes with which PHPUnit reads its config, and loads nothing of the project.
 *
 * `phpunit --list-test-files` is no way to ask: it loads every test and runs the data providers.
 */

declare(strict_types=1);

(static function (string $composer, string $config): void {
    $files = require "{$composer}/autoload_classmap.php";
    spl_autoload_register(static function (string $class) use ($files): void {
        if (isset($files[$class])) {
            require_once $files[$class];
        }
    });
    $iterator = new SebastianBergmann\FileIterator\Facade();
    $answer = ['suites' => false, 'files' => [], 'before' => [], 'classes' => []];
    // Composer loads these in every process.
    if (is_file("{$composer}/autoload_files.php")) {
        $answer['before'] = array_values(require "{$composer}/autoload_files.php");
    }
    $suites = [];
    $wanted = [];
    $excluded = [];
    if ($config !== '') {
        $loader = new ReflectionClass(PHPUnit\TextUI\XmlConfiguration\Loader::class);
        // Later releases tell it where its warnings go.
        $emitter = $loader->getConstructor() === null ? [] : [PHPUnit\Event\Facade::emitter()];
        $loaded = $loader->newInstanceArgs($emitter)->load($config);
        $settings = $loaded->phpunit();
        if ($settings->hasBootstrap()) {
            $answer['before'][] = $settings->bootstrap();
        }
        // Not in the first releases of PHPUnit 12.
        if (method_exists($settings, 'bootstrapForTestSuite')) {
            array_push($answer['before'], ...array_values($settings->bootstrapForTestSuite()));
        }
        foreach ($loaded->extensions() as $extension) {
            $answer['classes'][] = $extension->className();
        }
        $wanted = $settings->hasDefaultTestSuite() ? explode(',', $settings->defaultTestSuite()) : [];
        $suites = $loaded->testSuite();
        foreach ($loaded->groups()->exclude()->asArray() as $group) {
            $excluded[] = $group->name();
        }
    }
    $fits = static fn (object $entry): bool => version_compare(
        PHP_VERSION,
        $entry->phpVersion(),
        $entry->phpVersionOperator()->asString(),
    );
    // All tests of an entry are in its groups, and by its path alone a file has none of them. The
    // first entry with a file counts.
    $seen = [];
    $add = static function (object $entry, array $files) use (&$answer, &$seen, $excluded): void {
        // Not in all releases of PHPUnit 12.
        $groups = method_exists($entry, 'groups') ? $entry->groups() : [];
        foreach ($files as $file) {
            if (!isset($seen[$file]) && array_intersect($groups, $excluded) === []) {
                $answer['files'][] = $file;
            }
            $seen[$file] = true;
        }
    };
    foreach ($suites as $suite) {
        $answer['suites'] = true;
        if ($wanted !== [] && !in_array($suite->name(), $wanted, true)) {
            continue;
        }
        $exclude = array_map(static fn ($file) => $file->path(), $suite->exclude()->asArray());
        foreach ($suite->directories() as $directory) {
            if ($fits($directory)) {
                $add($directory, $iterator->getFilesAsArray(
                    $directory->path(),
                    $directory->suffix(),
                    $directory->prefix(),
                    $exclude,
                ));
            }
        }
        foreach ($suite->files() as $file) {
            if ($fits($file)) {
                $add($file, [$file->path()]);
            }
        }
    }
    echo "\nchaos-php\n", json_encode($answer, JSON_THROW_ON_ERROR), "\n";
})($argv[1], $argv[2]);
