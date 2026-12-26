<?php

declare(strict_types=1);

namespace App;

final class Harbour
{
    public static function mayEnter(int $draught, int $metres): bool
    {
        return Tide::isHigh($metres) && $draught === 3;
    }
}
