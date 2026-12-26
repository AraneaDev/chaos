<?php

declare(strict_types=1);

namespace Tests;

use App\Harvest;
use PHPUnit\Framework\TestCase;

final class HarvestTest extends TestCase
{
    public function testWeigh(): void
    {
        self::assertSame(12, Harvest::weigh(3, 4));
    }

    public function testGrade(): void
    {
        self::assertSame(1, Harvest::grade('red'));
        self::assertSame(-2, Harvest::grade('green'));
    }

    public function testMayShip(): void
    {
        self::assertTrue(Harvest::mayShip(true, false));
        self::assertFalse(Harvest::mayShip(false, true));
    }
}
