<?php

declare(strict_types=1);

namespace Tests;

use App\Signal;
use PHPUnit\Framework\TestCase;

final class SignalTest extends TestCase
{
    public function testSpeed(): void
    {
        self::assertSame(0, Signal::Stop->speed());
        self::assertSame(80, Signal::Go->speed());
    }

    public function testRead(): void
    {
        self::assertSame(Signal::Slow, Signal::read('slow'));
    }
}
