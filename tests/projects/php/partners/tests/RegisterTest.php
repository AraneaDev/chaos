<?php

declare(strict_types=1);

namespace Tests;

use App\Register;
use PHPUnit\Framework\TestCase;

final class RegisterTest extends TestCase
{
    public function testTidy(): void
    {
        self::assertSame(['Bo', 'Al'], Register::tidy(['Al', '', 'Bo']));
    }

    public function testBest(): void
    {
        self::assertSame(7, Register::best(7, 4));
    }

    public function testShout(): void
    {
        self::assertSame('HI', Register::shout('HI'));
    }
}
