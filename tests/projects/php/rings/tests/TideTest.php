<?php

declare(strict_types=1);

namespace Tests;

use App\Tide;
use PHPUnit\Framework\TestCase;

final class TideTest extends TestCase
{
    public function testHeight(): void
    {
        self::assertSame(5, Tide::height(3));
    }
}
