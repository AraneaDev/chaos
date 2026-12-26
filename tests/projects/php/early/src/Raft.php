<?php

declare(strict_types=1);

namespace App;

final class Raft
{
    public static int $sunk = 0;

    public function __construct(private int $logs)
    {
    }

    public function __destruct()
    {
        self::$sunk += 2;
    }

    public static function logsFor(int $people): int
    {
        return $people * 3;
    }

    public static function isWide(int $logs): bool
    {
        return $logs > 7;
    }

    public function floats(): bool
    {
        return $this->logs !== 1;
    }
}
