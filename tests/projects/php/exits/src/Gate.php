<?php

declare(strict_types=1);

namespace App;

final class Gate
{
    public static function enter(int $age): string
    {
        if ($age < 0) {
            exit(3);
        }

        return $age >= 18 ? 'open' : 'closed';
    }
}
