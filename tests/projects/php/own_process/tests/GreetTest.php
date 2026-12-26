<?php

declare(strict_types=1);

namespace Tests;

use PHPUnit\Framework\TestCase;

final class GreetTest extends TestCase
{
    private const string BIN = __DIR__ . '/../bin/';

    public function testGreets(): void
    {
        exec(escapeshellarg(PHP_BINARY) . ' ' . escapeshellarg(self::BIN . 'greet.php') . ' 2', $lines, $code);

        self::assertSame('hello hello hello', trim($lines[0]));
        self::assertSame(0, $code);
    }

    public function testIsRude(): void
    {
        $greet = proc_open([PHP_BINARY, self::BIN . 'greet.php', '1', 'rude'], [1 => ['pipe', 'w']], $pipes);
        self::assertIsResource($greet);
        stream_get_contents($pipes[1]);

        self::assertGreaterThan(0, proc_close($greet));
    }

    /** With an empty environment, so this process does not know that it is part of an audit. */
    public function testEchoes(): void
    {
        $echo = proc_open([PHP_BINARY, self::BIN . 'echo.php'], [], $pipes, null, []);
        self::assertIsResource($echo);

        self::assertSame(2, proc_close($echo));
    }
}
