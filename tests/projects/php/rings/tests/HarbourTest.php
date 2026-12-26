<?php

declare(strict_types=1);

namespace Tests;

use App\Harbour;
use PHPUnit\Framework\TestCase;

final class HarbourTest extends TestCase
{
    public function testMayEnter(): void
    {
        self::assertTrue(Harbour::mayEnter(3, 9));
        self::assertFalse(Harbour::mayEnter(3, 1));
    }
}
