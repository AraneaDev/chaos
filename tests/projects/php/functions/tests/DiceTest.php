<?php

declare(strict_types=1);

namespace Tests;

use PHPUnit\Framework\TestCase;
use function App\Dice\isDouble;
use function App\Dice\roll;
use function App\Dice\wrap;

final class DiceTest extends TestCase
{
    public function testWrap(): void
    {
        self::assertSame(3, wrap(8));
    }

    public function testIsDouble(): void
    {
        self::assertTrue(isDouble(4, 4));
    }

    public function testRoll(): void
    {
        self::assertSame(3, roll(2));
    }
}
