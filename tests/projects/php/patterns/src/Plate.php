<?php

declare(strict_types=1);

namespace App;

final class Plate
{
    public static function isValid(string $plate): bool
    {
        return preg_match('/^[A-Z]{2}\d+$/', $plate) === 1;
    }
}
