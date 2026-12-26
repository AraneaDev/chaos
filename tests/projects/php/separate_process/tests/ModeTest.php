<?php

declare(strict_types=1);

namespace Tests;

use App\Mode;
use PHPUnit\Framework\Attributes\RunInSeparateProcess;
use PHPUnit\Framework\TestCase;

final class ModeTest extends TestCase
{
    #[RunInSeparateProcess]
    public function testStart(): void
    {
        self::assertSame(3, Mode::start(2));
    }

    #[RunInSeparateProcess]
    public function testStartAgain(): void
    {
        self::assertSame(8, Mode::start(7));
    }

    #[RunInSeparateProcess]
    public function testIsLoud(): void
    {
        self::assertTrue(Mode::isLoud(9));
    }
}
