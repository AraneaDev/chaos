<?php

declare(strict_types=1);

// Compiles files for the runs after this one, and runs nothing of them. It gets a file with their
// paths, a zero byte between them, and the folder where opcache keeps what it has compiled.
(static function (string $list, string $folder): void {
    foreach (explode("\0", (string) file_get_contents($list)) as $file) {
        error_clear_last();
        try {
            @opcache_compile_file($file);
        } catch (Throwable) {
            // It is compiled again by the test that loads it, and fails there.
            continue;
        }
        // PHP tells this each time it compiles the file, and never for what is compiled already. A
        // test can fail because of it, so this file is compiled by each run.
        if (error_get_last() !== null) {
            foreach (scandir($folder) ?: [] as $version) {
                @unlink("{$folder}/{$version}{$file}.bin");
            }
        }
    }
    echo "\nchaos-compiled\n";
})($argv[1], $argv[2]);
