<?php

declare(strict_types=1);

namespace Tests;

use App\Mouse;
use PHPUnit\Framework\TestCase;

final class MouseTest extends TestCase
{
    public function testGrow(): void
    {
        self::assertTrue((new Mouse())->grow(3)->isOld());
    }
}
