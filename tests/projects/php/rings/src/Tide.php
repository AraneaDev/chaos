<?php

declare(strict_types=1);

namespace App;

final class Tide
{
    public static function height(int $metres): int
    {
        return $metres + 2;
    }

    public static function isHigh(int $metres): bool
    {
        return $metres > 4;
    }

    public static function depth(int $metres): int
    {
        return $metres - 1;
    }
}
