<?php

declare(strict_types=1);

namespace App;

final class Fare
{
    public static function total(int $base, int $extra): int
    {
        return $base + $extra;
    }

    public static function isLong(int $kilometres): bool
    {
        return $kilometres > 100;
    }

    public static function refund(int $paid): int
    {
        return $paid - 5;
    }
}
