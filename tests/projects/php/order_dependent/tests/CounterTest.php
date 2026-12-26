<?php

declare(strict_types=1);

namespace Tests;

use App\Counter;
use PHPUnit\Framework\TestCase;

final class CounterTest extends TestCase
{
    public function testFirst(): void
    {
        self::assertSame(1, Counter::next());
    }

    /** Fails when it runs without the test above. */
    public function testSecond(): void
    {
        self::assertSame(3, Counter::next());
    }

    public function testIsEven(): void
    {
        self::assertTrue(Counter::isEven(4));
    }
}
