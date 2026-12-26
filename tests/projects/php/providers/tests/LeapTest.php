<?php

declare(strict_types=1);

namespace Tests;

use App\Leap;
use PHPUnit\Framework\Attributes\DataProvider;
use PHPUnit\Framework\TestCase;

final class LeapTest extends TestCase
{
    /** @return iterable<string, array{int, bool}> */
    public static function years(): iterable
    {
        yield 'a usual year' => [2023, false];
        yield 'a leap year' => [2024, true];
        yield 'a century' => [1900, false];
    }

    #[DataProvider('years')]
    public function testIsLeap(int $year, bool $expected): void
    {
        self::assertSame($expected, Leap::isLeap($year));
    }
}
