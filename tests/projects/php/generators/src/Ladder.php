<?php

declare(strict_types=1);

namespace App;

final class Ladder
{
    /** @return \Generator<int, int, mixed, string> */
    public static function climb(int $rungs): \Generator
    {
        for ($rung = 1; $rung <= $rungs; $rung++) {
            yield $rung * 10;
        }

        return 'top';
    }

    /** @return \Generator<int, int> */
    public static function twice(int $rungs): \Generator
    {
        yield from self::climb($rungs);
        yield 0;
    }
}
