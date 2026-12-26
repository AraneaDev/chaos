<?php

declare(strict_types=1);

namespace App;

final class Counter
{
    private static int $value = 0;

    public static function next(): int
    {
        self::$value = self::$value * 2 + 1;

        return self::$value;
    }

    public static function isEven(int $number): bool
    {
        return $number % 2 === 0;
    }
}
