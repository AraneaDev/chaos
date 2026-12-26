<?php

declare(strict_types=1);

namespace App;

final class Rates
{
    /** @var array<string, int>|null */
    private static ?array $all = null;

    public static function of(string $country): int
    {
        self::$all ??= self::load();

        return self::$all[$country];
    }

    /** @return array<string, int> */
    private static function load(): array
    {
        return ['nl' => 20 + 1, 'be' => 7 * 3];
    }
}
