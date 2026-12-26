<?php

declare(strict_types=1);

namespace App;

final class Greeter
{
    public static function times(int $asked): int
    {
        return $asked + 1;
    }

    public static function code(bool $rude): int
    {
        return $rude ? 4 : 0;
    }

    public static function echoes(int $heard): int
    {
        return $heard - 1;
    }
}
