<?php

declare(strict_types=1);

namespace Tests;

use App\Fare;
use PHPUnit\Framework\TestCase;

final class FareTest extends TestCase
{
    public function testTotal(): void
    {
        self::assertSame(3, Fare::total(1, 2));
    }

    public function testIsLong(): void
    {
        self::assertTrue(Fare::isLong(500));
    }
}
