<?php

declare(strict_types=1);

namespace App;

final class Spare
{
    public static function half(int $amount): float
    {
        return $amount / 2;
    }
}
