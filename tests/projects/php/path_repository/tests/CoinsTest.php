<?php

declare(strict_types=1);

namespace Tests;

use Harbour\Money\Coins;
use PHPUnit\Framework\TestCase;

final class CoinsTest extends TestCase
{
    public function testToCents(): void
    {
        self::assertSame(250, Coins::toCents(2, 50));
    }

    public function testIsRound(): void
    {
        self::assertTrue(Coins::isRound(300));
    }
}
