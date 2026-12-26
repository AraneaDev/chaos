<?php

declare(strict_types=1);

namespace Tests;

use App\Rates;
use PHPUnit\Framework\TestCase;

final class RatesTest extends TestCase
{
    /** The first one to ask, so only this one loads the rates. */
    public function testNetherlands(): void
    {
        self::assertSame(21, Rates::of('nl'));
    }

    public function testBelgium(): void
    {
        self::assertSame(21, Rates::of('be'));
    }
}
