<?php

declare(strict_types=1);

namespace Harbour\Money;

final class Coins
{
    public static function toCents(int $euros, int $cents): int
    {
        return $euros * 100 + $cents;
    }

    public static function isRound(int $cents): bool
    {
        return $cents % 100 === 0;
    }
}
