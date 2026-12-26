<?php

declare(strict_types=1);

namespace Tests;

use App\Knot;
use PHPUnit\Framework\TestCase;

final class KnotTest extends TestCase
{
    public function testTie(): void
    {
        self::assertSame(4, Knot::tie(9, 5));
        self::assertSame(6, Knot::tie(2, 3));
    }
}
