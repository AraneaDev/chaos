<?php

declare(strict_types=1);

namespace Tests;

use App\Lift;
use PHPUnit\Framework\TestCase;

final class LiftTest extends TestCase
{
    public function testCarriesEight(): void
    {
        self::assertTrue(Lift::carries(8));
    }

    public function testFiveMinutesIsLate(): void
    {
        self::assertTrue(Lift::isLate(5));
    }

    public function testGround(): void
    {
        self::assertTrue(Lift::isGround(0));
        self::assertFalse(Lift::isGround(2));
    }
}
