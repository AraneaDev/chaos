<?php

declare(strict_types=1);

namespace App;

final class Mode
{
    public static function start(int $level): int
    {
        define('APP_LEVEL', $level + 1);

        return APP_LEVEL;
    }

    public static function isLoud(int $level): bool
    {
        return $level > 5;
    }
}
