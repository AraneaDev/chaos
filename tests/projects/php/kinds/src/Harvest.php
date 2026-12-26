<?php

declare(strict_types=1);

namespace App;

final class Harvest
{
    public static function weigh(int $crates, int $each): int
    {
        $weight = 0;
        for ($i = 0; $i < $crates; $i++) {
            $weight += $each;
        }

        return $weight;
    }

    public static function grade(string $colour): int
    {
        switch ($colour) {
            case 'red':
                return 1;
            case 'green':
                return -2;
            default:
                return 0;
        }
    }

    public static function mayShip(bool $dry, bool $paid): bool
    {
        return $dry && !$paid;
    }
}
