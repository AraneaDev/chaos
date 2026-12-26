<?php

declare(strict_types=1);

namespace App;

final class Countdown
{
    public static function steps(int $from): int
    {
        $steps = 0;
        while ($from > 0) {
            $from -= 1;
            $steps++;
        }

        return $steps;
    }
}
