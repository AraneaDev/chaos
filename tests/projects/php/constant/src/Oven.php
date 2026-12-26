<?php

declare(strict_types=1);

namespace App;

final class Oven
{
    public const int HOTTEST = 200 + 50;

    private const array PROGRAMS = ['bread' => 45, 'cake' => 30];

    private int $degrees = 20;

    public function heat(int $by = 10): int
    {
        $this->degrees = min(self::HOTTEST, $this->degrees + $by);

        return $this->degrees;
    }

    public static function minutes(string $program): int
    {
        return self::PROGRAMS[$program] ?? 0;
    }
}
