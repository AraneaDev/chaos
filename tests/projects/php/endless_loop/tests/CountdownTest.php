<?php

declare(strict_types=1);

namespace Tests;

use App\Countdown;
use PHPUnit\Framework\TestCase;

final class CountdownTest extends TestCase
{
    public function testSteps(): void
    {
        self::assertSame(3, Countdown::steps(3));
    }
}
