<?php

declare(strict_types=1);

namespace App\Dice;

const SIDES = 6;

function wrap(int $eyes): int
{
    return $eyes % SIDES + 1;
}

function isDouble(int $first, int $second): bool
{
    return $first === $second;
}

if (!function_exists('App\Dice\roll')) {
    function roll(int $seed): int
    {
        return wrap($seed * 7);
    }
}
