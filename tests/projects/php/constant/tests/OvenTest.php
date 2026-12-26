<?php

declare(strict_types=1);

namespace Tests;

use App\Oven;
use PHPUnit\Framework\TestCase;

final class OvenTest extends TestCase
{
    public function testHeat(): void
    {
        self::assertSame(30, (new Oven())->heat());
    }

    public function testStopsAtTheHottest(): void
    {
        self::assertSame(250, (new Oven())->heat(900));
    }

    public function testMinutes(): void
    {
        self::assertSame(45, Oven::minutes('bread'));
    }
}
