<?php

declare(strict_types=1);

namespace Tests;

use App\Gate;
use PHPUnit\Framework\TestCase;

final class GateTest extends TestCase
{
    public function testAdult(): void
    {
        self::assertSame('open', Gate::enter(40));
    }

    public function testChild(): void
    {
        self::assertSame('closed', Gate::enter(9));
    }
}
