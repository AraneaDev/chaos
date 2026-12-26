<?php

declare(strict_types=1);

namespace Tests;

use App\Oak;
use PHPUnit\Framework\TestCase;

final class OakTest extends TestCase
{
    public function testGrow(): void
    {
        self::assertFalse((new Oak())->grow(150)->isOld());
    }
}
