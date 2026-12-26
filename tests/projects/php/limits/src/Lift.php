<?php

declare(strict_types=1);

namespace App;

final class Lift
{
    public static function carries(int $people): bool
    {
        return $people <= 8;
    }

    public static function isLate(int $minutes): bool
    {
        return $minutes >= 5;
    }

    public static function isGround(int $floor): bool
    {
        return $floor === 0;
    }
}
